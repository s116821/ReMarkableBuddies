use super::*;
use crate::{
    archive_maintenance as archive,
    config::Config,
    conversation::{target_source::tests::populate, Ledger},
    mode_maintenance::{self, Operation as ModeOp},
    reader_runtime, restore_maintenance as restore,
    storage::drive::shared_fixture::CLIENT_ID,
};
use std::os::fd::AsRawFd;
use std::os::unix::fs::PermissionsExt;

fn install(fixture: &Fixture, wire: &Wire) -> String {
    let credentials = fixture.paths().credentials;
    let grant = wire.install_grant(credentials.join("drive.json"), Uuid::new_v4());
    files::atomic_json(
        &credentials.join("drive-client.json"),
        &json!({"schema":1,"type":"google-desktop","clientId":CLIENT_ID}),
    )
    .unwrap();
    grant
}

fn use_mode(store: &Store, choice: mode::SyncModeChoice) -> mode::SyncModeSnapshot {
    let before = store.sync_mode_snapshot().unwrap();
    store
        .set_sync_mode(&before.token, Uuid::new_v4(), choice)
        .unwrap();
    store.sync_mode_snapshot().unwrap()
}

#[test]
fn recovery_discovery_distinguishes_signed_out_from_an_unavailable_grant() {
    let target = Fixture::new();
    let wire = Wire::new();
    let store = target.open();
    let mode = use_mode(&store, mode::SyncModeChoice::LocalOnly);
    install(&target, &wire);
    let credentials = store.paths.credentials.clone();
    let grant = credentials.join("drive.json");
    let valid_grant = fs::read(&grant).unwrap();
    drop(store);
    fs::remove_file(&grant).unwrap();
    let request = serde_json::to_vec(&json!({
        "control_version":1, "operation":Uuid::new_v4(), "expected_mode":mode.token,
        "budget_ms":10_000, "action":"discover", "recovery":{},
    }))
    .unwrap();
    let discover = || {
        let file = target.root.join("wired-output");
        let mut output = fs::File::create(&file).unwrap();
        mode_maintenance::write_backup_cli_with(
            ModeOp::ReadIsolatedBackup,
            Some(Path::new("-")),
            Some(target.root.join("config.json")),
            &mut request.as_slice(),
            &mut output,
            true,
            |store, config| wire.reopen_registered(store, config, CLIENT_ID),
        )
        .unwrap();
        serde_json::from_slice::<Value>(&fs::read(file).unwrap()).unwrap()
    };
    let signed_out = discover();
    assert_eq!(signed_out["status"], "unavailable");
    assert_eq!(
        signed_out["isolated_backup_read"]["outcome"],
        "authorization-required"
    );
    assert!(!grant.exists());

    let assert_unavailable = || {
        let report = discover();
        assert_eq!(report["status"], "unavailable");
        assert!(report.get("isolated_backup_read").is_none(), "{report}");
    };
    files::atomic(&grant, b"malformed grant").unwrap();
    assert_unavailable();
    files::atomic(&grant, &valid_grant).unwrap();
    fs::set_permissions(&grant, fs::Permissions::from_mode(0o644)).unwrap();
    assert_unavailable();
    fs::remove_file(&grant).unwrap();
    fs::set_permissions(&credentials, fs::Permissions::from_mode(0o755)).unwrap();
    assert_unavailable();
    fs::set_permissions(&credentials, fs::Permissions::from_mode(0o700)).unwrap();
    fs::remove_file(credentials.join("owner.json")).unwrap();
    assert_unavailable();
    assert!(wire.requests().is_empty());
}

#[test]
fn replacement_cloud_recovery_uses_its_own_grant_after_original_storage_is_lost() {
    let wire = Wire::new();
    let source = Fixture::new();
    let old_root = source.root.clone();
    let source_config = source.root.join("config.json");
    let config = Config::load(Some(source_config.clone())).unwrap();
    let reader_runtime::StartupDecision::Ordinary(startup) = reader_runtime::startup(&config)
    else {
        panic!("ordinary source profile refused");
    };
    let store = reader_runtime::ordinary_store(&config, startup)
        .unwrap_or_else(|report| panic!("{}", report.into_ordinary_startup_error()));
    let source_actor = store.actor_id;
    let source_generation = store.inner.lock().unwrap().generation;
    let ledger = Ledger::new(store.clone());
    let (conversation, _) = populate(&ledger);
    let expected_history = ledger.inspect(conversation, false).unwrap();
    drop(ledger);
    let manifests = store.manifests().unwrap();
    let media = manifests
        .iter()
        .flat_map(|manifest| &manifest.media)
        .next()
        .unwrap();
    let expected_media = store.read_object(media).unwrap();
    let original_grant = install(&source, &wire);
    let chosen = use_mode(
        &store,
        mode::SyncModeChoice::IsolatedBackup {
            binding_sha256: original_grant.clone(),
        },
    );
    let provision = Request::parse(
        &serde_json::to_vec(&json!({
            "control_version":1, "operation":Uuid::new_v4(), "expected":chosen.token,
        }))
        .unwrap(),
    )
    .unwrap();
    let root = run_with(
        store.clone(),
        provision,
        &source_config,
        wire.reopen_registered(&store, &source_config, CLIENT_ID),
    )
    .unwrap();
    assert_eq!(root.outcome, State::RootVerified);
    let worker = launch_rooted(
        store.clone(),
        SyncPolicy::default(),
        &source_config,
        |store| wire.reopen_registered(store, &source_config, CLIENT_ID),
    )
    .unwrap()
    .unwrap();
    wait_for_publication(&store, &worker);
    drop(worker);
    let state: Checkpoint =
        read_private(&checkpoint_dir(&store, root.backup).join("publisher.json")).unwrap();
    let original_marker = state.latest.unwrap().marker.sha256;
    drop(store);
    drop(source);
    assert!(!old_root.exists());

    let target = Fixture::new();
    let target_store = target.open();
    let target_actor = target_store.actor_id;
    assert_ne!(target_actor, source_actor);
    let own_grant = install(&target, &wire);
    assert_ne!(own_grant, original_grant);
    let target_mode = use_mode(&target_store, mode::SyncModeChoice::LocalOnly);
    drop(target_store);
    let target_config_dir = target.root.join("settings");
    files::directory(&target_config_dir).unwrap();
    let target_config = target_config_dir.join("config.json");
    fs::copy(target.root.join("config.json"), &target_config).unwrap();
    let provider_start = wire.requests().len();
    let grant_path = target.paths().credentials.join("drive.json");
    let original_grant_bytes = fs::read(&grant_path).unwrap();
    let call = |operation, action: Value| {
        let mut request = json!({
            "control_version":1, "operation":Uuid::new_v4(), "expected_mode":target_mode.token,
            "budget_ms":10_000
        });
        request
            .as_object_mut()
            .unwrap()
            .extend(action.as_object().unwrap().clone());
        let bytes = serde_json::to_vec(&request).unwrap();
        let file = target.root.join("wired-output");
        let mut output = fs::File::create(&file).unwrap();
        mode_maintenance::write_backup_cli_with(
            operation,
            Some(Path::new("-")),
            Some(target_config.clone()),
            &mut bytes.as_slice(),
            &mut output,
            true,
            |store, config| wire.reopen_registered(store, config, CLIENT_ID),
        )
        .unwrap();
        fs::read(file).unwrap()
    };
    let query = |action| {
        serde_json::from_slice::<Value>(&call(ModeOp::ReadIsolatedBackup, action)).unwrap()
    };
    let discover = || json!({"action":"discover","recovery":{}});
    let mut wrong_account: Value = serde_json::from_slice(&original_grant_bytes).unwrap();
    wrong_account["account_permission_id"] = json!("different-account");
    files::atomic_json(&grant_path, &wrong_account).unwrap();
    assert_eq!(
        query(discover())["isolated_backup_read"]["outcome"],
        "authorization-required"
    );
    assert!(wire.requests()[provider_start..]
        .iter()
        .all(|line| !line.starts_with("GET /drive/v3/files")));
    files::atomic(&grant_path, &original_grant_bytes).unwrap();
    let discovered = query(discover());
    let roots = discovered["isolated_backup_read"]["sources"]
        .as_array()
        .unwrap();
    assert_eq!(roots.len(), 1);
    assert_eq!(roots[0]["backup"], json!(root.backup));
    assert_eq!(roots[0]["device"], json!(root.device));
    let recovery = json!({"source_reference": roots[0]["reference"]});
    let listed = query(json!({"action":"list","recovery":recovery}));
    let revision = &listed["isolated_backup_read"]["revisions"][0]["reference"];
    let selected = query(json!({"action":"select","recovery":recovery,"revision":revision}));
    let selected = &selected["isolated_backup_read"];
    assert_eq!(
        selected["origin"],
        json!({"actor":source_actor,"generation":source_generation})
    );
    assert_eq!(selected["revision"]["marker_sha256"], original_marker);
    let wrong = call(
        ModeOp::DownloadIsolatedBackup,
        json!({"action":"download","recovery":recovery,"revision":revision,"marker_sha256":"0".repeat(64)}),
    );
    assert_eq!(
        serde_json::from_slice::<Value>(&wrong).unwrap()["status"],
        "conflict"
    );
    let frame = call(
        ModeOp::DownloadIsolatedBackup,
        json!({"action":"download","recovery":recovery,"revision":revision,"marker_sha256":original_marker}),
    );
    let header_end = frame.iter().position(|byte| *byte == b'\n').unwrap();
    let raw_header = &frame[..header_end];
    let body = &frame[header_end + 1..];
    let header: Value = serde_json::from_slice(raw_header).unwrap();
    assert_eq!(header["status"], "streaming");
    assert_eq!(header["origin"], selected["origin"]);
    assert_eq!(header["source_reference"], roots[0]["reference"]);
    assert!(header.get("epoch").is_none());
    assert_eq!(fs::read(&grant_path).unwrap(), original_grant_bytes);
    assert!(wire.requests()[provider_start..]
        .iter()
        .all(|line| line.starts_with("GET ") || line.starts_with("POST /tokeninfo ")));

    let boot = fs::read_to_string("/proc/sys/kernel/random/boot_id").unwrap();
    let receive = json!({
        "version":1, "stage_id":Uuid::new_v4(), "boot_id":boot.trim(),
        "marker_sha256":original_marker, "inventory_sha256":header["inventory_sha256"],
        "object_count":header["object_count"], "payload_bytes":header["payload_bytes"], "budget_ms":12_000,
    });
    let mut input = serde_json::to_vec(&receive).unwrap();
    input.push(b'\n');
    input.extend_from_slice(body);
    let stage_frame = target.root.join("receive-frame");
    fs::write(&stage_frame, input).unwrap();
    let stage_file = fs::File::open(&stage_frame).unwrap();
    let mut status = Vec::new();
    archive::run_stage_fd(
        archive::Operation::ReceiveIsolatedStage,
        Some(target_config.clone()),
        stage_file.as_raw_fd(),
    )
    .write_to(&mut status)
    .unwrap();
    let report: Value = serde_json::from_slice(&status).unwrap();
    assert_eq!(report["data"]["settlement"], "sealed", "{report}");
    let receipt = &report["data"]["receipt"];
    let archive_root = PathBuf::from(receipt["root"].as_str().unwrap());
    let inspect =
        serde_json::to_vec(&json!({"path":archive_root,"marker_sha256":original_marker})).unwrap();
    status.clear();
    archive::run(
        archive::Operation::InspectIsolated,
        Path::new("-"),
        None,
        &mut inspect.as_slice(),
    )
    .write_to(&mut status)
    .unwrap();
    let report: Value = serde_json::from_slice(&status).unwrap();
    assert_eq!(report["status"], "ok");
    assert_eq!(report["data"]["isolated_package"]["data"]["format"], 6);
    assert_eq!(report["incomplete"], false);

    let data = archive_root.join("data");
    let restore = |operation, input: Value| {
        let bytes = serde_json::to_vec(&input).unwrap();
        let mut report = Vec::new();
        restore::run(
            operation,
            Path::new("-"),
            Some(target_config.clone()),
            &mut bytes.as_slice(),
        )
        .write_to(&mut report)
        .unwrap();
        serde_json::from_slice::<Value>(&report).unwrap()
    };
    let prepared = restore(
        restore::Operation::PrepareReplacement,
        json!({"restore_version":3,"operation":Uuid::new_v4(),"source":data}),
    );
    assert_eq!(prepared["outcome"], "prepared", "{prepared}");
    assert_eq!(prepared["data"]["intent"]["actor"], json!(target_actor));
    let apply = json!({"source":data,"intent":prepared["data"]["intent"]});
    let receipt = restore(restore::Operation::ApplyReplacement, apply.clone());
    assert_eq!(receipt["outcome"], "restored", "{receipt}");
    assert_eq!(
        restore(restore::Operation::StatusReplacement, apply)["outcome"],
        "desired-generation-observed"
    );
    let reopened = target.open();
    assert_eq!(reopened.actor_id, target_actor);
    assert_eq!(
        reopened.sync_mode_snapshot().unwrap().token,
        target_mode.token
    );
    assert_eq!(reopened.read_object(media).unwrap(), expected_media);
    assert_eq!(
        Ledger::new(reopened).inspect(conversation, false).unwrap(),
        expected_history
    );
    assert_eq!(fs::read(grant_path).unwrap(), original_grant_bytes);
}
