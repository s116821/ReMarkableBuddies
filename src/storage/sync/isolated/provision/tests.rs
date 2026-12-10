use super::*;
use crate::storage::{
    drive::shared_fixture::Wire,
    ordinary_restore::tests::{record, Fixture},
};

#[cfg(target_os = "linux")]
mod replacement;

struct Setup {
    root: Fixture,
    wire: Wire,
    grant: String,
    store: Arc<Store>,
}

impl Setup {
    fn new() -> Self {
        let root = Fixture::new();
        let store = root.open();
        let wire = Wire::new();
        let group = Uuid::new_v4();
        let grant = wire
            .client(store.paths.credentials.join("drive.json"), group)
            .binding_digest();
        Self {
            root,
            wire,
            grant,
            store,
        }
    }

    fn choose(&self, choice: mode::SyncModeChoice) {
        let before = self.store.sync_mode_snapshot().unwrap();
        self.store
            .set_sync_mode(&before.token, Uuid::new_v4(), choice)
            .unwrap();
    }

    fn isolated(&self) -> Request {
        self.choose(mode::SyncModeChoice::IsolatedBackup {
            binding_sha256: self.grant.clone(),
        });
        let snapshot = self.store.sync_mode_snapshot().unwrap();
        Request::parse(
            &serde_json::to_vec(&json!({
                "control_version":1, "operation":Uuid::new_v4(), "expected":snapshot.token,
            }))
            .unwrap(),
        )
        .unwrap()
    }

    fn client(&self) -> GoogleDrive {
        self.wire
            .reopen_client(self.store.paths.credentials.join("drive.json"))
    }

    fn execute(&self, request: &Request) -> Outcome {
        run_with(
            self.store.clone(),
            request.clone(),
            &self.root.root.join("config.json"),
            Ok(self.client()),
        )
        .unwrap()
    }

    fn checkpoint(&self, outcome: &Outcome) -> PathBuf {
        checkpoint_dir(&self.store, outcome.backup).join("publisher.json")
    }

    fn allocations(&self) -> usize {
        self.wire
            .requests()
            .iter()
            .filter(|line| line.contains("/generateIds?"))
            .count()
    }

    fn refresh_requests(&self) -> usize {
        self.wire
            .requests()
            .iter()
            .filter(|line| line.starts_with("POST /token "))
            .count()
    }
}

#[cfg(target_os = "linux")]
#[test]
fn installed_registration_qualifies_original_grant_before_provision_and_worker() {
    use crate::storage::drive::shared_fixture::CLIENT_ID;

    let test = Setup::new();
    let request = test.isolated();
    let config = test.root.root.join("config.json");
    let path = test.store.paths.credentials.join("drive-client.json");
    let grant = test.store.paths.credentials.join("drive.json");
    let original_grant = fs::read(&grant).unwrap();
    let registration = json!({"schema":1,"type":"google-desktop","clientId":CLIENT_ID});
    let write_registration = |value: &Value| files::atomic_json(&path, value).unwrap();
    let open = || test.wire.reopen_registered(&test.store, &config, CLIENT_ID);

    write_registration(&json!({
        "schema":1,"type":"google-desktop","clientId":"unapproved.apps.googleusercontent.com",
    }));
    assert!(open().is_err());
    assert!(test.wire.requests().is_empty());
    write_registration(&registration);

    let mut wrong_grant: Value = serde_json::from_slice(&original_grant).unwrap();
    wrong_grant["client_id"] = json!("unapproved.apps.googleusercontent.com");
    files::atomic_json(&grant, &wrong_grant).unwrap();
    assert!(open().is_err());
    assert!(test.wire.requests().is_empty());
    files::atomic(&grant, &original_grant).unwrap();

    let provision = || {
        run_with(
            test.store.clone(),
            request.clone(),
            &config,
            Ok(open().unwrap()),
        )
        .unwrap()
    };
    test.wire.reply_with_scope(json!(format!(
        "{} other-scope",
        crate::storage::drive::APP_SCOPE
    )));
    assert_eq!(provision().outcome, State::AuthorizationRequired);
    assert_eq!(test.allocations(), 0);
    let changed = path.clone();
    let mut changed_registration = serde_json::to_vec(&registration).unwrap();
    changed_registration.push(b'\n');
    test.wire.observe_requests(move |line| {
        if line.starts_with("GET /drive/v3/about?") {
            files::atomic(&changed, &changed_registration).unwrap();
        }
    });
    assert_eq!(provision().outcome, State::AuthorizationRequired);
    assert_eq!(test.allocations(), 0);
    test.wire.observe_requests(|_| {});
    write_registration(&registration);

    let qualified = provision();
    assert_eq!(qualified.outcome, State::RootVerified);
    assert_eq!(test.allocations(), 1);
    assert_eq!(fs::read(grant).unwrap(), original_grant);
    test.store
        .commit(vec![record(&test.store)], BTreeMap::new())
        .unwrap();
    let worker = launch_rooted(test.store.clone(), SyncPolicy::default(), &config, |_| {
        open()
    })
    .unwrap()
    .unwrap();
    wait_for_publication(&test.store, &worker);
    drop(worker);
}

#[test]
fn root_lost_ack_reopens_original_and_worker_publishes_existing_v1_package() {
    let test = Setup::new();
    let original = test.isolated();
    let token = test.store.sync_mode_snapshot().unwrap().token;
    let observed_store = Arc::downgrade(&test.store);
    test.wire.observe_requests(move |_| {
        if let Some(store) = observed_store.upgrade() {
            drop(store.inner.try_lock().expect("provider holds Store mutex"));
        }
    });
    test.wire.lose_root_once();
    let unknown = test.execute(&original);
    assert_eq!(unknown.outcome, State::OutcomeUnknown);
    let path = test.checkpoint(&unknown);
    let candidate: Candidate = read_private(&path).unwrap();
    let root_id = candidate.root.unwrap();
    assert_eq!(
        test.wire.slot_posts().as_slice(),
        std::slice::from_ref(&root_id)
    );
    assert!(test.store.sync_mode_snapshot().unwrap().token == token);
    let Setup {
        root,
        wire,
        grant,
        store,
    } = test;
    drop(store);
    let store = root.open();
    let test = Setup {
        root,
        wire,
        grant,
        store,
    };
    assert!(test.store.sync_mode_snapshot().unwrap().token == token);
    let confirmed = test.execute(&original);
    assert_eq!(confirmed.outcome, State::RootVerified);
    assert_eq!(
        test.wire.slot_posts().as_slice(),
        std::slice::from_ref(&root_id)
    );
    assert_eq!(test.allocations(), 1);
    let published: Checkpoint = read_private(&path).unwrap();
    assert_eq!(published.binding.root, root_id);
    assert!(published.latest.is_none());
    test.store
        .commit(vec![record(&test.store)], BTreeMap::new())
        .unwrap();
    let worker = launch_rooted(
        test.store.clone(),
        SyncPolicy::default(),
        &test.root.root.join("config.json"),
        |_| Ok(test.client()),
    )
    .unwrap()
    .unwrap();
    assert!(!wait_for_publication(&test.store, &worker)
        .to_string()
        .contains(&root_id));
}

fn wait_for_publication(store: &Store, worker: &Worker) -> Value {
    let deadline = std::time::Instant::now() + Duration::from_secs(12);
    loop {
        if let Ok(value) =
            files::json::<Value>(&store.paths.data.join("sync/health.json"), 8 * 1024)
        {
            assert_ne!(value["status"], "recovery-required", "{value}");
            if value["latest_verified"].is_object() {
                break value;
            }
        }
        assert!(std::time::Instant::now() < deadline);
        let _ = worker.wake.try_send(());
        thread::sleep(Duration::from_millis(20));
    }
}

#[cfg(target_os = "linux")]
#[test]
fn connected_catalogue_selects_the_original_published_marker_after_an_append() {
    use crate::config::Config;
    use base64::{engine::general_purpose::STANDARD, Engine as _};
    use sha2::Digest;

    let test = Setup::new();
    let original = test.isolated();
    let verified = test.execute(&original);
    assert_eq!(verified.outcome, State::RootVerified);
    let path = test.root.root.join("config.json");
    let config = Config::load(Some(path.clone())).unwrap();
    let snapshot = test.store.sync_mode_snapshot().unwrap();
    let read_started = |action: Value, started| {
        let mut frame = json!({
            "control_version":1, "operation":Uuid::new_v4(), "expected_mode":snapshot.token,
            "budget_ms":10_000,
        });
        frame
            .as_object_mut()
            .unwrap()
            .extend(action.as_object().unwrap().clone());
        let request = reader::Request::parse(&serde_json::to_vec(&frame).unwrap()).unwrap();
        let _lease = test.store.sync_mode_lease(&snapshot.token).unwrap();
        reader::read_with(
            &test.store,
            &config,
            &path,
            &request,
            request.deadline(started),
            || Ok(test.client()),
        )
        .map(|outcome| serde_json::to_value(request.report(outcome)).unwrap())
    };
    let read = |action| read_started(action, std::time::Instant::now());
    let list = || read(json!({"action":"list"})).unwrap();
    assert_eq!(list()["revisions"], json!([]));

    test.store
        .commit(vec![record(&test.store)], BTreeMap::new())
        .unwrap();
    let worker = launch_rooted(test.store.clone(), SyncPolicy::default(), &path, |_| {
        Ok(test.client())
    })
    .unwrap()
    .unwrap();
    wait_for_publication(&test.store, &worker);
    drop(worker);
    let checkpoint_path = test.checkpoint(&verified);
    let checkpoint_bytes = fs::read(&checkpoint_path).unwrap();
    let state: Checkpoint = read_private(&checkpoint_path).unwrap();
    let grant_path = test.store.paths.credentials.join("drive.json");
    let grant_bytes = fs::read(&grant_path).unwrap();
    let provider_before = test.wire.requests().len();
    let latest = state.latest.unwrap();
    let retained = list();
    assert_eq!(retained["revisions"].as_array().unwrap().len(), 1);
    assert_eq!(
        retained["revisions"][0]["marker_sha256"],
        latest.marker.sha256
    );
    test.wire.omit_from_listing(Some(&latest.id));
    assert!(matches!(
        read(json!({"action":"list"})),
        Err(reader::Failure::Unavailable)
    ));
    test.wire.omit_from_listing(None);
    let selected = retained["revisions"][0]["reference"].clone();
    let select = || read(json!({"action":"select", "revision":selected}));
    let original = select().unwrap();
    let marker = STANDARD
        .decode(original["marker_b64"].as_str().unwrap())
        .unwrap();
    assert_eq!(digest(&marker), latest.marker.sha256);
    assert!(!original.to_string().contains(&latest.id));
    assert!(!original.to_string().contains(&state.binding.root));

    test.wire.immutable(
        "later-marker",
        &state.binding.marker_properties(&latest.id, &latest.marker),
        marker.clone(),
    );
    let after_append = list();
    assert_eq!(after_append["revisions"].as_array().unwrap().len(), 2);
    assert_eq!(after_append["revisions"][1], retained["revisions"][0]);
    assert_eq!(select().unwrap()["marker_b64"], original["marker_b64"]);

    let transfer = |marker_sha256: &str, output: &mut Vec<u8>| {
        let request = reader::Request::parse(
            &serde_json::to_vec(&json!({
                "control_version":1, "operation":Uuid::new_v4(), "expected_mode":snapshot.token,
                "budget_ms":10_000, "action":"download", "revision":selected, "marker_sha256":marker_sha256,
            })).unwrap(),
        ).unwrap();
        let _lease = test.store.sync_mode_lease(&snapshot.token).unwrap();
        reader::download_with(
            &test.store,
            &config,
            &path,
            &request,
            request.deadline(std::time::Instant::now()),
            output,
            || Ok(test.client()),
        )
    };
    let mut output = Vec::new();
    assert!(matches!(
        transfer(&"0".repeat(64), &mut output),
        Err(reader::Failure::Conflict)
    ));
    assert!(output.is_empty());
    transfer(&latest.marker.sha256, &mut output)
        .unwrap()
        .unwrap();
    let header_end = output.iter().position(|byte| *byte == b'\n').unwrap();
    let header: Value = serde_json::from_slice(&output[..header_end]).unwrap();
    assert_eq!(header["revision"]["reference"], selected);
    assert_eq!(header["revision"]["marker_sha256"], latest.marker.sha256);
    assert_eq!(header["status"], "streaming");
    let object_count = header["object_count"].as_u64().unwrap() as usize;
    let stage = test.root.root.join("selected-package");
    files::directory(&stage.join("data/objects")).unwrap();
    let mut inventory = sha2::Sha256::new();
    inventory.update(b"remarkable-buddies-restore-stage-inventory-v1\0");
    inventory.update((object_count as u32).to_be_bytes());
    let mut remaining = &output[header_end + 1..];
    let mut payload_bytes = 0;
    for member in 0..object_count + 3 {
        let (descriptor, rest) = remaining.split_at(40);
        inventory.update(descriptor);
        let size = u64::from_be_bytes(descriptor[..8].try_into().unwrap()) as usize;
        let (bytes, rest) = rest.split_at(size);
        payload_bytes += size;
        remaining = rest;
        let sha256 = digest(bytes);
        assert_eq!(
            descriptor[8..]
                .iter()
                .map(|byte| format!("{byte:02x}"))
                .collect::<String>(),
            sha256
        );
        let name = if member == 0 {
            "data/backup.json".into()
        } else if member <= object_count {
            format!("data/objects/{sha256}")
        } else if member == object_count + 1 {
            "portable-configuration.json".into()
        } else {
            assert_eq!(bytes, marker.as_slice());
            "isolated-backup.json".into()
        };
        files::atomic(&stage.join(name), bytes).unwrap();
    }
    assert!(remaining.is_empty());
    assert_eq!(
        header["inventory_sha256"],
        format!("{:x}", inventory.finalize())
    );
    assert_eq!(header["payload_bytes"], payload_bytes);
    let package = package_members(&stage, &latest.marker.sha256).unwrap();
    assert_eq!(package.objects.len(), object_count + 2);
    let backup_marker = crate::storage::recovery::isolated_backup::parse_marker(&marker).unwrap();
    test.wire.immutable(
        "duplicate-portable",
        &state
            .binding
            .object_properties(&backup_marker.portable_configuration),
        fs::read(stage.join("portable-configuration.json")).unwrap(),
    );
    let mut interrupted = Vec::new();
    assert!(transfer(&latest.marker.sha256, &mut interrupted)
        .unwrap()
        .is_err());
    assert!(!interrupted.is_empty() && interrupted.len() < output.len());
    test.wire.remove_fixture_object("duplicate-portable");

    test.wire.incomplete_listing(true);
    assert!(matches!(
        read(json!({"action":"list"})),
        Err(reader::Failure::Unavailable)
    ));
    test.wire.incomplete_listing(false);
    test.wire.immutable(
        &latest.id,
        &state
            .binding
            .marker_properties(&latest.predecessor, &latest.marker),
        vec![b' '; marker.len()],
    );
    assert!(matches!(select(), Err(reader::Failure::Unavailable)));
    test.wire.immutable(
        "ambiguous-marker",
        &state
            .binding
            .marker_properties(&latest.predecessor, &latest.marker),
        marker,
    );
    assert!(matches!(
        read(json!({"action":"list"})),
        Err(reader::Failure::Unavailable)
    ));
    let requests = test.wire.requests();
    let reads = &requests[provider_before..];
    assert!(reads
        .iter()
        .all(|line| line.starts_with("GET ") || line.starts_with("POST /tokeninfo ")));
    assert!(reads
        .iter()
        .any(|line| line.starts_with("POST /tokeninfo ")));
    assert!(reads
        .iter()
        .any(|line| line.starts_with("GET /drive/v3/about?")));
    assert_eq!(fs::read(checkpoint_path).unwrap(), checkpoint_bytes);
    assert_eq!(fs::read(&grant_path).unwrap(), grant_bytes);

    let mut expired: Value = serde_json::from_slice(&grant_bytes).unwrap();
    expired["expires_at"] = json!(1);
    files::atomic_json(&grant_path, &expired).unwrap();
    let expired_bytes = fs::read(&grant_path).unwrap();
    let requests_before_refusal = test.wire.requests().len();
    assert!(matches!(
        read(json!({"action":"list"})),
        Err(reader::Failure::AuthorizationRequired)
    ));
    assert!(matches!(
        select(),
        Err(reader::Failure::AuthorizationRequired)
    ));
    assert!(matches!(
        read_started(
            json!({"action":"list"}),
            std::time::Instant::now() - Duration::from_secs(11),
        ),
        Err(reader::Failure::Unavailable)
    ));
    assert_eq!(test.wire.requests().len(), requests_before_refusal);
    assert_eq!(fs::read(grant_path).unwrap(), expired_bytes);
}

#[cfg(target_os = "linux")]
#[test]
fn rotated_refresh_survives_restart_and_the_worker_publishes_without_reinstalling() {
    use std::os::unix::fs::PermissionsExt;
    let test = Setup::new();
    let request = test.isolated();
    let path = test.store.paths.credentials.join("drive.json");
    let permissions = fs::metadata(&path).unwrap().permissions().mode();
    let mut expected: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    test.wire.rotate_refresh_once();
    test.wire.truncate_about_once();
    assert_eq!(test.execute(&request).outcome, State::RootVerified);
    assert_eq!(test.refresh_requests(), 1);
    expected["refresh_token"] = json!("wire-replacement");
    let rotated = fs::read(&path).unwrap();
    assert_eq!(serde_json::from_slice::<Value>(&rotated).unwrap(), expected);
    assert_eq!(
        fs::metadata(&path).unwrap().permissions().mode(),
        permissions
    );

    let Setup {
        root, store, wire, ..
    } = test;
    drop(store);
    let reopened = root.open();
    reopened
        .commit(vec![record(&reopened)], BTreeMap::new())
        .unwrap();
    let worker = launch_rooted(
        reopened.clone(),
        SyncPolicy::default(),
        &root.root.join("config.json"),
        |_| Ok(wire.reopen_client(path.clone())),
    )
    .unwrap()
    .unwrap();
    wait_for_publication(&reopened, &worker);
    drop(worker);
    assert_eq!(fs::read(path).unwrap(), rotated);
}

#[cfg(target_os = "linux")]
#[test]
fn rotating_refresh_preserves_a_concurrent_disconnect_or_replacement() {
    for disconnect in [true, false] {
        let test = Setup::new();
        let request = test.isolated();
        let path = test.store.paths.credentials.join("drive.json");
        let mut replacement: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
        replacement["refresh_token"] = json!("new-manager-grant");
        let changed = path.clone();
        let updated = replacement.clone();
        test.wire.rotate_refresh_once();
        test.wire.observe_requests(move |line| {
            if line.contains("/drive/v3/about?") {
                if disconnect {
                    fs::remove_file(&changed).unwrap();
                } else {
                    files::atomic_json(&changed, &updated).unwrap();
                }
            }
        });
        assert_eq!(test.execute(&request).outcome, State::AuthorizationRequired);
        assert_eq!(test.allocations(), 0);
        if disconnect {
            assert!(!path.exists());
        } else {
            assert_eq!(
                serde_json::from_slice::<Value>(&fs::read(path).unwrap()).unwrap(),
                replacement
            );
        }
    }
}

#[cfg(target_os = "linux")]
#[test]
fn temporary_account_failure_resumes_the_returned_rotation_without_another_exchange() {
    let test = Setup::new();
    let request = test.isolated();
    let token = request.token().unwrap();
    let config = test.root.root.join("config.json");
    let path = test.store.paths.credentials.join("drive.json");
    let original = fs::read(&path).unwrap();
    let mut client = test.client();
    let _lease = test.store.sync_mode_lease(&token).unwrap();
    test.wire.rotate_refresh_once();
    test.wire.fail_about_reads(2);
    assert!(client
        .qualify_isolated_grant(&test.grant, &test.store, &config, &token)
        .is_err());
    assert!(client.rotation_pending());
    assert_eq!(fs::read(&path).unwrap(), original);
    client
        .qualify_isolated_grant(&test.grant, &test.store, &config, &token)
        .unwrap();
    assert!(!client.rotation_pending());
    assert_eq!(test.refresh_requests(), 1);
    assert_eq!(
        serde_json::from_slice::<Value>(&fs::read(path).unwrap()).unwrap()["refresh_token"],
        "wire-replacement"
    );
}

#[cfg(target_os = "linux")]
#[test]
fn rejected_rotation_during_one_shot_provisioning_requires_a_fresh_grant() {
    let test = Setup::new();
    let request = test.isolated();
    let path = test.store.paths.credentials.join("drive.json");
    let original = fs::read(&path).unwrap();
    test.wire.rotate_refresh_once();
    test.wire.about_status(403);
    assert_eq!(test.execute(&request).outcome, State::AuthorizationRequired);
    assert_eq!(test.refresh_requests(), 1);
    assert_eq!(test.allocations(), 0);
    assert_eq!(fs::read(path).unwrap(), original);
}

#[cfg(target_os = "linux")]
#[test]
fn refused_custody_prevents_an_oauth_exchange() {
    let test = Setup::new();
    let token = test.isolated().token().unwrap();
    let config = test.root.root.join("config.json");
    let original_path = test.store.paths.credentials.join("drive.json");
    let mut client = test.client();
    assert!(client
        .qualify_isolated_grant(
            &test.grant,
            &test.store,
            &test.root.root.join("missing.json"),
            &token
        )
        .is_err());
    assert!(test.wire.requests().is_empty());
    test.wire.expire_next_bearer();
    client
        .qualify_isolated_grant(&test.grant, &test.store, &config, &token)
        .unwrap();
    let prior_requests = test.wire.requests();
    let same_bytes = fs::read(&original_path).unwrap();
    files::atomic(&original_path, &same_bytes).unwrap();
    assert!(client
        .qualify_isolated_grant(&test.grant, &test.store, &config, &token)
        .is_err());
    assert_eq!(test.wire.requests(), prior_requests);
}

#[test]
fn stale_original_can_observe_and_reentry_has_new_root_and_custody() {
    let test = Setup::new();
    let original = test.isolated();
    test.wire.lose_root_once();
    let unknown = test.execute(&original);
    let candidate: Candidate = read_private(&test.checkpoint(&unknown)).unwrap();
    test.choose(mode::SyncModeChoice::LocalOnly);
    let next = test.isolated();
    let exchanges = test.refresh_requests();
    let verified = test.execute(&original);
    assert_eq!(verified.outcome, State::RootVerified);
    let report = serde_json::to_value(verified).unwrap();
    assert_eq!(report["currency"], "historical");
    assert_eq!(test.refresh_requests(), exchanges);
    assert!(test
        .wire
        .requests()
        .iter()
        .any(|line| line.starts_with("POST /tokeninfo ")));
    assert_eq!(test.allocations(), 1);
    let new = test.execute(&next);
    assert_eq!(new.outcome, State::RootVerified);
    assert_ne!(new.backup, unknown.backup);
    let checkpoint: Checkpoint = read_private(&test.checkpoint(&new)).unwrap();
    assert_ne!(Some(checkpoint.binding.root), candidate.root);
    assert_eq!(test.allocations(), 2);
    fs::remove_file(test.checkpoint(&new)).unwrap();
    let missing = test.execute(&next);
    assert_eq!(missing.outcome, State::RecoveryRequired);
    assert_eq!(test.allocations(), 2);
}

#[test]
fn same_backup_new_epoch_readmits_verified_root_without_allocation() {
    let test = Setup::new();
    let original = test.isolated();
    let first = test.execute(&original);
    assert_eq!(first.outcome, State::RootVerified);
    let next = test.isolated();
    let readmitted = test.execute(&next);
    assert_eq!(readmitted.outcome, State::RootVerified);
    assert_eq!(readmitted.backup, first.backup);
    assert_ne!(readmitted.epoch, first.epoch);
    let checkpoint: Checkpoint = read_private(&test.checkpoint(&readmitted)).unwrap();
    assert_eq!(checkpoint.binding.epoch, readmitted.epoch);
    assert_eq!(checkpoint.provisioning.unwrap().binding.epoch, first.epoch);
    assert_eq!(test.allocations(), 1);
    assert_eq!(test.wire.slot_posts().len(), 1);
    assert_eq!(
        serde_json::to_value(test.execute(&original)).unwrap()["currency"],
        "historical"
    );
}

#[test]
fn changed_protected_grant_is_checked_at_dispatch() {
    let test = Setup::new();
    let original = test.isolated();
    let credential = test.store.paths.credentials.join("drive.json");
    test.wire.observe_requests(move |line| {
        if line.contains("/files/generated-1?") {
            let mut raw = fs::read(&credential).unwrap();
            raw.push(b'\n');
            files::atomic(&credential, &raw).unwrap();
        }
    });
    let refused = test.execute(&original);
    assert!(matches!(
        refused.outcome,
        State::OutcomeUnknown | State::AuthorizationRequired
    ));
    assert!(test.wire.slot_posts().is_empty());
    assert_eq!(test.allocations(), 1);
    let confirmed = test.execute(&original);
    // The hook changes the replacement again before the create.
    assert!(matches!(
        confirmed.outcome,
        State::OutcomeUnknown | State::AuthorizationRequired
    ));
    assert_eq!(test.allocations(), 1);
}

#[test]
fn current_epoch_cannot_rebind_unsettled_package_or_adopt_foreign_root() {
    let test = Setup::new();
    let request = test.isolated();
    let first = test.execute(&request);
    let path = test.checkpoint(&first);
    let mut state: Checkpoint = read_private(&path).unwrap();
    state.attempt = Some(Attempt {
        id: Uuid::new_v4(),
        predecessor: state.binding.root.clone(),
        source: PublicationSource {
            generation: Uuid::new_v4(),
            history: digest(b"history"),
            config_path: digest(b"config path"),
            config_sha256: digest(b"config bytes"),
        },
        marker: None,
        objects: BTreeMap::new(),
        marker_id: None,
        marker_observed: false,
    });
    write_private(&path, &state).unwrap();
    let next = test.isolated();
    assert_eq!(test.execute(&next).outcome, State::RecoveryRequired);
    let retained: Checkpoint = read_private(&path).unwrap();
    assert_eq!(
        retained.attempt.unwrap().id,
        state.attempt.take().unwrap().id
    );
    assert_eq!(retained.binding.epoch, first.epoch);
    write_private(&path, &state).unwrap();
    let foreign = BTreeMap::from([("kind".into(), "foreign".into())]);
    test.wire
        .immutable(&state.binding.root, &foreign, Vec::new());
    assert_eq!(test.execute(&next).outcome, State::RecoveryRequired);
    assert_eq!(test.allocations(), 1);
    assert_eq!(test.wire.slot_posts().len(), 1);
    let missing: Result<GoogleDrive> = Err(anyhow::anyhow!("fixture missing protected grant"));
    assert!(launch_rooted(
        test.store.clone(),
        SyncPolicy::default(),
        &test.root.root.join("config.json"),
        |_| missing
    )
    .unwrap()
    .is_none());
    let health: Value = files::json(&test.store.paths.data.join("sync/health.json"), 8192).unwrap();
    assert_eq!(health["reason"], "root-admission-stale");
}

#[test]
fn rooted_worker_keeps_local_store_usable_when_private_paths_are_blocked() {
    for blocked_path in [
        "checkpoint-parent",
        "checkpoint",
        "lock",
        "staging",
        "sessions",
    ] {
        let test = Setup::new();
        let request = test.isolated();
        let snapshot = test.store.sync_mode_snapshot().unwrap();
        let Some(mode::SyncMode::IsolatedBackup { backup, .. }) = snapshot.mode else {
            panic!("isolated fixture mode unavailable");
        };
        let directory = checkpoint_dir(&test.store, backup);
        if !matches!(blocked_path, "checkpoint-parent" | "checkpoint") {
            let verified = test.execute(&request);
            assert_eq!(verified.outcome, State::RootVerified);
            let path = test.checkpoint(&verified);
            let mut state: Checkpoint = read_private(&path).unwrap();
            state.latest = Some(Revision {
                id: "marker-fixture".into(),
                predecessor: state.binding.root.clone(),
                marker: ObjectRef {
                    sha256: digest(b"last marker"),
                    bytes: 11,
                },
                complete_media: true,
                source: PublicationSource {
                    generation: Uuid::new_v4(),
                    history: digest(b"history"),
                    config_path: digest(b"path"),
                    config_sha256: digest(b"config"),
                },
                verified_at_unix_seconds: 17,
            });
            write_private(&path, &state).unwrap();
        }
        let obstruction = match blocked_path {
            "checkpoint-parent" => test.store.paths.data.join("sync/isolated"),
            "checkpoint" => directory.join("publisher.json"),
            "lock" => directory.join("publisher.lock"),
            "staging" => test
                .root
                .root
                .join(format!(".buddy-isolated-{}", test.store.actor_id)),
            "sessions" => test.store.paths.credentials.join("isolated"),
            _ => unreachable!(),
        };
        if blocked_path == "checkpoint" {
            files::directory(&obstruction).unwrap();
            let sentinel = obstruction.join("keep");
            fs::write(&sentinel, b"PRIVATE_BLOCKED_PATH").unwrap();
            assert!(test.launch_without_provider().is_none());
            assert_eq!(test.health()["reason"], "root-custody-invalid");
            assert_eq!(fs::read(sentinel).unwrap(), b"PRIVATE_BLOCKED_PATH");
        } else if blocked_path == "lock" {
            // Use the real lock owner to refuse a competing publisher without
            // altering the legitimate file.
            let lock = publisher_lock(&directory).unwrap();
            assert!(test.launch_without_provider().is_none());
            let health = test.health();
            assert_eq!(health["status"], "recovery-required");
            assert_eq!(health["reason"], "publisher-storage-unavailable");
            assert!(obstruction.is_file());
            drop(lock);
        } else {
            fs::write(&obstruction, b"PRIVATE_BLOCKED_PATH").unwrap();
            assert!(test.launch_without_provider().is_none());
            let health = test.health();
            assert_eq!(health["status"], "recovery-required");
            assert_eq!(
                health["reason"],
                if blocked_path == "checkpoint-parent" {
                    "root-custody-invalid"
                } else {
                    "publisher-storage-unavailable"
                }
            );
            assert!(!health.to_string().contains("PRIVATE"));
            assert_eq!(fs::read(&obstruction).unwrap(), b"PRIVATE_BLOCKED_PATH");
        }
        if !matches!(blocked_path, "checkpoint-parent" | "checkpoint") {
            assert_eq!(
                test.health()["latest_verified"]["marker_sha256"],
                digest(b"last marker")
            );
        }
        let entry = record(&test.store);
        test.store
            .commit(vec![entry.clone()], BTreeMap::new())
            .unwrap();
        assert_eq!(
            test.store
                .heads(entry.namespace, entry.record_id)
                .unwrap()
                .len(),
            1
        );
    }
}

impl Setup {
    fn launch_without_provider(&self) -> Option<Worker> {
        let before = self.wire.requests();
        let worker = launch_rooted(
            self.store.clone(),
            SyncPolicy::default(),
            &self.root.root.join("config.json"),
            |_| Ok(self.client()),
        )
        .unwrap();
        assert_eq!(self.wire.requests(), before);
        worker
    }

    fn health(&self) -> Value {
        files::json(&self.store.paths.data.join("sync/health.json"), 8192).unwrap()
    }
}
