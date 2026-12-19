//! Actual one-shot subprocesses over owned synthetic Stores; no tablet/provider.
use buddy::storage::{digest, sync::mode::SyncModeChoice, Envelope, Kind, Namespace, Store, Uuid};
use remarkable_reader_buddy as buddy;
use serde_json::{json, Value};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    io::Write,
    path::{Path, PathBuf},
    process::{Command, Output, Stdio},
    time::{Duration, Instant},
};
#[path = "support/archive_fixture.rs"]
mod fixture;
use fixture::Fixture;
fn record(store: &Store) -> Envelope {
    Envelope {
        envelope_version: 1,
        namespace: Namespace::Conversation,
        domain_schema_version: 1,
        record_id: Uuid::new_v4(),
        revision_id: Uuid::new_v4(),
        parents: BTreeSet::new(),
        operation_id: Uuid::new_v4(),
        actor_id: store.actor_id,
        kind: Kind::Value,
        payload: json!({"text":"PRIVATE_ARCHIVE_RECORD"}),
        media_descriptors: vec![],
    }
}
fn archive(source: &Fixture) -> PathBuf {
    let store = Store::open(source.paths()).unwrap();
    store.commit(vec![record(&store)], BTreeMap::new()).unwrap();
    let path = source.root.join("archive");
    store.export(&path).unwrap();
    path
}
fn command(target: &Fixture, operation: &str) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_reader-buddy"));
    command
        .env_clear()
        .current_dir(&target.root)
        .env("REMARKABLE_BUDDIES_CONFIG", target.root.join("config.json"))
        .env("OPENAI_API_KEY", "PRIVATE_ENV_SECRET")
        .env("OPENAI_BASE_URL", "http://127.0.0.1:1/PRIVATE_PROVIDER")
        .env("RUST_LOG", "trace")
        .args(["--restore-operation", operation, "--restore-input", "-"]);
    command
}
fn output(mut command: Command, input: &[u8]) -> Output {
    command
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child = command.spawn().unwrap();
    let mut pipe = child.stdin.take().unwrap();
    let input = input.to_vec();
    let writer = std::thread::spawn(move || pipe.write_all(&input));
    let deadline = Instant::now() + Duration::from_secs(15);
    while child.try_wait().unwrap().is_none() {
        if Instant::now() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            panic!("restore child exceeded caller deadline");
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    if let Err(e) = writer.join().unwrap() {
        assert_eq!(e.kind(), std::io::ErrorKind::BrokenPipe);
    }
    child.wait_with_output().unwrap()
}
fn run_bytes(target: &Fixture, operation: &str, input: &[u8]) -> Value {
    let out = output(command(target, operation), input);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(out.stderr.is_empty());
    assert!(out.stdout.len() <= buddy::restore_maintenance::MAX_IO && out.stdout.ends_with(b"\n"));
    assert!(!String::from_utf8_lossy(&out.stdout).contains("PRIVATE_"));
    let value: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(value.as_object().unwrap().len(), 7);
    assert_eq!(value["runtime_activation"], "unverified");
    value
}
fn run(target: &Fixture, operation: &str, input: &Value) -> Value {
    run_bytes(target, operation, &serde_json::to_vec(input).unwrap())
}
fn prepare(target: &Fixture, source: &Path) -> Value {
    let p = run(
        target,
        "prepare",
        &json!({"restore_version":1,"operation":Uuid::new_v4(),"source":source}),
    );
    assert_eq!(p["outcome"], "prepared", "{p}");
    json!({"source":source,"intent":p["data"]["intent"]})
}
#[test]
fn actual_notebook_restore_selectors_keep_media_identity_and_legacy_refusal() {
    let target = Fixture::new();
    let store = Store::prepare_notebook(target.paths()).unwrap();
    let media = b"notebook restore owned media".to_vec();
    let hash = digest(&media);
    let mut envelope = record(&store);
    let revision = envelope.revision_id;
    envelope.media_descriptors.push(buddy::storage::Media {
        sha256: hash.clone(),
        bytes: media.len() as u64,
        media_type: "application/octet-stream".into(),
    });
    store
        .commit(
            vec![envelope],
            BTreeMap::from([(hash.clone(), media.clone())]),
        )
        .unwrap();
    let archive = target.root.join("notebook-archive");
    store.export_notebook_backup(&archive).unwrap();
    drop(store);
    let before = fs::read(target.paths().data.join("CURRENT")).unwrap();
    let prepared = run(
        &target,
        "prepare-notebook",
        &json!({"restore_version":2,"operation":Uuid::new_v4(),"source":archive}),
    );
    assert_eq!(prepared["outcome"], "prepared", "{prepared}");
    assert_eq!(prepared["report_version"], 2);
    let body = json!({"source":archive,"intent":prepared["data"]["intent"]});
    assert_eq!(run(&target, "apply", &body)["status"], "unsupported");
    assert_eq!(
        fs::read(target.paths().data.join("CURRENT")).unwrap(),
        before
    );
    let applied = run(&target, "apply-notebook", &body);
    assert_eq!(applied["outcome"], "restored", "{applied}");
    let desired = fs::read(target.paths().data.join("CURRENT")).unwrap();
    assert_ne!(desired, before);
    // Status has no source-archive dependency and never resubmits Apply.
    fs::rename(&archive, target.root.join("held-archive")).unwrap();
    let mut wrong_protocol = body.clone();
    wrong_protocol["intent"]["restore_version"] = json!(3);
    assert_eq!(
        run(&target, "status-replacement", &wrong_protocol)["outcome"],
        "unresolved"
    );
    assert_eq!(
        run(&target, "status-notebook", &body)["outcome"],
        "desired-generation-observed"
    );
    assert_ne!(run(&target, "apply-notebook", &body)["outcome"], "restored");
    assert_eq!(
        fs::read(target.paths().data.join("CURRENT")).unwrap(),
        desired
    );
    let generation: String = serde_json::from_slice(&desired).unwrap();
    assert_eq!(
        fs::read(
            target
                .paths()
                .data
                .join("generations")
                .join(generation)
                .join("objects")
                .join(hash)
        )
        .unwrap(),
        media
    );
    let reopened = Store::prepare_notebook(target.paths()).unwrap();
    assert!(reopened
        .snapshot_revisions_matching(&[Namespace::Conversation], 32, |_| true)
        .unwrap()
        .iter()
        .any(|record| record.revision_id == revision));
}

#[test]
fn replacement_restore_cli_keeps_original_history_under_a_new_local_actor() {
    use buddy::conversation::{ImageUse, Ledger, Mode, Outcome, Role, SourceObservation, Turn};
    use buddy::storage::{Media, ObjectRef};
    use std::{io::Cursor, sync::Arc};

    let source = Fixture::new();
    let config = buddy::config::Config {
        paths: source.paths(),
        ..Default::default()
    };
    let source_store = buddy::reader_runtime::ordinary_store(&config, None)
        .map_err(|report| report.into_ordinary_startup_error())
        .unwrap();
    let source_actor = source_store.actor_id;
    let ledger = Ledger::new(source_store.clone());
    let conversation = Uuid::new_v4();
    ledger.create(conversation, Uuid::new_v4(), 1).unwrap();
    let turn = |text: &str, sources: Vec<Uuid>, time| Turn {
        id: Uuid::new_v4(),
        conversation,
        exchange: Uuid::new_v4(),
        sequence: 0,
        role: Role::User,
        mode: Mode::Reader,
        outcome: Outcome::Interpreted,
        text: Some(text.into()),
        sources,
        correction_of: None,
        created_ms: time,
        updated_ms: time,
        completion: None,
    };
    let mut png = Cursor::new(Vec::new());
    image::DynamicImage::new_luma8(2, 2)
        .write_to(&mut png, image::ImageFormat::Png)
        .unwrap();
    let png = png.into_inner();
    let evidence = ObjectRef {
        sha256: digest(&png),
        bytes: png.len() as u64,
    };
    let media = Media {
        sha256: evidence.sha256.clone(),
        bytes: evidence.bytes,
        media_type: "image/png".into(),
    };
    ledger.stage_image(&media, png.as_slice()).unwrap();
    let source_id = Uuid::new_v4();
    let first = turn("Explain this equation.", vec![source_id], 2);
    let first_id = first.id;
    let image = ImageUse {
        id: source_id,
        conversation,
        turn: first_id,
        image: media,
        observation: SourceObservation {
            document: Uuid::new_v4(),
            page: Uuid::new_v4(),
            session: "synthetic".into(),
            visit: "synthetic".into(),
            content_revision: None,
            order_revision: None,
            capability_revision: "synthetic".into(),
            evidence_procedure: "fixture".into(),
        },
        stock_page_order: None,
        width: 2,
        height: 2,
        purpose: "overview".into(),
        ordinal: 0,
        parent: None,
        parent_dimensions: None,
        crop: None,
        transform: [0.5, 0., 0., 0.5, 0., 0.],
        target: None,
        captured_ms: 2,
    };
    ledger
        .append(
            Uuid::new_v4(),
            ledger
                .expected(Namespace::Conversation, conversation)
                .unwrap(),
            first,
            vec![image],
        )
        .unwrap();
    let original = source_store
        .value(Namespace::Conversation, first_id)
        .unwrap()
        .unwrap();
    assert_eq!(original.actor_id, source_actor);
    let history = ledger.inspect(conversation, false).unwrap();
    drop(ledger);
    let archive = source.root.join("notebook-data");
    let exported = source_store.export_notebook_backup(&archive).unwrap();
    assert_eq!(exported.format, 6);
    assert!(exported.complete_media && !exported.configuration_included);
    drop(source_store);

    // Exercise a backup from a build that embedded the other Git line ending.
    let contract = include_str!("../src/storage/contract-v5.json");
    let other_checkout = if contract.contains("\r\n") {
        contract.replace("\r\n", "\n")
    } else {
        contract.replace('\n', "\r\n")
    };
    assert_ne!(other_checkout, contract);
    let marker = archive.join("backup.json");
    let mut backup: Value = serde_json::from_slice(&fs::read(&marker).unwrap()).unwrap();
    let fingerprint = &mut backup["target_feature"]["feature"]["contract_sha256"];
    assert_eq!(*fingerprint, json!(digest(contract.as_bytes())));
    *fingerprint = json!(digest(other_checkout.as_bytes()));
    let marker_bytes = serde_json::to_vec(&backup).unwrap();
    fs::write(&marker, &marker_bytes).unwrap();

    let request = json!({"restore_version":3,"operation":Uuid::new_v4(),"source":archive});
    let target = Fixture::new();
    let target_store = Store::open(target.paths()).unwrap();
    let actor = target_store.actor_id;
    assert_ne!(actor, source_actor);
    assert!(target_store.manifests().unwrap().is_empty());
    assert_eq!(
        run(&target, "prepare-replacement", &request)["status"],
        "busy"
    );
    drop(target_store);
    let before = target.inventory();
    let prepared = run(&target, "prepare-replacement", &request);
    assert_eq!(prepared["outcome"], "prepared", "{prepared}");
    assert_eq!(prepared["report_version"], 3);
    let intent = &prepared["data"]["intent"];
    assert_eq!(intent["restore_version"], 3);
    assert_eq!(intent["actor"], json!(actor));
    assert_eq!(intent["operation"], request["operation"]);
    let body = json!({"source":archive,"intent":intent});
    let mut wrong_actor = body.clone();
    wrong_actor["intent"]["actor"] = json!(source_actor);
    assert_eq!(
        run(&target, "status-replacement", &wrong_actor)["status"],
        "conflict"
    );
    assert_eq!(
        run(&target, "apply-notebook", &body)["status"],
        "unsupported"
    );
    assert_eq!(
        run(&target, "status-replacement", &body)["outcome"],
        "unresolved"
    );
    assert_eq!(target.inventory(), before);

    let applied = run(&target, "apply-replacement", &body);
    assert_eq!(applied["outcome"], "restored", "{applied}");
    assert_eq!(applied["report_version"], 3);
    assert_eq!(applied["disk_readback_verified"], true);
    assert_eq!(applied["data"]["configuration_applied"], false);
    assert_eq!(fs::read(&marker).unwrap(), marker_bytes);
    let held = source.root.join("held-notebook-data");
    fs::rename(&archive, &held).unwrap();
    let applied_inventory = target.inventory();
    let observed = run(&target, "status-replacement", &body);
    assert_eq!(
        observed["outcome"], "desired-generation-observed",
        "{observed}"
    );
    assert_eq!(observed["report_version"], 3);
    let mut wrong_protocol = body.clone();
    wrong_protocol["intent"]["restore_version"] = json!(2);
    assert_eq!(
        run(&target, "status-notebook", &wrong_protocol)["outcome"],
        "unresolved"
    );
    assert_eq!(target.inventory(), applied_inventory);
    fs::rename(&held, &archive).unwrap();
    assert_ne!(
        run(&target, "apply-replacement", &body)["outcome"],
        "restored"
    );
    assert_eq!(target.inventory(), applied_inventory);

    let reopened = Arc::new(Store::open(target.paths()).unwrap());
    assert_eq!(reopened.actor_id, actor);
    assert!(reopened.value(Namespace::Conversation, first_id).unwrap() == Some(original));
    assert_eq!(reopened.read_object(&evidence).unwrap(), png);
    let ledger = Ledger::new(reopened.clone());
    assert_eq!(ledger.inspect(conversation, false).unwrap(), history);
    let next = turn("Show the next step.", vec![], 3);
    let next_id = next.id;
    ledger
        .append(
            Uuid::new_v4(),
            ledger
                .expected(Namespace::Conversation, conversation)
                .unwrap(),
            next,
            vec![],
        )
        .unwrap();
    let next = reopened
        .value(Namespace::Conversation, next_id)
        .unwrap()
        .unwrap();
    assert_eq!(next.actor_id, actor);
    drop(ledger);
    drop(reopened);
    let reopened = Store::open(target.paths()).unwrap();
    assert!(reopened.value(Namespace::Conversation, next_id).unwrap() == Some(next));
    let second = target.root.join("second-notebook-data");
    let exported = reopened.export_notebook_backup(&second).unwrap();
    assert_eq!(exported.format, 6);
    assert!(exported.complete_media && !exported.configuration_included);
    assert_eq!(Store::inspect_notebook_backup(&second).unwrap(), exported);
    assert_eq!(
        fs::read(second.join("objects").join(&evidence.sha256)).unwrap(),
        png
    );
    drop(reopened);

    let assert_refused = |fixture: &Fixture| {
        let inventory = fixture.inventory();
        let refused = run(fixture, "prepare-replacement", &request);
        assert_eq!(refused["report_version"], 3);
        assert_eq!(refused["outcome"], "not-dispatched", "{refused}");
        assert!(refused["data"].is_null());
        assert_eq!(fixture.inventory(), inventory);
    };
    assert_refused(&target);
    let shared = Fixture::new();
    let store = Store::open(shared.paths()).unwrap();
    store
        .set_sync_mode(
            &store.sync_mode_snapshot().unwrap().token,
            Uuid::new_v4(),
            SyncModeChoice::SharedGroup {
                group: Uuid::new_v4(),
                binding_sha256: digest(b"fixture binding"),
                root_id: "fixture-root".into(),
            },
        )
        .unwrap();
    drop(store);
    assert_refused(&shared);
    assert_refused(&Fixture::new());

    let notebook = Fixture::new();
    drop(Store::prepare_notebook(notebook.paths()).unwrap());
    let before = notebook.inventory();
    let preview = run(&notebook, "prepare-replacement", &request);
    assert_eq!(preview["outcome"], "prepared", "{preview}");
    assert_eq!(notebook.inventory(), before);
}

#[test]
fn actual_restore_additive_readback_source_config_privacy_and_archive_absent_status() {
    let source = Fixture::new();
    let path = archive(&source);
    let source_before = fs::read(path.join("backup.json")).unwrap();
    for local in [false, true] {
        let target = Fixture::new();
        let store = Store::open(target.paths()).unwrap();
        let existing = record(&store);
        store
            .commit(vec![existing.clone()], BTreeMap::new())
            .unwrap();
        if local {
            store
                .set_sync_mode(
                    &store.sync_mode_snapshot().unwrap().token,
                    Uuid::new_v4(),
                    SyncModeChoice::LocalOnly,
                )
                .unwrap();
        }
        fs::write(target.paths().cache.join("keep"), b"PRIVATE_CACHE").unwrap();
        fs::write(
            target.paths().credentials.join("keep"),
            b"PRIVATE_CREDENTIAL",
        )
        .unwrap();
        fs::write(target.root.join("original.pdf"), b"PRIVATE_NATIVE_DOCUMENT").unwrap();
        let old: Uuid =
            serde_json::from_slice(&fs::read(target.paths().data.join("CURRENT")).unwrap())
                .unwrap();
        let config = fs::read(target.root.join("config.json")).unwrap();
        let before = target.inventory();
        drop(store);
        let intent = prepare(&target, &path);
        assert_eq!(target.inventory(), before);
        assert_eq!(run(&target, "status", &intent)["outcome"], "unresolved");
        let applied = run(&target, "apply", &intent);
        assert_eq!(applied["outcome"], "restored");
        assert_eq!(applied["disk_readback_verified"], true);
        assert_eq!(applied["data"]["configuration_applied"], false);
        assert_eq!(
            run(&target, "status", &intent)["outcome"],
            "desired-generation-observed"
        );
        assert_eq!(run(&target, "apply", &intent)["status"], "conflict");
        let after = target.inventory();
        for (name, bytes) in before {
            if name.file_name().unwrap() != "CURRENT" {
                // The shared fixture represents store.lock by its length, so
                // compare the same normalized inventory on both sides.
                assert_eq!(after.get(&name), Some(&bytes));
            }
        }
        assert!(target
            .paths()
            .data
            .join("generations")
            .join(old.to_string())
            .exists());
        assert_eq!(fs::read(target.root.join("config.json")).unwrap(), config);
        assert_eq!(
            fs::read(target.root.join("original.pdf")).unwrap(),
            b"PRIVATE_NATIVE_DOCUMENT"
        );
        let store = Store::open_existing(target.paths()).unwrap();
        assert_eq!(
            store
                .heads(existing.namespace, existing.record_id)
                .unwrap()
                .len(),
            1
        );
        drop(store);
    }
    assert_eq!(fs::read(path.join("backup.json")).unwrap(), source_before);
    let target = Fixture::new();
    drop(Store::open(target.paths()).unwrap());
    let intent = prepare(&target, &path);
    assert_eq!(run(&target, "apply", &intent)["outcome"], "restored");
    assert_eq!(path.parent(), Some(source.root.as_path()));
    fs::remove_dir_all(&path).unwrap();
    assert_eq!(
        run(&target, "status", &intent)["outcome"],
        "desired-generation-observed"
    );
    assert_eq!(run(&target, "apply", &intent)["outcome"], "not-dispatched");
}
#[test]
fn actual_restore_original_history_source_config_and_target_directory_conditions() {
    let source = Fixture::new();
    let path = archive(&source);
    let target = Fixture::new();
    drop(Store::open(target.paths()).unwrap());
    let intent = prepare(&target, &path);
    let store = Store::open_existing(target.paths()).unwrap();
    store.commit(vec![record(&store)], BTreeMap::new()).unwrap();
    drop(store);
    let before = target.inventory();
    assert_eq!(run(&target, "apply", &intent)["status"], "conflict");
    assert_eq!(target.inventory(), before);
    let intent = prepare(&target, &path);
    let root = target
        .paths()
        .data
        .join("generations")
        .join(intent["intent"]["target_generation"].as_str().unwrap());
    fs::create_dir(&root).unwrap();
    fs::write(root.join("keep"), b"retained stage").unwrap();
    let before = target.inventory();
    assert_eq!(run(&target, "apply", &intent)["status"], "conflict");
    assert_eq!(target.inventory(), before);
    let intent = prepare(&target, &path);
    let mut original = fs::read(path.join("backup.json")).unwrap();
    original.push(b' ');
    fs::write(path.join("backup.json"), &original).unwrap();
    let before = target.inventory();
    assert_eq!(run(&target, "apply", &intent)["status"], "conflict");
    assert_eq!(target.inventory(), before);
    let intent = prepare(&target, &path);
    let config_path = target.root.join("config.json");
    let mut config = fs::read(&config_path).unwrap();
    config.push(b' ');
    fs::write(&config_path, &config).unwrap();
    assert_eq!(run(&target, "apply", &intent)["status"], "conflict");
    assert_eq!(run(&target, "status", &intent)["status"], "conflict");
}
#[test]
fn actual_restore_busy_uninitialized_selected_and_nonlocal_modes_never_mutate() {
    let source = Fixture::new();
    let path = archive(&source);
    let request = json!({"restore_version":1,"operation":Uuid::new_v4(),"source":path});
    let target = Fixture::new();
    assert_eq!(run(&target, "prepare", &request)["status"], "unavailable");
    assert!(!target.paths().data.exists());
    let store = Store::open(target.paths()).unwrap();
    let before = target.inventory();
    assert_eq!(run(&target, "prepare", &request)["status"], "busy");
    assert_eq!(target.inventory(), before);
    drop(store);
    for choice in [
        SyncModeChoice::IsolatedBackup {
            binding_sha256: digest(b"binding"),
        },
        SyncModeChoice::SharedGroup {
            group: Uuid::new_v4(),
            binding_sha256: digest(b"binding"),
            root_id: "fixture-root".into(),
        },
    ] {
        let target = Fixture::new();
        let store = Store::open(target.paths()).unwrap();
        store
            .set_sync_mode(
                &store.sync_mode_snapshot().unwrap().token,
                Uuid::new_v4(),
                choice,
            )
            .unwrap();
        drop(store);
        let before = target.inventory();
        assert_eq!(run(&target, "prepare", &request)["status"], "unsupported");
        assert_eq!(target.inventory(), before);
    }
    let selected = Fixture::new();
    let (store, _) = selected.selected(false);
    drop(store);
    let before = selected.inventory();
    assert_eq!(run(&selected, "prepare", &request)["status"], "unsupported");
    assert_eq!(selected.inventory(), before);
    let selected_source = Fixture::new();
    let (store, _) = selected_source.selected(false);
    let selected_path = selected_source.root.join("selected-archive");
    store.export_selected(&selected_path).unwrap();
    drop(store);
    let before = target.inventory();
    assert_eq!(
        run(
            &target,
            "prepare",
            &json!({"restore_version":1,"operation":Uuid::new_v4(),"source":selected_path})
        )["status"],
        "unsupported"
    );
    assert_eq!(target.inventory(), before);
}
#[test]
fn actual_restore_strict_shapes_nullable_presence_caps_and_cli_inventory() {
    let source = Fixture::new();
    let path = archive(&source);
    let target = Fixture::new();
    drop(Store::open(target.paths()).unwrap());
    let intent = prepare(&target, &path);
    let before = target.inventory();
    let mut missing = intent.clone();
    missing["intent"]
        .as_object_mut()
        .unwrap()
        .remove("staged_configuration_sha256");
    for raw in [
        b"[]".to_vec(),
        b"{\"source\":\"x\",\"intent\":[]}".to_vec(),
        serde_json::to_vec(&missing).unwrap(),
        vec![b' '; buddy::restore_maintenance::MAX_IO + 1],
        b"{} {}".to_vec(),
        b"{\"intent\":{},\"intent\":{}}".to_vec(),
    ] {
        assert_eq!(run_bytes(&target, "apply", &raw)["status"], "invalid-input");
        assert_eq!(target.inventory(), before);
    }
    for extra in [
        vec!["--api-key", "PRIVATE_ARGUMENT_SECRET"],
        vec!["--simulate", "scenario"],
        vec!["--configuration-operation", "inspect"],
        vec!["--basic-settings-operation", "inspect"],
        vec!["--archive-operation", "inspect", "--archive-input", "-"],
        vec!["--log-level", "trace"],
    ] {
        let mut cmd = command(&target, "prepare");
        cmd.args(extra);
        let out = output(cmd, b"{}");
        assert!(!out.status.success());
        assert!(!String::from_utf8_lossy(&out.stderr).contains("PRIVATE_ARGUMENT_SECRET"));
        assert_eq!(target.inventory(), before);
    }
    let mut wrong = Command::new(env!("CARGO_BIN_EXE_reader-buddy"));
    wrong.env_clear().args(["--restore-operation", "prepare"]);
    assert!(!output(wrong, b"{}").status.success());
    let mut wrong = Command::new(env!("CARGO_BIN_EXE_reader-buddy"));
    wrong
        .env_clear()
        .env("REMARKABLE_BUDDIES_CONFIG", target.root.join("config.json"))
        .args(["--restore-operation", "prepare", "--restore-input"])
        .arg(target.root.join("does-not-exist"));
    let out = output(wrong, b"{}");
    assert!(out.status.success());
    assert_eq!(
        serde_json::from_slice::<Value>(&out.stdout).unwrap()["status"],
        "invalid-input"
    );
    assert_eq!(target.inventory(), before);
}

#[cfg(windows)]
#[test]
fn actual_restore_windows_case_alias_inside_owned_root_is_refused() {
    let source = Fixture::new();
    drop(Store::open(source.paths()).unwrap());
    let source_store = Store::open_existing(source.paths()).unwrap();
    source_store
        .commit(vec![record(&source_store)], BTreeMap::new())
        .unwrap();
    let target = Fixture::new();
    drop(Store::open(target.paths()).unwrap());
    let inside = target.paths().data.join("inside-archive");
    source_store.export(&inside).unwrap();
    drop(source_store);
    let alias = PathBuf::from(
        inside
            .to_str()
            .unwrap()
            .chars()
            .map(|c| {
                if c.is_ascii_uppercase() {
                    c.to_ascii_lowercase()
                } else {
                    c.to_ascii_uppercase()
                }
            })
            .collect::<String>(),
    );
    assert_eq!(
        fs::read(alias.join("backup.json")).unwrap(),
        fs::read(inside.join("backup.json")).unwrap()
    );
    let before = target.inventory();
    for path in [&inside, &alias] {
        let report = run(
            &target,
            "prepare",
            &json!({"restore_version":1,"operation":Uuid::new_v4(),"source":path}),
        );
        assert_eq!(report["status"], "invalid-input");
        assert_eq!(report["outcome"], "not-dispatched");
        assert_eq!(target.inventory(), before);
    }
}
