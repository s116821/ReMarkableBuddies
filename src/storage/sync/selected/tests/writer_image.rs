use super::super::corrections as route;
use super::corrections::{confirm, observed, png, CorrectionFixture};
use super::*;
use crate::{
    conversation::{
        fixture_defer_pending_for_worker, resident_capture::tests::capture_for,
        selected_reader_prepare::ResidentPrepared, SelectedWriterImage,
    },
    llm::ModelHandoff,
    writer::{
        self,
        selected::{run_image, Selection, WriterImageRequest},
    },
    LLMEngine,
};
use base64::{engine::general_purpose::STANDARD, Engine as _};
use serde_json::json;
use std::path::{Path, PathBuf};

#[cfg(all(target_os = "linux", feature = "installed-resident-output"))]
mod notebook_draft;

#[cfg(all(target_os = "linux", feature = "installed-resident-output"))]
#[path = "selected_note_save.rs"]
mod selected_note_save;

#[cfg(all(target_os = "linux", feature = "installed-resident-output"))]
#[path = "typed_note.rs"]
mod typed_note;

#[cfg(all(target_os = "linux", feature = "installed-resident-output"))]
fn reader_metadata_fixture(question: &str, marked: bool) -> serde_json::Value {
    json!({
        "status": "complete",
        "question": question,
        "question_box": [10,10,60,30],
        "handwritten_question_mark": if marked { "present" } else { "absent" },
        "selection_center": [153,204],
        "target": {
            "subject": "arithmetic",
            "geometry": {"components": [[[100000,100000],[300000,100000],[300000,300000],[100000,300000]]]},
            "understanding": {"status": "interpreted"}
        },
        "request_web": {"version":1,"intent":"no-restriction"}
    })
}

#[cfg(all(target_os = "linux", feature = "installed-resident-output"))]
fn routed_reader_fixture(question: &str, marked: bool) -> String {
    json!({"intent":"reader","reading":reader_metadata_fixture(question, marked)}).to_string()
}

struct Model<'a> {
    writer: &'a SelectedAdmission,
    store: &'a Store,
    input: &'a WriterImageRequest,
    preparation: Uuid,
    before: Option<(usize, &'a dyn Fn())>,
    after: Option<(usize, &'a dyn Fn())>,
    calls: Vec<Vec<String>>,
    current: Vec<String>,
    sent_text: Vec<Vec<String>>,
    text: Vec<String>,
}

impl LLMEngine for Model<'_> {
    fn guarded_timeout(&self) -> Option<Duration> {
        Some(Duration::from_secs(1))
    }
    fn add_text_content(&mut self, value: &str) {
        self.text.push(value.to_owned());
    }
    fn add_image_content(&mut self, value: &str) {
        self.current.push(value.to_owned());
    }
    fn clear_content(&mut self) {
        self.current.clear();
        self.text.clear();
    }
    fn execute(&mut self) -> Result<String> {
        panic!("unguarded selected Writer")
    }
    fn execute_with_handoff(
        &mut self,
        progress: &mut dyn FnMut() -> Result<()>,
        handoff: &mut ModelHandoff<'_>,
    ) -> Result<String> {
        progress()?;
        let ordinal = self.calls.len();
        assert!(self
            .store
            .selected_receipt(self.writer.scope(), self.preparation)?
            .is_some());
        if let Some((_, change)) = self.before.filter(|(stage, _)| *stage == ordinal) {
            change();
        }
        handoff(&mut || {
            self.calls.push(self.current.clone());
            self.sent_text.push(self.text.clone());
            Ok(())
        })?;
        if let Some((_, change)) = self.after.filter(|(stage, _)| *stage == ordinal) {
            change();
        }
        if ordinal == 0 {
            Ok(json!({"pages":[{"page":self.input.image.page,"status":"transcribed","text":"x = 7"}]}).to_string())
        } else {
            assert!(self
                .store
                .selected_receipt(self.writer.scope(), self.input.operation)?
                .is_some());
            Ok("# Draft\n\nx = 7".into())
        }
    }
}

struct WriterFixture {
    correction: CorrectionFixture,
    writer: SelectedAdmission,
    scope: SelectionScope,
    path: PathBuf,
    root: Uuid,
    image: SelectedWriterImage,
}

#[derive(Clone, Copy, Debug)]
enum Change {
    Source,
    Preference,
}

impl WriterFixture {
    fn new(handwriting: bool) -> Self {
        Self::with_targets(handwriting, false)
    }

    fn with_targets(handwriting: bool, targets: bool) -> Self {
        let mut f = CorrectionFixture::new();
        if targets {
            crate::storage::target_generation::prepare(
                Arc::get_mut(&mut f.a).expect("fixture Store already shared"),
                &digest(b"selected writer fixture configuration"),
                crate::storage::target_generation::BaseKind::CompoundSelected,
                |_| Ok(()),
            )
            .expect("fixture target family");
        }
        let identity = catalog::Identity {
            group: f.binding.group,
            profile: f.owner.profile,
            binding_sha256: f.binding.digest.clone(),
        };
        let document_owner = catalog::Owner::Document {
            document: f.document,
        };
        let scope = identity.aggregate_scope(&document_owner).unwrap();
        let mut items = 32;
        let genesis = f
            .engine(&f.a)
            .refresh_root_catalog(&mut items)
            .unwrap()
            .unwrap()
            .root_sha;
        let (token, _, _) = fixture_defer_pending_for_worker(
            f.a.clone(),
            scope.clone(),
            f.document,
            genesis_base(&genesis, &scope.key_sha256),
        );
        super::recovery::register_document(f.a.clone(), &identity, document_owner, &genesis);
        let capture =
            ResidentPrepared::new(&f.a, &token, &capture_for(f.document), Uuid::new_v4(), 2)
                .unwrap();
        let writer = SelectedAdmission::new(f.a.clone(), scope.clone()).unwrap();
        let (_, capture) = SelectedAdmission::with_gates(&[&writer], |store| {
            capture.publish_locked(store, &token, &mut route::allowance())
        })
        .unwrap();
        let path = f.storage.0.join("selected-recognition-writer.json");
        files::atomic_json(
        &path,
        &json!({"paths":f.a.paths, "handwriting":{"enabled":handwriting,"profile":f.owner.profile}}),
    )
    .unwrap();
        preference_command::set_fixture_preference(
            f.a.clone(),
            &path,
            f.binding.clone(),
            &f.wire,
            json!({"product_settings":{"writer_enabled":true}}),
        )
        .unwrap();
        Self {
            correction: f,
            writer,
            scope,
            path,
            root: capture.root.record_id,
            image: SelectedWriterImage {
                source: capture.capture,
                turn: capture.user,
                ordinal: 0,
                page: 1,
            },
        }
    }

    fn policy(&self) -> preference_consumer::RequestPreferences {
        preference_consumer::RequestPreferences::writer_image_from_binding(
            self.correction.a.clone(),
            self.path.clone(),
            self.correction.binding.clone(),
            |_| panic!("selected Writer opened transport"),
        )
        .unwrap()
    }

    fn selection(&self) -> Selection {
        let snapshot = self
            .correction
            .a
            .selected_snapshot(&self.scope, MAX_ITEMS)
            .unwrap()
            .unwrap();
        let root = crate::conversation::SelectedDomainProjection::from_snapshot(&snapshot)
            .unwrap()
            .current_reference(Namespace::Conversation, self.root)
            .unwrap();
        Selection {
            accepted: snapshot.token,
            root,
            refine: None,
        }
    }

    fn request(&self) -> WriterImageRequest {
        WriterImageRequest {
            operation: Uuid::new_v4(),
            request: "Make a note".into(),
            image: self.image.clone(),
            guidance: None,
            model_profile: "fixture".into(),
        }
    }

    fn change(&self, kind: Change) {
        match kind {
            Change::Source => {
                let snapshot = self
                    .correction
                    .a
                    .selected_snapshot(&self.scope, MAX_ITEMS)
                    .unwrap()
                    .unwrap();
                let projection =
                    crate::conversation::SelectedDomainProjection::from_snapshot(&snapshot)
                        .unwrap();
                let mut capture = projection
                    .head(Namespace::Source, self.image.source.record_id)
                    .unwrap()
                    .0
                    .clone();
                capture.parents = BTreeSet::from([capture.revision_id]);
                capture.revision_id = Uuid::new_v4();
                capture.operation_id = Uuid::new_v4();
                SelectedAdmission::with_gates(&[&self.writer], |store| {
                    store.commit_selected(
                        &snapshot.token,
                        Uuid::new_v4(),
                        vec![capture],
                        BTreeMap::new(),
                    )?;
                    Ok(())
                })
                .unwrap();
            }
            Change::Preference => {
                let before = self.selection().accepted;
                preference_command::set_fixture_preference(
                    self.correction.a.clone(),
                    &self.path,
                    self.correction.binding.clone(),
                    &self.correction.wire,
                    json!({"product_settings":{"writer_enabled":false}}),
                )
                .unwrap();
                assert_eq!(before, self.selection().accepted);
            }
        }
    }

    fn has_receipt(&self, operation: Uuid) -> bool {
        self.correction
            .a
            .selected_receipt(&self.scope, operation)
            .unwrap()
            .is_some()
    }

    fn model<'a>(&'a self, input: &'a WriterImageRequest) -> Model<'a> {
        Model {
            writer: &self.writer,
            store: &self.correction.a,
            input,
            preparation: input.preparation(),
            before: None,
            after: None,
            calls: Vec::new(),
            current: Vec::new(),
            sent_text: Vec::new(),
            text: Vec::new(),
        }
    }
}

#[test]
fn selected_writer_image_stale_source_and_preference_refuse_submission_or_result() {
    for (kind, stage, after, calls) in [
        (Change::Source, 0, false, 0),
        (Change::Source, 0, true, 1),
        (Change::Preference, 1, false, 1),
        (Change::Preference, 1, true, 2),
    ] {
        let fixture = WriterFixture::new(false);
        let selection = fixture.selection();
        let input = fixture.request();
        let policy = fixture.policy();
        let entered = std::cell::Cell::new(false);
        let change = || {
            assert!(!entered.replace(true));
            fixture.change(kind);
        };
        let interlock = (stage, &change as &dyn Fn());
        let mut model = fixture.model(&input);
        model.before = (!after).then_some(interlock);
        model.after = after.then_some(interlock);
        let result = run_image(
            &fixture.writer,
            &selection,
            &input,
            &mut model,
            policy,
            None,
            &mut || false,
        );
        assert!(entered.get(), "{kind:?} did not reach stage {stage}");
        assert_eq!(
            model.calls.len(),
            calls,
            "{kind:?} changed at stage {stage}"
        );
        assert!(result.is_err() || result.unwrap().publication.is_none());
        assert!(fixture.has_receipt(input.preparation()));
        assert_eq!(fixture.has_receipt(input.operation), stage == 1);
        assert!(!fixture.has_receipt(writer::stage(input.operation, "finish")));
    }
}

#[test]
fn selected_writer_image_retains_one_joined_memory_view() {
    for change_stage in [None, Some(0), Some(1)] {
        let fixture = WriterFixture::new(false);
        let f = &fixture.correction;
        let identity = catalog::Identity {
            group: f.binding.group,
            profile: f.owner.profile,
            binding_sha256: f.binding.digest.clone(),
        };
        let provider = selected_memory::SelectedMemory::new(f.a.clone(), identity.clone()).unwrap();
        let mut original = fact(identity.profile);
        original.claim = "note convention".into();
        original.subject = "note".into();
        original.value = "fixture original shared convention".into();
        let registration = provider
            .initialize_aggregate(selected_memory::InitializeAggregate {
                operation: Uuid::new_v4(),
                accepted_base_sha256: digest(b"independent Writer image memory"),
                fact: original.clone(),
            })
            .unwrap()
            .registration
            .unwrap();
        provider
            .register_selection(selected_memory::RegisterSelection {
                operation: Uuid::new_v4(),
                registration,
            })
            .unwrap();
        let mut config: serde_json::Value =
            files::json(&fixture.path, MAX_METADATA as u64).unwrap();
        config["memory"] = json!({"enabled":true,"profile":identity.profile,"selection":identity});
        files::atomic_json(&fixture.path, &config).unwrap();
        let input = fixture.request();
        let entered = std::cell::Cell::new(false);
        let change = || {
            assert!(!entered.replace(true));
            let document = fixture.selection().accepted;
            let expected = provider
                .inspect(&original.key)
                .unwrap()
                .into_iter()
                .map(|record| record.revision_id)
                .collect();
            let mut edited = original.clone();
            edited.value = "fixture independently changed convention".into();
            provider
                .put(memory::Mutation {
                    operation: Uuid::new_v4(),
                    expected,
                    fact: edited,
                })
                .unwrap();
            assert_eq!(fixture.selection().accepted, document);
        };
        let mut model = fixture.model(&input);
        model.after = change_stage.map(|stage| (stage, &change as &dyn Fn()));
        let result = run_image(
            &fixture.writer,
            &fixture.selection(),
            &input,
            &mut model,
            fixture.policy(),
            Some(&provider),
            &mut || false,
        );
        assert_eq!(entered.get(), change_stage.is_some());
        assert_eq!(
            model.calls.len(),
            if change_stage == Some(0) { 1 } else { 2 }
        );
        assert!(model.sent_text[0]
            .iter()
            .all(|part| !part.contains(&original.value)));
        if model.calls.len() == 2 {
            assert!(model.sent_text[1]
                .iter()
                .any(|part| part.contains(&original.value)));
        }
        assert!(fixture.has_receipt(input.preparation()));
        assert_eq!(
            fixture.has_receipt(input.operation),
            change_stage != Some(0)
        );
        assert_eq!(
            fixture.has_receipt(writer::stage(input.operation, "finish")),
            change_stage.is_none()
        );
        if change_stage.is_none() {
            assert_eq!(result.unwrap().report.status, writer::Status::Generated);
        } else {
            assert!(result.is_err() || result.unwrap().publication.is_none());
        }
    }
}

#[test]
fn selected_writer_image_preparation_fault_recovers_only_exact_history() {
    use crate::conversation::IntentSelectionEvidence;
    use crate::writer::selected_command::{self, Operation};

    for fault in [
        Fault::BeforeActivation,
        Fault::AfterCommit,
        Fault::AfterActivation,
    ] {
        let fixture = WriterFixture::new(false);
        let selection = fixture.selection();
        let input = fixture.request();
        let before = fixture
            .correction
            .a
            .selected_snapshot_with_budget(&fixture.scope, MAX_ITEMS, &mut route::allowance())
            .unwrap()
            .unwrap();
        let envelope = json!({
            "wire_version":1,
            "expected":{
                "selection":IntentSelectionEvidence::from_token(&selection.accepted),
                "raw_head_sha256":before.accepted_history[0].sha256,
            },
            "root":selection.root,
            "request":input,
        });
        let policy = fixture.policy();
        let mut model = fixture.model(&input);
        fixture.correction.a.set_fault(fault).unwrap();
        let result = run_image(
            &fixture.writer,
            &selection,
            &input,
            &mut model,
            policy,
            None,
            &mut || false,
        );
        assert!(
            format!("{:#}", result.err().expect("faulted preparation continued"))
                .contains("injected storage interruption")
        );
        assert!(model.calls.is_empty(), "{fault:?}");
        let durable = fault != Fault::BeforeActivation;
        assert_eq!(
            fixture.has_receipt(input.preparation()),
            durable,
            "{fault:?}"
        );
        assert!(!fixture.has_receipt(input.operation));
        if !durable {
            assert_eq!(fixture.selection().accepted, selection.accepted);
            continue;
        }
        assert_ne!(fixture.selection().accepted, selection.accepted);
        assert!(run_image(
            &fixture.writer,
            &fixture.selection(),
            &input,
            &mut model,
            fixture.policy(),
            None,
            &mut || false,
        )
        .is_err());
        assert!(model.calls.is_empty());
        let WriterFixture {
            correction,
            writer,
            path,
            scope,
            ..
        } = fixture;
        let CorrectionFixture {
            a, wire, storage, ..
        } = correction;
        let before_network = wire.requests().len();
        let paths = a.paths.clone();
        let before_state = std::fs::read(paths.data.join("sync/state.json")).unwrap();
        let selected_before = a
            .selected_snapshot(&scope, MAX_ITEMS)
            .unwrap()
            .unwrap()
            .token;
        let credential = paths.credentials.join("drive.json");
        let quarantined = paths.credentials.join("fixture-drive-unused.json");
        assert!(credential.is_file());
        std::fs::rename(&credential, &quarantined).unwrap();
        let mut config: serde_json::Value = files::json(&path, MAX_METADATA as u64).unwrap();
        config["model_credential"] = json!("missing-key");
        files::atomic_json(&path, &config).unwrap();
        drop(writer);
        drop(a);

        let command = |value: &serde_json::Value| {
            let bytes = serde_json::to_vec(value).unwrap();
            let mut report = selected_command::run(
                Operation::GenerateImage,
                Path::new("-"),
                Some(path.clone()),
                &mut bytes.as_slice(),
            );
            let mut bytes = Vec::new();
            report.write_to(&mut bytes).unwrap();
            serde_json::from_slice::<serde_json::Value>(&bytes).unwrap()
        };
        let report = command(&envelope);
        assert_eq!(
            report["status"], "historical-pending",
            "{fault:?}: {report}"
        );
        assert_eq!(report["data"]["disposition"], "historical");
        assert_eq!(report["native_authority"], false);
        assert!(report["data"]["handles"].is_null());
        assert_eq!(
            report["data"]["preparation"]["operation"],
            json!(input.preparation())
        );
        let mut altered = envelope.clone();
        altered["request"]["request"] = json!("Altered instruction");
        assert_eq!(command(&altered)["status"], "unavailable");
        let mut altered = envelope;
        altered["expected"]["raw_head_sha256"] = json!(digest(b"different predecessor"));
        assert_eq!(command(&altered)["status"], "unavailable");
        assert_eq!(wire.requests().len(), before_network);
        assert!(!credential.exists() && quarantined.exists());
        assert_eq!(
            std::fs::read(paths.data.join("sync/state.json")).unwrap(),
            before_state
        );
        let reopened = Store::open(paths).unwrap();
        assert_eq!(
            reopened
                .selected_snapshot(&scope, MAX_ITEMS)
                .unwrap()
                .unwrap()
                .token,
            selected_before
        );
        assert!(reopened
            .selected_receipt(&scope, input.operation)
            .unwrap()
            .is_none());
        drop(reopened);
        drop(storage);
    }
}

#[test]
fn selected_handwriting_writer_normalizes_only_current_images_and_never_replays() {
    let fixture = WriterFixture::new(true);
    let f = &fixture.correction;
    let writer = &fixture.writer;
    let scope = &fixture.scope;
    let selection = || fixture.selection();
    let policy = || fixture.policy();
    let image = fixture.image.clone();
    let target_png = match writer
        .capture_images(&selection().accepted, image.source.record_id)
        .unwrap()
    {
        crate::conversation::SelectedCaptureImages::Resident(capture) => capture.images[0].clone(),
        _ => panic!("expected resident fixture capture"),
    };
    let mut target_correction = confirm(f.owner, Uuid::new_v4());
    target_correction["sample_png_base64"] = json!(STANDARD.encode(&target_png));
    let owner = HandwritingOwner::new(f.owner.profile, Uuid::new_v4());
    let first = confirm(owner, Uuid::new_v4());
    let mut revision = Uuid::nil();
    for index in 0..6 {
        match index {
            0 => {
                let target_revision = observed(f.command(&f.a, &target_correction, true));
                f.drive(&mut f.engine(&f.a), target_revision);
            }
            1 => revision = observed(f.command(&f.a, &first, true)),
            2 => {
                let mut sender = f.engine(&f.a);
                let key = owner.domain().unwrap().key_sha256().to_owned();
                for _ in 0..16 {
                    sender.step().unwrap();
                    if sender.view().unwrap().unwrap().entries.contains_key(&key) {
                        break;
                    }
                }
                let mut items = 32;
                assert!(sender
                    .refresh_root_catalog(&mut items)
                    .unwrap()
                    .unwrap()
                    .entries
                    .contains_key(&key));
            }
            _ => {}
        }
        let selection = selection();
        let input = WriterImageRequest {
            operation: Uuid::new_v4(),
            request: "Make a note".into(),
            image: image.clone(),
            guidance: None,
            model_profile: "fixture".into(),
        };
        let next = std::cell::Cell::new(None);
        let previous = revision;
        let replace = || {
            let mut update = first.clone();
            update["command"] = json!("update");
            update["operation"] = json!(Uuid::new_v4());
            update["expected_heads"] = json!([previous]);
            update["corrected_text"] = json!(format!("replacement {index}"));
            next.set(Some(observed(f.command(&f.a, &update, false))));
        };
        let mut model = fixture.model(&input);
        model.before = (index == 3).then_some((0, &replace as &dyn Fn()));
        model.after = match index {
            4 => Some((0, &replace as &dyn Fn())),
            5 => Some((1, &replace as &dyn Fn())),
            _ => None,
        };
        let report = run_image(
            writer,
            &selection,
            &input,
            &mut model,
            policy(),
            None,
            &mut || false,
        );
        assert_eq!(model.calls.len(), [2, 0, 2, 0, 1, 2][index]);
        assert_eq!(
            f.a.selected_receipt(scope, input.preparation())
                .unwrap()
                .is_some(),
            index != 1
        );
        if index == 0 || index == 2 {
            let report = report.unwrap();
            assert_eq!(report.report.status, writer::Status::Generated);
            assert_eq!(model.calls[0].len(), if index == 0 { 1 } else { 2 });
            if index == 2 {
                assert!(model.calls[0][0].ends_with(&STANDARD.encode(png())));
            }
            assert!(model.calls[0]
                .last()
                .unwrap()
                .ends_with(&STANDARD.encode(&target_png)));
            assert!(model.calls[1].is_empty());
        } else {
            assert!(report.is_err() || report.unwrap().publication.is_none());
            assert_eq!(
                f.a.selected_receipt(scope, input.operation)
                    .unwrap()
                    .is_some(),
                index == 5
            );
            assert!(f
                .a
                .selected_receipt(scope, writer::stage(input.operation, "finish"))
                .unwrap()
                .is_none());
            if index == 1 {
                continue;
            }
            revision = next.get().unwrap();
            let before = model.calls.len();
            let snapshot = f.a.selected_snapshot(scope, MAX_ITEMS).unwrap().unwrap();
            let root = crate::conversation::SelectedDomainProjection::from_snapshot(&snapshot)
                .unwrap()
                .current_reference(Namespace::Conversation, selection.root.record_id)
                .unwrap();
            let latest = Selection {
                accepted: snapshot.token,
                root,
                refine: None,
            };
            assert!(run_image(
                writer,
                &latest,
                &input,
                &mut model,
                policy(),
                None,
                &mut || false
            )
            .is_err());
            assert_eq!(model.calls.len(), before);
        }
    }
    let selection = selection();
    let input = WriterImageRequest {
        operation: Uuid::new_v4(),
        request: "Make a note".into(),
        image: SelectedWriterImage { page: 2, ..image },
        guidance: None,
        model_profile: "fixture".into(),
    };
    let mut model = fixture.model(&input);
    let error = run_image(
        writer,
        &selection,
        &input,
        &mut model,
        policy(),
        None,
        &mut || false,
    )
    .err()
    .expect("wrong page was admitted");
    assert!(error.to_string().contains("capture page differs"));
    assert!(model.calls.is_empty());
    assert!(f
        .a
        .selected_receipt(scope, input.preparation())
        .unwrap()
        .is_none());
}

#[cfg(all(target_os = "linux", feature = "installed-resident-output"))]
#[test]
fn installed_bound_writer_opens_before_any_model_and_publishes_one_turn() -> Result<()> {
    use crate::conversation::{
        BindingAcquisition, Ledger, Mode, Outcome, Record, Role, SelectedDomainProjection,
    };

    #[derive(Clone, Copy, Eq, PartialEq)]
    enum Request {
        Unconfirmed,
        SelectionChangedWhileWaiting,
        InitialReader,
        FollowUp,
        MalformedReader,
        Writer,
    }

    struct InstalledModel {
        observed: PathBuf,
        target: Uuid,
        calls: std::rc::Rc<std::cell::Cell<usize>>,
        request: Request,
        context: Option<(Uuid, Uuid)>,
        text: Vec<String>,
    }
    impl InstalledModel {
        fn check_prior_exchange(&self) -> Result<()> {
            let Some((question, answer)) = self.context else {
                return Ok(());
            };
            if self.request != Request::FollowUp {
                return Ok(());
            }
            let mut histories = self.text.iter().filter_map(|part| {
                part.split_once("PRIOR_CONVERSATION: ")
                    .map(|(_, history)| history)
            });
            let history: Vec<serde_json::Value> =
                serde_json::from_str(histories.next().context("prior Reader history absent")?)?;
            assert!(histories.next().is_none());
            for (id, text) in [(question, "24 / 6"), (answer, "About: arithmetic\n4")] {
                let matches: Vec<_> = history
                    .iter()
                    .filter(|turn| turn["id"] == json!(id))
                    .collect();
                let [turn] = matches.as_slice() else {
                    panic!("original Reader turn missing or duplicated");
                };
                assert_eq!(turn["text"], text);
            }
            assert!(history.iter().all(|turn| turn["text"] != "double that"));
            Ok(())
        }
    }

    impl LLMEngine for InstalledModel {
        fn guarded_timeout(&self) -> Option<Duration> {
            Some(Duration::from_secs(1))
        }
        fn add_text_content(&mut self, text: &str) {
            self.text.push(text.into());
        }
        fn add_image_content(&mut self, _: &str) {}
        fn clear_content(&mut self) {
            self.text.clear();
        }
        fn execute(&mut self) -> Result<String> {
            panic!("unguarded selected request")
        }
        fn execute_with_handoff(
            &mut self,
            progress: &mut dyn FnMut() -> Result<()>,
            handoff: &mut ModelHandoff<'_>,
        ) -> Result<String> {
            progress()?;
            let call = self.calls.get();
            handoff(&mut || {
                assert_eq!(
                    std::fs::read_to_string(&self.observed)?,
                    self.target.to_string()
                );
                self.check_prior_exchange()?;
                self.calls.set(call + 1);
                Ok(())
            })?;
            let response = match (self.request, call) {
                (Request::InitialReader | Request::FollowUp, 0) => {
                    let question = if self.request == Request::FollowUp {
                        "double that"
                    } else {
                        "24 / 6"
                    };
                    return Ok(routed_reader_fixture(question, false));
                }
                (Request::InitialReader, 1) => "ANSWER: 4",
                (Request::FollowUp, 1) => "ANSWER: 8",
                (Request::MalformedReader, 0) => {
                    r#"{"intent":"reader","reading":"malformed reading"}"#
                }
                (Request::Writer, 0) => {
                    r#"{"intent":"writer-current-page","request":"make a note from this page"}"#
                }
                (Request::Writer, 1) => {
                    r#"{"pages":[{"page":1,"status":"transcribed","text":"x = 7"}]}"#
                }
                (Request::Writer, 2) => "# Draft\n\nx = 7",
                _ => panic!("duplicate or unexpected selected model handoff"),
            };
            Ok(response.into())
        }
    }

    let mut f = CorrectionFixture::new();
    crate::storage::target_generation::prepare(
        Arc::get_mut(&mut f.a).context("fixture Store already shared")?,
        &digest(b"installed bound Reader fixture configuration"),
        crate::storage::target_generation::BaseKind::CompoundSelected,
        |_| Ok(()),
    )?;
    let identity = catalog::Identity {
        group: f.binding.group,
        profile: f.owner.profile,
        binding_sha256: f.binding.digest.clone(),
    };
    let owner = catalog::Owner::Document {
        document: f.document,
    };
    let scope = identity.aggregate_scope(&owner)?;
    let genesis = f
        .engine(&f.a)
        .refresh_root_catalog(&mut 32)?
        .unwrap()
        .root_sha;
    let (token, _, _) = fixture_defer_pending_for_worker(
        f.a.clone(),
        scope.clone(),
        f.document,
        genesis_base(&genesis, &scope.key_sha256),
    );
    super::recovery::register_document(f.a.clone(), &identity, owner, &genesis);
    let reader = Arc::new(SelectedAdmission::new(f.a.clone(), scope.clone())?);
    let snapshot = f.a.selected_snapshot(&scope, MAX_ITEMS)?.unwrap();
    let (mut envelope, mut binding) = snapshot
        .selected_records
        .iter()
        .find_map(|entry| match Ledger::decode(entry).unwrap() {
            Record::Binding(binding) => Some((entry.clone(), binding)),
            _ => None,
        })
        .unwrap();
    let original_conversation = binding.conversation;
    let source = Uuid::new_v4();
    let target = binding.receipt.observed_page;
    // Model the historical shape produced by the installed backend. The
    // fresh observation and modeled output owner remain separate below.
    binding.receipt.evidence_origin = "installed-native-guarded-v1".into();
    binding.receipt.acquisition = BindingAcquisition::Inserted;
    binding.receipt.source.page = source;
    binding.receipt.expected_order = vec![source];
    binding.receipt.observed_order = vec![source, target];
    envelope.parents = BTreeSet::from([envelope.revision_id]);
    envelope.revision_id = Uuid::new_v4();
    envelope.operation_id = Uuid::new_v4();
    envelope.actor_id = f.a.actor_id;
    envelope.payload = serde_json::to_value(Record::Binding(binding))?;
    let binding_revision = envelope.revision_id;
    SelectedAdmission::with_gates(&[&reader], |store| {
        store.commit_selected(&token, Uuid::new_v4(), vec![envelope], BTreeMap::new())
    })?;
    let path = f.storage.0.join("installed-writer.json");
    files::atomic_json(
        &path,
        &json!({"paths": f.a.paths,
        "research_policy":"disabled",
        "reader":{"selection":scope},
        "product_settings":{"reader_enabled":true,"writer_enabled":true}}),
    )?;
    preference_command::set_fixture_preference(
        f.a.clone(),
        &path,
        f.binding.clone(),
        &f.wire,
        json!({"product_settings":{"reader_enabled":true,"writer_enabled":true}}),
    )?;
    let mut previous = None;
    for request in [
        Request::Unconfirmed,
        Request::Writer,
        Request::InitialReader,
        Request::FollowUp,
        Request::MalformedReader,
        Request::SelectionChangedWhileWaiting,
    ] {
        let (policy, token) = ReaderPreferences::from_binding(
            f.a.clone(),
            path.clone(),
            &reader,
            Instant::now(),
            f.binding.clone(),
            |_| panic!("unexpected transport"),
        )?;
        let calls = std::rc::Rc::new(std::cell::Cell::new(0));
        let after_navigation = (request == Request::SelectionChangedWhileWaiting).then(|| {
            let reader = reader.clone();
            let token = token.clone();
            let scope = scope.clone();
            Box::new(move || {
                reader.fixture_require_idle_gate()?;
                SelectedAdmission::with_gates(&[&reader], |store| {
                    let snapshot = store.selected_snapshot(&scope, MAX_ITEMS)?.unwrap();
                    let mut record = snapshot
                        .selected_records
                        .iter()
                        .find(|e| e.revision_id == binding_revision)
                        .unwrap()
                        .clone();
                    record.parents = BTreeSet::from([record.revision_id]);
                    record.revision_id = Uuid::new_v4();
                    record.operation_id = Uuid::new_v4();
                    store.commit_selected(&token, Uuid::new_v4(), vec![record], BTreeMap::new())?;
                    Ok(())
                })
            }) as Box<dyn FnOnce() -> Result<()>>
        });
        let result = crate::workflow::bound_writer_fixture(
            reader.clone(),
            policy,
            token.clone(),
            f.document,
            &[source, target],
            (request != Request::Unconfirmed, after_navigation),
            |observed| InstalledModel {
                observed,
                target,
                calls: calls.clone(),
                request,
                context: previous,
                text: Vec::new(),
            },
        );
        let snapshot = f.a.selected_snapshot(&scope, MAX_ITEMS)?.unwrap();
        if request == Request::SelectionChangedWhileWaiting {
            let error = result.expect_err("stale selection was accepted");
            assert!(
                format!("{error:#}").contains("Reader registered document changed"),
                "{error:#}"
            );
            assert_eq!(calls.get(), 0);
            assert_ne!(snapshot.token, token, "{error:#}");
            break;
        }
        if request == Request::MalformedReader {
            let error = result.expect_err("malformed reading was accepted");
            assert!(format!("{error:#}").contains("Source intent result unreadable"));
            assert_eq!(calls.get(), 1);
            assert_eq!(snapshot.token, token);
            continue;
        }
        result?;
        if request == Request::Unconfirmed {
            assert_eq!(calls.get(), 0);
            assert_eq!(snapshot.token, token);
            continue;
        }
        assert_eq!(calls.get(), if request == Request::Writer { 3 } else { 2 });
        let projection = SelectedDomainProjection::from_snapshot(&snapshot)?;
        let records = projection.inspect(original_conversation)?;
        if request != Request::Writer {
            let (question, answer) = if request == Request::FollowUp {
                ("double that", "About: arithmetic\n8")
            } else {
                ("24 / 6", "About: arithmetic\n4")
            };
            let user = records
                .iter()
                .find_map(|record| match record {
                    Record::Turn(t)
                        if t.role == Role::User
                            && t.mode == Mode::Reader
                            && t.text.as_deref() == Some(question) =>
                    {
                        Some(t)
                    }
                    _ => None,
                })
                .context("Reader question absent")?;
            let assistant = records
                .iter()
                .find_map(|record| match record {
                    Record::Turn(t)
                        if t.role == Role::Assistant
                            && t.mode == Mode::Reader
                            && t.outcome == Outcome::Generated
                            && t.exchange == user.exchange
                            && t.text.as_deref() == Some(answer) =>
                    {
                        Some(t)
                    }
                    _ => None,
                })
                .context("Reader answer absent")?;
            if request == Request::InitialReader {
                previous = Some((user.id, assistant.id));
            }
            continue;
        }
        let owners = projection.document_ownership()?;
        assert_eq!(owners.len(), 1);
        let users = records
            .iter()
            .filter_map(|record| match record {
                Record::Turn(t) if t.role == Role::User && t.mode == Mode::Writer => Some(t),
                _ => None,
            })
            .collect::<Vec<_>>();
        let [user, normalization] = users.as_slice() else {
            panic!("expected the authored request and normalization admission: {users:?}");
        };
        assert_eq!(user.text.as_deref(), Some("make a note from this page"));
        let [preparation, _] = crate::writer::selected::normalization_preparations(user.exchange);
        assert_eq!(normalization.exchange, preparation);
        assert_eq!(
            normalization.id,
            crate::writer::stage(preparation, "source-normalization")
        );
        assert_eq!(normalization.outcome, Outcome::Prepared);
        assert!(normalization.text.is_none() && normalization.sources.is_empty());
        assert!(records
            .iter()
            .any(|record| matches!(record, Record::ResidentCapture(capture)
            if capture.turn == user.id && capture.before.page == source
                && user.sources.contains(&capture.id))));
        let drafts = records
            .iter()
            .filter_map(|record| match record {
                Record::Turn(t) if t.role == Role::Assistant && t.mode == Mode::Writer => Some(t),
                _ => None,
            })
            .collect::<Vec<_>>();
        let [draft] = drafts.as_slice() else {
            panic!("expected one Writer draft")
        };
        assert_eq!(draft.outcome, Outcome::Generated);
        assert_eq!(draft.exchange, user.exchange);
        assert_eq!(draft.text.as_deref(), Some("# Draft\n\nx = 7"));
        let crate::conversation::SelectedBindingInspection::HistoricalCandidate(binding) = reader
            .inspect_buddy_binding(
            &snapshot.token,
            original_conversation,
            f.document,
            target,
        )?
        else {
            panic!("selected binding was lost");
        };
        assert_eq!(binding.binding_revision(), binding_revision);
    }
    Ok(())
}

#[cfg(all(target_os = "linux", feature = "installed-resident-output"))]
struct SharedReaderFixture {
    store: Arc<Store>,
    identity: catalog::Identity,
    wire: Wire,
    document: Uuid,
    group_binding: Binding,
    storage: Fixture,
    scope: SelectionScope,
    path: PathBuf,
}
#[cfg(all(target_os = "linux", feature = "installed-resident-output"))]
fn shared_reader_fixture() -> Result<SharedReaderFixture> {
    shared_reader_fixture_with_writer(false)
}

#[cfg(all(target_os = "linux", feature = "installed-resident-output"))]
fn shared_reader_fixture_with_writer(writer_enabled: bool) -> Result<SharedReaderFixture> {
    shared_reader_fixture_with_handwriting(writer_enabled, false)
}

#[cfg(all(target_os = "linux", feature = "installed-resident-output"))]
fn shared_reader_fixture_with_handwriting(
    writer_enabled: bool,
    handwriting_enabled: bool,
) -> Result<SharedReaderFixture> {
    shared_reader_fixture_with_settings(
        json!({"reader_enabled":true,"writer_enabled":writer_enabled}),
        handwriting_enabled,
    )
}

#[cfg(all(target_os = "linux", feature = "installed-resident-output"))]
fn shared_reader_fixture_with_settings(
    settings: serde_json::Value,
    handwriting_enabled: bool,
) -> Result<SharedReaderFixture> {
    let mut f = CorrectionFixture::new();
    crate::storage::target_generation::prepare(
        Arc::get_mut(&mut f.a).context("fixture Store already shared")?,
        &digest(b"selected first page fixture"),
        crate::storage::target_generation::BaseKind::CompoundSelected,
        |_| Ok(()),
    )?;
    if handwriting_enabled {
        let correction = confirm(f.owner, Uuid::new_v4());
        let revision = observed(f.command(&f.a, &correction, true));
        f.drive(&mut f.engine(&f.a), revision);
    }
    let identity = catalog::Identity {
        group: f.binding.group,
        profile: f.owner.profile,
        binding_sha256: f.binding.digest.clone(),
    };
    let owner = catalog::Owner::Document {
        document: f.document,
    };
    let scope = identity.aggregate_scope(&owner)?;
    let genesis = f
        .engine(&f.a)
        .refresh_root_catalog(&mut 32)?
        .unwrap()
        .root_sha;
    drop(fixture_defer_pending_for_worker(
        f.a.clone(),
        scope.clone(),
        f.document,
        genesis_base(&genesis, &scope.key_sha256),
    ));
    super::recovery::register_document(f.a.clone(), &identity, owner, &genesis);
    let path = f.storage.0.join("shared-reader.json");
    let mut config = json!({
        "paths": f.a.paths, "reader":{"selection": scope},
        "product_settings":settings, "research_policy":"disabled"
    });
    if handwriting_enabled {
        config["handwriting"] = json!({"enabled": true, "profile": f.owner.profile});
    }
    files::atomic_json(&path, &config)?;
    preference_command::set_fixture_preference(
        f.a.clone(),
        &path,
        f.binding.clone(),
        &f.wire,
        json!({"product_settings":settings}),
    )?;
    Ok(SharedReaderFixture {
        store: f.a,
        identity,
        wire: f.wire,
        document: f.document,
        group_binding: f.binding,
        storage: f.storage,
        scope,
        path,
    })
}

#[cfg(all(target_os = "linux", feature = "installed-resident-output"))]
#[test]
fn installed_selected_writer_displays_its_first_draft() -> Result<()> {
    check_installed_selected_writer_first_draft(&[FirstDraft::Stock, FirstDraft::Oversized])
}

#[cfg(all(target_os = "linux", feature = "installed-resident-output"))]
#[test]
fn installed_selected_native_writer_draft_can_be_saved_and_followed_up() -> Result<()> {
    check_installed_selected_writer_first_draft(&[
        FirstDraft::NativeSave,
        FirstDraft::Circled,
        FirstDraft::CircledOversized,
        FirstDraft::CircledFailure,
        FirstDraft::DirectSave,
        FirstDraft::DirectSaveFailure,
    ])
}

#[cfg(all(target_os = "linux", feature = "installed-resident-output"))]
enum FirstDraft {
    Stock,
    Oversized,
    NativeSave,
    Circled,
    CircledOversized,
    CircledFailure,
    DirectSave,
    DirectSaveFailure,
}

#[cfg(all(target_os = "linux", feature = "installed-resident-output"))]
const FIRST_PAGE_HEADING: &str = "ReMarkableBuddies\n\n";

#[cfg(all(target_os = "linux", feature = "installed-resident-output"))]
const UNSENT_WRITER_REVISION: &str = "Make the note shorter.";

#[cfg(all(target_os = "linux", feature = "installed-resident-output"))]
fn long_note_body() -> String {
    "14 ÷ 2 = 7. ".repeat(48).trim_end().to_owned()
}

#[cfg(all(target_os = "linux", feature = "installed-resident-output"))]
fn check_installed_selected_writer_first_draft(cases: &[FirstDraft]) -> Result<()> {
    use crate::conversation::{
        selected_reviewed_save::WriterDisplay, target::geometry::Geometry, Ledger, Mode, Outcome,
        Record, Role, SelectedDomainProjection,
    };
    use crate::workflow::resident_source::tests::{
        bound_writer_fixture_in_session, BoundFixtureSession,
    };
    use std::{
        cell::{Cell, RefCell},
        rc::Rc,
    };

    const REQUEST: &str = "make a note from this page";
    const CIRCLED: [&str; 2] = [
        "Make a note from the circle",
        "Draft another note from the circle",
    ];
    const DIRECT_SAVE: [&str; 2] = [
        "Save a note from the circle",
        "Save a separate note from this page",
    ];
    const HIGHLIGHT: &str = "Draft another note from the highlighted passage";
    const SAVE_HIGHLIGHT: &str = "Save a note from the highlighted passage";

    struct WriterModel<'a> {
        observed: PathBuf,
        target: &'a Cell<Option<Uuid>>,
        calls: &'a Cell<usize>,
        markdown: &'a str,
        writes: &'a RefCell<Vec<String>>,
        prior_writes: usize,
        circled: Option<&'a str>,
        direct_save: bool,
        fail_draft: bool,
        regional_instruction: bool,
        correction_instruction: bool,
        payload: serde_json::Value,
        images: Vec<String>,
        source: Vec<u8>,
        masks: &'a RefCell<Vec<(String, String)>>,
    }

    impl LLMEngine for WriterModel<'_> {
        fn guarded_timeout(&self) -> Option<Duration> {
            Some(Duration::from_secs(1))
        }
        fn add_text_content(&mut self, text: &str) {
            self.regional_instruction |=
                text.contains("Use only the supplied regional transcription");
            self.correction_instruction |= text.contains("latest explicit user correction");
            if let Ok(payload) = serde_json::from_str::<serde_json::Value>(text) {
                if payload.get("history").is_some() {
                    self.payload = payload;
                }
            }
        }
        fn add_image_content(&mut self, image: &str) {
            self.images.push(image.to_owned());
        }
        fn clear_content(&mut self) {
            self.regional_instruction = false;
            self.correction_instruction = false;
            self.payload = serde_json::Value::Null;
            self.images.clear();
        }
        fn execute(&mut self) -> Result<String> {
            panic!("unguarded selected Writer request")
        }
        fn execute_with_handoff(
            &mut self,
            progress: &mut dyn FnMut() -> Result<()>,
            handoff: &mut ModelHandoff<'_>,
        ) -> Result<String> {
            progress()?;
            let call = self.calls.get();
            handoff(&mut || {
                let opened = std::fs::read_to_string(&self.observed)?.parse::<Uuid>()?;
                if let Some(expected) = self.target.replace(Some(opened)) {
                    assert_eq!(opened, expected);
                }
                let writes = self.writes.borrow();
                assert_eq!(writes[0], FIRST_PAGE_HEADING);
                assert_eq!(writes.len(), self.prior_writes);
                self.calls.set(call + 1);
                Ok(())
            })?;
            assert_eq!(self.writes.borrow().len(), self.prior_writes);
            let highlighted = matches!(self.circled, Some(HIGHLIGHT | SAVE_HIGHLIGHT));
            Ok(match (call, self.circled) {
                (0, Some(request)) => {
                    self.source = STANDARD.decode(self.images.last().context("missing source")?)?;
                    let mut reading = reader_metadata_fixture(request, true);
                    if highlighted {
                        // One highlighted line on the 192 x 128 capture, distinct from the circle.
                        reading["target"]["geometry"]["components"] = json!([[
                            [125000, 156250],
                            [500000, 156250],
                            [500000, 218750],
                            [125000, 218750]
                        ]]);
                    }
                    if self.direct_save {
                        json!({
                            "intent": "writer-export-circled", "request": request,
                            "target": reading["target"], "separate_note": false
                        })
                    } else {
                        json!({
                            "intent": "writer-circled", "request": request,
                            "target": reading["target"]
                        })
                    }
                    .to_string()
                }
                (0, None) if self.direct_save => json!({
                    "intent": "writer-export-current-page", "request": DIRECT_SAVE[1],
                    "separate_note": true
                })
                .to_string(),
                (0, None) => {
                    json!({"intent": "writer-current-page", "request": REQUEST}).to_string()
                }
                (1, circled) => {
                    if circled.is_some() {
                        let [example, image] = self.images.as_slice() else {
                            anyhow::bail!(
                                "expected only confirmed handwriting and the selected region"
                            )
                        };
                        assert_eq!(example, &STANDARD.encode(png()));
                        let masked = STANDARD.decode(image)?;
                        let original = image::load_from_memory(&self.source)?.to_rgb8();
                        let pixels = image::load_from_memory(&masked)?.to_rgb8();
                        assert_eq!(pixels.dimensions(), original.dimensions());
                        assert!(pixels.pixels().any(|pixel| pixel.0 != [255; 3]));
                        assert_eq!(pixels.get_pixel(32, 24), original.get_pixel(32, 24));
                        assert_eq!(pixels.get_pixel(150, 24).0, [255; 3]);
                        if highlighted {
                            for (x, y, pixel) in pixels.enumerate_pixels() {
                                let inside = (24..96).contains(&x) && (20..28).contains(&y);
                                let expected = if inside {
                                    original.get_pixel(x, y).0
                                } else {
                                    [255; 3]
                                };
                                assert_eq!(pixel.0, expected, "highlight mask at {x},{y}");
                            }
                        }
                        assert!(pixels != original);
                        self.masks
                            .borrow_mut()
                            .push((digest(&self.source), digest(&masked)));
                    }
                    r#"{"pages":[{"page":1,"status":"transcribed","text":"x = 7"}]}"#.into()
                }
                (2, circled) => {
                    assert!(self.images.is_empty());
                    assert_eq!(self.regional_instruction, circled.is_some());
                    if self.direct_save && circled.is_none() && !self.fail_draft {
                        assert!(self.correction_instruction);
                        assert_eq!(self.payload["request"], DIRECT_SAVE[1]);
                        let history = self.payload["history"]
                            .as_array()
                            .context("Shared handwritten Writer history missing")?;
                        let [prior_request, prior_draft] = history.as_slice() else {
                            anyhow::bail!("expected only the prior request and visible draft");
                        };
                        assert_eq!(prior_request["text"], SAVE_HIGHLIGHT);
                        assert_eq!(prior_request["input"], "handwriting");
                        assert_eq!(prior_request["outcome"], "interpreted");
                        assert_eq!(prior_draft["outcome"], "generated");
                        assert!(prior_draft["text"]
                            .as_str()
                            .is_some_and(|text| text.contains("x = 7")));
                        assert!(history.iter().all(|turn| turn["completion"].is_null()));
                    }
                    if self.fail_draft {
                        anyhow::bail!("private provider diagnostic");
                    }
                    self.markdown.into()
                }
                _ => panic!("unexpected Writer provider request"),
            })
        }
    }

    for case in cases {
        let oversized = matches!(case, FirstDraft::Oversized);
        let oversized_second = matches!(case, FirstDraft::CircledOversized);
        let native_save = matches!(case, FirstDraft::NativeSave);
        let direct_save = matches!(case, FirstDraft::DirectSave | FirstDraft::DirectSaveFailure);
        let failed_second = matches!(
            case,
            FirstDraft::DirectSaveFailure | FirstDraft::CircledFailure
        );
        let fails = |i: usize| failed_second && i == 1;
        let requests: &[&str] = match case {
            FirstDraft::Circled => &[CIRCLED[0], HIGHLIGHT],
            FirstDraft::CircledFailure | FirstDraft::CircledOversized => &CIRCLED,
            FirstDraft::DirectSave => &[SAVE_HIGHLIGHT, DIRECT_SAVE[1]],
            FirstDraft::DirectSaveFailure => &DIRECT_SAVE,
            _ => &[REQUEST],
        };
        let reuse = requests.len() > 1;
        let request_scope = |i| {
            let circled = reuse && (!direct_save || i == 0);
            (circled, if circled { "About: arithmetic\n\n" } else { "" })
        };
        let markdown = if oversized {
            format!("# Draft\n\n**{}**", "x ".repeat(800).trim_end())
        } else if native_save {
            format!("# Draft\n\n**{}**", long_note_body())
        } else {
            "# Draft\n\n**x = 7**".into()
        };
        let SharedReaderFixture {
            store,
            document,
            group_binding,
            storage: _storage,
            scope,
            path,
            ..
        } = if direct_save {
            // No grant in this fixture. Never use the ambient Mem credentials.
            shared_reader_fixture_with_settings(
                json!({"reader_enabled":true,"writer_enabled":true,"export_destination":"capacities"}),
                true,
            )?
        } else {
            shared_reader_fixture_with_handwriting(true, native_save || reuse)?
        };
        let source = Uuid::new_v4();
        let stock_target = (!native_save && !reuse).then(Uuid::new_v4);
        let target = Cell::new(stock_target);
        let calls = Cell::new(0);
        let writes = Rc::new(RefCell::new(Vec::new()));
        let saved = Rc::new(RefCell::new(Vec::new()));
        let notice = Rc::new(RefCell::new(None));
        let masks = RefCell::new(Vec::new());
        let mut session = BoundFixtureSession::default();
        let mut pages = vec![source];
        // A reused page accepts the same long note above the prior exchange.
        let second = if oversized_second {
            // A valid Writer note whose plain body alone exceeds the SDK's single edit.
            format!("# Draft\n\n**{}**", "x = 7. ".repeat(2400).trim_end())
        } else {
            format!("# Draft\n\n**{}**", long_note_body())
        };
        let mut expected = FIRST_PAGE_HEADING.to_owned();
        for (i, &request) in requests.iter().enumerate() {
            let (circled, about) = request_scope(i);
            let saved_only = oversized_second && i == 1;
            let reader = Arc::new(SelectedAdmission::new(store.clone(), scope.clone())?);
            let (policy, token) = ReaderPreferences::from_binding(
                store.clone(),
                path.clone(),
                &reader,
                Instant::now(),
                group_binding.clone(),
                |_| panic!("unexpected transport"),
            )?;
            let first_answer = crate::workflow::FirstAnswerFixture {
                writes: writes.clone(),
                saved: Some(saved.clone()),
                notice: (fails(i) || saved_only).then(|| notice.clone()),
                early_draft: native_save.then_some(UNSENT_WRITER_REVISION),
                depart_during_question: false,
                save_question_on_departure: false,
                progress_events: None,
            };
            calls.set(0);
            if direct_save {
                assert_eq!(
                    policy.config().export_destination(),
                    crate::config::product::ExportDestination::Capacities
                );
                assert!(policy.config().capacities_export.is_none());
            }
            let model = |observed| WriterModel {
                observed,
                target: &target,
                calls: &calls,
                markdown: if i == 0 { &markdown } else { &second },
                writes: &writes,
                prior_writes: i + 1,
                circled: circled.then_some(request),
                direct_save,
                fail_draft: fails(i),
                regional_instruction: false,
                correction_instruction: false,
                payload: serde_json::Value::Null,
                images: Vec::new(),
                source: Vec::new(),
                masks: &masks,
            };
            if reuse {
                let before = Geometry::mask_derivations_for_test();
                bound_writer_fixture_in_session(
                    reader,
                    policy,
                    token,
                    document,
                    &pages,
                    first_answer,
                    &mut session,
                    model,
                )?;
                if circled {
                    assert_eq!(Geometry::mask_derivations_for_test() - before, 1);
                }
                if i == 0 {
                    pages.push(target.get().context("missing circled draft page")?);
                }
            } else if let Some(stock_target) = stock_target {
                crate::workflow::stock_first_fixture(
                    reader,
                    policy,
                    token,
                    document,
                    &pages,
                    crate::workflow::StockFirstFixture::Append {
                        target: stock_target,
                        confirms_append: true,
                        deleted_page: None,
                    },
                    Some(first_answer),
                    model,
                )?;
            } else {
                crate::workflow::bound_writer_fixture_using(
                    reader,
                    policy,
                    token,
                    document,
                    &pages,
                    (true, None),
                    Some(first_answer),
                    model,
                )?;
            }
            assert_eq!(calls.get(), 3);
            let mut body = if fails(i) {
                let message = crate::conversation_feedback::draft_failure_message();
                format!("Q: {request}\n\nA: {message}\n")
            } else if oversized || saved_only {
                "Full draft saved in Buddy history.\n".to_owned()
            } else if native_save || i > 0 {
                format!("Q: {request}\n\nA: Draft\n\n{about}{}\n", long_note_body())
            } else {
                format!("Q: {request}\n\nA: Draft\n\n{about}x = 7\n")
            };
            if direct_save && !fails(i) {
                body.push_str("\nDraft saved. The configured note destination is unavailable.\n");
            }
            assert_eq!(writes.borrow().len(), i + 2);
            assert_eq!(writes.borrow()[i + 1], body);
            expected.insert_str(FIRST_PAGE_HEADING.len(), &body);
            if !native_save {
                assert_eq!(saved.borrow().concat(), expected);
            }
        }
        drop(session);
        let target = target.get().context("Writer never opened its bound page")?;
        let paths = store.paths.clone();
        drop(store);
        let reopened = Store::open(paths)?;
        let selected = reopened.selected_snapshot(&scope, MAX_ITEMS)?.unwrap();
        let projection = SelectedDomainProjection::from_snapshot(&selected)?;
        let Some((_, Some(Record::Binding(binding)))) = projection.head(
            Namespace::Conversation,
            Ledger::binding_id(document, target),
        ) else {
            panic!("display target has no reopened binding");
        };
        assert_eq!(binding.receipt.source.page, source);
        assert_eq!(binding.receipt.observed_order, [source, target]);
        let records = projection.inspect(binding.conversation)?;
        assert!(!records.iter().any(|r| matches!(r, Record::Export(_))));
        let mut turns: Vec<_> = records
            .iter()
            .filter_map(|record| match record {
                Record::Turn(turn) => Some(turn),
                _ => None,
            })
            .collect();
        turns.sort_by_key(|turn| turn.sequence);
        assert_eq!(turns.len(), 3 * requests.len());
        for (i, [user, normalization, draft]) in turns.as_chunks::<3>().0.iter().enumerate() {
            let (circled, about) = request_scope(i);
            let note = if i == 0 { &markdown } else { &second };
            let stored = note.replacen("\n\n", &format!("\n\n{about}"), 1);
            assert_eq!(user.role, Role::User);
            assert_eq!(user.mode, Mode::Writer);
            assert_eq!(user.outcome, Outcome::Interpreted);
            assert_eq!(user.text.as_deref(), Some(requests[i]));
            assert_eq!(user.id, writer::stage(user.exchange, "user"));
            let capture = records
                .iter()
                .find_map(|r| match r {
                    Record::ResidentCapture(c) if c.turn == user.id => Some(c),
                    _ => None,
                })
                .context("missing original native capture")?;
            assert_eq!(capture.before.page, source);
            assert!(user.sources.contains(&capture.id));
            if circled {
                let region = records
                    .iter()
                    .find_map(|r| match r {
                        Record::RegionSource(r) if r.turn == user.id => Some(r),
                        _ => None,
                    })
                    .context("missing circled source")?;
                let masks = masks.borrow();
                let (original, masked) = &masks[i];
                assert_ne!(original, masked);
                assert_eq!(&capture.original_png.sha256, original);
                assert_eq!(region.original, capture.original_png);
                assert_eq!(&region.derived.sha256, masked);
                assert_eq!(region.about, "About: arithmetic");
                if direct_save {
                    let installed = region
                        .installed_region
                        .as_ref()
                        .context("missing export region")?;
                    assert_eq!((installed.document, installed.page), (document, source));
                    assert_eq!(&installed.mask_sha256, masked);
                } else {
                    assert!(region.installed_region.is_none());
                }
                let Some((_, Some(Record::SourceTarget(t)))) =
                    projection.head(Namespace::Source, region.target.record)
                else {
                    anyhow::bail!("missing selected target")
                };
                assert_eq!(t.introduced_by, user.id);
                assert_eq!(t.source.record.record, capture.id);
            }

            // Normalization owns its own textless admission, outside the authored exchange.
            let preparation =
                writer::selected::normalization_preparations(user.exchange)[usize::from(circled)];
            assert_eq!(normalization.exchange, preparation);
            assert_eq!(
                normalization.id,
                writer::stage(preparation, "source-normalization")
            );
            assert_eq!(normalization.role, Role::User);
            assert_eq!(normalization.mode, Mode::Writer);
            assert_eq!(normalization.outcome, Outcome::Prepared);
            assert!(normalization.text.is_none() && normalization.sources.is_empty());

            assert_eq!(draft.role, Role::Assistant);
            assert_eq!(draft.mode, Mode::Writer);
            assert_eq!(draft.exchange, user.exchange);
            assert_eq!(draft.id, writer::stage(user.exchange, "draft"));
            if fails(i) {
                assert_eq!(draft.outcome, Outcome::Failed);
                assert!(draft.text.is_none());
            } else {
                assert_eq!(draft.outcome, Outcome::Generated);
                assert_eq!(draft.text.as_deref(), Some(stored.as_str()));
            }
        }
        if failed_second || oversized_second {
            let latest = projection.current_reference(Namespace::Conversation, turns[5].id)?;
            let previous = projection.current_reference(Namespace::Conversation, turns[2].id)?;
            let reader = SelectedAdmission::new(Arc::new(reopened), scope)?;
            let display = if oversized_second {
                WriterDisplay::saved_writer_notice(latest.revision_id)
            } else {
                WriterDisplay::Notice(latest.revision_id)
            };
            check_shared_writer_notice_return(
                &reader,
                path,
                group_binding,
                &binding.receipt,
                (
                    display,
                    Some(ReusedWriterNotice {
                        previous: previous.revision_id,
                        request: turns[3],
                        revision: latest.revision_id,
                        draft: oversized_second.then_some(turns[5]),
                    }),
                ),
                notice
                    .borrow()
                    .as_ref()
                    .context("Writer notice did not arm Submit")?,
                &expected,
            )?;
        } else if native_save {
            let first_save = saved.borrow().concat();
            assert_eq!(
                first_save,
                expected.replacen("\n\n", &format!("\n{UNSENT_WRITER_REVISION}\n"), 1)
            );
            let reader = SelectedAdmission::new(Arc::new(reopened), scope)?;
            check_installed_selected_native_writer_save(
                &reader,
                path,
                group_binding,
                &binding.receipt,
                turns[2],
                &expected,
                &first_save,
            )?;
            assert_eq!(calls.get(), 3);
        }
    }
    Ok(())
}

#[cfg(all(target_os = "linux", feature = "installed-resident-output"))]
fn reused_editor(
    binding: &crate::conversation::SelectedBindingCandidate,
    visit: &crate::conversation::SourceObservation,
) -> Result<(
    crate::workflow::resident_source::SelectedFirstOutputTarget,
    crate::device::stock_reader::Selection,
)> {
    use crate::workflow::resident_source::SelectedFirstOutputTarget;
    let opened = editor_selection(binding, visit)?;
    let proof = SelectedFirstOutputTarget::for_reused_native_fixture(
        binding,
        &opened,
        visit
            .content_revision
            .as_deref()
            .context("cleared scene absent")?,
        visit,
    )?;
    Ok((proof, opened))
}

#[cfg(all(target_os = "linux", feature = "installed-resident-output"))]
fn editor_selection(
    binding: &crate::conversation::SelectedBindingCandidate,
    visit: &crate::conversation::SourceObservation,
) -> Result<crate::device::stock_reader::Selection> {
    use remarkable_open_sdk::{native_adapter::ReaderFacts, PageKey, Uuid as PageUuid};

    let receipt = binding.receipt();
    let id = |value: Uuid| PageUuid::parse(&value.to_string()).context("invalid page ID");
    let opened = crate::device::stock_reader::Selection {
        facts: ReaderFacts::new(
            PageKey {
                document: id(receipt.observed_document)?,
                page: id(receipt.observed_page)?,
            },
            receipt
                .observed_order
                .iter()
                .copied()
                .map(id)
                .collect::<Result<_>>()?,
        )
        .map_err(|error| anyhow::anyhow!("native conversation page: {error:?}"))?,
        session: visit
            .session
            .split_once(':')
            .context("native editor session absent")?
            .1
            .into(),
        visit: visit.visit.clone(),
        template: "Blank".into(),
        pdf: None,
    };
    Ok(opened)
}

#[cfg(all(target_os = "linux", feature = "installed-resident-output"))]
fn claim_reused_scene(
    reader: &SelectedAdmission,
    policy: &ReaderPreferences,
    binding: &crate::conversation::SelectedBindingCandidate,
    followup: &crate::conversation::selected_reviewed_save::SelectedSubmittedReader,
    visit: &crate::conversation::SourceObservation,
) -> Result<(
    crate::storage::selection::SelectionToken,
    crate::device::stock_reader::Selection,
)> {
    use crate::conversation::selected_reader_output::reader_scene_operation;
    let opened = editor_selection(binding, visit)?;
    let proof = crate::workflow::resident_source::SelectedFirstOutputTarget::for_editor_submit(
        binding,
        &opened,
        visit
            .content_revision
            .as_deref()
            .context("cleared scene absent")?,
        visit,
        followup,
    )?;
    let operation = reader_scene_operation(binding, followup.user_ref(), &proof);
    let [catalog, preference] = policy.gates();
    let claimed = SelectedAdmission::with_gates(&[reader, catalog, preference], |store| {
        let mut reads = policy.reads(ReaderPhase::Result)?;
        policy.verify_locked(store, reader, followup.token(), &mut reads)?;
        let _pin = store.pin_selected_effect(
            followup.token(),
            operation,
            &[catalog.scope(), preference.scope()],
            &mut reads,
        )?;
        reader.claim_first_reader_scene(
            store,
            binding,
            followup.token(),
            (followup.root(), followup.user_ref()),
            &proof,
            &mut reads,
        )
    })?;
    Ok((claimed, opened))
}

#[cfg(all(target_os = "linux", feature = "installed-resident-output"))]
fn writer_followup(conversation: Uuid, now: u64, text: &str) -> crate::conversation::Turn {
    use crate::conversation::{Mode, Outcome, Role, Turn};
    let exchange = Uuid::new_v4();
    Turn {
        id: writer::stage(exchange, "composer-user"),
        conversation,
        exchange,
        sequence: 0,
        role: Role::User,
        mode: Mode::Reader,
        outcome: Outcome::Interpreted,
        text: Some(text.to_owned()),
        sources: vec![],
        correction_of: None,
        created_ms: now,
        updated_ms: now,
        completion: None,
    }
}

#[cfg(all(target_os = "linux", feature = "installed-resident-output"))]
struct ReusedWriterNotice<'a> {
    previous: Uuid,
    request: &'a crate::conversation::Turn,
    revision: Uuid,
    draft: Option<&'a crate::conversation::Turn>,
}

#[cfg(all(target_os = "linux", feature = "installed-resident-output"))]
fn check_shared_writer_notice_return(
    reader: &SelectedAdmission,
    path: PathBuf,
    group_binding: Binding,
    receipt: &crate::conversation::BindingReceipt,
    (display, reused_page): (
        crate::conversation::selected_reviewed_save::WriterDisplay,
        Option<ReusedWriterNotice<'_>>,
    ),
    (immediate, armed): &(crate::conversation::SourceObservation, Uuid),
    saved: &str,
) -> Result<()> {
    use crate::conversation::{
        selected_reviewed_save::{
            submit_native_after_writer, submit_native_save, WriterDisplay, INSTALLED_SAVED_DRAFT,
        },
        SelectedBindingInspection,
    };
    const SAVE: &str = "save that note";
    let WriterDisplay::Notice(revision) = display else {
        anyhow::bail!("expected a Writer notice")
    };
    let refine = reused_page.as_ref().and_then(|page| page.draft);
    let message = if refine.is_some() {
        UNSENT_WRITER_REVISION
    } else {
        "What do my notes say about x?"
    };
    assert_eq!(*armed, revision);
    assert_eq!(immediate.evidence_procedure, INSTALLED_SAVED_DRAFT);
    let (policy, token) = ReaderPreferences::from_editor_binding(
        reader.writer_store().clone(),
        path,
        reader,
        Instant::now(),
        group_binding,
        |_| panic!("unexpected transport"),
    )?;
    let SelectedBindingInspection::HistoricalCandidate(binding) = reader.inspect_buddy_binding(
        &token,
        receipt.conversation,
        receipt.observed_document,
        receipt.observed_page,
    )?
    else {
        anyhow::bail!("Writer notice lost the conversation binding");
    };
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)?
        .as_millis()
        .try_into()?;
    let user = |text| writer_followup(receipt.conversation, now, text);
    if let Some(page) = &reused_page {
        // Even on the original visit, a notice cannot authorize the older draft.
        assert!(submit_native_save(
            reader,
            &policy,
            &binding,
            immediate,
            user(SAVE),
            SAVE,
            page.previous,
        )
        .is_err());
    }
    let (returned, reopened) = crate::workflow::SharedStockReader::check_shared_notice_return(
        reader,
        &binding,
        immediate.clone(),
        saved
            .strip_prefix(FIRST_PAGE_HEADING)
            .context("Writer heading absent")?,
        message,
    )?;
    assert_eq!(reopened, revision);
    let stale = if let Some(page) = reused_page.as_ref().filter(|page| page.draft.is_some()) {
        // Reopening preserves the unsent message without granting Save for the hidden draft.
        assert!(submit_native_save(
            reader,
            &policy,
            &binding,
            &returned,
            user(SAVE),
            SAVE,
            page.revision,
        )
        .is_err());
        page.revision
    } else {
        Uuid::new_v4()
    };
    let question = user(message);
    assert!(submit_native_after_writer(
        reader,
        &policy,
        &binding,
        &returned,
        question.clone(),
        message,
        WriterDisplay::Notice(stale),
    )
    .is_err());
    // Exercise the live input line as well as a draft recovered after reopening.
    let input = if reused_page.is_some() && refine.is_none() {
        immediate
    } else {
        &returned
    };
    let submitted = submit_native_after_writer(
        reader,
        &policy,
        &binding,
        input,
        question,
        message,
        WriterDisplay::Notice(reopened),
    )?;
    assert_eq!(submitted.user().text.as_deref(), Some(message));
    assert_eq!(submitted.draft().map(|draft| &draft.written), refine);
    let request = submitted.context(reader, &policy, &binding)?;
    assert_eq!(request.context.request(), submitted.user());
    if let Some(page) = reused_page {
        let [capture] = request.source.resident_captures.as_slice() else {
            anyhow::bail!("expected the Writer request's original capture");
        };
        assert_eq!(capture.turn, page.request.id);
        assert_eq!(capture.before.page, receipt.source.page);
        assert!(!request.images.attachments.is_empty());
        if let Some(draft) = submitted.draft() {
            assert!(!draft.notebook);
            assert_eq!(draft.turn.revision_id, page.revision);
            assert_eq!(draft.request, page.request.text);
            assert_eq!(draft.written.sources, [draft.source.record_id]);
            assert!(page.request.sources.contains(&draft.source.record_id));
            assert!(request.context.history().contains(&draft.written));
        }
    } else {
        // The whole-notebook fixture has no page capture to attach.
        assert!(request.source.resident_captures.is_empty());
        assert!(request.images.attachments.is_empty());
    }
    Ok(())
}

#[cfg(all(target_os = "linux", feature = "installed-resident-output"))]
fn check_installed_selected_native_writer_save(
    reader: &SelectedAdmission,
    path: PathBuf,
    group_binding: Binding,
    receipt: &crate::conversation::BindingReceipt,
    draft: &crate::conversation::Turn,
    saved: &str,
    first_save: &str,
) -> Result<()> {
    use crate::conversation::{
        selected_note_export::SelectedNoteExport,
        selected_reviewed_save::{submit, submit_native_after_writer, submit_native_save},
        Mode, SelectedBindingInspection, SelectedDomainProjection, SourceObservation,
    };

    const SAVE: &str = "save that note";
    const FOLLOWUP: &str = "I meant this section. Why was x set to 7?";

    let store = reader.writer_store();
    let snapshot = || {
        store
            .selected_snapshot(reader.scope(), MAX_ITEMS)?
            .context("selected Writer history missing")
    };
    let open_policy = || {
        ReaderPreferences::from_binding(
            store.clone(),
            path.clone(),
            reader,
            Instant::now(),
            group_binding.clone(),
            |_| panic!("unexpected transport"),
        )
    };
    let bound = |token| match reader.inspect_buddy_binding(
        token,
        draft.conversation,
        receipt.observed_document,
        receipt.observed_page,
    )? {
        SelectedBindingInspection::HistoricalCandidate(binding) => Ok(binding),
        _ => anyhow::bail!("selected native Writer binding missing"),
    };
    let user_turn = |text: &str| writer_followup(draft.conversation, draft.updated_ms, text);

    assert_eq!(receipt.evidence_origin, "installed-native-guarded-v1");
    let original = snapshot()?;
    let projection = SelectedDomainProjection::from_snapshot(&original)?;
    let draft_revision = projection
        .current_reference(Namespace::Conversation, draft.id)?
        .revision_id;
    let (policy, token) = open_policy()?;
    let binding = bound(&token)?;
    let observation = crate::workflow::SharedStockReader::check_shared_writer_return(
        reader,
        &binding,
        draft_revision,
        first_save,
        UNSENT_WRITER_REVISION,
    )?;
    assert_eq!(snapshot()?.token, original.token);
    assert_ne!(observation.session, receipt.source.session);
    let save = user_turn(SAVE);
    let mut unverified = observation.clone();
    for procedure in [
        "installed-saved-draft-v1",
        crate::conversation::selected_reviewed_save::REOPENED_READER_DRAFT,
    ] {
        unverified.evidence_procedure = procedure.into();
        assert!(submit_native_save(
            reader,
            &policy,
            &binding,
            &unverified,
            save.clone(),
            SAVE,
            draft_revision,
        )
        .is_err());
    }
    assert!(submit(reader, &policy, &binding, &observation, save.clone(), SAVE).is_err());
    assert!(submit_native_save(
        reader,
        &policy,
        &binding,
        &observation,
        save.clone(),
        SAVE,
        Uuid::new_v4(),
    )
    .is_err());
    assert_eq!(snapshot()?.token, token, "stale Save retained a turn");

    let submitted = submit_native_save(
        reader,
        &policy,
        &binding,
        &observation,
        save.clone(),
        SAVE,
        draft_revision,
    )?;
    assert_eq!(submitted.user().id, save.id);
    assert_eq!(submitted.user().text.as_deref(), Some(SAVE));
    assert_eq!(
        submitted.draft().context("reviewed draft missing")?.written,
        *draft
    );
    use crate::workflow::resident_source::SelectedFirstOutputTarget;
    let cleared = SourceObservation {
        evidence_procedure: "installed-saved-draft-v1".into(),
        content_revision: Some(digest(saved.as_bytes())),
        ..observation.clone()
    };
    let opened = editor_selection(&binding, &cleared)?;
    let check_clear = |seen: &SourceObservation| {
        SelectedFirstOutputTarget::for_editor_submit(
            &binding,
            &opened,
            &digest(saved.as_bytes()),
            seen,
            &submitted,
        )
    };
    let mut stale = cleared.clone();
    stale.session = receipt.source.session.clone();
    assert!(check_clear(&stale).is_err());
    check_clear(&cleared)?;
    let journal = SelectedNoteExport::from_reviewed(reader, &policy, &binding, &submitted)?;
    let note = journal.note();
    assert_eq!(note.conversation, draft.conversation);
    assert_eq!(note.title, "Draft");
    assert_eq!(note.markdown, format!("**{}**", long_note_body()));
    assert_eq!(
        note.correlation,
        writer::page_note(receipt.source.document, receipt.source.page)
    );

    let (policy, token) = open_policy()?;
    let binding = bound(&token)?;
    let replay = submit_native_save(
        reader,
        &policy,
        &binding,
        &observation,
        save,
        SAVE,
        draft_revision,
    )
    .err()
    .context("duplicate Save was retained")?;
    assert!(format!("{replay:#}").contains("already retained"));
    assert_eq!(snapshot()?.token, token, "duplicate Save retained a turn");

    // Model a post-clear status readback. Destination settlement is exercised
    // by the selected note exporter tests.
    let (heading, history) = saved.split_once("\n\n").context("Writer heading absent")?;
    let after_save = format!(
        "{heading}\n\nQ: {SAVE}\n\nA: Draft saved. Export could not be verified.\n{history}"
    );
    let after_save = crate::workflow::SharedStockReader::check_shared_writer_feedback(
        reader,
        &binding,
        draft_revision,
        cleared,
        &after_save,
    )?;
    let followup = submit_native_after_writer(
        reader,
        &policy,
        &binding,
        &after_save,
        user_turn(FOLLOWUP),
        FOLLOWUP,
        crate::conversation::selected_reviewed_save::WriterDisplay::Draft(draft_revision),
    )?;
    let prepared = followup.context(reader, &policy, &binding)?;
    assert_eq!(prepared.context.request().text.as_deref(), Some(FOLLOWUP));
    assert!(prepared.context.history().contains(draft));
    let [capture] = prepared.source.resident_captures.as_slice() else {
        anyhow::bail!("expected the original Writer capture");
    };
    assert_eq!(capture.turn, writer::stage(draft.exchange, "user"));
    assert_eq!(prepared.context.handwritten, BTreeSet::from([capture.turn]));
    assert_eq!(capture.before.document, receipt.source.document);
    assert_eq!(capture.before.page, receipt.source.page);
    assert!(!prepared.images.attachments.is_empty());

    let mut cleared = after_save;
    cleared.evidence_procedure = "installed-saved-draft-v1".into();
    let (claimed, _) = claim_reused_scene(reader, &policy, &binding, &followup, &cleared)?;
    let (confirmation_policy, current) = open_policy()?;
    assert_eq!(current, claimed);
    let confirmation = followup.confirmed_handwriting(
        reader,
        &confirmation_policy,
        &binding,
        &claimed,
        capture.turn,
        ("page", "section"),
    )?;
    let confirmation = confirmation.input();
    let crate::handwriting::Request::Confirm(input) = confirmation.request() else {
        anyhow::bail!("expected a new Writer handwriting confirmation");
    };
    assert_eq!(
        input.operation,
        writer::stage(followup.user().exchange, "writer-handwriting-correction")
    );
    let correction = confirmation.correction().context("correction absent")?;
    assert_eq!(
        correction.original_text.as_deref(),
        Some("make a note from this page")
    );
    assert_eq!(correction.corrected_text, "make a note from this section");
    assert_eq!(
        correction.provenance.source,
        Some([draft.conversation, capture.turn, capture.id])
    );
    assert_eq!(correction.sample, capture.original_png);
    assert_eq!(
        digest(confirmation.sample().context("correction PNG absent")?),
        capture.original_png.sha256
    );
    assert!(followup
        .confirmed_handwriting(
            reader,
            &confirmation_policy,
            &binding,
            &claimed,
            submitted.user().id,
            ("note", "section"),
        )
        .is_err());
    let mut inherited = submitted.user().clone();
    inherited.mode = Mode::Writer;
    inherited.sources = vec![capture.id];
    assert!(crate::conversation::receiving::original_handwriting(
        &inherited,
        &projection.inspect(draft.conversation)?,
    )
    .is_err());
    assert_eq!(snapshot()?.token, claimed, "preparation modified history");
    Ok(())
}

#[cfg(all(target_os = "linux", feature = "installed-resident-output"))]
fn mark_for(records: &[crate::conversation::Record], user: Uuid) -> Result<serde_json::Value> {
    use crate::conversation::Record;
    records
        .iter()
        .find_map(|record| match record {
            Record::Receipt(receipt) if receipt.acknowledgment.records.contains(&user) => {
                receipt.marked_question.as_deref()
            }
            _ => None,
        })
        .map(serde_json::to_value)
        .transpose()?
        .context("selected marked-question evidence absent")
}

#[cfg(all(target_os = "linux", feature = "installed-resident-output"))]
fn marked_question_reading(question: &str) -> serde_json::Value {
    json!({
        "status":"marked-only",
        "question":question,
        "question_box":[12,24,48,16],
        "handwritten_question_mark":"present",
        "request_web":{"version":1,"intent":"no-restriction"}
    })
}

#[cfg(all(target_os = "linux", feature = "installed-resident-output"))]
#[test]
fn installed_selected_marked_question_is_retained_without_an_answer_call() -> Result<()> {
    use crate::conversation::{Ledger, Outcome, Record, Role, SelectedDomainProjection};
    use std::{cell::RefCell, rc::Rc};

    struct MarkedModel {
        observation: PathBuf,
        target: Uuid,
        question: &'static str,
        prior_question: Option<&'static str>,
        parts: Vec<String>,
        submitted: bool,
    }
    impl LLMEngine for MarkedModel {
        fn guarded_timeout(&self) -> Option<Duration> {
            Some(Duration::from_secs(1))
        }

        fn add_text_content(&mut self, text: &str) {
            self.parts.push(text.into());
        }

        fn add_image_content(&mut self, _: &str) {}

        fn clear_content(&mut self) {
            self.parts.clear();
        }

        fn execute(&mut self) -> Result<String> {
            panic!("unguarded marked Reader request")
        }

        fn execute_with_handoff(
            &mut self,
            progress: &mut dyn FnMut() -> Result<()>,
            handoff: &mut ModelHandoff<'_>,
        ) -> Result<String> {
            progress()?;
            handoff(&mut || {
                assert!(
                    !self.submitted,
                    "a marked-only question invoked the answer model"
                );
                self.submitted = true;
                let page = Uuid::parse_str(&std::fs::read_to_string(&self.observation)?)?;
                assert_eq!(page, self.target, "recognition preceded adjacent opening");
                let mut history = self.parts.iter().filter_map(|part| {
                    part.split_once("PRIOR_CONVERSATION: ")
                        .map(|(_, history)| history)
                });
                if let Some(prior) = self.prior_question {
                    let previous: Vec<serde_json::Value> = serde_json::from_str(
                        history.next().context("reopened question context absent")?,
                    )?;
                    assert_eq!(previous.len(), 2);
                    assert_eq!(previous[0]["text"], prior);
                    assert_eq!(previous[1]["text"], TYPED_CLARIFICATION);
                }
                assert!(history.next().is_none());
                Ok(())
            })?;
            let reading = marked_question_reading(self.question);
            Ok(json!({"intent":"reader","reading":reading}).to_string())
        }
    }

    const FIRST: &str = "G? unc. here";
    const NEXT: &str = "And g? here";
    let SharedReaderFixture {
        mut store,
        document,
        group_binding,
        storage,
        scope,
        path,
        ..
    } = shared_reader_fixture()?;
    let source = Uuid::new_v4();
    let target = Uuid::new_v4();
    let writer = |store: &Arc<Store>| -> Result<_> {
        let reader = Arc::new(SelectedAdmission::new(store.clone(), scope.clone())?);
        let (policy, token) = ReaderPreferences::from_binding(
            store.clone(),
            path.clone(),
            &reader,
            Instant::now(),
            group_binding.clone(),
            |_| panic!("unexpected transport"),
        )?;
        Ok((reader, policy, token))
    };
    let (reader, policy, token) = writer(&store)?;
    let writes = Rc::new(RefCell::new(Vec::new()));
    let notice = Rc::new(RefCell::new(None));
    crate::workflow::stock_first_fixture(
        reader,
        policy,
        token,
        document,
        &[source],
        crate::workflow::StockFirstFixture::Append {
            target,
            confirms_append: true,
            deleted_page: None,
        },
        Some(crate::workflow::FirstAnswerFixture {
            writes: writes.clone(),
            saved: Some(Default::default()),
            notice: Some(notice.clone()),
            early_draft: None,
            depart_during_question: false,
            save_question_on_departure: false,
            progress_events: None,
        }),
        |observation| MarkedModel {
            observation,
            target,
            question: FIRST,
            prior_question: None,
            parts: Vec::new(),
            submitted: false,
        },
    )?;
    let clarification = "I'm not sure what you meant. Could you rephrase that?";
    assert_eq!(
        writes.borrow().as_slice(),
        [
            FIRST_PAGE_HEADING.to_owned(),
            format!("Q: {FIRST}\n\nA: {clarification}\n")
        ]
    );
    let paths = store.paths.clone();
    drop(store);
    store = Arc::new(Store::open(paths)?);
    let initial = store.selected_snapshot(&scope, MAX_ITEMS)?.unwrap();
    let binding = initial
        .selected_records
        .iter()
        .find_map(|entry| match Ledger::decode(entry).ok()? {
            Record::Binding(binding) if binding.receipt.observed_page == target => Some(binding),
            _ => None,
        })
        .context("bound question page absent")?;
    let projection = SelectedDomainProjection::from_snapshot(&initial)?;
    let records = projection.inspect(binding.conversation)?;
    let turns = records
        .iter()
        .filter_map(|record| match record {
            Record::Turn(turn) => Some(turn),
            _ => None,
        })
        .collect::<Vec<_>>();
    let [question, reply] = turns.as_slice() else {
        anyhow::bail!("marked question created an unexpected turn");
    };
    assert_eq!(question.role, Role::User);
    assert_eq!(question.outcome, Outcome::Interpreted);
    assert_eq!(question.text.as_deref(), Some(FIRST));
    assert!(crate::conversation_feedback::is_opened_reply(reply));
    assert_eq!(reply.text.as_deref(), Some(clarification));
    assert!(reply.completion.is_none());
    assert!(records
        .iter()
        .any(|record| matches!(record, Record::ResidentCapture(capture)
        if capture.turn == question.id && question.sources == [capture.id])));
    let old_turn = projection.current_reference(Namespace::Conversation, question.id)?;
    let old_capture = projection.current_reference(Namespace::Source, question.sources[0])?;
    let first_mark = mark_for(&records, question.id)?;
    assert_eq!(first_mark["region"], json!([12, 24, 48, 16]));
    assert_eq!(first_mark["source"]["document"], json!(document));
    assert_eq!(first_mark["source"]["page"], json!(source));
    let interpreted: crate::storage::captured::RecordRef =
        serde_json::from_value(first_mark["interpreted_turn"].clone())?;
    assert_eq!(interpreted.record, old_turn.record_id);
    // The clarification publishes a later User revision. The mark pins the
    // interpretation that originally saved the region and wording together.
    let original = projection.exact_reference(&crate::conversation::IntentRecordRef {
        namespace: interpreted.namespace,
        record_id: interpreted.record,
        revision_id: interpreted.revision,
        object: interpreted.object,
    })?;
    assert!(
        matches!(original, Record::Turn(turn) if turn.text.as_deref() == Some(FIRST)
        && turn.outcome == Outcome::Interpreted && turn.sources == [old_capture.record_id])
    );
    assert_eq!(first_mark["capture"]["object"], json!(old_capture.object));

    check_shared_notice_followup(
        &store,
        &scope,
        (&path, group_binding.clone()),
        notice
            .take()
            .context("saved marked question did not arm Submit")?,
        (question, reply),
        &records,
        "",
    )?;

    let (reader, policy, token) = writer(&store)?;
    let reused_writes = Rc::new(RefCell::new(Vec::new()));
    crate::workflow::bound_writer_fixture_using(
        reader,
        policy,
        token,
        document,
        &[source, target],
        (true, None),
        Some(crate::workflow::FirstAnswerFixture {
            writes: reused_writes.clone(),
            saved: None,
            notice: None,
            early_draft: None,
            depart_during_question: false,
            save_question_on_departure: false,
            progress_events: None,
        }),
        |observation| MarkedModel {
            observation,
            target,
            question: NEXT,
            prior_question: Some(FIRST),
            parts: Vec::new(),
            submitted: false,
        },
    )?;
    assert!(reused_writes.borrow().is_empty());
    let current = store.selected_snapshot(&scope, MAX_ITEMS)?.unwrap();
    let projection = SelectedDomainProjection::from_snapshot(&current)?;
    assert_eq!(
        projection.current_reference(Namespace::Conversation, old_turn.record_id)?,
        old_turn
    );
    assert_eq!(
        projection.current_reference(Namespace::Source, old_capture.record_id)?,
        old_capture
    );
    let records = projection.inspect(binding.conversation)?;
    let turns = records
        .iter()
        .filter_map(|record| match record {
            Record::Turn(turn) => Some(turn),
            _ => None,
        })
        .collect::<Vec<_>>();
    let [_, reply, typed, follow_up] = turns.as_slice() else {
        anyhow::bail!("expected two handwritten questions with a clarification in between");
    };
    assert_eq!(typed.text.as_deref(), Some(TYPED_CLARIFICATION));
    assert!(crate::conversation_feedback::is_opened_reply(reply));
    assert_eq!(follow_up.role, Role::User);
    assert_eq!(follow_up.outcome, Outcome::Interpreted);
    assert_eq!(follow_up.text.as_deref(), Some(NEXT));
    assert_eq!(mark_for(&records, old_turn.record_id)?, first_mark);
    let follow_up_mark = mark_for(&records, follow_up.id)?;
    assert_eq!(follow_up_mark["region"], json!([12, 24, 48, 16]));
    assert_ne!(follow_up_mark["capture"], first_mark["capture"]);
    drop((store, storage));
    Ok(())
}

#[cfg(all(target_os = "linux", feature = "installed-resident-output"))]
fn require_fixture_research(store: &Store, path: &Path, opt_out: bool) -> Result<()> {
    let mut config: serde_json::Value = serde_json::from_slice(&std::fs::read(path)?)?;
    // These cases exercise the explicit Required path. An opt-out needs no credentials.
    config["research_policy"] = json!("required");
    if !opt_out {
        files::atomic(
            &store.paths.credentials.join("fixture_model_key"),
            b"PRIVATE_RESEARCH_FIXTURE",
        )?;
        config["model"] = json!("gpt-6.1-terra");
        config["base_url"] = json!("https://api.openai.com");
        config["model_credential"] = json!("fixture_model_key");
    }
    files::atomic_json(path, &config)?;
    Ok(())
}

#[cfg(all(target_os = "linux", feature = "installed-resident-output"))]
fn check_handwritten_lookup(
    request: &serde_json::Value,
    question: &str,
    source: Uuid,
) -> Result<()> {
    let text = request["input"][0]["content"][0]["text"]
        .as_str()
        .context("missing research context")?;
    let context: serde_json::Value = serde_json::from_str(text)?;
    assert_eq!(context["request_context"]["request"]["text"], question);
    assert_eq!(
        context["request_context"]["source"]["kind"],
        "captured-page"
    );
    assert!(text.contains(&source.to_string()));
    Ok(())
}

#[cfg(all(target_os = "linux", feature = "installed-resident-output"))]
#[test]
fn installed_shared_handwritten_reader_applies_research_policy_after_question() -> Result<()> {
    use super::researched_reader::SearchPeer;
    use crate::{
        conversation::{Ledger, Outcome, Record, Role, SelectedDomainProjection},
        workflow::orchestrator::researched_fixture,
    };
    use std::{
        cell::{Cell, RefCell},
        rc::Rc,
    };

    const OPT_OUT: &str = "Don't use the internet.";
    const ANSWER: &str = "Four.";
    const RESEARCHED: &str = "Four [R1].";

    struct ResearchModel<'a> {
        reading: String,
        researches: bool,
        automatic: bool,
        unclear: bool,
        question: &'a str,
        saved: Rc<RefCell<Vec<String>>>,
        peer: &'a SearchPeer,
        calls: Rc<Cell<usize>>,
        prompt: Vec<String>,
    }

    impl LLMEngine for ResearchModel<'_> {
        fn guarded_timeout(&self) -> Option<Duration> {
            Some(Duration::from_secs(1))
        }

        fn add_text_content(&mut self, text: &str) {
            self.prompt.push(text.to_owned());
        }

        fn add_image_content(&mut self, _: &str) {}

        fn clear_content(&mut self) {
            self.prompt.clear();
        }

        fn execute(&mut self) -> Result<String> {
            panic!("unguarded Shared Reader request")
        }

        fn supports_optional_web(&self) -> bool {
            self.automatic
        }

        fn execute_with_optional_web(
            &mut self,
            progress: &mut dyn FnMut() -> Result<()>,
            handoff: &mut ModelHandoff<'_>,
            _deadline: Instant,
        ) -> Result<String> {
            assert!(
                self.automatic && !self.unclear,
                "web search lacks permission"
            );
            progress()?;
            handoff(&mut || {
                assert_eq!(self.calls.get(), 1);
                assert!(self
                    .saved
                    .borrow()
                    .concat()
                    .contains(&format!("Q: {}\n", self.question)));
                self.calls.set(2);
                Ok(())
            })?;
            Ok(ANSWER.to_owned())
        }

        fn execute_with_handoff(
            &mut self,
            progress: &mut dyn FnMut() -> Result<()>,
            handoff: &mut ModelHandoff<'_>,
        ) -> Result<String> {
            progress()?;
            handoff(&mut || {
                self.calls.set(self.calls.get() + 1);
                Ok(())
            })?;
            match self.calls.get() {
                1 => {
                    assert_eq!(self.saved.borrow().as_slice(), [FIRST_PAGE_HEADING]);
                    Ok(self.reading.clone())
                }
                2 => {
                    assert!(
                        !self.automatic || self.unclear,
                        "Automatic bypassed the optional tool"
                    );
                    let saved = self.saved.borrow().concat();
                    assert!(saved.contains(&format!("Q: {}\n", self.question)));
                    assert!(!saved.contains("\nA: "));
                    assert_eq!(
                        self.peer.requests.lock().unwrap().len(),
                        usize::from(self.researches)
                    );
                    if self.researches {
                        assert!(self
                            .prompt
                            .concat()
                            .contains("Provider fixture summary, unverified"));
                        Ok(
                            json!({"status":"answered","text":RESEARCHED,"citations":["R1"]})
                                .to_string(),
                        )
                    } else {
                        Ok(ANSWER.to_owned())
                    }
                }
                _ => panic!("extra Shared Reader model handoff"),
            }
        }
    }

    use crate::conversation::receiving::memory::research::ResearchPolicy::{
        Automatic, Disabled, Required,
    };
    use crate::workflow::orchestrator::stock_research_fixture::FixtureIntent::{
        NoInternet, NoRestriction, Unclear,
    };
    for (policy, intent, refused) in [
        (Automatic, NoRestriction, false),
        (Automatic, Unclear, false),
        (Disabled, NoRestriction, false),
        (Disabled, Unclear, false),
        (Required, NoRestriction, false),
        (Required, NoInternet, false),
        (Required, Unclear, false),
        (Required, NoRestriction, true),
    ] {
        let automatic = policy == Automatic;
        let disabled = policy == Disabled;
        let opt_out = intent == NoInternet;
        let unclear = intent == Unclear;
        let researches = policy == Required && intent == NoRestriction;
        let refuses_intent = policy == Required && unclear;
        let SharedReaderFixture {
            store,
            document,
            group_binding,
            storage: _storage,
            scope,
            path,
            ..
        } = shared_reader_fixture()?;
        if automatic {
            let mut config: serde_json::Value = serde_json::from_slice(&std::fs::read(&path)?)?;
            config.as_object_mut().unwrap().remove("research_policy");
            files::atomic_json(&path, &config)?;
        } else if !disabled {
            require_fixture_research(&store, &path, opt_out)?;
        }
        let reader = Arc::new(SelectedAdmission::new(store.clone(), scope.clone())?);
        let (policy, token) = ReaderPreferences::from_binding(
            store.clone(),
            path,
            &reader,
            Instant::now(),
            group_binding,
            |_| panic!("unexpected transport"),
        )?;
        let peer =
            SearchPeer::with_status(Default::default(), None, if refused { 503 } else { 200 });
        let network = researched_fixture::Scope::new(Some(peer.endpoint.clone()), false);
        let saved = Rc::new(RefCell::new(Vec::new()));
        let question = if opt_out {
            "What is 24 / 6? Don't use the internet."
        } else {
            "What is 24 / 6?"
        };
        let mut reading = reader_metadata_fixture(question, true);
        if opt_out {
            reading["request_web"] = json!({"version":1,"intent":"no-internet","quote":OPT_OUT});
        } else if unclear {
            reading["request_web"] = json!({"version":1,"intent":"unclear"});
        }
        let source = Uuid::new_v4();
        let calls = Rc::new(Cell::new(0));
        let result = crate::workflow::bound_writer_fixture_using(
            reader,
            policy,
            token,
            document,
            &[source],
            (true, None),
            Some(crate::workflow::FirstAnswerFixture {
                writes: Default::default(),
                saved: Some(saved.clone()),
                // The fixture completes pending editor saves on failed turns
                // only when the notice observer is active.
                notice: (refused || refuses_intent).then(Default::default),
                early_draft: None,
                depart_during_question: false,
                save_question_on_departure: false,
                progress_events: None,
            }),
            |_| ResearchModel {
                reading: json!({"intent":"reader","reading":reading}).to_string(),
                researches,
                automatic,
                unclear,
                question,
                saved: saved.clone(),
                peer: &peer,
                calls: calls.clone(),
                prompt: Vec::new(),
            },
        );
        assert_eq!(
            calls.get(),
            if refused || refuses_intent { 1 } else { 2 },
            "{result:?}"
        );
        assert_eq!(network.constructions(), usize::from(researches));
        let requests = peer.requests.lock().unwrap();
        assert_eq!(requests.len(), usize::from(researches));
        if let [request] = requests.as_slice() {
            check_handwritten_lookup(request, question, source)?;
        }
        if refused || refuses_intent {
            assert!(
                result.is_err(),
                "Required research refusal became an answer"
            );
        } else {
            result?;
        }
        let snapshot = store
            .selected_snapshot(&scope, MAX_ITEMS)?
            .context("missing Shared Reader result")?;
        let projection = SelectedDomainProjection::from_snapshot(&snapshot)?;
        let binding = snapshot
            .selected_records
            .iter()
            .find_map(|record| match Ledger::decode(record).unwrap() {
                Record::Binding(binding) if binding.receipt.source.page == source => Some(binding),
                _ => None,
            })
            .context("missing opened Shared page")?;
        let records = projection.inspect(binding.conversation)?;
        assert_eq!(crate::workflow::resident_client::attempts(&store)?.len(), 1);
        let answer = records
            .iter()
            .find_map(|record| match record {
                Record::Turn(turn) if turn.role == Role::Assistant => Some(turn),
                _ => None,
            })
            .context("missing Shared Reader answer")?;
        if refused || refuses_intent {
            use crate::conversation::AttemptReason;
            let (outcome, reason) = if refuses_intent {
                (Outcome::Interpreted, AttemptReason::UnclearRequest)
            } else {
                (Outcome::Failed, AttemptReason::RequestFailed)
            };
            assert!(records
                .iter()
                .any(|record| matches!(record, Record::Turn(turn)
                if turn.role == Role::User && turn.text.as_deref() == Some(question)
                && turn.exchange == answer.exchange && turn.outcome == outcome)));
            assert_eq!(answer.outcome, Outcome::Failed);
            let message = answer.text.as_deref().context("missing failure message")?;
            assert_eq!(
                message,
                crate::conversation_feedback::describe_reason(&reason, false).2
            );
            let saved = saved.borrow().concat();
            assert!(!saved.contains(ANSWER));
            assert!(saved.contains(&format!("Q: {question}\n\nA: {message}\n")));
            continue;
        }
        assert_eq!(answer.outcome, Outcome::Completed);
        assert_eq!(
            answer.completion.as_ref().unwrap().observation.page,
            binding.receipt.observed_page
        );
        let saved = saved.borrow().concat();
        if unclear {
            assert!(saved.contains(&format!("Q: {question}\n\nA: {ANSWER}\n")));
        } else {
            assert!(saved.contains(if researches { RESEARCHED } else { ANSWER }));
        }
    }
    Ok(())
}

#[cfg(all(target_os = "linux", feature = "installed-resident-output"))]
#[test]
fn installed_selected_reader_opens_and_reuses_its_first_page() -> Result<()> {
    check_installed_selected_first_page_using(None, false, false, FollowUp::ResumeUnwritten)?;
    for notice in [
        SharedNotice::Clarification,
        SharedNotice::NoSelection,
        SharedNotice::ProviderFailure,
        SharedNotice::Unreadable(
            r#"{"intent":"reader","reading":"private malformed transcription"}"#,
        ),
        SharedNotice::Unreadable(r#"{"intent":"clarify-export","request":"Save this"}"#),
        SharedNotice::SavedAnswer { reused: false },
        SharedNotice::SavedAnswer { reused: true },
    ] {
        check_installed_selected_first_page_using(None, false, false, FollowUp::Notice(notice))?;
    }
    Ok(())
}

#[cfg(all(target_os = "linux", feature = "installed-resident-output"))]
#[test]
fn shared_blank_start_arms_the_first_typed_question_without_reading_ink() -> Result<()> {
    check_shared_blank_start(false)?;
    check_shared_blank_start(true)
}

#[cfg(all(target_os = "linux", feature = "installed-resident-output"))]
fn check_shared_blank_start(lose_session: bool) -> Result<()> {
    use crate::workflow::resident_supervisor::writer_request::{FixtureSlot, RegionalRequest};
    use crate::{
        conversation::{Record, SelectedBindingInspection, SelectedDomainProjection},
        workflow::{
            resident_client::attempts, stock_first_fixture, FirstAnswerFixture, StockFirstFixture,
        },
    };
    use std::{cell::RefCell, rc::Rc};

    let fixture = shared_reader_fixture_with_writer(true)?;
    let SharedReaderFixture {
        store,
        identity,
        document,
        scope,
        ..
    } = &fixture;
    // Both facts match the question. Only the global one belongs in a blank chat.
    let provider = selected_memory::SelectedMemory::new(store.clone(), identity.clone())?;
    let mut notebook = fact(identity.profile);
    notebook.key.scope = memory::Scope::Document {
        document: *document,
    };
    notebook.claim = "two plus two notation".into();
    notebook.tags.push("double".into());
    notebook.value = "notebook arithmetic convention".into();
    provider.put(memory::Mutation {
        operation: Uuid::new_v4(),
        expected: BTreeSet::new(),
        fact: notebook,
    })?;
    let mut global = fact(identity.profile);
    global.claim = "two plus two preference".into();
    global.tags.push("double".into());
    global.value = "global arithmetic convention".into();
    let registration = provider
        .initialize_aggregate(selected_memory::InitializeAggregate {
            operation: Uuid::new_v4(),
            accepted_base_sha256: digest(b"blank chat preference"),
            fact: global,
        })?
        .registration
        .context("Missing global memory registration")?;
    provider.register_selection(selected_memory::RegisterSelection {
        operation: Uuid::new_v4(),
        registration,
    })?;
    let mut query = memory::Query::new("What is two plus two?".into(), 2);
    query.document = Some(*document);
    assert_eq!(provider.query(&query)?.context.facts.len(), 2);
    query.text = "double that".into();
    assert_eq!(provider.query(&query)?.context.facts.len(), 2);
    let suffix = " two plus two";
    query.text = format!(
        "{}{suffix}",
        "x".repeat(crate::conversation::MAX_REQUEST_BYTES - suffix.len())
    );
    assert!(provider.query(&query).is_err());
    assert_eq!(
        provider
            .query_selected_composer(&query, selected_memory::budget())?
            .context
            .facts
            .len(),
        2
    );
    query.text.push('!');
    assert!(provider
        .query_selected_composer(&query, selected_memory::budget())
        .is_err());
    let mut config: serde_json::Value = files::json(&fixture.path, MAX_METADATA as u64)?;
    config["memory"] = json!({"enabled":true,"profile":identity.profile,"selection":identity});
    files::atomic_json(&fixture.path, &config)?;

    let reader = Arc::new(SelectedAdmission::new(store.clone(), scope.clone())?);
    let open_editor = || {
        ReaderPreferences::from_editor_binding(
            store.clone(),
            fixture.path.clone(),
            &reader,
            Instant::now(),
            fixture.group_binding.clone(),
            |_| panic!("Blank Start unexpectedly opened a transport"),
        )
    };
    let source = Uuid::new_v4();
    let queued = Rc::new(FixtureSlot::new(RegionalRequest {
        document: *document,
        page: source,
        operation: Uuid::new_v4(),
        request: "Make a note from this region".into(),
        guidance: None,
    }));
    let observed = Rc::new(RefCell::new(None));
    let saved = Rc::new(RefCell::new(Vec::new()));
    let (policy, token) = open_editor()?;
    stock_first_fixture(
        reader.clone(),
        policy,
        token,
        *document,
        &[source],
        StockFirstFixture::Blank {
            observed: observed.clone(),
            queued: queued.clone(),
        },
        Some(FirstAnswerFixture {
            writes: Rc::default(),
            saved: Some(saved.clone()),
            notice: None,
            early_draft: None,
            depart_during_question: false,
            save_question_on_departure: false,
            progress_events: None,
        }),
        |_| writer::command::NoModel,
    )?;
    let heading = format!("{}\n\n", crate::conversation_layout::CONVERSATION_TITLE);
    assert_eq!(saved.borrow().as_slice(), std::slice::from_ref(&heading));
    let mut live = observed
        .borrow_mut()
        .take()
        .context("Missing first draft boundary")?;
    let inserted = attempts(store)?;
    let [attempt] = inserted.as_slice() else {
        anyhow::bail!("expected exactly one new conversation page");
    };
    let snapshot = store
        .selected_snapshot(scope, MAX_ITEMS)?
        .context("missing blank page")?;
    assert!(reader.current_native_conversation(&snapshot, *document, live.page)?);
    let records =
        SelectedDomainProjection::from_snapshot(&snapshot)?.inspect(attempt.conversation)?;
    assert!(!records
        .iter()
        .any(|record| matches!(record, Record::Turn(_) | Record::ResidentCapture(_))));

    // The same gesture from the source reuses the empty page. No renderer
    // is supplied on revisit, so a second title write would fail.
    let (policy, token) = open_editor()?;
    stock_first_fixture(
        reader.clone(),
        policy,
        token,
        *document,
        &[source, live.page],
        StockFirstFixture::Blank {
            observed,
            queued: queued.clone(),
        },
        None,
        |_| writer::command::NoModel,
    )?;
    assert!(!queued.pending());
    assert_eq!(attempts(store)?.len(), 1);
    let (policy, token) = open_editor()?;
    assert_eq!(token, snapshot.token);
    let SelectedBindingInspection::HistoricalCandidate(binding) =
        reader.inspect_buddy_binding(&token, attempt.conversation, *document, live.page)?
    else {
        anyhow::bail!("lost blank conversation binding");
    };
    live.evidence_procedure = "installed-saved-draft-v1".into();
    live.order_revision = None;
    let (_, mut opened) = reused_editor(&binding, &live)?;
    opened.session = "8765:4321".into();
    opened.visit = Uuid::new_v4().to_string();
    live.session = format!("{}:{}", Uuid::new_v4(), opened.session);
    live.visit = opened.visit.clone();
    let (submitted, proof) = crate::workflow::SharedStockReader::check_shared_blank_return(
        &reader, &policy, &binding, &live, &heading, &opened,
    )?;
    let (mut editor, request, claimed) =
        crate::workflow::SharedStockReader::claimed_editor_question(
            &reader, policy, *binding, submitted, &proof,
        )?;
    assert_eq!(request.context.request(), editor.user());
    assert!(request.context.history().is_empty());
    assert!(request.context.handwritten.is_empty());
    assert!(request.source.resident_captures.is_empty());
    assert!(request.images.attachments.is_empty());
    editor.check_blank_answer(
        (&claimed, &request),
        &opened,
        &live,
        &fixture.storage.0.join("blank-answer"),
        lose_session,
        open_editor,
    )?;

    let saved = store
        .selected_snapshot(scope, MAX_ITEMS)?
        .context("Missing first answer")?;
    let records = SelectedDomainProjection::from_snapshot(&saved)?.inspect(attempt.conversation)?;
    let turns: Vec<_> = records
        .iter()
        .filter_map(|record| match record {
            Record::Turn(turn) => Some(turn),
            _ => None,
        })
        .collect();
    let [question, answer, later @ ..] = turns.as_slice() else {
        anyhow::bail!("Missing first typed question or answer");
    };
    if lose_session {
        use crate::conversation::{AttemptReason, Outcome};
        assert_eq!(question.id, editor.user().id);
        assert_eq!(question.text, editor.user().text);
        assert_eq!(answer.exchange, question.exchange);
        assert_eq!(question.outcome, Outcome::Canceled);
        assert_eq!(answer.outcome, Outcome::Canceled);
        assert_eq!(answer.text.as_deref(), Some("This request was canceled."));
        assert!(answer.completion.is_none());
        assert!(records
            .iter()
            .any(|record| matches!(record, Record::OutcomeFact(fact)
            if fact.turn == question.id && fact.reason == AttemptReason::Canceled
                && fact.outcome == Outcome::Canceled)));
    } else {
        assert_eq!(*question, editor.user());
        assert_eq!(answer.exchange, question.exchange);
        assert_eq!(answer.outcome, crate::conversation::Outcome::Completed);
        assert_eq!(answer.text.as_deref(), Some("2 × 2 = 4"));
        let shown = &answer
            .completion
            .as_ref()
            .context("Missing first save")?
            .observation;
        assert_eq!((shown.document, shown.page), (*document, live.page));
        assert_eq!(shown.session, live.session);
        assert_eq!(shown.visit, live.visit);
    }
    let [followup, reply] = later else {
        anyhow::bail!("Expected one more exchange after reopening");
    };
    assert_ne!(followup.exchange, question.exchange);
    let (prompt, result) = if lose_session {
        ("double six", "12")
    } else {
        ("double that", "8")
    };
    assert_eq!(followup.text.as_deref(), Some(prompt));
    assert_eq!(reply.exchange, followup.exchange);
    assert_eq!(reply.outcome, crate::conversation::Outcome::Completed);
    assert_eq!(reply.text.as_deref(), Some(result));
    let second = &reply
        .completion
        .as_ref()
        .context("Missing second save")?
        .observation;
    assert_eq!((second.document, second.page), (*document, live.page));
    assert_ne!(second.session, live.session);
    assert_eq!(attempts(store)?.len(), 1);
    Ok(())
}

#[cfg(all(target_os = "linux", feature = "installed-resident-output"))]
#[test]
fn installed_selected_native_submit_uses_the_saved_answer_and_original_capture() -> Result<()> {
    for visit in [
        NativeSubmitVisit::Current,
        NativeSubmitVisit::Reopened,
        NativeSubmitVisit::ReturnedReply,
        NativeSubmitVisit::QueuedSubmit,
        NativeSubmitVisit::Correction,
    ] {
        check_installed_selected_first_page_using(None, false, false, FollowUp::Submit(visit))?;
    }
    Ok(())
}

#[cfg(all(target_os = "linux", feature = "installed-resident-output"))]
#[test]
fn installed_selected_reader_first_stock_append() -> Result<()> {
    check_installed_selected_first_page(None, true, false)
}

#[cfg(all(target_os = "linux", feature = "installed-resident-output"))]
#[test]
fn installed_selected_reader_replaces_only_a_confirmed_deleted_page() -> Result<()> {
    check_installed_selected_first_page(None, true, true)?;
    check_installed_selected_first_page(None, false, true)
}

#[cfg(all(target_os = "linux", feature = "installed-resident-output"))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum FirstRecognitionTiming {
    CrossAcquisition,
    ExpireParent,
    RemoveSource,
    RemoveDestination,
    ReturnToSource,
    SwitchNotebook,
    SwitchNotebookDuringAnswer,
    LeaveEditor,
}

#[cfg(all(target_os = "linux", feature = "installed-resident-output"))]
impl FirstRecognitionTiming {
    fn leaves_foreground(self) -> bool {
        matches!(
            self,
            Self::RemoveDestination
                | Self::ReturnToSource
                | Self::SwitchNotebook
                | Self::SwitchNotebookDuringAnswer
                | Self::LeaveEditor
        )
    }

    fn action_call(self) -> usize {
        usize::from(self == Self::SwitchNotebookDuringAnswer)
    }
}

#[cfg(all(target_os = "linux", feature = "installed-resident-output"))]
#[test]
fn installed_selected_first_reader_uses_the_original_parent_after_recognition() -> Result<()> {
    check_installed_selected_first_page(
        Some(FirstRecognitionTiming::CrossAcquisition),
        false,
        false,
    )
}

#[cfg(all(target_os = "linux", feature = "installed-resident-output"))]
#[test]
fn installed_selected_first_reader_rejects_recognition_after_parent_expiry() -> Result<()> {
    check_installed_selected_first_page(Some(FirstRecognitionTiming::ExpireParent), false, false)
}

#[cfg(all(target_os = "linux", feature = "installed-resident-output"))]
#[test]
fn installed_selected_first_reader_rejects_a_missing_source_after_recognition() -> Result<()> {
    check_installed_selected_first_page(Some(FirstRecognitionTiming::RemoveSource), false, false)
}

#[cfg(all(target_os = "linux", feature = "installed-resident-output"))]
#[test]
fn installed_selected_first_reader_retains_the_reply_after_destination_deletion() -> Result<()> {
    check_installed_selected_first_page(
        Some(FirstRecognitionTiming::RemoveDestination),
        false,
        false,
    )
}

#[cfg(all(target_os = "linux", feature = "installed-resident-output"))]
#[test]
fn installed_selected_first_reader_retains_the_reply_after_returning_to_source() -> Result<()> {
    check_installed_selected_first_page(Some(FirstRecognitionTiming::ReturnToSource), false, false)
}

#[cfg(all(target_os = "linux", feature = "installed-resident-output"))]
#[test]
fn installed_selected_first_reader_retains_the_reply_after_switching_during_recognition(
) -> Result<()> {
    for timing in [
        FirstRecognitionTiming::SwitchNotebook,
        FirstRecognitionTiming::SwitchNotebookDuringAnswer,
    ] {
        check_installed_selected_first_page(Some(timing), false, false)?;
    }
    Ok(())
}

#[cfg(all(target_os = "linux", feature = "installed-resident-output"))]
#[test]
fn installed_selected_first_reader_retains_the_reply_after_leaving_the_editor() -> Result<()> {
    check_installed_selected_first_page(Some(FirstRecognitionTiming::LeaveEditor), false, false)
}

#[cfg(all(target_os = "linux", feature = "installed-resident-output"))]
fn check_installed_selected_first_page(
    timing: Option<FirstRecognitionTiming>,
    stock_append: bool,
    replace_deleted: bool,
) -> Result<()> {
    check_installed_selected_first_page_using(
        timing,
        stock_append,
        replace_deleted,
        FollowUp::Answer,
    )
}

#[cfg(all(target_os = "linux", feature = "installed-resident-output"))]
enum FollowUp {
    Answer,
    ResumeUnwritten,
    Notice(SharedNotice),
    Submit(NativeSubmitVisit),
}

#[cfg(all(target_os = "linux", feature = "installed-resident-output"))]
#[derive(Clone, Copy, PartialEq, Eq)]
enum SharedNotice {
    Clarification,
    NoSelection,
    ProviderFailure,
    Unreadable(&'static str),
    SavedAnswer { reused: bool },
}

#[cfg(all(target_os = "linux", feature = "installed-resident-output"))]
enum NativeSubmitVisit {
    Current,
    Reopened,
    ReturnedReply,
    QueuedSubmit,
    Correction,
    Writer,
    MarkedWriter,
}

#[cfg(all(target_os = "linux", feature = "installed-resident-output"))]
#[test]
fn shared_typed_writer_reuses_the_reader_exchange_for_a_note_and_revision() -> Result<()> {
    for visit in [NativeSubmitVisit::Writer, NativeSubmitVisit::MarkedWriter] {
        check_installed_selected_first_page_using(None, false, false, FollowUp::Submit(visit))?;
    }
    Ok(())
}

#[cfg(all(target_os = "linux", feature = "installed-resident-output"))]
fn check_installed_selected_first_page_using(
    timing: Option<FirstRecognitionTiming>,
    stock_append: bool,
    replace_deleted: bool,
    next: FollowUp,
) -> Result<()> {
    use crate::{
        conversation::{Ledger, Outcome, Record, Role, SelectedDomainProjection},
        workflow::resident_source::tests::{bound_writer_fixture_in_session, BoundFixtureSession},
    };
    use std::{cell::RefCell, rc::Rc};

    type ProgressEvents = Rc<RefCell<Vec<&'static str>>>;

    struct FirstQuestionOutput {
        writes: Rc<RefCell<Vec<String>>>,
        progress_events: Option<ProgressEvents>,
        notice: Option<SharedNotice>,
    }

    struct ReaderModel {
        observation: PathBuf,
        calls: std::rc::Rc<std::cell::Cell<usize>>,
        selected: std::rc::Rc<std::cell::Cell<Option<Uuid>>>,
        follow_up: bool,
        replacement: bool,
        recognition_timing: Option<(FirstRecognitionTiming, Instant)>,
        prior_outcome: Outcome,
        first_question_output: Option<FirstQuestionOutput>,
        parts: Vec<String>,
    }
    impl LLMEngine for ReaderModel {
        fn guarded_timeout(&self) -> Option<Duration> {
            Some(Duration::from_secs(1))
        }

        fn add_text_content(&mut self, text: &str) {
            if self.calls.get() == 0 && !self.follow_up {
                if let Some(output) = &self.first_question_output {
                    assert_eq!(output.writes.borrow().as_slice(), [FIRST_PAGE_HEADING]);
                }
            }
            self.parts.push(text.into());
        }
        fn add_image_content(&mut self, _: &str) {}
        fn clear_content(&mut self) {
            self.parts.clear();
        }
        fn execute(&mut self) -> Result<String> {
            panic!("unguarded request")
        }
        fn execute_with_handoff(
            &mut self,
            progress: &mut dyn FnMut() -> Result<()>,
            handoff: &mut ModelHandoff<'_>,
        ) -> Result<String> {
            let progress_events = self
                .first_question_output
                .as_ref()
                .and_then(|output| output.progress_events.as_ref());
            let start = progress_events.map_or(0, |events| events.borrow().len());
            let assert_progress_count = |expected| {
                if let Some(events) = progress_events {
                    let events = events.borrow();
                    let current = &events[start..];
                    if expected == 0 {
                        assert!(
                            !current.contains(&"ink inspected"),
                            "inspected before dispatch"
                        );
                    }
                    assert_eq!(
                        current
                            .iter()
                            .filter(|event| **event == "progress requested")
                            .count(),
                        expected,
                        "offer progress only after dispatch: {current:?}"
                    );
                    assert!(!current.contains(&"progress detached"));
                }
            };
            progress()?;
            let call = self.calls.get();
            handoff(&mut || {
                assert_progress_count(0);
                let observed = Uuid::parse_str(&std::fs::read_to_string(&self.observation)?)?;
                if let Some(expected) = self.selected.get() {
                    assert_eq!(observed, expected);
                } else {
                    self.selected.set(Some(observed));
                }
                if call == 1
                    && self
                        .recognition_timing
                        .is_some_and(|(timing, _)| timing == FirstRecognitionTiming::ReturnToSource)
                {
                    let (_, source): (Uuid, Uuid) = serde_json::from_slice(&std::fs::read(
                        self.observation.with_file_name("declared-source.json"),
                    )?)?;
                    let foreground = std::fs::read_to_string(
                        self.observation.with_file_name("last-observed-selection"),
                    )?;
                    assert_eq!(Uuid::parse_str(&foreground)?, source);
                }
                if call == 1
                    && self.recognition_timing.is_some_and(|(timing, _)| {
                        timing == FirstRecognitionTiming::RemoveDestination
                    })
                {
                    assert!(self
                        .observation
                        .with_file_name("observed-source-after-removal")
                        .is_file());
                }
                if let Some(output) = &self.first_question_output {
                    let writes = output.writes.borrow();
                    if call == 0 {
                        if self.follow_up {
                            assert!(writes.is_empty());
                        } else {
                            assert_eq!(writes.as_slice(), [FIRST_PAGE_HEADING]);
                        }
                    } else if self.recognition_timing.is_some_and(|(timing, _)| {
                        timing.leaves_foreground() && timing.action_call() < call
                    }) {
                        assert_eq!(writes.as_slice(), [FIRST_PAGE_HEADING]);
                    } else if self.follow_up {
                        assert_eq!(writes.as_slice(), ["About: arithmetic\nQ: double that\n"]);
                    } else {
                        let question = if self.replacement { "16 / 2" } else { "24 / 6" };
                        assert_eq!(
                            writes.as_slice(),
                            [
                                FIRST_PAGE_HEADING.to_owned(),
                                format!("About: arithmetic\nQ: {question}\n")
                            ]
                        );
                    }
                }
                if self.replacement {
                    assert!(!self.parts.iter().any(|part| {
                        part.contains("PRIOR_CONVERSATION: ")
                            || part.contains("24 / 6")
                            || part.contains("About: arithmetic\n4")
                    }));
                }
                if self.follow_up {
                    let transcript = self
                        .parts
                        .iter()
                        .filter_map(|part| {
                            part.split_once("PRIOR_CONVERSATION: ")
                                .map(|(_, history)| history)
                        })
                        .collect::<Vec<_>>();
                    let [history] = transcript.as_slice() else {
                        panic!("prior transcript absent or duplicated");
                    };
                    let turns: Vec<serde_json::Value> = serde_json::from_str(history)?;
                    let mut transcriptions =
                        turns.iter().filter(|turn| turn["input"] == "handwriting");
                    let original = transcriptions
                        .next()
                        .context("missing handwritten question")?;
                    assert_eq!(original["text"], "24 / 6");
                    assert!(transcriptions.next().is_none());
                    assert_eq!(
                        turns
                            .iter()
                            .filter(|turn| turn["text"] == "About: arithmetic\n4")
                            .count(),
                        1
                    );
                    let prior = turns
                        .iter()
                        .find(|turn| turn["text"] == "About: arithmetic\n4")
                        .context("prior assistant text absent")?;
                    assert_eq!(prior["outcome"], serde_json::to_value(&self.prior_outcome)?);
                    assert!(prior["completion"].is_null());
                }
                self.calls.set(call + 1);
                Ok(())
            })?;
            if call == 0 && !self.follow_up {
                if let Some(output) = &self.first_question_output {
                    assert_eq!(output.writes.borrow().as_slice(), [FIRST_PAGE_HEADING]);
                }
            }
            if (call == 1 || self.follow_up) && progress_events.is_some() {
                for _ in 0..2 {
                    progress()?;
                    assert_progress_count(1);
                }
            }
            if let Some((timing, acquisition)) = self.recognition_timing {
                let start = acquisition - Duration::from_secs(5);
                eprintln!(
                    "{timing:?}: provider handoff {} at {:?}",
                    call + 1,
                    start.elapsed()
                );
                if call == 0 {
                    assert!(
                        Instant::now() < acquisition,
                        "first handoff was already late"
                    );
                }
                if call == timing.action_call() {
                    match timing {
                        FirstRecognitionTiming::ReturnToSource => {
                            std::fs::write(
                                self.observation
                                    .with_file_name("returned-to-insertion-source"),
                                [],
                            )?;
                        }
                        FirstRecognitionTiming::RemoveDestination => {
                            std::fs::write(
                                self.observation.with_file_name("deleted-insertion-target"),
                                [],
                            )?;
                        }
                        FirstRecognitionTiming::RemoveSource => {
                            let (document, _): (Uuid, Uuid) =
                                serde_json::from_slice(&std::fs::read(
                                    self.observation.with_file_name("declared-source.json"),
                                )?)?;
                            let target = self.selected.get().context("opened page absent")?;
                            std::fs::write(
                                self.observation.with_file_name("temporary-source.json"),
                                serde_json::to_vec(&(document, [target], false))?,
                            )?;
                        }
                        FirstRecognitionTiming::SwitchNotebook
                        | FirstRecognitionTiming::SwitchNotebookDuringAnswer => {
                            std::fs::write(
                                self.observation.with_file_name("source-switch"),
                                serde_json::to_vec(&[Uuid::new_v4(), Uuid::new_v4()])?,
                            )?;
                        }
                        FirstRecognitionTiming::LeaveEditor => {
                            // The fixture returns the SDK's UnknownIdentity refusal.
                            std::fs::write(
                                self.observation.with_file_name("temporary-source.json"),
                                serde_json::to_vec(&(Uuid::new_v4(), [Uuid::new_v4()], true))?,
                            )?;
                        }
                        _ => {
                            std::thread::sleep(
                                acquisition.saturating_duration_since(Instant::now()),
                            );
                            assert!(Instant::now() >= acquisition);
                        }
                    }
                    if timing.leaves_foreground() {
                        progress()?;
                    }
                }
                eprintln!(
                    "{timing:?}: provider reply {} at {:?}",
                    call + 1,
                    start.elapsed()
                );
            }
            let notice = self
                .first_question_output
                .as_ref()
                .and_then(|output| output.notice);
            let answer = if matches!(notice, Some(SharedNotice::SavedAnswer { .. })) {
                if self.follow_up {
                    "4 × 2 = 8"
                } else {
                    "24 ÷ 6 = 4"
                }
            } else if self.follow_up || self.replacement {
                "8"
            } else {
                "4"
            };
            Ok(match call {
                0 => {
                    let question = if self.follow_up {
                        "double that"
                    } else if self.replacement {
                        "16 / 2"
                    } else {
                        "24 / 6"
                    };
                    match notice {
                        Some(SharedNotice::Clarification) => {
                            marked_question_reading("And this?").to_string()
                        }
                        Some(SharedNotice::Unreadable(raw)) => raw.to_owned(),
                        Some(SharedNotice::ProviderFailure) => {
                            return Err(crate::llm::ProviderRefused.into())
                        }
                        Some(SharedNotice::NoSelection) => {
                            json!({"intent":"reader","reading":{"status":"none"}}).to_string()
                        }
                        _ if self.follow_up => reader_metadata_fixture(question, false).to_string(),
                        _ => routed_reader_fixture(question, progress_events.is_some()),
                    }
                }
                1 => answer.to_owned(),
                _ => panic!("multiple model submissions"),
            })
        }
    }

    if stock_append || replace_deleted {
        for confirms_append in [true, false]
            .into_iter()
            .filter(|confirms| !replace_deleted || *confirms)
        {
            let SharedReaderFixture {
                mut store,
                document,
                group_binding,
                storage,
                scope,
                path,
                ..
            } = shared_reader_fixture()?;
            let source = Uuid::new_v4();
            let placement = |assigned, deleted_page| match assigned {
                Some(target) => crate::workflow::StockFirstFixture::Append {
                    target,
                    confirms_append,
                    deleted_page,
                },
                None => crate::workflow::StockFirstFixture::Native { deleted_page },
            };
            let assigned = stock_append.then(Uuid::new_v4);
            let calls = std::rc::Rc::new(std::cell::Cell::new(0));
            let selected = std::rc::Rc::new(std::cell::Cell::new(assigned));
            let writes = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
            let saved = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
            let accepted = store.selected_snapshot(&scope, MAX_ITEMS)?.unwrap().token;
            let mut original_order = vec![source];
            if !stock_append {
                // Insert before an ordinary page, then repeat with that neighbor intact.
                original_order.push(Uuid::new_v4());
            }
            let after_order;
            let fixtures: &[&[Uuid]] = if confirms_append {
                &[&original_order]
            } else {
                after_order = [source, assigned.expect("unconfirmed stock append")];
                &[&original_order, &after_order]
            };
            for (round, pages) in fixtures.iter().enumerate() {
                let reader = Arc::new(SelectedAdmission::new(store.clone(), scope.clone())?);
                let (policy, token) = ReaderPreferences::from_binding(
                    store.clone(),
                    path.clone(),
                    &reader,
                    Instant::now(),
                    group_binding.clone(),
                    |_| panic!("unexpected transport"),
                )?;
                let result = crate::workflow::stock_first_fixture(
                    reader,
                    policy,
                    token,
                    document,
                    pages,
                    placement(assigned, None),
                    Some(crate::workflow::FirstAnswerFixture {
                        writes: writes.clone(),
                        saved: Some(saved.clone()),
                        notice: None,
                        early_draft: None,
                        depart_during_question: false,
                        save_question_on_departure: false,
                        progress_events: None,
                    }),
                    |observation| ReaderModel {
                        observation,
                        calls: calls.clone(),
                        selected: selected.clone(),
                        follow_up: false,
                        replacement: false,
                        recognition_timing: None,
                        prior_outcome: Outcome::Completed,
                        first_question_output: Some(FirstQuestionOutput {
                            writes: writes.clone(),
                            progress_events: None,
                            notice: None,
                        }),
                        parts: Vec::new(),
                    },
                );
                if confirms_append {
                    result.context("open the first shared conversation page")?;
                } else {
                    let error = result.expect_err("unconfirmed stock append was accepted");
                    let expected = if round == 0 {
                        "resident output source/order changed"
                    } else {
                        "already has stock append work"
                    };
                    assert!(format!("{error:#}").contains(expected), "{error:#}");
                }
                let paths = store.paths.clone();
                drop(store);
                store = Arc::new(Store::open(paths)?);
                if stock_append {
                    assert!(crate::workflow::resident_client::attempts(&store)?.is_empty());
                    assert_eq!(
                        std::fs::read_dir(store.paths.data.join("stock-notebook-append"))?.count(),
                        1
                    );
                } else {
                    assert_eq!(crate::workflow::resident_client::attempts(&store)?.len(), 1);
                }
                let snapshot = store.selected_snapshot(&scope, MAX_ITEMS)?.unwrap();
                if confirms_append {
                    assert_eq!(calls.get(), 2);
                    assert_eq!(
                        writes.borrow().as_slice(),
                        [
                            FIRST_PAGE_HEADING,
                            "About: arithmetic\nQ: 24 / 6\n",
                            "\nA: 4\n"
                        ]
                    );
                    assert_eq!(
                        saved.borrow().concat(),
                        "ReMarkableBuddies\n\nAbout: arithmetic\nQ: 24 / 6\n\nA: 4\n"
                    );
                    let binding = snapshot
                        .selected_records
                        .iter()
                        .find_map(|entry| match Ledger::decode(entry).unwrap() {
                            Record::Binding(binding) if binding.receipt.source.page == source => {
                                Some(binding)
                            }
                            _ => None,
                        })
                        .context("reopened shared binding absent")?;
                    let target = selected
                        .get()
                        .context("model did not observe an open page")?;
                    let mut expected_order = original_order.clone();
                    expected_order.insert(1, target);
                    assert_eq!(binding.receipt.expected_order, original_order);
                    assert_eq!(binding.receipt.observed_order, expected_order);
                    assert_eq!(binding.receipt.observed_page, target);
                    let check_journal = |store: &Store,
                                         deleted,
                                         operation: Option<Uuid>|
                     -> Result<()> {
                        if stock_append {
                            let key = remarkable_open_sdk::PageKey {
                                document: remarkable_open_sdk::Uuid::parse(&document.to_string())
                                    .unwrap(),
                                page: remarkable_open_sdk::Uuid::parse(&source.to_string())
                                    .unwrap(),
                            };
                            let facts = remarkable_open_sdk::native_adapter::ReaderFacts::new(
                                key,
                                vec![key.page],
                            )
                            .map_err(|error| anyhow::anyhow!("stock fixture facts: {error:?}"))?;
                            assert_eq!(
                                crate::device::stock_notebook::retained_operation(
                                    &store.paths.data,
                                    &facts,
                                    deleted
                                )?,
                                operation.map(Some)
                            );
                        } else {
                            let attempts = crate::workflow::resident_client::attempts(store)?;
                            let mut expected = vec![binding.receipt.operation];
                            if let (Some(_), Some(new)) = (deleted, operation) {
                                expected.push(new);
                            }
                            assert_eq!(attempts.len(), expected.len());
                            for id in expected {
                                assert!(attempts.iter().any(|attempt| attempt
                                    .request
                                    .frame()
                                    .operation
                                    .0
                                    .as_bytes()
                                    == id.as_bytes()));
                            }
                        }
                        Ok(())
                    };
                    check_journal(&store, None, Some(binding.receipt.operation))?;
                    let records = SelectedDomainProjection::from_snapshot(&snapshot)?
                        .inspect(binding.conversation)?;
                    assert!(records.iter().any(|record| matches!(record, Record::Turn(turn)
                        if turn.role == Role::Assistant
                            && turn.outcome == Outcome::Completed
                            && turn.completion.as_ref().is_some_and(|saved| saved.observation.page == target))));
                    if replace_deleted {
                        let old_conversation = binding.conversation;
                        let original_records = serde_json::to_value(&records)?;
                        let next = stock_append.then(Uuid::new_v4);
                        let new_page = std::rc::Rc::new(std::cell::Cell::new(next));
                        for deleted_page in [None, Some(target)] {
                            let reader =
                                Arc::new(SelectedAdmission::new(store.clone(), scope.clone())?);
                            let (policy, token) = ReaderPreferences::from_binding(
                                store.clone(),
                                path.clone(),
                                &reader,
                                Instant::now(),
                                group_binding.clone(),
                                |_| panic!("unexpected transport"),
                            )?;
                            let calls = std::rc::Rc::new(std::cell::Cell::new(0));
                            let writes = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
                            let saved = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
                            let result = crate::workflow::stock_first_fixture(
                                reader,
                                policy,
                                token,
                                document,
                                &original_order,
                                placement(next, deleted_page),
                                Some(crate::workflow::FirstAnswerFixture {
                                    writes: writes.clone(),
                                    saved: Some(saved.clone()),
                                    notice: None,
                                    early_draft: None,
                                    depart_during_question: false,
                                    save_question_on_departure: false,
                                    progress_events: None,
                                }),
                                |observation| ReaderModel {
                                    observation,
                                    calls: calls.clone(),
                                    selected: new_page.clone(),
                                    follow_up: false,
                                    replacement: true,
                                    recognition_timing: None,
                                    prior_outcome: Outcome::Completed,
                                    first_question_output: Some(FirstQuestionOutput {
                                        writes: writes.clone(),
                                        progress_events: None,
                                        notice: None,
                                    }),
                                    parts: Vec::new(),
                                },
                            );
                            if deleted_page.is_some() {
                                result.context(
                                    "open a new selected conversation after confirmed deletion",
                                )?;
                                assert_eq!(calls.get(), 2);
                                assert_eq!(
                                    saved.borrow().concat(),
                                    "ReMarkableBuddies\n\nAbout: arithmetic\nQ: 16 / 2\n\nA: 8\n"
                                );
                            } else {
                                let error =
                                    result.expect_err("absence alone admitted a replacement");
                                assert!(
                                    format!("{error:#}")
                                        .contains("deletion of the prior Buddy page"),
                                    "{error:#}"
                                );
                                assert_eq!(calls.get(), 0);
                                assert!(writes.borrow().is_empty());
                                assert_eq!(
                                    store.selected_snapshot(&scope, MAX_ITEMS)?.unwrap().token,
                                    snapshot.token
                                );
                                check_journal(&store, Some(target), None)?;
                            }
                        }
                        let replacement = new_page.get().context("replacement was not opened")?;
                        assert_ne!(replacement, target);
                        let paths = store.paths.clone();
                        drop(store);
                        let store = Store::open(paths)?;
                        let snapshot = store.selected_snapshot(&scope, MAX_ITEMS)?.unwrap();
                        let projection = SelectedDomainProjection::from_snapshot(&snapshot)?;
                        let Some((_, Some(Record::Binding(new_binding)))) = projection.head(
                            crate::storage::Namespace::Conversation,
                            Ledger::binding_id(document, replacement),
                        ) else {
                            panic!("replacement binding absent after reopening");
                        };
                        assert_ne!(new_binding.conversation, old_conversation);
                        expected_order[1] = replacement;
                        assert_eq!(new_binding.receipt.expected_order, original_order);
                        assert_eq!(new_binding.receipt.observed_order, expected_order);
                        check_journal(&store, Some(target), Some(new_binding.receipt.operation))?;
                        assert_eq!(
                            serde_json::to_value(projection.inspect(old_conversation)?)?,
                            original_records
                        );
                        let new_records = projection.inspect(new_binding.conversation)?;
                        let texts = new_records
                            .iter()
                            .filter_map(|record| match record {
                                Record::Turn(turn) => turn.text.as_deref(),
                                _ => None,
                            })
                            .collect::<Vec<_>>();
                        assert_eq!(texts, ["16 / 2", "About: arithmetic\n8"]);
                        assert!(new_records.iter().any(|record| matches!(record, Record::Turn(turn)
                        if turn.outcome == Outcome::Completed
                            && turn.completion.as_ref().is_some_and(|saved| saved.observation.page == replacement))));
                        return Ok(());
                    }
                } else {
                    assert_eq!(calls.get(), 0);
                    assert!(writes.borrow().is_empty() && saved.borrow().is_empty());
                    assert_eq!(snapshot.token, accepted);
                }
            }
            drop((store, storage));
        }
        return Ok(());
    }

    let resume_unwritten = matches!(next, FollowUp::ResumeUnwritten);
    let (expected_notice, native_submit) = match next {
        FollowUp::Answer | FollowUp::ResumeUnwritten => (None, None),
        FollowUp::Notice(notice) => (Some(notice), None),
        FollowUp::Submit(visit) => (None, Some(visit)),
    };
    let SharedReaderFixture {
        mut store,
        document,
        group_binding,
        storage,
        scope,
        path,
        wire,
        ..
    } = shared_reader_fixture_with_handwriting(
        matches!(
            native_submit,
            Some(NativeSubmitVisit::Writer | NativeSubmitVisit::MarkedWriter)
        ),
        matches!(native_submit, Some(NativeSubmitVisit::Correction)),
    )?;

    let source = Uuid::new_v4();
    let observed = std::rc::Rc::new(std::cell::Cell::new(None));
    let mut pages = vec![source];
    let mut original = None;
    let saved = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
    let verify_second_save = timing.is_none() && native_submit.is_none();
    let mut session = BoundFixtureSession::default();
    let submit_after_save = matches!(native_submit, Some(NativeSubmitVisit::Reopened));
    let progress_events = (verify_second_save || submit_after_save).then(|| {
        let mut events = vec!["progress available", "ink available"];
        if submit_after_save {
            events.push("submit available");
        }
        Rc::new(RefCell::new(events))
    });
    for (interrupted, follow_up) in [(true, false), (false, false), (false, true)] {
        if interrupted && !resume_unwritten {
            continue;
        }
        session.interrupt_before_receive = interrupted;
        let visible = Rc::new(RefCell::new(Vec::new()));
        let reader = Arc::new(SelectedAdmission::new(store.clone(), scope.clone())?);
        let (mut policy, token) = ReaderPreferences::from_binding(
            store.clone(),
            path.clone(),
            &reader,
            Instant::now(),
            group_binding.clone(),
            |_| panic!("unexpected transport"),
        )?;
        let recognition_timing = timing.map(|timing| {
            let parent = if timing == FirstRecognitionTiming::ExpireParent {
                Duration::from_secs(5)
            } else {
                policy.deadline().saturating_duration_since(Instant::now())
            };
            policy.cap_fixture_windows(Duration::from_secs(5), parent);
            (timing, policy.acquisition_deadline())
        });
        let calls = std::rc::Rc::new(std::cell::Cell::new(0));
        let start = progress_events.as_ref().map_or(0, |events| {
            if follow_up {
                events.borrow_mut().push("keep progress attached");
            }
            events.borrow().len()
        });
        let current_notice = expected_notice.filter(|notice| match notice {
            SharedNotice::SavedAnswer { reused } => *reused == follow_up,
            _ => follow_up,
        });
        let saved_answer = matches!(current_notice, Some(SharedNotice::SavedAnswer { .. }));
        let notice = current_notice.map(|_| Rc::new(RefCell::new(None)));
        let output = crate::workflow::FirstAnswerFixture {
            writes: visible.clone(),
            saved: Some(saved.clone()),
            notice: notice.clone(),
            early_draft: matches!(native_submit, Some(NativeSubmitVisit::Current))
                .then_some("double that"),
            depart_during_question: false,
            save_question_on_departure: timing
                == Some(FirstRecognitionTiming::SwitchNotebookDuringAnswer),
            progress_events: progress_events.clone(),
        };
        let model = |observation| ReaderModel {
            observation,
            calls: calls.clone(),
            selected: observed.clone(),
            follow_up,
            replacement: false,
            recognition_timing,
            prior_outcome: Outcome::Completed,
            first_question_output: (!follow_up || verify_second_save).then(|| {
                FirstQuestionOutput {
                    writes: visible.clone(),
                    progress_events: progress_events.clone(),
                    notice: current_notice,
                }
            }),
            parts: Vec::new(),
        };
        let result = if verify_second_save {
            bound_writer_fixture_in_session(
                reader,
                policy,
                token,
                document,
                &pages,
                output,
                &mut session,
                model,
            )
        } else {
            crate::workflow::bound_writer_fixture_using(
                reader,
                policy,
                token,
                document,
                &pages,
                (true, None),
                (!follow_up).then_some(output),
                model,
            )
        };
        if interrupted {
            result?;
            assert_eq!(calls.get(), 0);
            assert!(visible.borrow().is_empty());
            assert!(saved.borrow().is_empty());
            let snapshot = store.selected_snapshot(&scope, MAX_ITEMS)?.unwrap();
            let binding = snapshot
                .selected_records
                .iter()
                .find_map(|entry| match Ledger::decode(entry).unwrap() {
                    Record::Binding(binding) if binding.receipt.source.page == source => {
                        Some(binding)
                    }
                    _ => None,
                })
                .context("interrupted opening did not bind the inserted page")?;
            let records = SelectedDomainProjection::from_snapshot(&snapshot)?
                .inspect(binding.conversation)?;
            assert!(records.iter().any(|record| matches!(record,
                Record::Root(root) if root.next_sequence == 0
            )));
            assert!(!records
                .iter()
                .any(|record| matches!(record, Record::Turn(_))));
            observed.set(Some(binding.receipt.observed_page));
            original = Some(binding.conversation);
            continue;
        }
        if let Some((timing, acquisition)) = recognition_timing {
            eprintln!(
                "{timing:?}: request ended at {:?}, provider calls {}",
                (acquisition - Duration::from_secs(5)).elapsed(),
                calls.get()
            );
        }
        if matches!(
            timing,
            Some(FirstRecognitionTiming::ExpireParent | FirstRecognitionTiming::RemoveSource)
        ) {
            let error = result.expect_err("invalid recognition response was accepted");
            let expected = if timing == Some(FirstRecognitionTiming::ExpireParent) {
                "expired"
            } else {
                "resident output source/order changed"
            };
            assert!(format!("{error:#}").contains(expected), "{error:#}");
            assert_eq!(
                calls.get(),
                1,
                "only the first interpretation was submitted"
            );
            assert_eq!(visible.borrow().as_slice(), [FIRST_PAGE_HEADING]);
            assert_eq!(saved.borrow().concat(), FIRST_PAGE_HEADING);
            let snapshot = store.selected_snapshot(&scope, MAX_ITEMS)?.unwrap();
            let conversation = snapshot
                .selected_records
                .iter()
                .find_map(|entry| match Ledger::decode(entry).unwrap() {
                    Record::Binding(binding) if binding.receipt.source.page == source => {
                        Some(binding.conversation)
                    }
                    _ => None,
                })
                .context("inserted shared binding absent")?;
            let records =
                SelectedDomainProjection::from_snapshot(&snapshot)?.inspect(conversation)?;
            assert!(!records
                .iter()
                .any(|record| matches!(record, Record::Turn(_))));
            return Ok(());
        }
        if matches!(
            current_notice,
            Some(
                SharedNotice::ProviderFailure
                    | SharedNotice::NoSelection
                    | SharedNotice::Unreadable(_)
            )
        ) {
            let error = result.expect_err("failed recognition reported success");
            assert!(
                format!("{error:#}").contains("admitted Reader request did not return a reply"),
                "{error:#}"
            );
        } else {
            result
                .with_context(|| format!("selected one-page request, continuation={follow_up}"))?;
        }
        assert_eq!(
            calls.get(),
            if notice.is_some() && !saved_answer {
                1
            } else {
                2
            }
        );
        if let Some(events) = &progress_events {
            let events = events.borrow();
            let current = &events[start..];
            let pending = current
                .iter()
                .position(|event| *event == "progress requested")
                .context("progress was not offered")?;
            let after = &current[pending + 1..];
            assert!(
                !after.contains(&"ink inspected"),
                "inspected after the label"
            );
            if follow_up {
                assert!(
                    !current.contains(&"ink inspected"),
                    "inspected unmarked follow-up"
                );
                assert!(
                    after.starts_with(&["progress detached", "reconnect", "observe"]),
                    "{current:?}"
                );
            } else {
                assert!(!after.contains(&"progress requested"));
                assert!(current[..pending].contains(&"ink inspected"), "{current:?}");
                assert!(
                    after.contains(&"reconnect"),
                    "closed pending-label peer was reused"
                );
            }
        }
        if follow_up {
            drop(std::mem::take(&mut session));
        }
        if follow_up || timing.is_some_and(FirstRecognitionTiming::leaves_foreground) {
            let paths = store.paths.clone();
            drop(store);
            store = Arc::new(Store::open(paths)?);
        }
        let snapshot = store.selected_snapshot(&scope, MAX_ITEMS)?.unwrap();
        let binding = snapshot
            .selected_records
            .iter()
            .find_map(|entry| match Ledger::decode(entry).unwrap() {
                Record::Binding(binding) if binding.receipt.source.page == source => Some(binding),
                _ => None,
            })
            .context("inserted shared binding absent")?;
        if resume_unwritten {
            assert_eq!(Some(binding.conversation), original);
        }
        let target = observed.get().context("never observed selected target")?;
        assert_eq!(binding.receipt.expected_order, [source]);
        assert_eq!(binding.receipt.observed_order, [source, target]);
        assert_eq!(binding.receipt.observed_page, target);
        let attempts = crate::workflow::resident_client::attempts(&store)?;
        let [attempt] = attempts.as_slice() else {
            panic!("expected one resident insertion");
        };
        assert_eq!(attempt.conversation, binding.conversation);
        assert_eq!(
            binding.receipt.operation.as_bytes(),
            attempt.request.frame().operation.0.as_bytes()
        );
        let records =
            SelectedDomainProjection::from_snapshot(&snapshot)?.inspect(binding.conversation)?;
        let turns = records
            .iter()
            .filter_map(|record| match record {
                Record::Turn(turn) => Some(turn),
                _ => None,
            })
            .collect::<Vec<_>>();
        if timing.is_some_and(FirstRecognitionTiming::leaves_foreground) {
            if timing == Some(FirstRecognitionTiming::SwitchNotebookDuringAnswer) {
                let question = [FIRST_PAGE_HEADING, "About: arithmetic\nQ: 24 / 6\n"];
                assert_eq!(visible.borrow().as_slice(), question);
                assert_eq!(saved.borrow().concat(), question.concat());
            } else {
                assert_eq!(visible.borrow().as_slice(), [FIRST_PAGE_HEADING]);
                assert_eq!(saved.borrow().concat(), FIRST_PAGE_HEADING);
            }
            let [user, answer] = turns.as_slice() else {
                panic!("expected exactly one exchange in the original notebook");
            };
            assert_eq!(user.conversation, binding.conversation);
            assert_eq!(answer.conversation, binding.conversation);
            assert_eq!(user.exchange, answer.exchange);
            assert_eq!(user.role, Role::User);
            assert_eq!(user.outcome, Outcome::Interpreted);
            assert_eq!(user.text.as_deref(), Some("24 / 6"));
            assert!(!user.sources.is_empty());
            assert_eq!(answer.role, Role::Assistant);
            assert_eq!(answer.outcome, Outcome::Generated);
            assert_eq!(answer.text.as_deref(), Some("About: arithmetic\n4"));
            assert!(answer.completion.is_none());
            return Ok(());
        }
        if saved_answer {
            let [.., user, answer] = turns.as_slice() else {
                anyhow::bail!("missing saved exchange");
            };
            let (question, generated, previous) = if follow_up {
                (
                    "double that",
                    "4 × 2 = 8",
                    "About: arithmetic\nQ: 24 / 6\n\nA: 4\n",
                )
            } else {
                ("24 / 6", "24 ÷ 6 = 4", "")
            };
            assert_eq!(user.text.as_deref(), Some(question));
            assert_eq!(answer.outcome, Outcome::Generated);
            assert_eq!(
                answer.text.as_ref(),
                Some(&format!("About: arithmetic\n{generated}"))
            );
            assert!(answer.completion.is_none());
            assert!(!records.iter().any(|record| matches!(record,
                Record::OutcomeFact(fact) if fact.turn == answer.id
            )));
            let heading = if follow_up { "" } else { FIRST_PAGE_HEADING };
            let message = crate::conversation_feedback::SAVED_ANSWER_UNDISPLAYABLE;
            let exchange = format!("About: arithmetic\nQ: {question}\n\nA: {message}\n");
            assert_eq!(visible.borrow().concat(), format!("{heading}{exchange}"));
            assert_eq!(
                saved.borrow().concat(),
                format!("{FIRST_PAGE_HEADING}{exchange}{previous}")
            );
            return check_shared_notice_followup(
                &store,
                &scope,
                (&path, group_binding),
                notice
                    .unwrap()
                    .take()
                    .context("saved-answer notice did not arm Submit")?,
                (user, answer),
                &records,
                previous,
            );
        }
        if follow_up {
            assert_eq!(original, Some(binding.conversation));
            let [first_user, first_answer, user, answer] = turns.as_slice() else {
                panic!("expected two exchanges");
            };
            assert_eq!(first_user.exchange, first_answer.exchange);
            assert_eq!(first_answer.outcome, Outcome::Completed);
            let completion = first_answer
                .completion
                .as_ref()
                .context("reopened save evidence absent")?;
            let reopened_reader = SelectedAdmission::new(store.clone(), scope.clone())?;
            let original = reopened_reader
                .recover_original_intent(completion.native_operation)?
                .context("reopened original output intent absent")?;
            let intent = original
                .receipt
                .admitted_intent
                .as_ref()
                .context("reopened pending pins absent")?;
            assert_eq!(intent.turn, first_answer.id);
            let settlement = records
                .iter()
                .find_map(|record| match record {
                    Record::OutcomeFact(fact) if fact.turn == first_answer.id => {
                        fact.settlement.as_ref()
                    }
                    _ => None,
                })
                .context("reopened output settlement absent")?;
            assert_eq!(
                settlement.state,
                crate::conversation::IntentSettlementState::VerifiedSubmitted
            );
            assert_eq!(settlement.original_receipt, original.receipt_reference);
            assert_eq!(settlement.original_turn, intent.turn_revision);
            assert_eq!(user.exchange, answer.exchange);
            if let (Some(kind), Some(notice)) = (current_notice, notice) {
                let previous = "About: arithmetic\nQ: 24 / 6\n\nA: 4\n";
                let (question, message) = match kind {
                    SharedNotice::Clarification => (
                        Some("And this?"),
                        "I'm not sure what you meant. Could you rephrase that?",
                    ),
                    SharedNotice::SavedAnswer { .. } => unreachable!(),
                    SharedNotice::NoSelection => (None, "No usable source selection was found."),
                    SharedNotice::Unreadable(_) => (None, "This request could not be completed."),
                    SharedNotice::ProviderFailure => (
                        None,
                        "The response service could not complete this request.",
                    ),
                };
                let exchange = match question {
                    Some(text) => format!("Q: {text}\n\nA: {message}\n"),
                    None => format!("A: {message}\n"),
                };
                assert_eq!(visible.borrow().as_slice(), [exchange.as_str()]);
                assert_eq!(
                    saved.borrow().as_slice(),
                    [format!("ReMarkableBuddies\n\n{exchange}{previous}")]
                );
                assert_eq!(user.text.as_deref(), question);
                assert_eq!(answer.text.as_deref(), Some(message));
                assert!(crate::conversation_feedback::is_opened_reply(answer));
                return check_shared_notice_followup(
                    &store,
                    &scope,
                    (&path, group_binding),
                    notice.take().context("reused notice did not arm Submit")?,
                    (user, answer),
                    &records,
                    previous,
                );
            }
            assert_eq!(user.text.as_deref(), Some("double that"));
            assert_eq!(answer.text.as_deref(), Some("About: arithmetic\n8"));
            assert_eq!(answer.outcome, Outcome::Completed);
            let second = answer
                .completion
                .as_ref()
                .context("second answer save absent")?;
            assert_ne!(second.native_operation, completion.native_operation);
            assert_eq!(second.observation.page, target);
            assert_eq!(second.observation.document, document);
            assert_eq!(second.observation.session, completion.observation.session);
            assert_eq!(
                visible.borrow().as_slice(),
                ["About: arithmetic\nQ: double that\n", "\nA: 8\n"],
            );
            assert_eq!(
                saved.borrow().as_slice(),
                [concat!(
                    "ReMarkableBuddies\n\n",
                    "About: arithmetic\nQ: double that\n\nA: 8\n",
                    "About: arithmetic\nQ: 24 / 6\n\nA: 4\n",
                )],
            );
            let original = reopened_reader
                .recover_original_intent(second.native_operation)?
                .context("second original output intent absent")?;
            assert_eq!(
                original
                    .receipt
                    .admitted_intent
                    .as_ref()
                    .context("second output pins absent")?
                    .turn,
                answer.id,
            );
            assert!(records.iter().any(|record| matches!(
                record,
                Record::OutcomeFact(fact)
                    if fact.turn == answer.id && fact.settlement.as_ref().is_some_and(|settlement|
                        settlement.state == crate::conversation::IntentSettlementState::VerifiedSubmitted
                        && settlement.original_receipt == original.receipt_reference)
            )));
        } else {
            let [user, answer] = turns.as_slice() else {
                panic!("expected first exchange");
            };
            assert_eq!(user.role, Role::User);
            assert_eq!(user.text.as_deref(), Some("24 / 6"));
            assert_eq!(answer.outcome, Outcome::Completed);
            assert_eq!(answer.text.as_deref(), Some("About: arithmetic\n4"));
            let completion = answer
                .completion
                .as_ref()
                .context("saved first answer evidence absent")?;
            assert_eq!(completion.observation.page, target);
            assert_eq!(completion.observation.document, document);
            assert_eq!(
                visible.borrow().as_slice(),
                [
                    FIRST_PAGE_HEADING,
                    "About: arithmetic\nQ: 24 / 6\n",
                    "\nA: 4\n"
                ]
            );
            let draft = if matches!(native_submit, Some(NativeSubmitVisit::Current)) {
                "double that"
            } else {
                ""
            };
            assert_eq!(
                saved.borrow().concat(),
                format!("ReMarkableBuddies\n{draft}\nAbout: arithmetic\nQ: 24 / 6\n\nA: 4\n")
            );
            if timing.is_some() {
                return Ok(());
            }
            if let Some(visit) = &native_submit {
                use crate::conversation::{
                    receiving::SourceAssociation,
                    selected_reviewed_save::{
                        submit_native_reader, submit_native_successor, LiveReaderQuestion,
                    },
                    Mode, SelectedBindingInspection, Turn,
                };
                let reader = SelectedAdmission::new(store.clone(), scope.clone())?;
                let (policy, token) = ReaderPreferences::from_binding(
                    store.clone(),
                    path.clone(),
                    &reader,
                    Instant::now(),
                    group_binding.clone(),
                    |_| panic!("unexpected transport"),
                )?;
                let bound = |token| -> Result<_> {
                    let SelectedBindingInspection::HistoricalCandidate(bound) = reader
                        .inspect_buddy_binding(token, binding.conversation, document, target)?
                    else {
                        anyhow::bail!("selected native conversation binding missing");
                    };
                    Ok(bound)
                };
                let initial = bound(&token)?;
                let question = |text: &str| {
                    let exchange = Uuid::new_v4();
                    Turn {
                        id: writer::stage(exchange, "composer-user"),
                        conversation: binding.conversation,
                        exchange,
                        sequence: 0,
                        role: Role::User,
                        mode: Mode::Reader,
                        outcome: Outcome::Interpreted,
                        text: Some(text.to_owned()),
                        sources: vec![],
                        correction_of: None,
                        created_ms: answer.updated_ms,
                        updated_ms: answer.updated_ms,
                        completion: None,
                    }
                };
                let submit = |binding: &crate::conversation::SelectedBindingCandidate,
                              observation: &crate::conversation::SourceObservation,
                              text: &str| {
                    submit_native_reader(
                        &reader,
                        &policy,
                        binding,
                        observation,
                        question(text),
                        text,
                    )
                };
                let mut wrong_scene = completion.observation.clone();
                wrong_scene.content_revision = Some(digest(b"different saved transcript"));
                assert!(submit(&initial, &wrong_scene, "double that").is_err());
                assert!(submit_native_reader(
                    &reader,
                    &policy,
                    &initial,
                    &completion.observation,
                    question("double that"),
                    "unrelated text",
                )
                .is_err());
                assert_eq!(
                    store.selected_snapshot(&scope, MAX_ITEMS)?.unwrap().token,
                    token
                );

                let mut observation = completion.observation.clone();
                let candidate = match visit {
                    NativeSubmitVisit::Current
                    | NativeSubmitVisit::ReturnedReply
                    | NativeSubmitVisit::QueuedSubmit
                    | NativeSubmitVisit::Correction => *initial,
                    NativeSubmitVisit::Writer | NativeSubmitVisit::MarkedWriter => {
                        let marked = matches!(visit, NativeSubmitVisit::MarkedWriter);
                        if marked {
                            let settings = json!({"reader_enabled":false,"writer_enabled":true});
                            preference_command::set_fixture_preference(
                                store.clone(),
                                &path,
                                group_binding.clone(),
                                &wire,
                                json!({"product_settings":settings}),
                            )?;
                            assert!(policy.check_progress(&reader, &token).is_err());
                            let error = ReaderPreferences::from_binding(
                                store.clone(),
                                path.clone(),
                                &reader,
                                Instant::now(),
                                group_binding.clone(),
                                |_| panic!("unexpected transport"),
                            )
                            .err()
                            .context("Writer-only settings admitted a Reader request")?;
                            assert_eq!(
                                error.to_string(),
                                "effective selected Reader disabled or document changed"
                            );
                        }
                        return typed_note::exercise(
                            &reader,
                            &binding.receipt,
                            &observation,
                            &question,
                            marked,
                            || {
                                let (policy, token) = ReaderPreferences::from_editor_binding(
                                    store.clone(),
                                    path.clone(),
                                    &reader,
                                    Instant::now(),
                                    group_binding.clone(),
                                    |_| panic!("unexpected transport"),
                                )?;
                                assert_eq!(policy.config().reader_enabled(), !marked);
                                assert!(policy.config().admits_writer(false));
                                Ok((policy, token))
                            },
                        );
                    }
                    NativeSubmitVisit::Reopened => {
                        observation.visit = Uuid::new_v4().to_string();
                        observation.evidence_procedure = "installed-saved-draft-v1".into();
                        observation.order_revision = None;
                        let order = [source, target];
                        let mut wrong_scene = observation.clone();
                        wrong_scene.content_revision = Some(digest(b"different saved transcript"));
                        let mut wrong_session = observation.clone();
                        wrong_session.session = Uuid::new_v4().to_string();
                        assert!(reader
                            .reopened_native_answer(&wrong_scene, &order)?
                            .is_none());
                        assert!(reader
                            .reopened_native_answer(&wrong_session, &order)?
                            .is_none());
                        assert!(reader
                            .reopened_native_answer(
                                &observation,
                                &[source, Uuid::new_v4(), target]
                            )?
                            .is_none());
                        let reopened = reader
                            .reopened_native_answer(&observation, &order)?
                            .context("unchanged answer did not reopen on the fresh visit")?;
                        assert_eq!(&reopened, initial.as_ref());
                        assert!(submit(&reopened, &wrong_scene, "double that").is_err());
                        assert!(submit(&reopened, &wrong_session, "double that").is_err());
                        reopened
                    }
                };
                assert_eq!(
                    store.selected_snapshot(&scope, MAX_ITEMS)?.unwrap().token,
                    token
                );
                let typed = if matches!(visit, NativeSubmitVisit::Correction) {
                    "I meant 3, not 6."
                } else {
                    "double that"
                };
                let submitted = submit(&candidate, &observation, typed)?;
                assert_eq!(submitted.visit(), &observation);
                let prepared = submitted.context(&reader, &policy, &candidate)?;
                assert_eq!(prepared.context.request(), submitted.user());
                assert_eq!(
                    prepared.context.history(),
                    [(*user).clone(), (*answer).clone()]
                );
                let [capture] = prepared.source.resident_captures.as_slice() else {
                    anyhow::bail!("expected the one original Resident capture");
                };
                assert_eq!(capture.turn, user.id);
                assert_eq!(capture.before.page, source);
                assert!(user.sources.contains(&capture.id));
                assert_eq!(prepared.context.handwritten, BTreeSet::from([user.id]));
                assert!(
                    matches!(prepared.context.source(), SourceAssociation::CapturedPage {
                    origin_turn,
                    source_record,
                } if *origin_turn == user.id && matches!(source_record.as_ref(),
                    Record::ResidentCapture(original) if original.as_ref() == capture))
                );
                let expected = capture
                    .images
                    .iter()
                    .map(|image| image.media.sha256.clone())
                    .collect::<std::collections::BTreeSet<_>>();
                let actual = prepared
                    .images
                    .attachments
                    .iter()
                    .map(|image| STANDARD.decode(image).map(|bytes| digest(&bytes)))
                    .collect::<std::result::Result<std::collections::BTreeSet<_>, _>>()?;
                assert_eq!(actual, expected);
                assert!(prepared.images.associations.len() >= capture.images.len());
                assert!(submit(&candidate, &observation, "double again").is_err());
                let current = bound(submitted.token())?;
                assert!(submit(&current, &observation, "double again").is_err());

                let mut cleared = observation.clone();
                cleared.evidence_procedure = "installed-saved-draft-v1".into();
                cleared.order_revision = None;
                let mut displayed = cleared.clone();
                displayed.content_revision = Some(digest(format!("Q: {typed}\n").as_bytes()));
                let replacement = question("actually, triple that");
                let missing_claim = submit_native_successor(
                    &reader,
                    &policy,
                    &current,
                    &displayed,
                    replacement.clone(),
                    "actually, triple that",
                    LiveReaderQuestion {
                        request: &submitted,
                        claim: submitted.token(),
                        answer: None,
                    },
                )
                .err()
                .context("successor was accepted without a scene claim")?;
                assert!(missing_claim.to_string().contains("scene claim differs"));

                let (claimed, opened) =
                    claim_reused_scene(&reader, &policy, &candidate, &submitted, &cleared)?;
                let (fresh_policy, fresh_token) = ReaderPreferences::from_binding(
                    store.clone(),
                    path.clone(),
                    &reader,
                    Instant::now(),
                    group_binding.clone(),
                    |_| panic!("unexpected transport"),
                )?;
                assert_eq!(fresh_token, claimed);
                if matches!(visit, NativeSubmitVisit::Correction) {
                    use crate::handwriting::{selected::Owner, ProvenanceKind, Request};

                    let prepare = || {
                        submitted.confirmed_handwriting(
                            &reader,
                            &fresh_policy,
                            &candidate,
                            &claimed,
                            user.id,
                            ("6", "3"),
                        )
                    };
                    let prepared_confirmation = prepare()?;
                    let confirmation = prepared_confirmation.input();
                    assert!(submitted
                        .confirmed_handwriting(
                            &reader,
                            &fresh_policy,
                            &candidate,
                            &claimed,
                            answer.id,
                            ("6", "3")
                        )
                        .is_err());
                    let Request::Confirm(input) = confirmation.request() else {
                        anyhow::bail!("expected a new handwriting confirmation");
                    };
                    let correction = confirmation.correction().context("correction absent")?;
                    assert_eq!(correction.original_text.as_deref(), Some("24 / 6"));
                    assert_eq!(correction.corrected_text, "24 / 3");
                    assert!(matches!(
                        correction.provenance.kind,
                        ProvenanceKind::CallerConfirmedSample
                    ));
                    assert_eq!(
                        correction.provenance.source,
                        Some([binding.conversation, user.id, capture.id])
                    );
                    let sample = confirmation.sample().context("correction PNG absent")?;
                    assert_eq!(correction.sample, capture.original_png);
                    assert_eq!(digest(sample), capture.original_png.sha256);

                    let correction_scope = Owner::new(input.profile, input.correction)
                        .and_then(|owner| {
                            owner.scope(group_binding.group, group_binding.digest.clone())
                        })
                        .map_err(|_| anyhow::anyhow!("invalid confirmation scope"))?;
                    assert!(store
                        .selected_snapshot(&correction_scope, MAX_ITEMS)?
                        .is_none());
                    assert_eq!(input.confirmed_ms, submitted.user().created_ms);
                    let saved = prepared_confirmation.save(|live| {
                        assert!(std::ptr::eq(live, store.as_ref()));
                        reader.fixture_require_idle_gate()?;
                        for gate in fresh_policy.gates() {
                            gate.fixture_require_idle_gate()?;
                        }
                        Ok(wire.client(
                            live.paths.credentials.join("drive.json"),
                            group_binding.group,
                        ))
                    })?;
                    assert!(!saved.historical);
                    let revision = super::corrections::observed(saved);
                    let replay = prepare()?.save(|_| panic!("replay contacted Drive"))?;
                    assert!(replay.historical);
                    assert_eq!(super::corrections::observed(replay), revision);
                    let after = store.selected_snapshot(&scope, MAX_ITEMS)?.unwrap();
                    assert_eq!(after.token, claimed);
                    let selected = SelectedDomainProjection::from_snapshot(&after)?
                        .inspect(binding.conversation)?;
                    let turns = selected
                        .iter()
                        .filter_map(|record| match record {
                            Record::Turn(turn) => Some(turn),
                            _ => None,
                        })
                        .collect::<Vec<_>>();
                    assert_eq!(turns, [*user, *answer, submitted.user()]);

                    // Let the ordinary Worker register the example. The same PNG
                    // must not supply its own answer on the next recognition.
                    let mut worker = fixture_engine(&wire, store.clone(), group_binding.group, 32);
                    for _ in 0..24 {
                        worker.step()?;
                        if worker.view()?.is_some_and(|view| {
                            view.entries.contains_key(&correction_scope.key_sha256)
                        }) {
                            break;
                        }
                    }
                    worker.refresh_root_catalog(&mut 32)?;
                    let (next, token) = ReaderPreferences::from_binding(
                        store.clone(),
                        path.clone(),
                        &reader,
                        Instant::now(),
                        group_binding.clone(),
                        |_| panic!("unexpected preference transport"),
                    )?;
                    let examples = |target: &str| -> Result<_> {
                        let captured = next
                            .capture_handwriting(
                                &reader,
                                &token,
                                &BTreeSet::from([target.to_owned()]),
                            )?
                            .context("missing handwriting context")?;
                        Ok(captured.context.identity().examples.clone())
                    };
                    let available = examples(&digest(b"different handwriting"))?;
                    let example = available
                        .iter()
                        .find(|e| e.revision == revision)
                        .context("registered confirmation absent")?;
                    assert_eq!(example.sample_sha256, capture.original_png.sha256);
                    assert_eq!(example.corrected_text_sha256, digest(b"24 / 3"));
                    assert!(!examples(&capture.original_png.sha256)?
                        .iter()
                        .any(|e| e.revision == revision));
                    return Ok(());
                }
                if matches!(
                    visit,
                    NativeSubmitVisit::ReturnedReply | NativeSubmitVisit::QueuedSubmit
                ) {
                    let (accepted, generated) = submitted.retain_answer(
                        &reader,
                        &fresh_policy,
                        &candidate,
                        &claimed,
                        "8",
                        None,
                    )?;
                    assert_eq!(generated.written.outcome, Outcome::Generated);
                    let (reopened_policy, token) = ReaderPreferences::from_binding(
                        store.clone(),
                        path.clone(),
                        &reader,
                        Instant::now(),
                        group_binding.clone(),
                        |_| panic!("unexpected transport"),
                    )?;
                    assert_eq!(token, accepted);
                    if matches!(visit, NativeSubmitVisit::QueuedSubmit) {
                        let published = (accepted, generated);
                        let live = bound(&token)?;
                        let followup = question("double that again");
                        let queued = |claim| {
                            submit_native_successor(
                                &reader,
                                &reopened_policy,
                                &live,
                                &displayed,
                                followup.clone(),
                                "double that again",
                                LiveReaderQuestion {
                                    request: &submitted,
                                    claim,
                                    answer: Some(&published),
                                },
                            )
                        };
                        assert!(queued(submitted.token()).is_err());
                        let successor = queued(&claimed)?;
                        assert!(queued(&claimed).is_err());
                        let next = successor.context(&reader, &reopened_policy, &live)?;
                        assert_eq!(next.context.request(), successor.user());
                        assert_eq!(
                            next.context.history(),
                            [
                                (*user).clone(),
                                (*answer).clone(),
                                submitted.user().clone(),
                                published.1.written.clone()
                            ]
                        );
                        assert_eq!(next.context.handwritten, prepared.context.handwritten);
                        assert_eq!(next.images.attachments, prepared.images.attachments);
                        let (next_claim, _) = claim_reused_scene(
                            &reader,
                            &reopened_policy,
                            &live,
                            &successor,
                            &displayed,
                        )?;
                        let (_, result) = successor.retain_answer(
                            &reader,
                            &reopened_policy,
                            &live,
                            &next_claim,
                            "16",
                            None,
                        )?;
                        assert_eq!(result.written.text.as_deref(), Some("16"));
                        return Ok(());
                    }
                    crate::workflow::SharedStockReader::check_shared_return(
                        &reader,
                        &reopened_policy,
                        &candidate,
                        &accepted,
                        &generated,
                        &opened,
                        &displayed,
                    )?;

                    let after = store.selected_snapshot(&scope, MAX_ITEMS)?.unwrap();
                    let selected = SelectedDomainProjection::from_snapshot(&after)?
                        .inspect(binding.conversation)?;
                    let retained = selected
                        .iter()
                        .filter_map(|record| match record {
                            Record::Turn(turn) => Some(turn),
                            _ => None,
                        })
                        .collect::<Vec<_>>();
                    let [original_user, original_answer, typed_user, completed] =
                        retained.as_slice()
                    else {
                        anyhow::bail!("expected the original exchange and one returned reply");
                    };
                    assert_eq!(
                        [*original_user, *original_answer, *typed_user],
                        [*user, *answer, submitted.user()]
                    );
                    assert_eq!(completed.id, generated.written.id);
                    assert_eq!(completed.exchange, submitted.user().exchange);
                    assert_eq!(completed.text.as_deref(), Some("8"));
                    assert_eq!(completed.outcome, Outcome::Completed);
                    let saved = completed
                        .completion
                        .as_ref()
                        .context("returned save absent")?;
                    assert_eq!(saved.observation.document, document);
                    assert_eq!(saved.observation.page, target);
                    assert!(selected.iter().any(|record| matches!(record,
                        Record::ResidentCapture(original) if original.as_ref() == capture)));
                    return Ok(());
                }
                let claimed_binding = bound(&claimed)?;
                let supersede =
                    |observation: &crate::conversation::SourceObservation, user, text, token| {
                        submit_native_successor(
                            &reader,
                            &fresh_policy,
                            &claimed_binding,
                            observation,
                            user,
                            text,
                            LiveReaderQuestion {
                                request: &submitted,
                                claim: token,
                                answer: None,
                            },
                        )
                    };
                assert!(supersede(
                    &displayed,
                    replacement.clone(),
                    "actually, triple that",
                    submitted.token()
                )
                .is_err());
                let mut revisited = displayed.clone();
                revisited.visit = Uuid::new_v4().to_string();
                assert!(supersede(
                    &revisited,
                    replacement.clone(),
                    "actually, triple that",
                    &claimed
                )
                .is_err());
                assert!(supersede(
                    &displayed,
                    question("Save this draft"),
                    "Save this draft",
                    &claimed
                )
                .is_err());
                let mut duplicate = submitted.user().clone();
                duplicate.sequence = 0;
                let replayed = supersede(&displayed, duplicate, "double that", &claimed)
                    .err()
                    .context("duplicate native Submit was accepted")?;
                assert!(replayed.to_string().contains("Submit was already retained"));
                assert!(submit(&claimed_binding, &displayed, "actually, triple that").is_err());

                let successor =
                    supersede(&displayed, replacement, "actually, triple that", &claimed)?;
                assert_eq!(successor.visit(), &displayed);
                assert_eq!(
                    successor.user().text.as_deref(),
                    Some("actually, triple that")
                );
                assert!(submitted
                    .retain_answer(&reader, &policy, &candidate, &claimed, "stale 8", None)
                    .is_err());
                assert!(submitted
                    .retain_answer(
                        &reader,
                        &policy,
                        &candidate,
                        successor.token(),
                        "stale 8",
                        None
                    )
                    .is_err());
                let next = successor.context(&reader, &fresh_policy, &claimed_binding)?;
                assert_eq!(next.context.request(), successor.user());
                assert_eq!(
                    next.context.history(),
                    [(*user).clone(), (*answer).clone(), submitted.user().clone()]
                );
                assert_eq!(next.context.source(), prepared.context.source());
                assert_eq!(next.context.handwritten, prepared.context.handwritten);
                assert_eq!(
                    next.source.resident_captures.as_slice(),
                    std::slice::from_ref(capture)
                );
                assert_eq!(next.images.attachments, prepared.images.attachments);
                let after = store.selected_snapshot(&scope, MAX_ITEMS)?.unwrap();
                assert_eq!(after.token, *successor.token());
                let selected = SelectedDomainProjection::from_snapshot(&after)?
                    .inspect(binding.conversation)?;
                let retained = selected
                    .iter()
                    .filter_map(|record| match record {
                        Record::Turn(turn) => Some(turn),
                        _ => None,
                    })
                    .collect::<Vec<_>>();
                assert_eq!(
                    retained,
                    [*user, *answer, submitted.user(), successor.user()]
                );
                return Ok(());
            }
            original = Some(binding.conversation);
            pages.push(target);
        }
    }
    let middle = Uuid::new_v4();
    let target = observed.get().context("first target absent")?;
    let prior_order = [middle, source, target];
    let middle_observed = std::rc::Rc::new(std::cell::Cell::new(None));
    let reader = Arc::new(SelectedAdmission::new(store.clone(), scope.clone())?);
    let (policy, token) = ReaderPreferences::from_binding(
        store.clone(),
        path.clone(),
        &reader,
        Instant::now(),
        group_binding.clone(),
        |_| panic!("unexpected transport"),
    )?;
    let calls = std::rc::Rc::new(std::cell::Cell::new(0));
    let race_seen = std::rc::Rc::new(std::cell::Cell::new(false));
    let race = {
        let reader = reader.clone();
        let token = token.clone();
        let race_seen = race_seen.clone();
        move || {
            reader.fixture_require_idle_gate()?;
            let snapshot = reader
                .writer_store()
                .selected_snapshot(token.scope(), MAX_ITEMS)?
                .unwrap();
            let mut manifest = snapshot.transaction.selected;
            manifest.transaction_id = Uuid::new_v4();
            let competing = crate::storage::selection::SelectionChange {
                operation: Uuid::new_v4(),
                accepted_base_sha256: digest(b"competing selected activation"),
                selected: manifest,
                retained: vec![],
            };
            let error = reader
                .activate(&token, competing, BTreeMap::new())
                .map(|_| ())
                .expect_err("effect pin allowed a selection replacement");
            assert!(
                format!("{error:#}").contains("active native effect"),
                "{error:#}"
            );
            race_seen.set(true);
            Ok(())
        }
    };
    crate::workflow::bound_writer_fixture(
        reader,
        policy,
        token,
        document,
        &prior_order,
        (true, Some(Box::new(race))),
        |observation| ReaderModel {
            observation,
            calls: calls.clone(),
            selected: middle_observed.clone(),
            follow_up: false,
            replacement: false,
            recognition_timing: None,
            prior_outcome: Outcome::Completed,
            first_question_output: None,
            parts: Vec::new(),
        },
    )
    .context("middle insertion while selection replacement is attempted")?;
    assert_eq!(calls.get(), 2);
    assert!(race_seen.get());
    let snapshot = store.selected_snapshot(&scope, MAX_ITEMS)?.unwrap();
    let middle_binding = snapshot
        .selected_records
        .iter()
        .find_map(|entry| match Ledger::decode(entry).unwrap() {
            Record::Binding(binding) if binding.receipt.source.page == middle => Some(binding),
            _ => None,
        })
        .context("middle insertion binding absent")?;
    assert_eq!(middle_binding.receipt.expected_order, prior_order);
    assert_eq!(
        middle_binding.receipt.observed_order,
        [middle, middle_observed.get().unwrap(), source, target]
    );

    // The notebook now has an independent ordinary source. An unresolved
    // insertion on it must never publish a binding or be sent a second time.
    let uncertain_source = Uuid::new_v4();
    let mut uncertain_order = vec![uncertain_source];
    let accepted = store.selected_snapshot(&scope, MAX_ITEMS)?.unwrap().token;
    for _ in 0..2 {
        let reader = Arc::new(SelectedAdmission::new(store.clone(), scope.clone())?);
        let (policy, token) = ReaderPreferences::from_binding(
            store.clone(),
            path.clone(),
            &reader,
            Instant::now(),
            group_binding.clone(),
            |_| panic!("unexpected transport"),
        )?;
        let calls = std::rc::Rc::new(std::cell::Cell::new(0));
        crate::workflow::bound_writer_fixture(
            reader,
            policy,
            token,
            document,
            &uncertain_order,
            (false, None),
            |observation| ReaderModel {
                observation,
                calls: calls.clone(),
                selected: observed.clone(),
                follow_up: false,
                replacement: false,
                recognition_timing: None,
                prior_outcome: Outcome::Completed,
                first_question_output: None,
                parts: Vec::new(),
            },
        )
        .with_context(|| {
            format!(
                "uncertain insertion with source order of {} pages",
                uncertain_order.len()
            )
        })?;
        assert_eq!(calls.get(), 0);
        assert_eq!(
            store.selected_snapshot(&scope, MAX_ITEMS)?.unwrap().token,
            accepted
        );
        let attempts = crate::workflow::resident_client::attempts(&store)?;
        assert_eq!(attempts.len(), 3);
        if uncertain_order.len() == 1 {
            use remarkable_open_sdk::native_adapter::{Command, Message};
            let Message::Request(Command::InsertAfter(insertion)) =
                &attempts.last().unwrap().request.frame().message
            else {
                panic!("unknown insertion attempt missing");
            };
            uncertain_order.push(Uuid::from_bytes(*insertion.target.as_bytes()));
        }
    }

    drop((store, storage));
    let SharedReaderFixture {
        mut store,
        document,
        group_binding,
        storage,
        scope,
        path,
        ..
    } = shared_reader_fixture()?;
    let recovery_source = Uuid::new_v4();
    let reader = Arc::new(SelectedAdmission::new(store.clone(), scope.clone())?);
    let (policy, token) = ReaderPreferences::from_binding(
        store.clone(),
        path.clone(),
        &reader,
        Instant::now(),
        group_binding.clone(),
        |_| panic!("unexpected transport"),
    )?;
    let fail_publication = {
        let store = store.clone();
        move || store.set_fault(crate::storage::Fault::BeforeActivation)
    };
    let calls = std::rc::Rc::new(std::cell::Cell::new(0));
    let selected = std::rc::Rc::new(std::cell::Cell::new(None));
    let failed = crate::workflow::bound_writer_fixture(
        reader,
        policy,
        token.clone(),
        document,
        &[recovery_source],
        (true, Some(Box::new(fail_publication))),
        |observation| ReaderModel {
            observation,
            calls: calls.clone(),
            selected: selected.clone(),
            follow_up: false,
            replacement: false,
            recognition_timing: None,
            prior_outcome: Outcome::Completed,
            first_question_output: None,
            parts: Vec::new(),
        },
    );
    let error = failed.expect_err("binding publication fault was ignored");
    assert!(
        format!("{error:#}").contains("injected storage interruption"),
        "{error:#}"
    );
    assert_eq!(calls.get(), 0);
    assert_eq!(
        store.selected_snapshot(&scope, MAX_ITEMS)?.unwrap().token,
        token
    );
    let attempts = crate::workflow::resident_client::attempts(&store)?;
    let acknowledged = attempts.last().context("acknowledged insertion absent")?;
    let Some(remarkable_open_sdk::native_adapter::Reply::InsertionObserved { target, .. }) =
        &acknowledged.reply
    else {
        panic!("binding publication fault discarded the native acknowledgment");
    };
    let recovery_target = Uuid::from_bytes(*target.page.as_bytes());
    let paths = store.paths.clone();
    drop(store);
    store = Arc::new(Store::open(paths)?);
    let reader = Arc::new(SelectedAdmission::new(store.clone(), scope.clone())?);
    let (policy, recovered_token) = ReaderPreferences::from_binding(
        store.clone(),
        path,
        &reader,
        Instant::now(),
        group_binding,
        |_| panic!("unexpected transport"),
    )?;
    assert_eq!(recovered_token, token);
    crate::workflow::bound_writer_fixture(
        reader.clone(),
        policy,
        recovered_token,
        document,
        &[recovery_source, recovery_target],
        (true, None),
        |observation| ReaderModel {
            observation,
            calls: calls.clone(),
            selected: selected.clone(),
            follow_up: false,
            replacement: false,
            recognition_timing: None,
            prior_outcome: Outcome::Completed,
            first_question_output: None,
            parts: Vec::new(),
        },
    )
    .context("recover the acknowledged insertion after reopening the Store")?;
    assert_eq!(selected.get(), Some(recovery_target));
    assert_eq!(calls.get(), 2);
    assert_eq!(
        crate::workflow::resident_client::attempts(&store)?.len(),
        attempts.len()
    );
    let reopened = store.selected_snapshot(&scope, MAX_ITEMS)?.unwrap();
    assert!(
        matches!(reader.inspect_buddy_binding(&reopened.token, acknowledged.conversation, document, recovery_target)?,
        crate::conversation::SelectedBindingInspection::HistoricalCandidate(binding)
            if binding.receipt().operation.as_bytes() == acknowledged.request.frame().operation.0.as_bytes())
    );
    drop((reader, store, storage));

    let SharedReaderFixture {
        mut store,
        document,
        group_binding,
        storage,
        scope,
        path,
        ..
    } = shared_reader_fixture()?;
    let source = Uuid::new_v4();
    let wrote = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
    let calls = std::rc::Rc::new(std::cell::Cell::new(0));
    let selected = std::rc::Rc::new(std::cell::Cell::new(None));
    let reader = Arc::new(SelectedAdmission::new(store.clone(), scope.clone())?);
    let make_model = |observation| ReaderModel {
        observation,
        calls: calls.clone(),
        selected: selected.clone(),
        follow_up: false,
        replacement: false,
        recognition_timing: None,
        prior_outcome: Outcome::Completed,
        first_question_output: None,
        parts: Vec::new(),
    };
    let (policy, token) = ReaderPreferences::from_binding(
        store.clone(),
        path.clone(),
        &reader,
        Instant::now(),
        group_binding.clone(),
        |_| panic!("unexpected transport"),
    )?;
    let interrupted = crate::workflow::bound_writer_fixture_using(
        reader,
        policy,
        token,
        document,
        &[source],
        (true, None),
        Some(crate::workflow::FirstAnswerFixture {
            writes: wrote.clone(),
            saved: None,
            notice: None,
            early_draft: None,
            depart_during_question: false,
            save_question_on_departure: false,
            progress_events: None,
        }),
        make_model,
    )
    .expect_err("lost output acknowledgment was treated as success");
    assert!(
        format!("{interrupted:#}").contains("lost first output acknowledgment"),
        "{interrupted:#}"
    );
    assert_eq!(calls.get(), 2);
    assert_eq!(wrote.borrow().len(), 3, "heading, question and answer");
    let target = selected.get().context("uncertain output target absent")?;
    let paths = store.paths.clone();
    drop(store);
    store = Arc::new(Store::open(paths)?);
    let snapshot = store.selected_snapshot(&scope, MAX_ITEMS)?.unwrap();
    let projection = SelectedDomainProjection::from_snapshot(&snapshot)?;
    let attempt = crate::workflow::resident_client::attempts(&store)?
        .pop()
        .context("insertion absent")?;
    let records = projection.inspect(attempt.conversation)?;
    assert!(records
        .iter()
        .any(|record| matches!(record, Record::Binding(binding)
        if binding.receipt.observed_page == target && binding.receipt.source.page == source)));
    let original_answer = records
        .iter()
        .find_map(|record| match record {
            Record::Turn(turn) if turn.role == Role::Assistant => Some(turn),
            _ => None,
        })
        .context("pending answer absent")?;
    assert_eq!(original_answer.outcome, Outcome::ReconcileRequired);
    assert_eq!(
        original_answer.text.as_deref(),
        Some("About: arithmetic\n4")
    );
    assert!(original_answer.completion.is_none());
    let pending = records
        .iter()
        .find_map(|record| match record {
            Record::OutcomeFact(fact) if fact.turn == original_answer.id => Some(fact),
            _ => None,
        })
        .context("pending output fact absent")?;
    let answer_pin = projection.current_reference(Namespace::Conversation, original_answer.id)?;
    let pending_pin = projection.current_reference(Namespace::Conversation, pending.id)?;
    let reader = Arc::new(SelectedAdmission::new(store.clone(), scope.clone())?);
    let (policy, token) = ReaderPreferences::from_binding(
        store.clone(),
        path.clone(),
        &reader,
        Instant::now(),
        group_binding.clone(),
        |_| panic!("unexpected transport"),
    )?;
    let wrong_source = crate::workflow::bound_writer_fixture_using(
        reader.clone(),
        policy,
        token.clone(),
        document,
        &[Uuid::new_v4(), target],
        (true, None),
        None,
        make_model,
    )
    .expect_err("an unrelated source passed pending output admission");
    assert!(
        format!("{wrong_source:#}").contains("earlier active pending intent unresolved"),
        "{wrong_source:#}"
    );
    assert_eq!(calls.get(), 2);
    assert_eq!(
        store.selected_snapshot(&scope, MAX_ITEMS)?.unwrap().token,
        token
    );
    let (policy, token) = ReaderPreferences::from_binding(
        store.clone(),
        path,
        &reader,
        Instant::now(),
        group_binding,
        |_| panic!("unexpected transport"),
    )?;
    calls.set(0);
    let new_writes = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
    crate::workflow::bound_writer_fixture_using(
        reader,
        policy,
        token.clone(),
        document,
        &[source, target],
        (true, None),
        Some(crate::workflow::FirstAnswerFixture {
            writes: new_writes.clone(),
            saved: None,
            notice: None,
            early_draft: None,
            depart_during_question: false,
            save_question_on_departure: false,
            progress_events: None,
        }),
        |observation| ReaderModel {
            follow_up: true,
            prior_outcome: Outcome::ReconcileRequired,
            ..make_model(observation)
        },
    )
    .context("continue from the original source with pending output")?;
    assert_eq!(calls.get(), 2);
    assert_eq!(wrote.borrow().len(), 3, "heading, question and answer");
    assert!(new_writes.borrow().is_empty());
    let snapshot = store.selected_snapshot(&scope, MAX_ITEMS)?.unwrap();
    let projection = SelectedDomainProjection::from_snapshot(&snapshot)?;
    assert_eq!(
        projection.current_reference(Namespace::Conversation, original_answer.id)?,
        answer_pin,
    );
    assert_eq!(
        projection.current_reference(Namespace::Conversation, pending.id)?,
        pending_pin,
    );
    let records = projection.inspect(attempt.conversation)?;
    let turns = records
        .iter()
        .filter_map(|record| match record {
            Record::Turn(turn) => Some(turn),
            _ => None,
        })
        .collect::<Vec<_>>();
    let [_, _, question, answer] = turns.as_slice() else {
        panic!("expected exactly two exchanges");
    };
    assert_ne!(original_answer.exchange, question.exchange);
    assert_eq!(question.exchange, answer.exchange);
    assert_eq!(question.text.as_deref(), Some("double that"));
    assert_eq!(answer.text.as_deref(), Some("About: arithmetic\n8"));
    assert_eq!(answer.outcome, Outcome::Generated);
    assert!(answer.completion.is_none());
    assert_eq!(crate::workflow::resident_client::attempts(&store)?.len(), 1);
    drop((store, storage));
    Ok(())
}

#[cfg(all(target_os = "linux", feature = "installed-resident-output"))]
#[test]
fn installed_shared_reader_retains_and_displays_provider_failures() -> Result<()> {
    use super::researched_reader::HeldSearchPeer;
    use crate::conversation::{
        AttemptReason, Mode, Outcome, Record, Role, SelectedDomainProjection,
    };
    use crate::storage::selection::{SelectedReadBudget, SelectionToken};
    use crate::workflow::orchestrator::researched_fixture;
    use std::{
        cell::{Cell, RefCell},
        rc::Rc,
        sync::OnceLock,
    };

    #[derive(Clone, Copy, PartialEq, Eq)]
    enum Failure {
        Provider,
        SessionLost,
        Local,
        NoSelection,
        NoWriterSelection(&'static str),
        Unreadable(&'static str),
        Oversized,
        InvalidWebEvidence,
        Superseded,
        SupersededAfterGeneration,
        DraftAfterGeneration { saved: bool },
        SupersededDuringLookup,
    }

    type SubmitFollowup = Box<dyn FnOnce(Uuid, &str) -> Result<()> + Send>;

    struct FailingReader {
        observation: PathBuf,
        events: Rc<RefCell<Vec<&'static str>>>,
        opened: Arc<OnceLock<Uuid>>,
        calls: Rc<Cell<usize>>,
        fail_at: usize,
        switch_page: bool,
        edit_prefix: bool,
        saved_scene: Rc<RefCell<Vec<String>>>,
        failure: Failure,
        provider_calls: Rc<Cell<usize>>,
        submit_followup: Option<SubmitFollowup>,
    }

    impl LLMEngine for FailingReader {
        fn guarded_timeout(&self) -> Option<Duration> {
            Some(Duration::from_secs(1))
        }
        fn add_text_content(&mut self, _: &str) {}
        fn add_image_content(&mut self, _: &str) {}
        fn clear_content(&mut self) {}
        fn execute(&mut self) -> Result<String> {
            panic!("unguarded shared Reader")
        }
        fn execute_with_handoff(
            &mut self,
            progress: &mut dyn FnMut() -> Result<()>,
            handoff: &mut ModelHandoff<'_>,
        ) -> Result<String> {
            progress()?;
            let call = self.calls.get() + 1;
            handoff(&mut || {
                let page = Uuid::parse_str(&std::fs::read_to_string(&self.observation)?)?;
                assert_eq!(*self.opened.get_or_init(|| page), page);
                self.calls.set(call);
                Ok(())
            })?;
            if call == 1 {
                assert_eq!(self.saved_scene.borrow().concat(), FIRST_PAGE_HEADING);
            }
            if call == self.fail_at && self.failure == Failure::Local {
                anyhow::bail!("private predispatch setup error");
            }
            self.provider_calls.set(self.provider_calls.get() + 1);
            if call == self.fail_at {
                if let Some(submit) = self.submit_followup.take() {
                    // A failure in the injected Submit must not turn into a model failure.
                    submit(
                        *self.opened.get().expect("Reader page absent"),
                        &self.saved_scene.borrow().concat(),
                    )
                    .expect("Submit during the shared handwritten answer");
                    progress()?;
                    return Ok("late answer".into());
                }
                match self.failure {
                    Failure::SessionLost => {
                        self.events.borrow_mut().push("session lost");
                        // Even a transport that returns a result after the guard
                        // trips must not give that result to the conversation.
                        assert!(progress().is_err());
                        return Ok(if call == 1 {
                            routed_reader_fixture("late question", true)
                        } else {
                            "late answer".into()
                        });
                    }
                    Failure::NoSelection => {
                        return Ok(
                            json!({"intent":"reader","reading":{"status":"none"}}).to_string()
                        );
                    }
                    Failure::NoWriterSelection(raw) | Failure::Unreadable(raw) => {
                        return Ok(raw.to_owned())
                    }
                    Failure::Oversized => {
                        return Ok(format!(
                            "{}{}",
                            " ".repeat(8192),
                            routed_reader_fixture("private text", true)
                        ))
                    }
                    Failure::InvalidWebEvidence => {
                        let mut reading = reader_metadata_fixture("private text", true);
                        // A quote is valid only for an explicit no-internet instruction.
                        reading["request_web"] = json!({
                            "version": 1, "intent": "unclear", "quote": "private text"
                        });
                        return Ok(reading.to_string());
                    }
                    _ => {}
                }
                if self.switch_page {
                    assert!(!self.saved_scene.borrow().is_empty());
                    progress()?;
                    std::fs::write(
                        self.observation.with_file_name("source-switch"),
                        serde_json::to_vec(&[Uuid::new_v4(), Uuid::new_v4()])?,
                    )?;
                    progress()?;
                }
                if self.edit_prefix {
                    self.saved_scene
                        .replace(vec!["User edited the question".into()]);
                }
                return Err(crate::llm::ProviderRefused.into());
            }
            if call == 2 {
                return Ok("ANSWER: 4".into());
            }
            assert_eq!(call, 1);
            Ok(routed_reader_fixture("24 / 6", true))
        }
    }

    for (fail_at, switch_page, edit_prefix, failure, depart_during_question) in [
        (1, false, false, Failure::Provider, false),
        (2, false, false, Failure::Provider, false),
        (1, false, false, Failure::SessionLost, false),
        (2, false, false, Failure::SessionLost, false),
        (2, true, false, Failure::Provider, false),
        (2, false, false, Failure::Superseded, false),
        (2, false, false, Failure::SupersededAfterGeneration, false),
        (
            2,
            false,
            false,
            Failure::DraftAfterGeneration { saved: true },
            false,
        ),
        (
            2,
            false,
            false,
            Failure::DraftAfterGeneration { saved: false },
            false,
        ),
        (2, false, false, Failure::SupersededDuringLookup, false),
        (2, false, true, Failure::Provider, false),
        (1, false, false, Failure::Local, false),
        (3, false, false, Failure::Provider, true),
        (1, false, false, Failure::NoSelection, false),
        (
            1,
            false,
            false,
            Failure::Unreadable(r#"{"intent":"reader"}"#),
            false,
        ),
        (
            1,
            false,
            false,
            Failure::Unreadable(r#"{"intent":"unresolved"}"#),
            false,
        ),
        (
            1,
            false,
            false,
            Failure::NoWriterSelection(
                r#"{"intent":"writer-circled","request":"Make a note from the circle","target":null}"#,
            ),
            false,
        ),
        (
            1,
            false,
            false,
            Failure::NoWriterSelection(
                r#"{"intent":"writer-export-circled","request":"Save a note from the highlight","separate_note":false,"target":{"subject":"Two highlighted passages","geometry":null,"understanding":{"status":"uncertain","reason":"Two separate highlights"}}}"#,
            ),
            false,
        ),
        (1, false, false, Failure::Oversized, false),
        (1, false, false, Failure::InvalidWebEvidence, false),
    ] {
        let missed_selection = failure == Failure::NoSelection;
        let circled_note = matches!(failure, Failure::NoWriterSelection(_));
        let during_lookup = failure == Failure::SupersededDuringLookup;
        let drafted = match failure {
            Failure::DraftAfterGeneration { saved } => Some(saved),
            _ => None,
        };
        let after_generation = drafted.is_some() || failure == Failure::SupersededAfterGeneration;
        let superseded = during_lookup || after_generation || failure == Failure::Superseded;
        let canceled = failure == Failure::SessionLost;
        let expect_notice = !edit_prefix && !depart_during_question && !superseded && !canceled;
        let SharedReaderFixture {
            store,
            document,
            group_binding,
            storage,
            scope,
            path,
            ..
        } = shared_reader_fixture_with_handwriting(circled_note, missed_selection)?;
        if during_lookup {
            require_fixture_research(&store, &path, false)?;
        }
        let correction_heads = |store: &Store| -> Result<Vec<SelectionToken>> {
            let mut reads =
                SelectedReadBudget::new(64, MAX_ITEMS as u64, MAX_METADATA as u64, MAX_MEDIA);
            store
                .selected_scope_candidates(
                    scope.group,
                    &scope.binding_sha256,
                    Namespace::Handwriting,
                    &mut reads,
                )?
                .into_iter()
                .map(|scope| {
                    Ok(store
                        .selected_snapshot(&scope, MAX_ITEMS)?
                        .context("missing shared correction scope")?
                        .token)
                })
                .collect()
        };
        let original_corrections = if missed_selection {
            let heads = correction_heads(&store)?;
            assert_eq!(heads.len(), 1, "expected one seeded handwriting correction");
            heads
        } else {
            Vec::new()
        };
        let source = Uuid::new_v4();
        let reader = Arc::new(SelectedAdmission::new(store.clone(), scope.clone())?);
        let (policy, token) = ReaderPreferences::from_binding(
            store.clone(),
            path.clone(),
            &reader,
            Instant::now(),
            group_binding.clone(),
            |_| panic!("unexpected transport"),
        )?;
        assert_eq!(
            policy.writer_preferences().config().handwriting.enabled,
            missed_selection
        );
        let calls = Rc::new(Cell::new(0));
        let provider_calls = Rc::new(Cell::new(0));
        let opened = Arc::new(OnceLock::new());
        let notice = Rc::new(RefCell::new(None));
        let events = Rc::new(RefCell::new(Vec::new()));
        let fixture = crate::workflow::FirstAnswerFixture {
            writes: Default::default(),
            saved: Some(Default::default()),
            notice: expect_notice.then(|| notice.clone()),
            early_draft: None,
            depart_during_question,
            save_question_on_departure: false,
            progress_events: Some(events.clone()),
        };
        let mut submit_followup = superseded.then(|| {
            let reader = reader.clone();
            let reopen = policy.fixture_reopener();
            Box::new(move |target: Uuid, saved: &str| {
                let (policy, token) =
                    reopen(&reader).context("reopen shared Reader preferences")?;
                submit_during_handwritten_answer(
                    &reader,
                    &policy,
                    &token,
                    (document, target),
                    saved,
                    after_generation,
                    drafted,
                )
            }) as SubmitFollowup
        });
        let lookup = during_lookup.then(|| {
            // Submit only after the complete request arrives. Withholding the
            // response distinguishes cancellation from discarding a late answer.
            let page = opened.clone();
            let submit = submit_followup.take().unwrap();
            let peer = HeldSearchPeer::new(
                Default::default(),
                false,
                Some(Box::new(move || {
                    submit(*page.get().expect("Reader page absent"), SAVED_QUESTION)
                        .expect("Submit during the shared handwritten lookup");
                })),
            );
            let network = researched_fixture::Scope::new(Some(peer.endpoint.clone()), false);
            (peer, network, policy.deadline())
        });
        let result = crate::workflow::bound_writer_fixture_using(
            reader,
            policy,
            token,
            document,
            &[source],
            (true, None),
            Some(fixture.clone()),
            |observation| FailingReader {
                observation,
                events,
                opened: opened.clone(),
                calls: calls.clone(),
                fail_at,
                switch_page,
                edit_prefix,
                saved_scene: fixture.saved.as_ref().unwrap().clone(),
                failure,
                provider_calls: provider_calls.clone(),
                submit_followup,
            },
        );
        if let Some((mut peer, network, deadline)) = lookup {
            let observed = peer.finish()?;
            assert_eq!(network.constructions(), 1);
            // The peer fails before the transport timeout. Exclude expiry of
            // the parent request as another possible reason for closure.
            assert!(observed.closed_at < deadline);
            check_handwritten_lookup(&observed.request, "24 / 6", source)?;
        }
        let expected_calls = if during_lookup { 1 } else { fail_at.min(2) };
        assert_eq!(calls.get(), expected_calls);
        assert_eq!(
            provider_calls.get(),
            if failure == Failure::Local {
                expected_calls - 1
            } else {
                expected_calls
            }
        );
        let target = *opened
            .get()
            .context("conversation did not open before provider dispatch")?;
        let paths = store.paths.clone();
        drop(store);
        let store = Arc::new(Store::open(paths)?);
        let attempts = crate::workflow::resident_client::attempts(&store)?;
        let [attempt] = attempts.as_slice() else {
            panic!("expected one original insertion");
        };
        let snapshot = store.selected_snapshot(&scope, MAX_ITEMS)?.unwrap();
        let records =
            SelectedDomainProjection::from_snapshot(&snapshot)?.inspect(attempt.conversation)?;
        if circled_note {
            assert!(!records.iter().any(|r| matches!(r, Record::Export(_))));
        }
        let marks = records.iter().filter(|record| {
            matches!(
                record, Record::Receipt(receipt) if receipt.marked_question.is_some()
            )
        });
        assert_eq!(marks.count(), usize::from(fail_at > 1));
        if superseded {
            let turns: Vec<_> = records
                .iter()
                .filter_map(|record| match record {
                    Record::Turn(turn) => Some(turn),
                    _ => None,
                })
                .collect();
            let (question, followup, expected) = if after_generation {
                let [question, answer, followup] = turns.as_slice() else {
                    panic!("expected only the original exchange and queued Submit: {result:?}");
                };
                assert_eq!(answer.exchange, question.exchange);
                assert_eq!(answer.role, Role::Assistant);
                assert_eq!(answer.text.as_deref(), Some("About: arithmetic\n4"));
                assert_eq!(answer.outcome, Outcome::Generated);
                assert!(answer.completion.is_none());
                (question, followup, "double that")
            } else {
                let [question, followup] = turns.as_slice() else {
                    panic!("expected only the original question and clarification: {result:?}");
                };
                (question, followup, EARLY_CLARIFICATION)
            };
            for (turn, text) in [(question, "24 / 6"), (followup, expected)] {
                assert_eq!(turn.role, Role::User, "{result:?}");
                assert_eq!(turn.outcome, Outcome::Interpreted, "{result:?}");
                assert_eq!(turn.text.as_deref(), Some(text), "{result:?}");
            }
            assert_eq!(
                fixture.saved.as_ref().unwrap().borrow().concat(),
                SAVED_QUESTION
            );
            assert_eq!(
                fixture.writes.borrow().as_slice(),
                [FIRST_PAGE_HEADING, "About: arithmetic\nQ: 24 / 6\n"]
            );
            continue;
        }
        if depart_during_question {
            result.context("foreground loss discarded the accepted Reader question")?;
            let binding = records
                .iter()
                .find_map(|record| match record {
                    Record::Binding(binding) => Some(binding),
                    _ => None,
                })
                .context("original Reader binding absent")?;
            assert_eq!(binding.receipt.observed_page, target);
            let claim =
                crate::writer::stage(binding.receipt.operation, "resident-first-scene-output");
            assert!(store.selected_receipt(&scope, claim)?.is_some());
            let turns = records
                .iter()
                .filter_map(|record| match record {
                    Record::Turn(turn) => Some(turn),
                    _ => None,
                })
                .collect::<Vec<_>>();
            let [question, answer] = turns.as_slice() else {
                panic!("expected one retained Reader exchange");
            };
            assert_eq!(question.exchange, answer.exchange);
            assert_eq!(question.text.as_deref(), Some("24 / 6"));
            assert_eq!(question.outcome, Outcome::Interpreted);
            let mark = mark_for(&records, question.id)?;
            assert_eq!(mark["region"], json!([10, 10, 60, 30]));
            assert_eq!(mark["source"]["document"], json!(document));
            assert_eq!(mark["source"]["page"], json!(source));
            assert_eq!(mark["capture"]["record"], json!(question.sources[0]));
            assert_eq!(answer.text.as_deref(), Some("About: arithmetic\n4"));
            assert_eq!(answer.outcome, Outcome::Generated);
            assert!(answer.completion.is_none());
            assert_eq!(fixture.writes.borrow().as_slice(), [FIRST_PAGE_HEADING]);
            assert_eq!(
                fixture.saved.as_ref().unwrap().borrow().concat(),
                FIRST_PAGE_HEADING
            );
            continue;
        }
        let failed = result.expect_err("provider failure was treated as a successful Reader reply");
        let context = SelectedAdmission::new(store.clone(), scope.clone())?.context_range(
            &snapshot.token,
            attempt.conversation,
            None,
            &crate::conversation::ContextBudget {
                max_turns: 4,
                max_text_bytes: 512,
                provider_token_limit: Some(128),
            },
            |_| Ok(0),
        )?;
        let turns = records
            .iter()
            .filter_map(|record| match record {
                Record::Turn(turn) => Some(turn),
                _ => None,
            })
            .collect::<Vec<_>>();
        let [user, reply] = turns.as_slice() else {
            panic!(
                "expected one failed exchange, found {} turns: {failed:#}",
                turns.len()
            );
        };
        let outcome = if canceled {
            Outcome::Canceled
        } else {
            assert!(
                format!("{failed:#}").contains("admitted Reader request did not return a reply"),
                "{failed:#}"
            );
            Outcome::Failed
        };
        assert_eq!(user.exchange, reply.exchange);
        assert_eq!(user.role, Role::User);
        assert_eq!(reply.role, Role::Assistant);
        for turn in [user, reply] {
            assert_eq!(turn.mode, Mode::Reader);
            assert_eq!(turn.outcome, outcome);
            assert!(turn.completion.is_none());
        }
        assert!(
            context.turns.is_empty(),
            "failure leaked into provider history"
        );
        assert_eq!(user.text.as_deref(), (fail_at == 2).then_some("24 / 6"));
        let (reason, message) = match failure {
            Failure::SessionLost => (AttemptReason::Canceled, "This request was canceled."),
            Failure::NoSelection | Failure::NoWriterSelection(_) => (
                AttemptReason::NoSelection,
                "No usable source selection was found.",
            ),
            Failure::Superseded
            | Failure::SupersededAfterGeneration
            | Failure::DraftAfterGeneration { .. }
            | Failure::SupersededDuringLookup => {
                unreachable!("superseded answer was checked above")
            }
            Failure::Local
            | Failure::Unreadable(_)
            | Failure::Oversized
            | Failure::InvalidWebEvidence => (
                AttemptReason::RequestFailed,
                "This request could not be completed.",
            ),
            Failure::Provider => (
                AttemptReason::ProviderFailure,
                "The response service could not complete this request.",
            ),
        };
        assert_eq!(reply.text.as_deref(), Some(message));
        assert!(records
            .iter()
            .any(|record| matches!(record, Record::ResidentCapture(capture)
            if capture.turn == user.id && user.sources == [capture.id])));
        assert!(records
            .iter()
            .any(|record| matches!(record, Record::Binding(binding)
            if binding.receipt.observed_order == [source, target])));
        assert!(records
            .iter()
            .any(|record| matches!(record, Record::OutcomeFact(fact)
            if fact.turn == user.id && fact.reason == reason && fact.outcome == outcome)));
        let writes = fixture.writes.borrow();
        let question = "About: arithmetic\nQ: 24 / 6\n";
        if canceled {
            let expected = [FIRST_PAGE_HEADING, question];
            assert_eq!(writes.as_slice(), &expected[..fail_at]);
        } else if switch_page || edit_prefix {
            assert_eq!(writes.as_slice(), [FIRST_PAGE_HEADING, question]);
            if edit_prefix {
                assert_eq!(
                    fixture.saved.as_ref().unwrap().borrow().as_slice(),
                    ["User edited the question"]
                );
            }
        } else if fail_at == 1 {
            assert_eq!(
                writes.as_slice(),
                [FIRST_PAGE_HEADING.to_owned(), format!("A: {message}\n")]
            );
        } else {
            assert_eq!(
                writes.as_slice(),
                [
                    FIRST_PAGE_HEADING.to_owned(),
                    question.to_owned(),
                    format!("\nA: {message}\n")
                ]
            );
        }
        drop(writes);
        if expect_notice {
            let expected = if switch_page {
                format!("{FIRST_PAGE_HEADING}{question}")
            } else if fail_at == 1 {
                format!("{FIRST_PAGE_HEADING}A: {message}\n")
            } else {
                format!("{FIRST_PAGE_HEADING}{question}\nA: {message}\n")
            };
            assert_eq!(fixture.saved.as_ref().unwrap().borrow().concat(), expected);
            let (saved, revision) = notice
                .take()
                .context("confirmed selected notice did not arm Submit")?;
            check_shared_notice_followup(
                &store,
                &scope,
                (&path, group_binding),
                (saved, revision),
                (user, reply),
                &records,
                "",
            )?;
            if missed_selection {
                assert_eq!(correction_heads(&store)?, original_corrections);
            }
        }
        drop((store, storage));
    }
    Ok(())
}

#[cfg(all(target_os = "linux", feature = "installed-resident-output"))]
const EARLY_CLARIFICATION: &str = "I meant 30 divided by 6.";

#[cfg(all(target_os = "linux", feature = "installed-resident-output"))]
const SAVED_QUESTION: &str = "ReMarkableBuddies\n\nAbout: arithmetic\nQ: 24 / 6\n";

#[cfg(all(target_os = "linux", feature = "installed-resident-output"))]
fn submit_during_handwritten_answer(
    reader: &SelectedAdmission,
    policy: &ReaderPreferences,
    claim: &crate::storage::selection::SelectionToken,
    (document, page): (Uuid, Uuid),
    text: &str,
    after_generation: bool,
    drafted: Option<bool>,
) -> Result<()> {
    use crate::conversation::{
        selected_reader_output::first_reader_scene_operation,
        selected_reviewed_save::{
            submit_handwritten_successor, submit_native_after_writer, LiveHandwrittenQuestion,
            WriterDisplay, INSTALLED_SAVED_DRAFT,
        },
        Ledger, Mode, Outcome, Record, Role, SelectedBindingInspection, SelectedDomainProjection,
        SelectedReaderPublication, SelectedReaderText, SelectedReaderWrite, SourceObservation,
        Turn,
    };

    let store = reader.writer_store();
    let snapshot = store
        .selected_snapshot(reader.scope(), MAX_ITEMS)?
        .context("Missing handwritten question selection")?;
    assert_eq!(&snapshot.token, claim);
    let projection = SelectedDomainProjection::from_snapshot(&snapshot)?;
    let binding_id = Ledger::binding_id(document, page);
    let Some((_, Some(Record::Binding(binding)))) =
        projection.head(Namespace::Conversation, binding_id)
    else {
        anyhow::bail!("missing handwritten page binding");
    };
    let conversation = binding.conversation;
    let SelectedBindingInspection::HistoricalCandidate(opening) =
        reader.inspect_buddy_binding(claim, conversation, document, page)?
    else {
        anyhow::bail!("missing active handwritten page binding");
    };
    let interpreted = store
        .historical_predecessor_token(reader.scope(), first_reader_scene_operation(&opening))?
        .context("Missing interpreted question before the scene claim")?;
    let records = projection.inspect(conversation)?;
    let question = records
        .iter()
        .find_map(|record| match record {
            Record::Turn(turn) if turn.role == Role::User => Some(turn),
            _ => None,
        })
        .context("missing interpreted handwritten question")?;
    assert_eq!(question.text.as_deref(), Some("24 / 6"));
    let [capture] = question.sources.as_slice() else {
        anyhow::bail!("expected one source for the handwritten question");
    };
    assert_eq!(text, SAVED_QUESTION);
    let root = projection.current_reference(Namespace::Conversation, conversation)?;
    let user = projection.current_reference(Namespace::Conversation, question.id)?;
    let saved = SourceObservation {
        document,
        page,
        session: opening.receipt().source.session.clone(),
        visit: "fixture-open-page-visit".into(),
        content_revision: Some(digest(text.as_bytes())),
        order_revision: None,
        capability_revision: opening.receipt().source.capability_revision.clone(),
        evidence_procedure: "installed-quiet-fresh-scene-exact-readback-v1".into(),
    };
    let mut observed = SourceObservation {
        evidence_procedure: INSTALLED_SAVED_DRAFT.into(),
        ..saved.clone()
    };
    // Publish through the Reader store while the editor still shows only the
    // saved question. The listener's opening, claim and root stay unchanged.
    let (current, generated);
    let (binding, answer, followup) = if after_generation {
        let mut reads = policy.reads(ReaderPhase::Result)?;
        let SelectedReaderPublication::Published {
            publication,
            acknowledgment,
        } = reader.publish_resident_reader_text_joined(
            claim,
            SelectedReaderWrite {
                operation: Uuid::new_v4(),
                root: root.clone(),
                user: user.clone(),
                updated_ms: question.updated_ms,
                text: "About: arithmetic\n4".into(),
                kind: SelectedReaderText::Generate {
                    assistant: Uuid::new_v4(),
                },
            },
            &policy.gates(),
            &mut reads,
            |store, reads| policy.verify_locked(store, reader, claim, reads),
        )?
        else {
            anyhow::bail!("expected a newly generated handwritten answer");
        };
        let SelectedBindingInspection::HistoricalCandidate(candidate) =
            reader.inspect_buddy_binding(&publication.token, conversation, document, page)?
        else {
            anyhow::bail!("missing handwritten binding at generation");
        };
        current = candidate;
        generated = acknowledgment;
        (
            &current,
            Some((current.selection(), generated.as_ref())),
            "double that",
        )
    } else {
        (&opening, None, EARLY_CLARIFICATION)
    };
    let active = LiveHandwrittenQuestion {
        deadline: policy.deadline(),
        root: &root,
        user: &user,
        interpreted: &interpreted,
        claim,
        answer,
        opening: &opening,
        reused: false,
        saved: &saved,
    };
    let exchange = Uuid::new_v4();
    let make_user = |text: &str| Turn {
        id: writer::stage(exchange, "composer-user"),
        conversation,
        exchange,
        sequence: 0,
        role: Role::User,
        mode: Mode::Reader,
        outcome: Outcome::Interpreted,
        text: Some(text.into()),
        sources: vec![],
        correction_of: None,
        created_ms: question.updated_ms,
        updated_ms: question.updated_ms,
        completion: None,
    };
    let submit = |text: &str, observation: &SourceObservation, active| {
        submit_handwritten_successor(
            reader,
            policy,
            binding,
            observation,
            make_user(text),
            text,
            active,
        )
    };
    assert!(submit("save that note", &observed, active).is_err());
    observed.visit = "stale-fixture-visit".into();
    assert!(submit(followup, &observed, active).is_err());
    observed.visit.clone_from(&saved.visit);
    // The display claim cannot stand in for its predecessor.
    let wrong_predecessor = LiveHandwrittenQuestion {
        interpreted: claim,
        ..active
    };
    assert!(submit(followup, &observed, wrong_predecessor).is_err());
    if after_generation {
        let stale = LiveHandwrittenQuestion {
            claim: &interpreted,
            ..active
        };
        assert!(submit(followup, &observed, stale).is_err());
    }
    let reopened = if let Some(saved_draft) = drafted {
        let (_, generated) = answer.context("expected the published answer")?;
        let input = crate::workflow::SharedStockReader::check_shared_handwritten_draft(
            reader,
            policy,
            binding,
            generated,
            &observed,
            editor_selection(binding, &observed)?,
            (text, followup, saved_draft),
        )?;
        let latest = store
            .selected_snapshot(reader.scope(), MAX_ITEMS)?
            .unwrap()
            .token;
        assert_eq!(&latest == binding.selection(), saved_draft);
        Some(input)
    } else {
        None
    };
    let refreshed;
    let binding = if drafted == Some(false) {
        let (_, token) = policy.fixture_reopener()(reader)?;
        let SelectedBindingInspection::HistoricalCandidate(candidate) =
            reader.inspect_buddy_binding(&token, conversation, document, page)?
        else {
            anyhow::bail!("missing current binding after the refused write");
        };
        refreshed = candidate;
        &refreshed
    } else {
        binding
    };
    let send = || match &reopened {
        Some((visit, draft, revision)) => submit_native_after_writer(
            reader,
            policy,
            binding,
            visit,
            make_user(draft),
            draft,
            WriterDisplay::Notice(*revision),
        ),
        None => submit(followup, &observed, active),
    };
    let submitted = send().context("retain the follow-up")?;
    assert_eq!(submitted.user().text.as_deref(), Some(followup));
    assert!(submitted.user().sources.is_empty());
    assert!(send().is_err());
    let request = submitted.context(reader, policy, binding)?;
    assert!(request.context.handwritten.contains(&question.id));
    if let Some((_, answer)) = answer {
        assert_eq!(
            request.context.history(),
            [question.clone(), answer.written.clone()]
        );
    } else {
        assert!(request.context.history().contains(question));
    }
    assert_eq!(request.context.request(), submitted.user());
    assert_eq!(
        request
            .source
            .resident_captures
            .first()
            .map(|source| source.id),
        Some(*capture)
    );
    assert!(!request.images.attachments.is_empty());
    Ok(())
}

#[cfg(all(target_os = "linux", feature = "installed-resident-output"))]
const TYPED_CLARIFICATION: &str =
    "Actually, I meant the handwritten division on the original page.";

#[cfg(all(target_os = "linux", feature = "installed-resident-output"))]
fn check_shared_notice_followup(
    store: &Arc<Store>,
    scope: &SelectionScope,
    (path, group_binding): (&Path, Binding),
    (saved, revision): (crate::conversation::SourceObservation, Uuid),
    (original, notice): (&crate::conversation::Turn, &crate::conversation::Turn),
    records: &[crate::conversation::Record],
    previous: &str,
) -> Result<()> {
    use crate::conversation::{
        selected_reviewed_save::{submit_native_after_writer, WriterDisplay},
        Mode, Outcome, Record, Role, SelectedBindingInspection, SelectedDomainProjection, Turn,
    };

    const QUESTION: &str = TYPED_CLARIFICATION;

    let capture = records
        .iter()
        .find_map(|record| match record {
            Record::ResidentCapture(capture) if capture.turn == original.id => Some(capture),
            _ => None,
        })
        .context("missing original image from the failed recognition")?;
    let reader = SelectedAdmission::new(store.clone(), scope.clone())?;
    let open = || {
        ReaderPreferences::from_editor_binding(
            store.clone(),
            path.to_path_buf(),
            &reader,
            Instant::now(),
            group_binding.clone(),
            |_| panic!("clarification unexpectedly opened a transport"),
        )
    };
    let (policy, token) = open()?;
    let SelectedBindingInspection::HistoricalCandidate(binding) =
        reader.inspect_buddy_binding(&token, original.conversation, saved.document, saved.page)?
    else {
        anyhow::bail!("selected notice lost the original conversation binding");
    };
    assert_eq!(saved.evidence_procedure, "installed-saved-draft-v1");
    assert_eq!(saved.order_revision, None);
    let generated = notice.outcome == Outcome::Generated;
    let message = if generated {
        crate::conversation_feedback::SAVED_ANSWER_UNDISPLAYABLE
    } else {
        notice
            .text
            .as_deref()
            .context("missing handwritten notice")?
    };
    let body = match original.text.as_deref() {
        Some(text) if generated || original.outcome == Outcome::Failed => {
            format!("About: arithmetic\nQ: {text}\n\nA: {message}\n")
        }
        Some(text) => format!("Q: {text}\n\nA: {message}\n"),
        None => format!("A: {message}\n"),
    };
    let (returned, reopened) = crate::workflow::SharedStockReader::check_shared_notice_return(
        &reader,
        &binding,
        saved.clone(),
        &(body + previous),
        QUESTION,
    )?;
    assert_eq!(reopened, revision);
    // Exercise immediate Submit on the reused page and a fresh visit on the first page.
    let saved = if previous.is_empty() { returned } else { saved };
    let exchange = Uuid::new_v4();
    let user = Turn {
        id: writer::stage(exchange, "composer-user"),
        conversation: original.conversation,
        exchange,
        sequence: 0,
        role: Role::User,
        mode: Mode::Reader,
        outcome: Outcome::Interpreted,
        text: Some(QUESTION.into()),
        sources: vec![],
        correction_of: None,
        created_ms: notice.updated_ms,
        updated_ms: notice.updated_ms,
        completion: None,
    };
    assert!(submit_native_after_writer(
        &reader,
        &policy,
        &binding,
        &saved,
        user.clone(),
        QUESTION,
        WriterDisplay::Notice(Uuid::new_v4()),
    )
    .is_err());
    let submitted = submit_native_after_writer(
        &reader,
        &policy,
        &binding,
        &saved,
        user.clone(),
        QUESTION,
        WriterDisplay::Notice(revision),
    )?;
    assert_eq!(submitted.user().text.as_deref(), Some(QUESTION));
    assert!(submitted.user().sources.is_empty());
    assert!(submitted.user().correction_of.is_none());
    let request = submitted.context(&reader, &policy, &binding)?;
    assert_eq!(request.context.request(), submitted.user());
    if generated {
        let history = request.context.history();
        assert!(history.ends_with(&[original.clone(), notice.clone()]));
        assert!(request.context.handwritten.contains(&original.id));
    } else if !previous.is_empty() {
        let history = request.context.history();
        let interpreted = original.outcome == Outcome::Interpreted;
        assert_eq!(history.contains(original), interpreted);
        assert!(!history.contains(notice));
        assert_eq!(
            request.context.handwritten.contains(&original.id),
            interpreted
        );
        assert!(history
            .iter()
            .any(|turn| turn.text.as_deref() == Some("About: arithmetic\n4")));
    } else if original.outcome == Outcome::Interpreted {
        assert_eq!(request.context.history(), std::slice::from_ref(original));
        assert_eq!(request.context.handwritten, BTreeSet::from([original.id]));
    } else {
        assert!(request.context.history().is_empty());
        assert!(request.context.handwritten.is_empty());
    }
    assert_eq!(request.source.resident_captures, [capture.as_ref().clone()]);
    assert_eq!(
        request
            .source
            .bound_memory_document(capture.before.document),
        Some(capture.before.document)
    );
    let mut seen = BTreeSet::new();
    let expected_images: Vec<_> = capture
        .images
        .iter()
        .map(|image| &image.media.sha256)
        .filter(|hash| seen.insert(*hash))
        .collect();
    assert!(!expected_images.is_empty());
    let actual_images = request
        .images
        .attachments
        .iter()
        .map(|image| STANDARD.decode(image).map(|bytes| digest(&bytes)))
        .collect::<std::result::Result<Vec<_>, _>>()?;
    assert_eq!(actual_images.iter().collect::<Vec<_>>(), expected_images);

    let snapshot = store
        .selected_snapshot(scope, MAX_ITEMS)?
        .context("missing clarification")?;
    assert_eq!(&snapshot.token, submitted.token());
    let retained =
        SelectedDomainProjection::from_snapshot(&snapshot)?.inspect(original.conversation)?;
    let turns: Vec<_> = retained
        .iter()
        .filter_map(|record| match record {
            Record::Turn(turn) => Some(turn),
            _ => None,
        })
        .collect();
    let mut expected = records
        .iter()
        .filter_map(|record| match record {
            Record::Turn(turn) => Some(turn),
            _ => None,
        })
        .collect::<Vec<_>>();
    expected.push(submitted.user());
    assert_eq!(turns, expected);

    // Continue after an unreadable second capture. The model's answer to
    // the clarification is too long to type, but is still the latest reply.
    if original.outcome == Outcome::Failed && !previous.is_empty() {
        let (proof, _) = reused_editor(&binding, &saved)?;
        let (editor, claim) = crate::workflow::SharedStockReader::claim_editor(
            &reader, policy, *binding, submitted, &proof,
        )?;
        let full = "Division by six. ".repeat(40);
        let (saved, display, draft) = editor.check_saved_answer_notice(&claim, &full)?;
        let (policy, token) = open()?;
        let SelectedBindingInspection::HistoricalCandidate(current) = reader
            .inspect_buddy_binding(&token, original.conversation, saved.document, saved.page)?
        else {
            anyhow::bail!("saved-answer notice lost its binding");
        };
        let exchange = Uuid::new_v4();
        let followup = Turn {
            id: writer::stage(exchange, "composer-user"),
            exchange,
            text: Some(draft.clone()),
            ..user
        };
        let next = |display| {
            submit_native_after_writer(
                &reader,
                &policy,
                &current,
                &saved,
                followup.clone(),
                &draft,
                display,
            )
        };
        assert!(next(WriterDisplay::Notice(revision)).is_err());
        let next = next(display)?.context(&reader, &policy, &current)?;
        assert_eq!(next.source.resident_captures, [capture.as_ref().clone()]);
        let answer = next.context.history().last().context("no prior answer")?;
        assert_eq!(answer.exchange, editor.user().exchange);
        assert_eq!(answer.text.as_deref(), Some(full.as_str()));
        assert_eq!(answer.outcome, Outcome::Generated);
        assert!(answer.completion.is_none());
    }
    Ok(())
}

#[cfg(all(target_os = "linux", feature = "installed-resident-output"))]
#[test]
fn selected_stock_writer_saves_one_note_from_the_original_bound_page() -> Result<()> {
    use crate::conversation::{
        BindingAcquisition, BindingReceipt, Outcome, Record, Role, SelectedDomainProjection,
        SelectedWriterPublication, SourceObservation,
    };
    use crate::device::stock_reader::PROCEDURE;
    use crate::writer::selected::run_fresh_capture;
    use std::time::{SystemTime, UNIX_EPOCH};

    let fixture = WriterFixture::new(false);
    let store = &fixture.correction.a;
    let before = store.selected_snapshot(&fixture.scope, MAX_ITEMS)?.unwrap();
    let conversation = Uuid::new_v4();
    let document = fixture.correction.document;
    let source = Uuid::new_v4();
    let answer = Uuid::new_v4();
    let neighbor = Uuid::new_v4();
    let png = STOCK_INK_PNG.to_vec();
    let observation = SourceObservation {
        document,
        page: source,
        session: "fixture-stock-writer-session".into(),
        visit: "fixture-stock-writer-visit".into(),
        content_revision: Some(digest(STOCK_INK)),
        order_revision: Some(digest(&serde_json::to_vec(&[source, neighbor])?)),
        capability_revision: PROCEDURE.into(),
        evidence_procedure: PROCEDURE.into(),
    };
    let receipt = BindingReceipt {
        operation: Uuid::new_v4(),
        conversation,
        request_fingerprint: digest(b"stock Writer test"),
        adapter_fingerprint: PROCEDURE.into(),
        source: observation.clone(),
        intended_target: Some(answer),
        observed_document: document,
        observed_page: answer,
        expected_order: vec![source, neighbor],
        observed_order: vec![source, answer, neighbor],
        persisted_revision: "stock-writer-fixture".into(),
        observed_ms: 3,
        evidence_origin: PROCEDURE.into(),
        acquisition: BindingAcquisition::Inserted,
    };
    SelectedAdmission::with_gates(&[&fixture.writer], |store| {
        fixture.writer.publish_stock_first_page_locked(
            store,
            before,
            receipt,
            &[],
            &mut route::allowance(),
            &mut || Ok(()),
        )
    })?;
    use remarkable_open_sdk::{native_adapter::ReaderFacts, PageKey, Uuid as SdkUuid};
    let sdk = |id: Uuid| SdkUuid::parse(&id.to_string()).unwrap();
    let added_pages = (0..16).map(|_| Uuid::new_v4()).collect::<Vec<_>>();
    let grown = [source, answer]
        .into_iter()
        .chain(added_pages.iter().copied())
        .collect();
    let moved = added_pages.into_iter().chain([source, answer]).collect();
    let mut expected_notes = 0;
    for (order, page) in [(vec![source, answer, neighbor], 1), (grown, 1), (moved, 17)] {
        let facts = ReaderFacts::new(
            PageKey {
                document: sdk(document),
                page: sdk(source),
            },
            order.iter().copied().map(sdk).collect(),
        )
        .map_err(|error| anyhow::anyhow!("stock fixture facts: {error:?}"))?;
        let observation = SourceObservation {
            order_revision: Some(digest(&serde_json::to_vec(&order)?)),
            visit: Uuid::new_v4().to_string(),
            ..observation.clone()
        };
        let operation = Uuid::new_v4();
        let request = "Make a note from this page".to_owned();
        let (accepted, prepared) = SelectedAdmission::with_gates(&[&fixture.writer], |store| {
            let mut reads = route::allowance();
            let snapshot = store
                .selected_snapshot_with_budget(&fixture.scope, MAX_ITEMS, &mut reads)?
                .unwrap()
                .snapshot;
            let token = snapshot.token.clone();
            let verified = reads.usage().aggregates;
            let (binding, _, _) = fixture
                .writer
                .stock_successor_locked(store, &token, &snapshot, &facts, &mut reads)?
                .context("intact pair did not resolve to the original conversation")?;
            assert_eq!(
                reads.usage().aggregates,
                verified,
                "reopened an already verified notebook"
            );
            assert_eq!(binding.receipt().conversation, conversation);
            assert_eq!(binding.receipt().observed_page, answer);
            ResidentPrepared::new_stock_bound(
                store,
                &token,
                (&observation, png.clone()),
                &binding,
                operation,
                SystemTime::now()
                    .duration_since(UNIX_EPOCH)?
                    .as_millis()
                    .try_into()?,
                Some((request.clone(), order.clone())),
                &mut reads,
            )?
            .publish_locked(store, &token, &mut reads)
        })?;
        let selection = Selection {
            accepted,
            root: prepared.root,
            refine: None,
        };
        let mut input = WriterImageRequest {
            operation,
            request: request.clone(),
            image: SelectedWriterImage {
                source: prepared.capture,
                turn: prepared.user,
                ordinal: 0,
                page: page + 1,
            },
            guidance: None,
            model_profile: "fixture".into(),
        };
        let mut wrong_page = fixture.model(&input);
        assert!(run_fresh_capture(
            &fixture.writer,
            &selection,
            &input,
            &mut wrong_page,
            &fixture.policy(),
            None,
            &mut || false,
            &|| Ok(()),
        )
        .is_err());
        assert!(wrong_page.calls.is_empty());
        input.image.page = page;
        let mut model = fixture.model(&input);
        let report = run_fresh_capture(
            &fixture.writer,
            &selection,
            &input,
            &mut model,
            &fixture.policy(),
            None,
            &mut || false,
            &|| Ok(()),
        )?;
        let Some(SelectedWriterPublication::Published { acknowledgment, .. }) = report.publication
        else {
            anyhow::bail!("stock note was not published");
        };
        assert_eq!(acknowledgment.written.outcome, Outcome::Generated);
        assert_eq!(
            acknowledgment.written.text.as_deref(),
            Some("# Draft\n\nx = 7")
        );
        assert_eq!(model.calls.len(), 2);
        assert_eq!(model.calls[0], vec![STANDARD.encode(&png)]);
        let snapshot = store.selected_snapshot(&fixture.scope, MAX_ITEMS)?.unwrap();
        let records = SelectedDomainProjection::from_snapshot(&snapshot)?.inspect(conversation)?;
        expected_notes += 1;
        assert_eq!(
            records
                .iter()
                .filter(|record| matches!(record, Record::Turn(turn)
            if turn.role == Role::User && turn.text.as_deref() == Some(request.as_str())))
                .count(),
            expected_notes
        );
        assert!(records
            .iter()
            .any(|record| matches!(record, Record::Source(image)
            if image.observation == observation && image.image.sha256 == digest(&png)
                && image.stock_page_order.as_ref() == Some(&order))));
        assert!(records
            .iter()
            .all(|record| !matches!(record, Record::Export(_))));
    }
    Ok(())
}

#[cfg(all(target_os = "linux", feature = "installed-resident-output"))]
#[test]
fn selected_stock_writer_drafts_from_the_mask_and_keeps_the_original_turn() -> Result<()> {
    use crate::{
        conversation::{
            target::geometry::Geometry, BindingAcquisition, BindingReceipt, Mode, Outcome, Record,
            Role, SelectedDomainProjection, SelectedReaderText, SelectedReaderWrite,
            SelectedWriterPublication, SourceObservation,
        },
        device::stock_reader::PROCEDURE,
        workflow::selected_stock_note_fixture,
        writer::selected::{run_fresh_capture, run_fresh_stock_target, WriterTargetRequest},
    };
    use remarkable_open_sdk::{native_adapter::ReaderFacts, PageKey, Uuid as SdkUuid};

    #[derive(Default)]
    struct RegionalModel {
        images: Vec<String>,
        requests: Vec<Vec<String>>,
    }
    impl LLMEngine for RegionalModel {
        fn guarded_timeout(&self) -> Option<Duration> {
            Some(Duration::from_secs(1))
        }
        fn add_text_content(&mut self, _: &str) {}
        fn add_image_content(&mut self, image: &str) {
            self.images.push(image.into());
        }
        fn clear_content(&mut self) {
            self.images.clear();
        }
        fn execute(&mut self) -> Result<String> {
            panic!("unguarded stock Writer model call")
        }
        fn execute_with_handoff(
            &mut self,
            progress: &mut dyn FnMut() -> Result<()>,
            handoff: &mut ModelHandoff<'_>,
        ) -> Result<String> {
            progress()?;
            handoff(&mut || {
                self.requests.push(self.images.clone());
                Ok(())
            })?;
            Ok(match self.requests.len() {
                1 => {
                    json!({"pages":[{"page":1,"status":"transcribed","text":"x = 7"}]}).to_string()
                }
                2 => "# Draft\n\nx = 7".into(),
                _ => panic!("repeated stock Writer stage"),
            })
        }
    }

    let fixture = shared_reader_fixture_with_handwriting(true, true)?;
    let store = &fixture.store;
    let reader = SelectedAdmission::new(store.clone(), fixture.scope.clone())?;
    let before = store.selected_snapshot(&fixture.scope, MAX_ITEMS)?.unwrap();
    let (document, source, answer, conversation) = (
        fixture.document,
        Uuid::new_v4(),
        Uuid::new_v4(),
        Uuid::new_v4(),
    );
    let image = image::RgbImage::from_fn(1404, 1872, |x, _| {
        if x < 702 {
            image::Rgb([28, 28, 28])
        } else {
            image::Rgb([140, 140, 140])
        }
    });
    let mut bytes = std::io::Cursor::new(Vec::new());
    image.write_to(&mut bytes, image::ImageFormat::Png)?;
    let original = bytes.into_inner();
    let initial = SourceObservation {
        document,
        page: source,
        session: "stock-writer-test".into(),
        visit: "first-open".into(),
        content_revision: Some(digest(b"original scene")),
        order_revision: Some(digest(&serde_json::to_vec(&[source])?)),
        capability_revision: PROCEDURE.into(),
        evidence_procedure: PROCEDURE.into(),
    };
    SelectedAdmission::with_gates(&[&reader], |store| {
        reader.publish_stock_first_page_locked(
            store,
            before,
            BindingReceipt {
                operation: Uuid::new_v4(),
                conversation,
                request_fingerprint: digest(b"stock Writer circle"),
                adapter_fingerprint: PROCEDURE.into(),
                source: initial.clone(),
                intended_target: Some(answer),
                observed_document: document,
                observed_page: answer,
                expected_order: vec![source],
                observed_order: vec![source, answer],
                persisted_revision: "stock-writer-fixture".into(),
                observed_ms: 3,
                evidence_origin: PROCEDURE.into(),
                acquisition: BindingAcquisition::Inserted,
            },
            &[],
            &mut route::allowance(),
            &mut || Ok(()),
        )
    })?;
    let order = vec![source, answer];
    let sdk = |id: Uuid| SdkUuid::parse(&id.to_string()).unwrap();
    let facts = ReaderFacts::new(
        PageKey {
            document: sdk(document),
            page: sdk(source),
        },
        order.iter().copied().map(sdk).collect(),
    )
    .map_err(|error| anyhow::anyhow!("stock Writer fixture order: {error:?}"))?;
    let observation = SourceObservation {
        order_revision: Some(digest(&serde_json::to_vec(&order)?)),
        ..initial
    };
    let route = selected_stock_note_fixture(
        r#"{"intent":"writer-circled","request":"Make a note from inside the circle","target":{"subject":"Left concept","geometry":{"components":[[[100000,100000],[500000,100000],[500000,900000],[100000,900000]]]},"understanding":{"status":"interpreted"}}}"#,
    )?.context("stock Writer fixture draft was not routed")?;
    assert!(route.separate_export.is_none());
    let candidate = route.outline.context("stock Writer fixture circle")?;
    let masked =
        candidate
            .geometry
            .as_ref()
            .unwrap()
            .mask_png(&original, [1404, 1872], &mut || Ok(()))?;
    let masked_pixels = image::load_from_memory(&masked)?.into_rgb8();
    assert_eq!(masked_pixels.get_pixel(200, 200).0, [28; 3]);
    assert_eq!(masked_pixels.get_pixel(1000, 200).0, [255; 3]);
    let mut expected_users = Vec::new();
    for (index, circled) in [false, true, true].into_iter().enumerate() {
        let operation = Uuid::from_u128(0x00000000_0000_4000_8000_000000000512 + index as u128);
        let request = if circled {
            route.request.as_str()
        } else {
            "Make a note from this page"
        };
        let (mut policy, token) = ReaderPreferences::from_binding(
            store.clone(),
            fixture.path.clone(),
            &reader,
            Instant::now(),
            fixture.group_binding.clone(),
            |_| panic!("stock Writer opened transport"),
        )?;
        policy.start_model_wait()?;
        // Move to the capture deadline without deferring the test. The
        // response and original end-to-end windows are still available.
        policy.cap_fixture_windows(Duration::ZERO, Duration::from_secs(420));
        policy.finish_model_wait();
        assert!(policy.require_acquisition_time().is_err());
        policy.require_result_time()?;
        assert!(policy.writer_preferences().config().handwriting.enabled);
        let (accepted, draft, target) = SelectedAdmission::with_gates(&[&reader], |store| {
            let mut reads = route::allowance();
            let snapshot = store
                .selected_snapshot_with_budget(reader.scope(), MAX_ITEMS, &mut reads)?
                .context("missing stock Writer notebook")?
                .snapshot;
            let (binding, _, _) = reader
                .stock_successor_locked(store, &token, &snapshot, &facts, &mut reads)?
                .context("existing stock Writer circle binding absent")?;
            let observed_ms = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)?
                .as_millis()
                .try_into()?;
            let (accepted, prepared) = ResidentPrepared::new_stock_bound(
                store,
                &token,
                (&observation, original.clone()),
                &binding,
                operation,
                observed_ms,
                Some((request.into(), order.clone())),
                &mut reads,
            )?
            .publish_locked(store, &token, &mut reads)?;
            if !circled {
                return Ok((accepted, prepared, None));
            }
            let intent = SelectedReaderWrite {
                operation: writer::stage(operation, "target-interpretation"),
                root: prepared.root.clone(),
                user: prepared.user.clone(),
                updated_ms: observed_ms,
                text: request.into(),
                kind: SelectedReaderText::InterpretTarget {
                    candidate: candidate.clone(),
                },
            };
            reader
                .interpret_fresh_writer_locked(
                    store,
                    &accepted,
                    &prepared,
                    &intent,
                    &mut reads,
                    &mut || Ok(()),
                )
                .map(|(accepted, draft, target)| (accepted, draft, Some(target)))
        })?;
        let mut model = RegionalModel::default();
        let selection = Selection {
            accepted,
            root: draft.root,
            refine: None,
        };
        let masks_before = Geometry::mask_derivations_for_test();
        let result = if let Some(target) = target {
            let input = WriterTargetRequest {
                operation,
                request: request.into(),
                target,
                guidance: None,
                model_profile: "fixture".into(),
            };
            run_fresh_stock_target(
                &reader,
                &selection,
                (&input, &draft.user, false),
                &mut model,
                policy.writer_preferences(),
                None,
                &mut || false,
                &|| Ok(()),
            )?
        } else {
            let input = WriterImageRequest {
                operation,
                request: request.into(),
                guidance: None,
                model_profile: "fixture".into(),
                image: SelectedWriterImage {
                    source: draft.capture.clone(),
                    turn: draft.user.clone(),
                    ordinal: 0,
                    page: 1,
                },
            };
            run_fresh_capture(
                &reader,
                &selection,
                &input,
                &mut model,
                policy.writer_preferences(),
                None,
                &mut || false,
                &|| Ok(()),
            )?
        };
        let Some(SelectedWriterPublication::Published { acknowledgment, .. }) = result.publication
        else {
            anyhow::bail!(
                "stock regional Writer did not publish: {:?}",
                result.report.status
            )
        };
        let written = acknowledgment.written;
        assert_eq!(
            Geometry::mask_derivations_for_test() - masks_before,
            usize::from(circled),
            "derive one mask per circled request, including on the same source again"
        );
        assert_eq!(
            (written.conversation, written.exchange, &written.outcome),
            (conversation, operation, &Outcome::Generated)
        );
        let source_image = if circled { &masked } else { &original };
        assert_eq!(
            model.requests,
            [
                vec![STANDARD.encode(png()), STANDARD.encode(source_image)],
                vec![]
            ]
        );
        let display = crate::conversation_layout::writer_draft_text(
            written.text.as_deref().unwrap(),
            circled.then_some("About: Left concept"),
        )?;
        assert_eq!(display.contains("About: Left concept"), circled);
        assert!(display.contains("x = 7"));
        let snapshot = store.selected_snapshot(&fixture.scope, MAX_ITEMS)?.unwrap();
        let records = SelectedDomainProjection::from_snapshot(&snapshot)?.inspect(conversation)?;
        let user = writer::stage(operation, "user");
        assert_eq!(draft.user.record_id, user);
        let normalization =
            writer::selected::normalization_preparations(operation)[usize::from(circled)];
        // Normalization reserves a distinct textless Prepared turn for its
        // durable receipt. The original request is the only visible User turn.
        expected_users.extend([
            (user, operation, Outcome::Interpreted, Some(request), false),
            (
                writer::stage(normalization, "source-normalization"),
                normalization,
                Outcome::Prepared,
                None,
                true,
            ),
        ]);
        let users = records
            .iter()
            .filter_map(|record| match record {
                Record::Turn(turn) if turn.mode == Mode::Writer && turn.role == Role::User => {
                    Some((
                        turn.id,
                        turn.exchange,
                        turn.outcome.clone(),
                        turn.text.as_deref(),
                        turn.sources.is_empty(),
                    ))
                }
                _ => None,
            })
            .collect::<Vec<_>>();
        assert_eq!(users, expected_users);
        let turns: Vec<_> = records
            .iter()
            .filter_map(|record| match record {
                Record::Turn(t) => Some(t.clone()),
                _ => None,
            })
            .collect();
        assert_eq!(
            crate::conversation::receiving::handwritten_inputs(&turns, &records),
            expected_users
                .iter()
                .filter_map(|(id, _, _, request, _)| request.map(|_| *id))
                .collect::<BTreeSet<_>>()
        );
        let assistants = records
            .iter()
            .filter_map(|record| match record {
                Record::Turn(turn)
                    if turn.exchange == operation && turn.role == Role::Assistant =>
                {
                    Some(turn)
                }
                _ => None,
            })
            .collect::<Vec<_>>();
        assert_eq!(assistants, [&written]);
        assert!(records
            .iter()
            .any(|record| matches!(record, Record::Source(capture)
            if capture.turn == draft.user.record_id && capture.image.sha256 == digest(&original)
            && capture.stock_page_order.as_ref() == Some(&order))));
        assert_eq!(
            records
                .iter()
                .any(|record| matches!(record, Record::RegionSource(region)
            if region.turn == draft.user.record_id && region.derived.sha256 == digest(&masked))),
            circled
        );
        assert!(!records
            .iter()
            .any(|record| matches!(record, Record::Export(_))));
    }
    Ok(())
}
