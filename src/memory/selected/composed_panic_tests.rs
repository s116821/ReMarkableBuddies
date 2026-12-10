use crate::{conversation::*, storage::*};
use remarkable_open_sdk::{
    capture::{synthetic::*, *},
    mock::MockPlatform,
    Platform,
};
use std::{collections::BTreeMap, io::Cursor, path::PathBuf, sync::Arc, time::Duration};

#[test]
fn selected_writer_join_panic_consumes_view_without_publication() {
    use crate::{
        memory::{self, Provider},
        retrieval::{NormalizedDocument, SourceFormat, SourceUnit},
    };
    let fixture = Fixture::new();
    let store = fixture.open();
    let ledger = Ledger::new(store.clone());
    let conversation = Uuid::new_v4();
    let document = Uuid::new_v4();
    ledger.create(conversation, Uuid::new_v4(), 1).unwrap();
    let identity = memory::catalog::Identity {
        group: Uuid::new_v4(),
        profile: Uuid::new_v4(),
        binding_sha256: digest(b"Writer panic fixture"),
    };
    let scope = identity
        .aggregate_scope(&memory::catalog::Owner::Document { document })
        .unwrap();
    let root = store
        .heads(Namespace::Conversation, conversation)
        .unwrap()
        .pop()
        .unwrap();
    let raw = serde_json::to_vec(&root).unwrap();
    let hash = digest(&raw);
    let selected = Manifest {
        format: FORMAT,
        transaction_id: Uuid::new_v4(),
        scope: Scope::SelectedRecords,
        records: vec![ObjectRef {
            sha256: hash.clone(),
            bytes: raw.len() as u64,
        }],
        record_namespaces: BTreeMap::from([(hash.clone(), Namespace::Conversation)]),
        media: vec![],
        media_coverage: vec![],
    };
    let publication = store
        .initialize_selected(
            &scope,
            crate::storage::selection::SelectionChange {
                operation: Uuid::new_v4(),
                accepted_base_sha256: digest(b"base"),
                selected,
                retained: vec![],
            },
            BTreeMap::from([(hash, raw)]),
        )
        .unwrap();
    let writer = SelectedAdmission::new(store.clone(), scope).unwrap();
    let operation = Uuid::new_v4();
    let normalized = NormalizedTextSource::new(
        conversation,
        crate::writer::stage(operation, "user"),
        NormalizedDocument {
            document,
            format: SourceFormat::Notebook,
            source_sha256: digest(b"source"),
            extractor_revision: "panic-fixture".into(),
            units: vec![SourceUnit {
                page: Some(1),
                section: None,
                text: "study notes x = 7".into(),
            }],
        },
        TextScope::SuppliedNotebook,
        None,
    )
    .unwrap();
    let req = SelectedWriterPrepare {
        operation,
        root: IntentRecordRef {
            namespace: root.namespace,
            record_id: root.record_id,
            revision_id: root.revision_id,
            object: ObjectRef {
                sha256: digest(&serde_json::to_vec(&root).unwrap()),
                bytes: serde_json::to_vec(&root).unwrap().len() as u64,
            },
        },
        request: "study notes".into(),
        source: SelectedWriterSource::Generate { normalized },
    };
    let SelectedWriterPreparation::Fresh { prepared, .. } = writer
        .prepare_selected_writer(&publication.token, req, 2)
        .unwrap()
    else {
        panic!("fresh Writer prep")
    };
    let memory = super::SelectedMemory::new(store.clone(), identity).unwrap();
    memory
        .initialize_selection(super::InitializeSelection {
            operation: Uuid::new_v4(),
            accepted_base_sha256: digest(b"catalog"),
            registrations: vec![],
        })
        .unwrap();
    let view = memory
        .query(&memory::Query::new("study notes".into(), 2))
        .unwrap();
    let finish = SelectedWriterFinish {
        operation: crate::writer::stage(operation, "finish"),
        prepared: *prepared,
        assistant: crate::writer::stage(operation, "draft"),
        outcome: Outcome::Generated,
        text: Some("# Study\n\nx = 7".into()),
        updated_ms: 3,
    };
    let before = serde_json::to_vec(&store.manifests().unwrap()).unwrap();
    let arm = PanicArm::new();
    assert!(std::panic::catch_unwind(std::panic::AssertUnwindSafe(
        || memory.publish_selected_writer(&view, &writer, finish.clone())
    ))
    .is_err());
    assert!(super::PANIC_AFTER_CONSUMPTION_WITNESSED.with(|v| v.get()));
    drop(arm);
    assert!(memory
        .publish_selected_writer(&view, &writer, finish)
        .is_err());
    assert_eq!(
        serde_json::to_vec(&store.manifests().unwrap()).unwrap(),
        before
    );
    assert!(store
        .selected_receipt(
            publication.token.scope(),
            crate::writer::stage(operation, "finish")
        )
        .unwrap()
        .is_none());
}

struct Fixture(PathBuf);
impl Fixture {
    fn new() -> Self {
        Self(std::env::temp_dir().join(format!("buddy-sdk-facts-{}", Uuid::new_v4())))
    }
    fn open(&self) -> Arc<Store> {
        Arc::new(
            Store::open(StorePaths {
                data: self.0.join("data"),
                cache: self.0.join("cache"),
                credentials: self.0.join("secrets"),
            })
            .unwrap(),
        )
    }
}
impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

#[test]
fn selected_reader_omits_verified_deleted_ordinary_memory_after_preparation() -> anyhow::Result<()>
{
    use crate::{
        memory::{self, Provider},
        storage::{compound_generation, sync::mode::SyncModeChoice},
    };

    #[derive(Default)]
    struct Model(Vec<String>);
    impl crate::LLMEngine for Model {
        fn add_text_content(&mut self, text: &str) {
            self.0.push(text.to_owned());
        }
        fn add_image_content(&mut self, _: &str) {}
        fn clear_content(&mut self) {
            self.0.clear();
        }
        fn execute(&mut self) -> anyhow::Result<String> {
            Ok("ANSWER: Modeled answer.".into())
        }
    }
    for deleted in [false, true] {
        let fixture = Fixture::new();
        let source = fixture.open();
        let ledger = Ledger::new(source.clone());
        let conversation = Uuid::new_v4();
        ledger.create(conversation, Uuid::new_v4(), 1)?;
        let identity = memory::catalog::Identity {
            group: Uuid::new_v4(),
            profile: Uuid::new_v4(),
            binding_sha256: digest(b"shared Reader fixture"),
        };
        let fact = |claim: &str, value: &str, conversation| memory::Fact {
            key: memory::Key {
                profile: identity.profile,
                scope: memory::Scope::Global,
                fact: Uuid::new_v4(),
            },
            claim: claim.into(),
            value: value.into(),
            subject: "gravity".into(),
            tags: vec![],
            provenance: memory::Provenance {
                basis: memory::Basis::UserConfirmed,
                description: "Explicitly supplied memory".into(),
                conversation,
                turn: None,
                source: None,
            },
            confidence_basis_points: 9000,
            observed_ms: 1,
            expires_ms: None,
        };
        let copied = fact(
            "gravity value",
            "Retained ordinary value",
            Some(conversation),
        );
        let independent = fact("gravity convention", "Independent value", None);
        let ambiguous = fact(
            "gravity notes",
            "Unresolved conversation ID",
            Some(conversation),
        );
        let ordinary = memory::LocalMemory::new_local(source.clone(), identity.profile)?;
        ordinary.put(memory::Mutation {
            operation: Uuid::new_v4(),
            expected: Default::default(),
            fact: copied.clone(),
        })?;
        drop(ordinary);
        if deleted {
            // The logical Store deletion leaves the true root parent for preparation.
            ledger.delete(
                conversation,
                Uuid::new_v4(),
                ledger.expected(Namespace::Conversation, conversation)?,
                None,
            )?;
        }
        let paths = source.paths.clone();
        let mode = serde_json::to_value(source.sync_mode_snapshot()?.token)?;
        let preparation = compound_generation::Request {
            operation: Uuid::new_v4(),
            actor: source.actor_id,
            source_generation: serde_json::from_slice(&std::fs::read(paths.data.join("CURRENT"))?)?,
            group: identity.group,
            binding_sha256: identity.binding_sha256.clone(),
            expected_mode: compound_generation::ModeEvidence {
                actor: source.actor_id,
                sha256: serde_json::from_value(mode["sha256"].clone())?,
            },
        };
        drop(ledger);
        drop(source);
        let prepared = Store::prepare_shared_notebook(paths.clone(), preparation)?;
        prepared.set_sync_mode(
            &prepared.sync_mode_snapshot()?.token,
            Uuid::new_v4(),
            SyncModeChoice::SharedGroup {
                group: identity.group,
                binding_sha256: identity.binding_sha256.clone(),
                root_id: "synthetic-root".into(),
            },
        )?;
        let mut registrations = Vec::new();
        let selected = super::SelectedMemory::new(Arc::new(prepared), identity.clone())?;
        for item in [&copied, &independent, &ambiguous] {
            let receipt = selected.initialize_aggregate(super::InitializeAggregate {
                operation: Uuid::new_v4(),
                accepted_base_sha256: digest(b"explicit fact setup"),
                fact: item.clone(),
            })?;
            registrations.push(receipt.registration.unwrap());
        }
        selected.initialize_selection(super::InitializeSelection {
            operation: Uuid::new_v4(),
            accepted_base_sha256: digest(b"explicit catalog setup"),
            registrations,
        })?;
        drop(selected);
        let store = Arc::new(Store::open(paths)?);
        let selected = super::SelectedMemory::new(store.clone(), identity)?;
        let query = memory::Query::new("gravity".into(), 2);
        assert_eq!(selected.query(&query)?.context.facts.len(), 3);
        let view = selected.query_selected_reader(&query, super::budget())?;
        let mut model = Model::default();
        memory::context::answer_with_selected_view(
            &mut model,
            &query.text,
            &["synthetic image".into()],
            &view,
            &store,
            None,
            &mut || Ok(()),
        )?;
        let submitted = model.0.join("\n");
        assert_eq!(submitted.contains(&copied.value), !deleted);
        assert!(submitted.contains(&independent.value));
        assert!(submitted.contains(&ambiguous.value));
    }
    Ok(())
}
fn sdk(id: Uuid) -> remarkable_open_sdk::Uuid {
    remarkable_open_sdk::Uuid::parse(&id.to_string()).unwrap()
}
fn png(image: &image::DynamicImage) -> Vec<u8> {
    let mut bytes = Cursor::new(Vec::new());
    image.write_to(&mut bytes, image::ImageFormat::Png).unwrap();
    bytes.into_inner()
}
fn batch(device: Uuid, document: Uuid, page: Uuid) -> CapturedBatch {
    let source = MockPlatform::new(sdk(device), sdk(document), vec![sdk(page)], sdk(page))
        .observe_page()
        .unwrap();
    let native = image::DynamicImage::ImageRgba8(image::RgbaImage::from_fn(4, 6, |x, y| {
        image::Rgba([(x * 40) as u8, (y * 30) as u8, 10, 255])
    }));
    let acquisition = Acquisition {
        before: source.clone(),
        after: source.clone(),
        rendered_owner: source.clone(),
        render_generation: u64::MAX,
        buffer_generation: u64::MAX,
        input_changed: false,
        interval: [
            Duration::new((1u64 << 53) + 1, 123_456_789),
            Duration::new(u64::MAX - 1, 999_999_999),
        ],
        viewport_revision: "fixture-viewport".into(),
        conversion_procedure: "fixture-rgba8".into(),
        procedure_revision: "fixture-generation-check".into(),
        native_png: png(&native),
        native_transform: Affine::new([0.25, -0.0, 0.0, 1.0 / 6.0, -0.0, 0.0]).unwrap(),
        valid_source_region: SourceRegion {
            x: -0.0,
            y: 0.0,
            width: 4.0,
            height: 6.0,
        },
        target: Some([-0.0, 0.5]),
    };
    let request = CaptureRequest::new(
        remarkable_open_sdk::OperationId(sdk(Uuid::new_v4())),
        source,
        Duration::new(u64::MAX, 0),
        false,
    );
    let images = vec![
        remarkable_open_sdk::capture::synthetic::ImageInput {
            role: ImageRole::Overview,
            crop: PixelRect {
                x: 0,
                y: 0,
                width: 4,
                height: 6,
            },
            output_dimensions: [2, 3],
            filter: ResizeFilter::Nearest,
            png: png(&native.resize_exact(2, 3, image::imageops::FilterType::Nearest)),
        },
        remarkable_open_sdk::capture::synthetic::ImageInput {
            role: ImageRole::Detail(7),
            crop: PixelRect {
                x: 0,
                y: 2,
                width: 4,
                height: 2,
            },
            output_dimensions: [4, 2],
            filter: ResizeFilter::Nearest,
            png: png(&native.crop_imm(0, 2, 4, 2)),
        },
    ];
    validate_batch(&request, acquisition, images, CaptureLimits::default()).unwrap()
}
fn request(conversation: Uuid) -> Turn {
    Turn {
        id: Uuid::new_v4(),
        conversation,
        exchange: Uuid::new_v4(),
        sequence: 0,
        role: Role::User,
        mode: Mode::Reader,
        outcome: Outcome::Prepared,
        text: None,
        sources: vec![],
        correction_of: None,
        created_ms: 10,
        updated_ms: 10,
        completion: None,
    }
}
fn root(ledger: &Ledger, conversation: Uuid) -> ExpectedHeads {
    ledger
        .expected(Namespace::Conversation, conversation)
        .unwrap()
}

fn select_fixture_scope(
    store: &Arc<Store>,
    scope: selection::SelectionScope,
) -> (Arc<SelectedAdmission>, selection::SelectionToken) {
    select_fixture_scope_filtered(store, scope, None)
}
fn select_fixture_scope_filtered(
    store: &Arc<Store>,
    scope: selection::SelectionScope,
    conversation: Option<Uuid>,
) -> (Arc<SelectedAdmission>, selection::SelectionToken) {
    let mut objects = BTreeMap::new();
    let mut records = BTreeMap::new();
    let mut namespaces = BTreeMap::new();
    let mut media = BTreeMap::new();
    for manifest in store.manifests().unwrap() {
        for reference in manifest.records {
            if let Some(conversation) = conversation {
                let envelope: Envelope =
                    serde_json::from_slice(&store.read_object(&reference).unwrap()).unwrap();
                if !matches!(
                    envelope.namespace,
                    Namespace::Conversation | Namespace::Source
                ) {
                    continue;
                }
                let value: Record = serde_json::from_value(envelope.payload).unwrap();
                let owner = match value {
                    Record::Root(root) => root.id,
                    Record::Turn(turn) => turn.conversation,
                    Record::Capture(capture) => capture.conversation,
                    Record::Receipt(receipt) => receipt.acknowledgment.conversation,
                    _ => panic!("unexpected opposing fixture record"),
                };
                if owner != conversation {
                    continue;
                }
            }

            namespaces.insert(
                reference.sha256.clone(),
                manifest.record_namespaces[&reference.sha256],
            );
            objects.insert(
                reference.sha256.clone(),
                store.read_object(&reference).unwrap(),
            );
            records.insert(reference.sha256.clone(), reference);
        }
        for reference in manifest.media {
            objects.insert(
                reference.sha256.clone(),
                store.read_object(&reference).unwrap(),
            );
            media.insert(reference.sha256.clone(), reference);
        }
    }
    let admission = Arc::new(SelectedAdmission::new(store.clone(), scope).unwrap());
    let selected = Manifest {
        format: FORMAT,
        transaction_id: Uuid::new_v4(),
        scope: Scope::SelectedRecords,
        records: records.into_values().collect(),
        record_namespaces: namespaces,
        media_coverage: media
            .keys()
            .map(|sha256| Coverage::Included {
                sha256: sha256.clone(),
            })
            .collect(),
        media: media.into_values().collect(),
    };
    let publication = admission
        .initialize(
            selection::SelectionChange {
                operation: Uuid::new_v4(),
                accepted_base_sha256: digest(b"fixture base"),
                selected,
                retained: vec![],
            },
            objects,
        )
        .unwrap();
    (admission, publication.token)
}
fn selected_pin(store: &Store, token: &selection::SelectionToken, id: Uuid) -> IntentRecordRef {
    let snapshot = store
        .selected_snapshot(token.scope(), MAX_ITEMS)
        .unwrap()
        .unwrap();
    let projection = SelectedDomainProjection::from_snapshot(&snapshot).unwrap();
    let (envelope, _) = projection.head(Namespace::Conversation, id).unwrap();
    let reference = snapshot
        .selected_records
        .iter()
        .zip(&snapshot.transaction.selected.records)
        .find(|(record, _)| record.revision_id == envelope.revision_id)
        .unwrap()
        .1;
    IntentRecordRef {
        namespace: Namespace::Conversation,
        record_id: id,
        revision_id: envelope.revision_id,
        object: reference.clone(),
    }
}

fn create(ledger: &Ledger) -> Uuid {
    let id = Uuid::new_v4();
    ledger.create(id, Uuid::new_v4(), 1).unwrap();
    id
}
struct PanicArm;
impl PanicArm {
    fn new() -> Self {
        super::PANIC_AFTER_CONSUMPTION_WITNESSED.with(|value| value.set(false));
        super::PANIC_AFTER_CONSUMPTION.with(|value| assert!(!value.replace(true)));
        Self
    }
}
impl Drop for PanicArm {
    fn drop(&mut self) {
        super::PANIC_AFTER_CONSUMPTION.with(|value| value.set(false));
    }
}
#[test]
fn composed_post_consumption_panic_is_sticky_without_publication() {
    const FILTER: &str = "memory::selected::composed_panic_tests::composed_post_consumption_panic_is_sticky_without_publication";
    if std::env::var_os("BUDDY_COMPOSED_PANIC_CHILD").is_none() {
        let nonce = Uuid::new_v4().to_string();
        let witness_path =
            std::env::temp_dir().join(format!("buddy-composed-panic-{nonce}.witness"));
        assert!(!witness_path.exists());
        let mut child = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", FILTER, "--nocapture"])
            .env("BUDDY_COMPOSED_PANIC_CHILD", "1")
            .env("BUDDY_COMPOSED_PANIC_NONCE", &nonce)
            .env("BUDDY_COMPOSED_PANIC_WITNESS_PATH", &witness_path)
            .spawn()
            .unwrap();
        let deadline = std::time::Instant::now() + Duration::from_secs(20);
        loop {
            if let Some(status) = child.try_wait().unwrap() {
                assert!(status.success());
                break;
            }
            if std::time::Instant::now() >= deadline {
                child.kill().unwrap();
                child.wait().unwrap();
                panic!("composed panic witness child deadline");
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        assert_eq!(std::fs::read(&witness_path).unwrap(), nonce.as_bytes());
        std::fs::remove_file(&witness_path).unwrap();
        return;
    }
    use crate::memory::{self, Provider};
    let fixture = Fixture::new();
    let store = fixture.open();
    let ledger = Ledger::new(store.clone());
    let conversation = create(&ledger);
    let document = Uuid::new_v4();
    let source = batch(Uuid::new_v4(), document, Uuid::new_v4());
    let original = ledger
        .prepare_sdk_fixture(
            Uuid::new_v4(),
            root(&ledger, conversation),
            request(conversation),
            &source,
        )
        .unwrap();
    let identity = memory::catalog::Identity {
        group: Uuid::new_v4(),
        profile: Uuid::new_v4(),
        binding_sha256: digest(b"composed binding"),
    };
    let local = memory::LocalMemory::new_local(store.clone(), identity.profile).unwrap();
    local
        .put(memory::Mutation {
            operation: Uuid::new_v4(),
            expected: Default::default(),
            fact: memory::Fact {
                key: memory::Key {
                    profile: identity.profile,
                    scope: memory::Scope::Document { document },
                    fact: Uuid::new_v4(),
                },
                claim: "gravity units".into(),
                value: "SI gravity units".into(),
                subject: "gravity".into(),
                tags: vec![],
                provenance: memory::Provenance {
                    basis: memory::Basis::UserConfirmed,
                    description: "Explicit fixture".into(),
                    conversation: None,
                    turn: None,
                    source: None,
                },
                confidence_basis_points: 9000,
                observed_ms: 1,
                expires_ms: None,
            },
        })
        .unwrap();
    drop(local);
    let scope = identity
        .aggregate_scope(&memory::catalog::Owner::Document { document })
        .unwrap();
    let (reader, initial) = select_fixture_scope(&store, scope);
    let genesis = store
        .selected_snapshot(initial.scope(), MAX_ITEMS)
        .unwrap()
        .unwrap()
        .transaction;
    // A raw initialized mixed snapshot is not ready for product admission.
    // Neither absent nor corrupt receiving bookkeeping can replace registration.
    let selected_before = serde_json::to_vec(&store.manifests().unwrap()).unwrap();
    assert!(reader.with_current(&initial, |_| Ok(())).is_err());
    let checkpoint = store.paths.data.join("sync/state.json");
    assert!(!checkpoint.exists());
    std::fs::write(&checkpoint, b"not a receiving checkpoint").unwrap();
    assert!(reader.with_current(&initial, |_| Ok(())).is_err());
    assert_eq!(
        serde_json::to_vec(&store.manifests().unwrap()).unwrap(),
        selected_before
    );
    std::fs::remove_file(checkpoint).unwrap();
    let memory = memory::selected::SelectedMemory::new(store.clone(), identity.clone()).unwrap();
    let global_key = memory::Key {
        profile: identity.profile,
        scope: memory::Scope::Global,
        fact: Uuid::new_v4(),
    };
    let global_registration = memory
        .initialize_aggregate(memory::selected::InitializeAggregate {
            operation: Uuid::new_v4(),
            accepted_base_sha256: digest(b"distinct global aggregate"),
            fact: memory::Fact {
                key: global_key.clone(),
                claim: "gravity global units".into(),
                value: "global SI context".into(),
                subject: "gravity".into(),
                tags: vec![],
                provenance: memory::Provenance {
                    basis: memory::Basis::UserConfirmed,
                    description: "Explicit global fixture".into(),
                    conversation: None,
                    turn: None,
                    source: None,
                },
                confidence_basis_points: 9000,
                observed_ms: 1,
                expires_ms: None,
            },
        })
        .unwrap()
        .registration
        .unwrap();
    let registrations = vec![
        global_registration,
        memory::catalog::Registration {
            format: 1,
            catalog: identity.record_id().unwrap(),
            key_sha256: initial.scope().key_sha256.clone(),
            owner: memory::catalog::Owner::Document { document },
            genesis_operation: genesis.operation,
            genesis_sha256: initial.selection_sha256().into(),
        },
    ];
    memory
        .initialize_selection(memory::selected::InitializeSelection {
            operation: Uuid::new_v4(),
            accepted_base_sha256: digest(b"composed catalog base"),
            registrations,
        })
        .unwrap();
    // The exact receiving-local registration now supplies readiness independently
    // of any worker status/checkpoint file.
    reader.with_current(&initial, |_| Ok(())).unwrap();
    let interpretation = SelectedReaderWrite {
        operation: Uuid::new_v4(),
        root: selected_pin(&store, &initial, conversation),
        user: selected_pin(&store, &initial, original.turn),
        updated_ms: 11,
        text: "gravity units?".into(),
        kind: SelectedReaderText::Interpret,
    };
    let SelectedReaderPublication::Published {
        publication,
        acknowledgment,
    } = reader
        .publish_reader_text(&initial, interpretation)
        .unwrap()
    else {
        panic!("interpretation replayed")
    };
    let mut query = memory::Query::new("gravity units".into(), 20);
    query.document = Some(document);
    let view = memory.query(&query).unwrap();
    assert_eq!(view.status, memory::Status::Complete);
    assert_eq!(view.context.facts.len(), 2);
    let draft = SelectedReaderWrite {
        operation: Uuid::new_v4(),
        root: acknowledgment.root,
        user: acknowledgment.turn,
        updated_ms: 12,
        text: "source and optional memory answer".into(),
        kind: SelectedReaderText::Generate {
            assistant: Uuid::new_v4(),
        },
    };

    let before = serde_json::to_vec(&store.manifests().unwrap()).unwrap();
    let media: Vec<_> = store
        .manifests()
        .unwrap()
        .iter()
        .flat_map(|manifest| manifest.media.clone())
        .map(|reference| {
            let bytes = store.read_object(&reference).unwrap();
            (reference, bytes)
        })
        .collect();
    let fresh_view = memory.query(&query).unwrap();
    let arm = PanicArm::new();
    let failure = match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        memory.publish_selected_reader_text(&view, &reader, &publication.token, draft.clone())
    })) {
        Err(failure) => failure,
        Ok(_) => panic!("armed joined callback must panic"),
    };
    let message = failure
        .downcast_ref::<&str>()
        .copied()
        .or_else(|| failure.downcast_ref::<String>().map(String::as_str));
    assert_eq!(message, Some("composed post-consumption panic witness"));
    assert!(super::PANIC_AFTER_CONSUMPTION_WITNESSED.with(|value| value.get()));
    drop(arm);
    let same = memory
        .publish_selected_reader_text(&view, &reader, &publication.token, draft.clone())
        .err()
        .expect("poisoned same receiving view must refuse");
    assert!(format!("{same:#}").contains("selected memory pins unavailable"));
    let another_reader = SelectedAdmission::new(store.clone(), initial.scope().clone()).unwrap();
    let fresh_error = memory
        .publish_selected_reader_text(
            &fresh_view,
            &another_reader,
            &publication.token,
            draft.clone(),
        )
        .err()
        .expect("live shared domain gates must remain poisoned");
    assert!(format!("{fresh_error:#}").contains("domain admission unavailable"));
    assert_eq!(
        serde_json::to_vec(&store.manifests().unwrap()).unwrap(),
        before
    );
    assert!(!ledger
        .inspect(conversation, true)
        .unwrap()
        .iter()
        .any(|record| matches!(record,Record::Turn(turn) if turn.role==Role::Assistant)));
    for (reference, bytes) in media {
        assert_eq!(store.read_object(&reference).unwrap(), bytes);
    }
    let nonce = std::env::var("BUDDY_COMPOSED_PANIC_NONCE").unwrap();
    let witness_path =
        PathBuf::from(std::env::var_os("BUDDY_COMPOSED_PANIC_WITNESS_PATH").unwrap());
    assert_eq!(
        witness_path,
        std::env::temp_dir().join(format!("buddy-composed-panic-{nonce}.witness"))
    );
    use std::io::Write;
    let mut witness = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&witness_path)
        .unwrap();
    witness.write_all(nonce.as_bytes()).unwrap();
    witness.sync_all().unwrap();
    println!(
        "COMPOSED_PANIC_WITNESS: post-consumption panic, poisoned retries, zero publication, exact media preserved"
    );
}
