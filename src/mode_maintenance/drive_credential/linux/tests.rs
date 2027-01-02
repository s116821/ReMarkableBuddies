use super::*;
use crate::{
    mode_maintenance::{self, Operation, Status as ModeStatus},
    storage::{sync::mode::SyncModeChoice, StorePaths},
};
use serde_json::{json, Value};
use std::os::unix::fs::{symlink, PermissionsExt};

struct Fixture {
    root: PathBuf,
    paths: StorePaths,
    config: PathBuf,
    token: Value,
    collection: Uuid,
}

impl Fixture {
    fn new() -> Self {
        let root = std::env::temp_dir().join(format!("buddy-drive-credential-{}", Uuid::new_v4()));
        let paths = StorePaths {
            data: root.join("data"),
            cache: root.join("cache"),
            credentials: root.join("credentials"),
        };
        let config = root.join("config.json");
        let store = Store::open(paths.clone()).unwrap();
        files::atomic_json(&config, &json!({"paths":paths})).unwrap();
        let token = Self::choose(&store, SyncModeChoice::LocalOnly);
        Self {
            root,
            paths,
            config,
            token,
            collection: Uuid::new_v4(),
        }
    }

    fn choose(store: &Store, mode: SyncModeChoice) -> Value {
        store
            .set_sync_mode(
                &store.sync_mode_snapshot().unwrap().token,
                Uuid::new_v4(),
                mode,
            )
            .unwrap();
        serde_json::to_value(store.sync_mode_snapshot().unwrap().token).unwrap()
    }

    fn target(&self) -> PathBuf {
        self.paths.credentials.join("drive.json")
    }

    fn credential(&self, token: &str) -> Vec<u8> {
        serde_json::to_vec(&json!({
            "credential_version": 1,
            "client_id": "fixture.apps.googleusercontent.com",
            "client_secret": null,
            "access_token": token,
            "refresh_token": "never-emit-synthetic-secret",
            "expires_at": SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_secs() + 1800,
            "scopes": [APP_SCOPE],
            "account_permission_id": "never-emit-synthetic-account",
            "collection": self.collection
        }))
        .unwrap()
    }

    fn report(&self, report: ModeReport) -> Value {
        let mut bytes = Vec::new();
        report.write_to(&mut bytes).unwrap();
        let json = std::str::from_utf8(&bytes).unwrap();
        assert!(json.ends_with('\n'));
        assert!(!json.contains("never-emit") && !json.contains(self.root.to_str().unwrap()));
        serde_json::from_str(json).unwrap()
    }

    fn run(&self, request: &Value) -> Value {
        let bytes = serde_json::to_vec(request).unwrap();
        self.report(mode_maintenance::run(
            Operation::DriveCredential,
            Some(Path::new("-")),
            Some(self.config.clone()),
            &mut bytes.as_slice(),
        ))
    }

    fn with_hook(&self, request: &Value, hook: impl FnMut(Phase) -> Checked<()>) -> Value {
        let bytes = serde_json::to_vec(request).unwrap();
        self.report(run_with(
            ModeReport::new(Operation::DriveCredential, ModeStatus::Unavailable),
            Some(self.config.clone()),
            &mut bytes.as_slice(),
            hook,
        ))
    }

    fn inspect(&self) -> Value {
        let report =
            self.run(&json!({"control_version":1,"action":"inspect","expected_mode":self.token}));
        assert_eq!(report["outcome"], "observed", "{report}");
        report["current"].clone()
    }

    fn apply(&self, kind: &str, original: &Value, bytes: &[u8]) -> Value {
        let mut change = json!({
            "kind":kind, "collection":self.collection, "binding_sha256":decode(bytes).unwrap().binding_digest(),
        });
        if kind != "remove" {
            change["credential_b64"] = json!(STANDARD.encode(bytes));
        }
        json!({"control_version":1,"action":"apply","operation":Uuid::new_v4(),"original":original,"change":change})
    }

    fn readback(&self, apply: &Value, desired: Value) -> Value {
        self.run(
            &json!({"control_version":1,"action":"readback","operation":apply["operation"],
            "original":apply["original"],"desired":desired}),
        )
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        assert_eq!(self.root.parent(), Some(std::env::temp_dir().as_path()));
        let _ = fs::remove_dir_all(&self.root);
    }
}

mod connected {
    use super::*;
    use crate::storage::sync::Status as SyncStatus;
    use std::{
        cell::{Cell, RefCell},
        collections::VecDeque,
        time::Instant,
    };

    struct Provider<F> {
        exchange: F,
        calls: Cell<usize>,
        refreshes: Cell<usize>,
        next_refresh: Cell<&'static str>,
        account_reads: Cell<usize>,
        account_errors: RefCell<VecDeque<consent::ProviderError>>,
        different_account: bool,
    }

    impl<F: Fn(&str, &str, &str)> Provider<F> {
        fn new(exchange: F) -> Self {
            Self {
                exchange,
                calls: Cell::new(0),
                refreshes: Cell::new(0),
                next_refresh: Cell::new("never-emit-next-refresh"),
                account_reads: Cell::new(0),
                account_errors: RefCell::default(),
                different_account: false,
            }
        }
    }

    impl<F: Fn(&str, &str, &str)> consent::Provider for Provider<F> {
        fn exchange(
            &self,
            _client: &consent::Registration,
            redirect: &str,
            verifier: &str,
            code: &str,
            _deadline: Instant,
        ) -> consent::ProviderResult<consent::TokenGrant> {
            self.calls.set(self.calls.get() + 1);
            (self.exchange)(redirect, verifier, code);
            Ok(grant("never-emit-new-access"))
        }

        fn refresh(
            &self,
            saved: &Credentials,
            _deadline: Instant,
        ) -> consent::ProviderResult<consent::TokenGrant> {
            assert_eq!(
                saved.refresh_token,
                self.next_refresh.replace("never-emit-rotated-refresh")
            );
            self.refreshes.set(self.refreshes.get() + 1);
            let mut renewed = grant("never-emit-renewed-access");
            renewed.refresh_token = Some("never-emit-rotated-refresh".into());
            Ok(renewed)
        }

        fn account(
            &self,
            token: &str,
            _deadline: Instant,
        ) -> consent::ProviderResult<consent::Account> {
            assert!(matches!(
                token,
                "never-emit-new-access" | "never-emit-renewed-access"
            ));
            self.account_reads.set(self.account_reads.get() + 1);
            if let Some(error) = self.account_errors.borrow_mut().pop_front() {
                return Err(error);
            }
            let permission_id = if self.different_account {
                "never-emit-other-account"
            } else {
                "never-emit-synthetic-account"
            };
            Ok(consent::Account {
                permission_id: permission_id.into(),
                label: Some("Synthetic User".into()),
            })
        }
    }

    fn grant(token: &str) -> consent::TokenGrant {
        consent::TokenGrant {
            access_token: token.into(),
            refresh_token: Some("never-emit-next-refresh".into()),
            expires_at: unix_seconds().unwrap() + 3600,
            exact_scope_returned: true,
        }
    }

    fn register(fixture: &Fixture) {
        let path = fixture.paths.credentials.join("drive-client.json");
        files::atomic_json(
            &path,
            &json!({
                "schema":1,
                "type":"google-desktop",
                "clientId":"fixture.apps.googleusercontent.com",
                "clientSecret":"never-emit-desktop-registration",
            }),
        )
        .unwrap();
        fs::set_permissions(path, fs::Permissions::from_mode(0o600)).unwrap();
    }

    fn run(fixture: &Fixture, request: &Value, provider: &impl consent::Provider) -> Value {
        let bytes = serde_json::to_vec(request).unwrap();
        fixture.report(run_with_provider(
            ModeReport::new(Operation::DriveCredential, ModeStatus::Unavailable),
            Some(fixture.config.clone()),
            &mut bytes.as_slice(),
            |_| Ok(()),
            provider,
        ))
    }

    fn begin(fixture: &Fixture, operation: Uuid) -> Value {
        fixture.run(&json!({
            "control_version":1,"action":"begin-consent","operation":operation,
            "expected_mode":fixture.token,"redirect_port":41351,
        }))
    }

    fn callback(begin: &Value) -> (Value, String) {
        assert_eq!(begin["outcome"], "consent-required", "{begin}");
        let url = begin["consent"]["authorization_url"].as_str().unwrap();
        let query: std::collections::BTreeMap<_, _> = url
            .strip_prefix("https://accounts.google.com/o/oauth2/v2/auth?")
            .unwrap()
            .split('&')
            .map(|item| item.split_once('=').unwrap())
            .collect();
        let decoded = |key| {
            percent_encoding::percent_decode_str(query[key])
                .decode_utf8()
                .unwrap()
        };
        assert_eq!(
            decoded("redirect_uri"),
            "http://127.0.0.1:41351/oauth/callback"
        );
        assert_eq!(decoded("scope"), APP_SCOPE);
        assert_eq!(decoded("code_challenge_method"), "S256");
        assert_eq!(decoded("access_type"), "offline");
        (
            json!({
                "control_version":1,"action":"finish-consent","operation":begin["operation"],
                "state":decoded("state"),"code":"never-emit-callback-code",
            }),
            decoded("code_challenge").into_owned(),
        )
    }

    #[test]
    fn connected_first_consent_and_renewal_report_only_verified_tablet_state() {
        use base64::engine::general_purpose::URL_SAFE_NO_PAD;
        use sha2::{Digest, Sha256};

        let mut fixture = Fixture::new();
        let operation = Uuid::new_v4();
        if option_env!("REMARKABLE_BUDDIES_GOOGLE_DESKTOP_CLIENT_ID").is_none() {
            assert_eq!(begin(&fixture, operation)["outcome"], "unsupported");
        }
        register(&fixture);
        let request = |fixture: &Fixture| {
            json!({
                "control_version":1,"action":"check-connection","expected_mode":fixture.token,
            })
        };
        assert_eq!(fixture.run(&request(&fixture))["outcome"], "not-connected");
        let (callback, challenge) = callback(&begin(&fixture, operation));
        assert_eq!(begin(&fixture, Uuid::new_v4())["outcome"], "busy");
        assert_eq!(
            fs::metadata(fixture.paths.credentials.join("drive-consent.json"))
                .unwrap()
                .mode()
                & 0o777,
            0o600
        );
        let provider = Provider::new(|redirect, verifier: &str, code| {
            assert_eq!(redirect, "http://127.0.0.1:41351/oauth/callback");
            assert_eq!(challenge, URL_SAFE_NO_PAD.encode(Sha256::digest(verifier)));
            assert_eq!(code, "never-emit-callback-code");
        });
        let mut wrong_state = callback.clone();
        wrong_state["state"] = json!("b".repeat(64));
        assert_eq!(
            run(&fixture, &wrong_state, &provider)["outcome"],
            "conflict"
        );
        assert_eq!(provider.calls.get(), 0);

        let completed = run(&fixture, &callback, &provider);
        assert_eq!(completed["outcome"], "verified", "{completed}");
        assert_eq!(completed["operation"], json!(operation));
        assert_eq!(completed["connection"]["account_verified"], true);
        assert_eq!(completed["connection"]["backup"]["mode"], "local-only");
        assert!(!fixture
            .paths
            .credentials
            .join("drive-consent.json")
            .exists());
        assert_eq!(run(&fixture, &callback, &provider)["outcome"], "conflict");
        assert_eq!(provider.calls.get(), 1);

        let saved = fs::read(fixture.target()).unwrap();
        assert_eq!(
            run(&fixture, &request(&fixture), &provider)["outcome"],
            "verified"
        );
        assert_eq!(saved, fs::read(fixture.target()).unwrap());
        let mut expired = decode(&saved).unwrap();
        expired.expires_at = unix_seconds().unwrap() - 1;
        fs::write(fixture.target(), serde_json::to_vec(&expired).unwrap()).unwrap();

        let store = Store::open_existing_for_mode(fixture.paths.clone()).unwrap();
        fixture.token = Fixture::choose(
            &store,
            SyncModeChoice::IsolatedBackup {
                binding_sha256: expired.binding_digest(),
            },
        );
        let snapshot = store.sync_mode_snapshot().unwrap();
        let Some(SyncMode::IsolatedBackup { backup, .. }) = snapshot.mode else {
            panic!("isolated mode");
        };
        files::atomic_json(&store.paths.data.join("sync/health.json"), &json!({
            "version":1,"mode":"isolated-backup","device":snapshot.device,"backup":Uuid::new_v4(),
            "status":SyncStatus::Current,"latest_verified":{
                "marker_sha256":"c".repeat(64),"complete_media":true,"verified_at_unix_seconds":1,
            },
        })).unwrap();
        drop(store);

        let refreshed = run(&fixture, &request(&fixture), &provider);
        assert_eq!(refreshed["outcome"], "verified", "{refreshed}");
        assert_eq!(
            refreshed["connection"]["backup"]["last_reported_status"],
            Value::Null
        );
        let renewed = decode(&fs::read(fixture.target()).unwrap()).unwrap();
        assert_eq!(renewed.binding_digest(), expired.binding_digest());
        assert_eq!(renewed.refresh_token, "never-emit-rotated-refresh");
        assert_eq!(provider.refreshes.get(), 1);

        let health = fixture.paths.data.join("sync/health.json");
        let mut value: Value = files::json(&health, 8192).unwrap();
        value["backup"] = json!(backup);
        files::atomic_json(&health, &value).unwrap();
        let status = run(&fixture, &request(&fixture), &provider);
        assert_eq!(
            status["connection"]["backup"]["last_reported_status"],
            "current"
        );
        assert_eq!(
            status["connection"]["backup"]["latest_verified"]["complete_media"],
            true
        );
        assert_eq!(provider.refreshes.get(), 1);
    }

    #[test]
    fn connected_cancellation_and_wrong_account_preserve_existing_grant() {
        let fixture = Fixture::new();
        register(&fixture);
        let prior = fixture.credential("never-emit-prior-access");
        assert_eq!(
            fixture.run(&fixture.apply("create", &fixture.inspect(), &prior))["outcome"],
            "verified"
        );
        let operation = Uuid::new_v4();
        let (submitted, _) = callback(&begin(&fixture, operation));
        let cancellation =
            json!({"control_version":1,"action":"cancel-consent","operation":operation});
        let provider = Provider::new(|_: &str, _: &str, _: &str| {
            assert_eq!(fixture.run(&cancellation)["outcome"], "cancelled");
        });
        assert_eq!(run(&fixture, &submitted, &provider)["outcome"], "conflict");
        assert_eq!(fs::read(fixture.target()).unwrap(), prior);
        assert_eq!(fixture.run(&cancellation)["outcome"], "no-pending-consent");

        let (submitted, _) = callback(&begin(&fixture, Uuid::new_v4()));
        let mut provider = Provider::new(|_: &str, _: &str, _: &str| {});
        provider.different_account = true;
        assert_eq!(run(&fixture, &submitted, &provider)["outcome"], "conflict");
        assert_eq!(fs::read(fixture.target()).unwrap(), prior);
        assert!(!fixture
            .paths
            .credentials
            .join("drive-consent.json")
            .exists());
    }

    fn isolated_grant() -> (Fixture, Vec<u8>) {
        let mut fixture = Fixture::new();
        register(&fixture);
        let grant = fixture.credential("never-emit-old-access");
        let create = fixture.apply("create", &fixture.inspect(), &grant);
        assert_eq!(fixture.run(&create)["outcome"], "verified");
        let store = Store::open_existing_for_mode(fixture.paths.clone()).unwrap();
        fixture.token = Fixture::choose(
            &store,
            SyncModeChoice::IsolatedBackup {
                binding_sha256: decode(&grant).unwrap().binding_digest(),
            },
        );
        (fixture, grant)
    }

    fn expired_connection() -> (Fixture, Value) {
        let (fixture, bytes) = isolated_grant();
        let mut saved = decode(&bytes).unwrap();
        saved.refresh_token = "never-emit-next-refresh".into();
        saved.expires_at = unix_seconds().unwrap() - 1;
        fs::write(fixture.target(), serde_json::to_vec(&saved).unwrap()).unwrap();
        let request =
            json!({"control_version":1,"action":"check-connection","expected_mode":fixture.token});
        (fixture, request)
    }

    #[test]
    fn connected_rotated_grant_recovers_an_interrupted_identity_read_and_reopens() {
        let (fixture, request) = expired_connection();
        let provider = Provider::new(|_, _, _| panic!("unexpected consent"));
        provider
            .account_errors
            .borrow_mut()
            .push_back(consent::ProviderError::Temporary);
        let checked = run(&fixture, &request, &provider);
        assert_eq!(checked["outcome"], "verified", "{checked}");
        assert_eq!(provider.account_reads.get(), 2);
        assert_eq!(provider.refreshes.get(), 1);
        let mut saved = decode(&fs::read(fixture.target()).unwrap()).unwrap();
        assert_eq!(saved.refresh_token, "never-emit-rotated-refresh");

        // A fresh maintenance invocation must renew using the installed replacement.
        saved.expires_at = unix_seconds().unwrap() - 1;
        fs::write(fixture.target(), serde_json::to_vec(&saved).unwrap()).unwrap();
        let reopened = run(&fixture, &request, &provider);
        assert_eq!(reopened["outcome"], "verified", "{reopened}");
        assert_eq!(provider.refreshes.get(), 2);
    }

    #[test]
    fn connected_rotation_never_publishes_without_a_verified_account() {
        use consent::ProviderError::{Temporary, Unavailable};
        for (errors, other_account, reads, outcome) in [
            (vec![Temporary, Temporary], false, 2, "unavailable"),
            (vec![Unavailable], false, 1, "unavailable"),
            (vec![Temporary], true, 2, "authorization-required"),
        ] {
            let (fixture, request) = expired_connection();
            let before = fs::read(fixture.target()).unwrap();
            let mut provider = Provider::new(|_, _, _| panic!("unexpected consent"));
            provider.different_account = other_account;
            provider.account_errors.borrow_mut().extend(errors);
            let checked = run(&fixture, &request, &provider);
            assert_eq!(checked["outcome"], outcome, "{checked}");
            assert_eq!(provider.refreshes.get(), 1);
            assert_eq!(provider.account_reads.get(), reads);
            assert_eq!(fs::read(fixture.target()).unwrap(), before);
        }
    }

    #[test]
    fn connected_reconnect_after_interrupted_remove_preserves_the_isolated_backup() {
        let (fixture, grant) = isolated_grant();
        let original = fixture.inspect();
        let remove = fixture.apply("remove", &original, &grant);
        let saved_binding = fixture.paths.credentials.join("drive-reconnect.json");

        // Until the reconnect record is durable, the credential must stay in place.
        symlink(fixture.target(), &saved_binding).unwrap();
        assert_eq!(fixture.run(&remove)["outcome"], "unsupported");
        assert_eq!(fs::read(fixture.target()).unwrap(), grant);
        fs::remove_file(&saved_binding).unwrap();

        let failed = fixture.with_hook(&remove, |phase| {
            if matches!(phase, Phase::BeforeSyscall) {
                return Err(Status::Unavailable);
            }
            Ok(())
        });
        assert_eq!(failed["outcome"], "unavailable");
        assert_eq!(fs::read(fixture.target()).unwrap(), grant);

        let lost = fixture.with_hook(&remove, |phase| {
            if matches!(phase, Phase::AfterSyscall) {
                return Err(Status::Unavailable);
            }
            Ok(())
        });
        assert_eq!(lost["outcome"], "outcome-unknown");
        assert_eq!(
            fixture.readback(&remove, json!({"kind":"absent"}))["outcome"],
            "desired-state-observed"
        );
        assert_eq!(fs::metadata(&saved_binding).unwrap().mode() & 0o777, 0o600);
        let binding_bytes = fs::read(&saved_binding).unwrap();
        let binding: Value = serde_json::from_slice(&binding_bytes).unwrap();
        assert!(!String::from_utf8_lossy(&binding_bytes).contains("never-emit"));
        assert_eq!(binding["collection"], json!(fixture.collection));
        assert_eq!(binding["backup"], original["mode"]["backup"]);
        assert!(!fixture.target().exists());

        let operation = Uuid::new_v4();
        let (submission, _) = callback(&begin(&fixture, operation));
        let mut provider = Provider::new(|_: &str, _: &str, _: &str| {});
        provider.different_account = true;
        assert_eq!(run(&fixture, &submission, &provider)["outcome"], "conflict");
        assert!(!fixture.target().exists());

        let (submission, _) = callback(&begin(&fixture, Uuid::new_v4()));
        provider.different_account = false;
        let reconnected = run(&fixture, &submission, &provider);
        assert_eq!(reconnected["outcome"], "verified", "{reconnected}");
        for field in ["mode", "mode_token", "epoch", "device"] {
            assert_eq!(reconnected["current"][field], original[field]);
        }
        let reopened = fixture.inspect();
        assert_eq!(reopened, reconnected["current"]);
        assert_eq!(
            reopened["slot"]["collection"],
            original["slot"]["collection"]
        );
        assert_eq!(
            reopened["slot"]["binding_sha256"],
            original["slot"]["binding_sha256"]
        );
        assert_eq!(fs::read(&saved_binding).unwrap(), binding_bytes);
    }

    #[test]
    fn connected_older_or_stale_isolated_binding_requires_recovery_before_consent() {
        let (fixture, grant) = isolated_grant();
        let original = fixture.inspect();
        // Reproduce a pre-upgrade removal, where only the mode digest survives.
        fs::remove_file(fixture.target()).unwrap();
        assert_eq!(
            begin(&fixture, Uuid::new_v4())["outcome"],
            "recovery-required"
        );
        assert!(!fixture
            .paths
            .credentials
            .join("drive-consent.json")
            .exists());

        let create = fixture.apply("create", &fixture.inspect(), &grant);
        assert_eq!(fixture.run(&create)["outcome"], "verified");
        let remove = fixture.apply("remove", &fixture.inspect(), &grant);
        assert_eq!(fixture.run(&remove)["outcome"], "verified");
        let (submission, _) = callback(&begin(&fixture, Uuid::new_v4()));
        let retained_file = fixture.paths.credentials.join("drive-reconnect.json");
        let mut stale: Value = files::json(&retained_file, 8192).unwrap();
        stale["epoch"] = json!(Uuid::new_v4());
        fs::write(&retained_file, serde_json::to_vec(&stale).unwrap()).unwrap();

        let provider = Provider::new(|_: &str, _: &str, _: &str| panic!("unexpected exchange"));
        assert_eq!(run(&fixture, &submission, &provider)["outcome"], "conflict");
        assert_eq!(
            begin(&fixture, Uuid::new_v4())["outcome"],
            "recovery-required"
        );
        assert!(!fixture.target().exists());
        assert_eq!(fixture.inspect()["mode"], original["mode"]);
    }

    #[test]
    fn connected_status_reads_from_the_running_owner_without_provider_or_writes() {
        let mut fixture = Fixture::new();
        let grant = fixture.credential("never-emit-running-access");
        let create = fixture.apply("create", &fixture.inspect(), &grant);
        assert_eq!(fixture.run(&create)["outcome"], "verified");
        let request = json!({"control_version":1,"action":"check-connection"});
        let provider = Provider::new(|_: &str, _: &str, _: &str| panic!("unexpected exchange"));
        assert_eq!(run(&fixture, &request, &provider)["outcome"], "observed");
        assert_eq!(provider.refreshes.get(), 0);

        let previous_token = fixture.token.clone();
        let owner = Arc::new(Store::open_existing_for_mode(fixture.paths.clone()).unwrap());
        fixture.token = Fixture::choose(
            &owner,
            SyncModeChoice::IsolatedBackup {
                binding_sha256: decode(&grant).unwrap().binding_digest(),
            },
        );
        let snapshot = owner.sync_mode_snapshot().unwrap();
        let Some(SyncMode::IsolatedBackup { backup, .. }) = snapshot.mode else {
            panic!("isolated mode");
        };
        let health_path = fixture.paths.data.join("sync/health.json");
        let mut health = json!({
            "version":1,"mode":"isolated-backup","device":snapshot.device,"backup":Uuid::new_v4(),
            "status":SyncStatus::Current,"latest_verified":{
                "marker_sha256":"c".repeat(64),"complete_media":true,"verified_at_unix_seconds":1,
            },
        });
        files::atomic_json(&health_path, &health).unwrap();
        assert_eq!(fixture.run(&request)["outcome"], "busy");

        let config = Config::load(Some(fixture.config.clone())).unwrap();
        let live = crate::config::personalization::start_live(&config, owner.clone()).unwrap();
        let stale_health = run(&fixture, &request, &provider);
        assert_eq!(stale_health["outcome"], "observed", "{stale_health}");
        assert_eq!(
            stale_health["connection"]["backup"]["last_reported_status"],
            Value::Null
        );

        health["backup"] = json!(backup);
        files::atomic_json(&health_path, &health).unwrap();
        let reported_at = unix_seconds().unwrap() - 120;
        let written = UNIX_EPOCH + std::time::Duration::from_secs(reported_at);
        fs::File::options()
            .write(true)
            .open(&health_path)
            .unwrap()
            .set_times(fs::FileTimes::new().set_modified(written))
            .unwrap();
        let observed = run(&fixture, &request, &provider);
        assert_eq!(observed["outcome"], "observed", "{observed}");
        assert_eq!(observed["current"]["slot"]["kind"], "present");
        assert_eq!(observed["current"]["mode_token"], fixture.token);
        assert_eq!(observed["disk_readback_verified"], true);
        assert_eq!(observed["connection"]["account_verified"], false);
        assert_eq!(observed["connection"]["account_label"], Value::Null);
        assert_eq!(
            observed["connection"]["backup"]["last_reported_status"],
            "current"
        );
        assert_eq!(
            observed["connection"]["backup"]["last_reported_at_unix_seconds"],
            reported_at
        );
        assert!(
            observed["connection"]["backup"]["last_reported_age_seconds"]
                .as_u64()
                .unwrap()
                >= 120
        );
        assert_eq!(
            observed["connection"]["backup"]["latest_verified"]["complete_media"],
            true
        );
        assert_eq!(provider.calls.get(), 0);
        assert_eq!(provider.refreshes.get(), 0);
        assert_eq!(fs::read(fixture.target()).unwrap(), grant);
        assert_eq!(files::json::<Value>(&health_path, 8192).unwrap(), health);

        let mut stale_request = request.clone();
        stale_request["expected_mode"] = previous_token;
        assert_eq!(fixture.run(&stale_request)["outcome"], "conflict");
        assert_eq!(begin(&fixture, Uuid::new_v4())["outcome"], "busy");
        drop(live);
        assert_eq!(fixture.run(&request)["outcome"], "busy");
    }
}

#[test]
fn fixed_selector_creates_then_reconnects_same_isolated_binding_and_removes() {
    let mut fixture = Fixture::new();
    let first = fixture.credential("never-emit-first-access");
    let second = fixture.credential("never-emit-second-access");
    let initial = fixture.inspect();
    assert_eq!(initial["slot"], json!({"kind":"absent"}));
    let create = fixture.apply("create", &initial, &first);
    assert_eq!(fixture.run(&create)["outcome"], "verified");
    assert_eq!(fs::read(fixture.target()).unwrap(), first);
    assert_eq!(
        fs::metadata(fixture.target()).unwrap().mode() & 0o777,
        0o600
    );
    assert_eq!(fixture.run(&create)["outcome"], "conflict");
    assert_eq!(fixture.inspect()["mode"], initial["mode"]);

    let store = Store::open_existing_for_mode(fixture.paths.clone()).unwrap();
    fixture.token = Fixture::choose(
        &store,
        SyncModeChoice::IsolatedBackup {
            binding_sha256: decode(&first).unwrap().binding_digest(),
        },
    );
    drop(store);
    let isolated = fixture.inspect();
    let replace = fixture.apply("replace", &isolated, &second);
    let result = fixture.run(&replace);
    assert_eq!(result["outcome"], "verified");
    assert_eq!(result["current"]["epoch"], isolated["epoch"]);
    assert_eq!(result["current"]["mode"], isolated["mode"]);
    assert_eq!(fs::read(fixture.target()).unwrap(), second);
    assert_eq!(fixture.run(&replace)["outcome"], "conflict");

    let remove = fixture.apply("remove", &fixture.inspect(), &second);
    assert_eq!(fixture.run(&remove)["outcome"], "verified");
    assert_eq!(
        fixture.readback(&remove, json!({"kind":"absent"}))["outcome"],
        "desired-state-observed"
    );
    assert!(!fixture.target().exists());
    assert_eq!(fixture.inspect()["mode_token"], isolated["mode_token"]);
    let reconnect = fixture.apply("create", &fixture.inspect(), &second);
    assert_eq!(fixture.run(&reconnect)["outcome"], "verified");
}

#[test]
fn exact_original_readback_handles_lost_ack_without_repeating_mutation() {
    let fixture = Fixture::new();
    let bytes = fixture.credential("never-emit-after-lost-ack");
    let create = fixture.apply("create", &fixture.inspect(), &bytes);
    let desired = json!({"kind":"present","sha256":digest(&bytes),
        "binding_sha256":decode(&bytes).unwrap().binding_digest(),"collection":fixture.collection});
    assert_eq!(
        fixture.readback(&create, desired.clone())["outcome"],
        "original-state-observed"
    );
    let failed = fixture.with_hook(&create, |phase| {
        if phase == Phase::BeforeReadback {
            Err(Status::Unavailable)
        } else {
            Ok(())
        }
    });
    assert_eq!(failed["outcome"], "outcome-unknown");
    assert_eq!(failed["disk_readback_verified"], false);
    let readback = fixture.readback(&create, desired);
    assert_eq!(readback["outcome"], "desired-state-observed");
    assert_eq!(readback["operation"], create["operation"]);
    assert_eq!(fs::read(fixture.target()).unwrap(), bytes);

    let mut config = fs::read(&fixture.config).unwrap();
    config.push(b'\n');
    fs::write(&fixture.config, config).unwrap();
    let original_slot = readback["current"]["slot"].clone();
    let desired = json!({"kind":"present","sha256":original_slot["sha256"],
        "binding_sha256":original_slot["binding_sha256"],"collection":fixture.collection});
    assert_eq!(fixture.readback(&create, desired)["outcome"], "unresolved");
}

#[test]
fn refuses_busy_unsafe_leaf_and_drift_before_publication() {
    let fixture = Fixture::new();
    let bytes = fixture.credential("never-emit-safe-only");
    let original = fixture.inspect();
    let create = fixture.apply("create", &original, &bytes);
    let live_store = Store::open_existing_for_mode(fixture.paths.clone()).unwrap();
    assert_eq!(fixture.run(&create)["outcome"], "busy");
    drop(live_store);
    let foreign = fixture.root.join("foreign");
    fs::write(&foreign, b"unrelated").unwrap();
    symlink(&foreign, fixture.target()).unwrap();
    assert_eq!(fixture.run(&create)["outcome"], "unsupported");
    assert_eq!(fs::read(&foreign).unwrap(), b"unrelated");
    fs::remove_file(fixture.target()).unwrap();
    fs::hard_link(&foreign, fixture.target()).unwrap();
    assert_eq!(fixture.run(&create)["outcome"], "unsupported");
    fs::remove_file(fixture.target()).unwrap();
    fs::write(fixture.target(), &bytes).unwrap();
    fs::set_permissions(fixture.target(), fs::Permissions::from_mode(0o644)).unwrap();
    assert_eq!(fixture.run(&create)["outcome"], "unsupported");
    assert_eq!(fs::read(fixture.target()).unwrap(), bytes);
    fs::remove_file(fixture.target()).unwrap();

    let result = fixture.with_hook(&create, |phase| {
        if phase == Phase::Staged {
            let mut config = fs::read(&fixture.config).unwrap();
            config.push(b'\n');
            fs::write(&fixture.config, config).unwrap();
        }
        Ok(())
    });
    assert_eq!(result["outcome"], "conflict");
    assert!(!fixture.target().exists());
    assert_eq!(fs::read_dir(&fixture.paths.credentials).unwrap().count(), 1); // only owner.json
}

#[test]
fn rejects_noncanonical_grant_and_input_file() {
    let fixture = Fixture::new();
    let bytes = fixture.credential("never-emit-bad");
    let original = fixture.inspect();
    let mut create = fixture.apply("create", &original, &bytes);
    let mut credential: Value = serde_json::from_slice(&bytes).unwrap();
    credential["scopes"] = json!([APP_SCOPE, "extra"]);
    create["change"]["credential_b64"] =
        json!(STANDARD.encode(serde_json::to_vec(&credential).unwrap()));
    assert_eq!(fixture.run(&create)["outcome"], "invalid-input");
    create["change"]["collection"] = json!(fixture.collection.simple().to_string());
    assert_eq!(fixture.run(&create)["outcome"], "invalid-input");
    let report = mode_maintenance::run(
        Operation::DriveCredential,
        Some(&fixture.config),
        Some(fixture.config.clone()),
        &mut b"".as_slice(),
    );
    assert_eq!(fixture.report(report)["outcome"], "invalid-input");
    assert!(!fixture.target().exists());
}
