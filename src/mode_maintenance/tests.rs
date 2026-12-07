use super::*;
use mode::SyncModeChoice;
use serde_json::{json, Value};
use std::fs;

struct Fixture(PathBuf);
impl Fixture {
    fn new() -> Self {
        Self(std::env::temp_dir().join(format!("mode-maintenance-{}", Uuid::new_v4())))
    }
    fn paths(&self) -> storage::StorePaths {
        storage::StorePaths {
            data: self.0.join("data"),
            cache: self.0.join("cache"),
            credentials: self.0.join("credentials"),
        }
    }
    fn store(&self) -> Arc<Store> {
        Arc::new(Store::open(self.paths()).unwrap())
    }
}
impl Drop for Fixture {
    fn drop(&mut self) {
        assert_eq!(self.0.parent(), Some(std::env::temp_dir().as_path()));
        let _ = fs::remove_dir_all(&self.0);
    }
}
fn choice(index: usize) -> SyncModeChoice {
    match index {
        0 => SyncModeChoice::LocalOnly,
        1 => SyncModeChoice::IsolatedBackup {
            binding_sha256: storage::digest(b"fixture"),
        },
        _ => SyncModeChoice::SharedGroup {
            group: Uuid::new_v4(),
            binding_sha256: storage::digest(b"fixture"),
            root_id: "fixture-root".into(),
        },
    }
}
fn set(store: &Store, choice: SyncModeChoice) -> SyncModeReceipt {
    store
        .set_sync_mode(
            &store.sync_mode_snapshot().unwrap().token,
            Uuid::new_v4(),
            choice,
        )
        .unwrap()
}
fn report_value(report: Report) -> Value {
    let mut bytes = Vec::new();
    report.write_to(&mut bytes).unwrap();
    serde_json::from_slice(&bytes).unwrap()
}

#[test]
fn connected_backup_read_honors_the_installed_provider_gate_and_fixed_stdin() {
    let operation = Uuid::new_v4();
    let mut input = json!({
        "control_version":1,"operation":operation,"action":"list",
        "expected_mode":{"actor":Uuid::new_v4(),"sha256":"1".repeat(64)},"budget_ms":10_000,
    });
    let call = |path: &str, request: &Value| {
        let bytes = serde_json::to_vec(request).unwrap();
        report_value(run(
            Operation::ReadIsolatedBackup,
            Some(Path::new(path)),
            None,
            &mut bytes.as_slice(),
        ))
    };
    let report = call("-", &input);
    assert_eq!(report["status"], "unsupported");
    assert_eq!(
        report["isolated_backup_read"],
        json!({
            "action":"list","operation":operation,"outcome":"provider-binding-unqualified",
        })
    );
    assert_eq!(call("input.json", &input)["status"], "invalid-input");
    input["action"] = json!("select");
    assert_eq!(call("-", &input)["status"], "invalid-input");
    input["action"] = json!("download");
    input["revision"] = json!("2".repeat(64));
    input["marker_sha256"] = json!("3".repeat(64));
    assert_eq!(call("-", &input)["status"], "invalid-input");
    let bytes = serde_json::to_vec(&input).unwrap();
    let mut output = Vec::new();
    write_cli(
        Operation::DownloadIsolatedBackup,
        Some(Path::new("-")),
        None,
        &mut bytes.as_slice(),
        &mut output,
    )
    .unwrap();
    let report: Value = serde_json::from_slice(&output).unwrap();
    assert_eq!(report["status"], "unsupported");
    assert_eq!(report["operation"], "download-isolated-backup");
    assert_eq!(
        report["isolated_backup_read"]["outcome"],
        "provider-binding-unqualified"
    );
}
fn validated(value: &Value) -> Validated {
    serde_json::from_value::<Request>(value.clone())
        .unwrap()
        .validate()
        .unwrap()
}

#[test]
fn provision_command_uses_original_and_preserves_the_inspect_shape() {
    use crate::storage::drive::shared_fixture::Wire;
    let fixture = Fixture::new();
    let store = fixture.store();
    let wire = Wire::new();
    let group = Uuid::new_v4();
    let credential = store.paths.credentials.join("drive.json");
    let grant = wire.install_grant(credential.clone(), group);
    let receipt = set(
        &store,
        SyncModeChoice::IsolatedBackup {
            binding_sha256: grant,
        },
    );
    let config = fixture.0.join("config.json");
    files::atomic_json(&config, &json!({"paths":fixture.paths()})).unwrap();
    let bytes = serde_json::to_vec(&json!({
        "control_version":1, "operation":Uuid::new_v4(), "expected":store.sync_mode_snapshot().unwrap().token,
    })).unwrap();
    let operation = Operation::ProvisionIsolatedBackup;
    let capture = |label: &str, report: Report| -> Value {
        let mut frame = Vec::new();
        report.write_to(&mut frame).unwrap();
        assert!(frame.ends_with(b"\n"));
        println!(
            "isolated-wire {label} {}",
            std::str::from_utf8(&frame).unwrap().trim_end_matches('\n')
        );
        serde_json::from_slice(&frame).unwrap()
    };
    println!(
        "isolated-wire request {}",
        std::str::from_utf8(&bytes).unwrap()
    );
    let invoke = |mut data: &[u8]| {
        run_with_provision(
            operation,
            Some(Path::new("-")),
            Some(config.clone()),
            &mut data,
            |store, request, config| {
                isolated_provision::run_with(
                    store,
                    request,
                    config,
                    Ok(wire.client(credential.clone(), group)),
                )
            },
        )
    };
    let busy = report_value(invoke(&bytes));
    assert_eq!(busy["status"], "busy");
    drop(store);
    let gate = capture(
        "unqualified",
        run(
            operation,
            Some(Path::new("-")),
            Some(config.clone()),
            &mut bytes.as_slice(),
        ),
    );
    assert_eq!(
        gate["data"]["isolated_root"]["outcome"],
        "provider-binding-unqualified"
    );
    assert!(wire.requests().is_empty());
    assert_eq!(
        report_value(invoke(br#"{"control_version":1,"control_version":1}"#))["status"],
        "invalid-input"
    );
    let valid = capture("current", invoke(&bytes));
    assert_eq!(valid["status"], "ok");
    assert_eq!(valid["data"]["isolated_root"]["outcome"], "root-verified");
    assert_eq!(
        valid["data"]["isolated_root"]["epoch"],
        receipt.epoch.to_string()
    );
    assert!(valid["data"]["receipt"].is_null());
    assert_eq!(valid["activation_performed"], false);
    assert!(!valid.to_string().contains("generated-1"));
    let reopened = fixture.store();
    set(&reopened, SyncModeChoice::LocalOnly);
    drop(reopened);
    let historical = capture("historical", invoke(&bytes));
    assert_eq!(historical["status"], "ok");
    assert_eq!(
        historical["data"]["isolated_root"]["currency"],
        "historical"
    );
    assert_eq!(
        historical["data"]["current_snapshot"]["mode"]["kind"],
        "local-only"
    );
    assert_eq!(wire.slot_posts().len(), 1);
    let different = serde_json::to_vec(&json!({
        "control_version":1,"operation":Uuid::new_v4(),
        "expected":serde_json::from_slice::<Value>(&bytes).unwrap()["expected"],
    }))
    .unwrap();
    let stale = report_value(invoke(&different));
    assert_eq!(stale["status"], "conflict");
    assert!(stale["data"].is_object() && stale["data"].get("isolated_root").is_none());
    let inspect = report_value(run(Operation::Inspect, None, Some(config), &mut &[][..]));
    assert!(inspect["data"].get("isolated_root").is_none());
    assert_eq!(inspect["status"], "ok");
}

#[test]
fn output_holds_current_mode_and_whole_store_through_success_or_prefix_failure() {
    struct Writer {
        store: Arc<Store>,
        calls: usize,
        bytes: Vec<u8>,
        fail: bool,
    }
    impl Write for Writer {
        fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
            self.calls += 1;
            assert!(self
                .store
                .set_sync_mode(
                    &self.store.sync_mode_snapshot().unwrap().token,
                    Uuid::new_v4(),
                    SyncModeChoice::LocalOnly
                )
                .is_err());
            assert!(matches!(
                Store::open_existing_for_mode(self.store.paths.clone()),
                Err(Refusal::Busy)
            ));
            if self.fail && self.calls == 2 {
                return Err(std::io::ErrorKind::BrokenPipe.into());
            }
            let count = if self.fail {
                7.min(bytes.len())
            } else {
                bytes.len()
            };
            self.bytes.extend_from_slice(&bytes[..count]);
            Ok(count)
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }
    for index in 0..4 {
        let fixture = Fixture::new();
        let store = fixture.store();
        if index > 0 {
            set(&store, choice(index - 1));
        }
        let report = finish(Operation::Inspect, Status::Ok, store.clone(), None);
        let expected = report.encoded().unwrap();
        let mut writer = Writer {
            store: store.clone(),
            calls: 0,
            bytes: vec![],
            fail: index == 3,
        };
        let result = report.write_to(&mut writer);
        if writer.fail {
            assert!(result.is_err());
            assert_eq!(writer.calls, 2);
            assert_eq!(writer.bytes, expected[..7]);
        } else {
            result.unwrap();
            assert_eq!(writer.bytes, expected);
        }
        // Report was consumed: no mode guard remains after either result.
        set(&store, SyncModeChoice::LocalOnly);
        drop(writer);
        drop(store);
        Store::open_existing_for_mode(fixture.paths()).unwrap();
    }
}

#[test]
fn original_uncertain_request_replays_history_without_fresh_precondition_or_second_commit() {
    let fixture = Fixture::new();
    let store = fixture.store();
    let request = json!({"operation":Uuid::new_v4(),"expected":store.sync_mode_snapshot().unwrap().token,"choice":choice(1)});
    store.set_fault(storage::Fault::AfterCommit).unwrap();
    let failed = report_value(choose(store.clone(), validated(&request)));
    assert_eq!(failed["status"], "failed");
    assert!(failed["data"]["receipt"].is_null());
    let path = fixture.paths().data.join("sync/mode.json");
    let first_bytes = fs::read(&path).unwrap();
    assert_eq!(
        serde_json::from_slice::<Value>(&first_bytes).unwrap()["transitions"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    let recovered = report_value(choose(store.clone(), validated(&request)));
    assert_eq!(recovered["status"], "ok");
    assert_eq!(recovered["data"]["receipt_status"], "current");
    assert_eq!(fs::read(&path).unwrap(), first_bytes);
    let old_receipt = recovered["data"]["receipt"].clone();
    let later = set(&store, SyncModeChoice::LocalOnly);
    let later_bytes = fs::read(&path).unwrap();
    let old = report_value(choose(store.clone(), validated(&request)));
    assert_eq!(old["data"]["receipt"], old_receipt);
    assert_eq!(old["data"]["receipt_status"], "historical");
    assert_eq!(old["data"]["current_snapshot"]["epoch"], json!(later.epoch));
    assert_eq!(
        old["data"]["current_snapshot"]["mode"]["kind"],
        "local-only"
    );
    assert_eq!(fs::read(&path).unwrap(), later_bytes);
    let mut changed = request.clone();
    changed["choice"] = json!(choice(0));
    assert_eq!(
        report_value(choose(store.clone(), validated(&changed)))["status"],
        "conflict"
    );
    assert_eq!(fs::read(&path).unwrap(), later_bytes);
}

#[test]
fn ordinary_runtime_owns_both_guards_and_refuses_explicit_or_selected_modes() {
    for index in 0..4 {
        let fixture = Fixture::new();
        let store = fixture.store();
        if index > 0 {
            set(&store, choice(index - 1));
        }
        if index >= 2 {
            assert!(admit_ordinary(&store, false).is_err());
            continue;
        }
        let guard = admit_ordinary(&store, false).unwrap();
        assert!(store
            .set_sync_mode(
                &store.sync_mode_snapshot().unwrap().token,
                Uuid::new_v4(),
                choice(1)
            )
            .is_err());
        let memory = crate::memory::selected::SelectedMemory::new(
            store.clone(),
            crate::memory::catalog::Identity {
                group: Uuid::new_v4(),
                profile: Uuid::new_v4(),
                binding_sha256: storage::digest(b"fixture"),
            },
        )
        .unwrap();
        assert!(memory
            .initialize_selection(crate::memory::selected::InitializeSelection {
                operation: Uuid::new_v4(),
                accepted_base_sha256: storage::digest(b"fixture"),
                registrations: vec![],
            })
            .is_err());
        drop(guard);
        if index == 0 {
            drop(admit_ordinary(&store, true).unwrap());
        }
        if index == 1 {
            assert!(admit_ordinary(&store, true).is_err());
        }
        // No leaked lease after rejection or guard cleanup.
        set(&store, choice(1));
    }
}

#[test]
fn a_live_legacy_publisher_is_reported_busy_without_stopping_or_rebasing_it() {
    let fixture = Fixture::new();
    let store = fixture.store();
    let request = json!({"operation":Uuid::new_v4(),"expected":store.sync_mode_snapshot().unwrap().token,"choice":choice(0)});
    let publisher = store.legacy_publisher_lease().unwrap();
    assert_eq!(
        report_value(choose(store.clone(), validated(&request)))["status"],
        "busy"
    );
    assert!(store.sync_mode_snapshot().unwrap().mode.is_none());
    assert!(!fixture.paths().data.join("sync/mode.json").exists());
    drop(publisher);
    assert_eq!(
        report_value(choose(store, validated(&request)))["status"],
        "ok"
    );
}

#[test]
fn selected_aware_opener_preserves_legacy_refusal_and_ordinary_startup_cannot_fallback() {
    let fixture = Fixture::new();
    let store = fixture.store();
    let identity = crate::memory::catalog::Identity {
        group: Uuid::new_v4(),
        profile: Uuid::new_v4(),
        binding_sha256: storage::digest(b"fixture"),
    };
    let memory =
        crate::memory::selected::SelectedMemory::new(store.clone(), identity.clone()).unwrap();
    memory
        .initialize_selection(crate::memory::selected::InitializeSelection {
            operation: Uuid::new_v4(),
            accepted_base_sha256: storage::digest(b"fixture"),
            registrations: vec![],
        })
        .unwrap();
    let current = fs::read(fixture.paths().data.join("CURRENT")).unwrap();
    assert!(admit_ordinary(&store, false).is_err());
    drop(memory);
    drop(store);
    assert!(matches!(
        Store::open_existing(fixture.paths()),
        Err(Refusal::Unsupported)
    ));
    let opened = Arc::new(Store::open_existing_for_mode(fixture.paths()).unwrap());
    assert!(admit_ordinary(&opened, false).is_err());
    let value = report_value(finish(Operation::Inspect, Status::Ok, opened, None));
    assert_eq!(value["status"], "ok");
    assert_eq!(
        fs::read(fixture.paths().data.join("CURRENT")).unwrap(),
        current
    );
}

#[test]
fn unsupported_input_never_reads_and_only_exact_trusted_errors_are_classified() {
    struct MustNotRead;
    impl Read for MustNotRead {
        fn read(&mut self, _: &mut [u8]) -> std::io::Result<usize> {
            panic!("unexpected input read")
        }
    }
    for operation in [Operation::Initialize, Operation::Inspect] {
        assert_eq!(
            run(operation, Some(Path::new("-")), None, &mut MustNotRead).status,
            Status::InvalidInput
        );
    }
    assert!(SyncModeToken::from_maintenance_request(Uuid::nil(), storage::digest(b"x")).is_err());
    assert!(SyncModeToken::from_maintenance_request(Uuid::new_v4(), "bad".into()).is_err());
    assert_eq!(
        mutation_status(&anyhow::anyhow!("stale mode token")),
        Status::Conflict
    );
    assert_eq!(
        mutation_status(&anyhow::anyhow!("private prefix stale mode token")),
        Status::Failed
    );
}

#[test]
fn admitted_memory_pins_exact_local_lifetime_until_final_provider_drop() {
    let fixture = Fixture::new();
    let store = fixture.store();
    let other_fixture = Fixture::new();
    let other = other_fixture.store();
    let lifetime = Arc::new(admit_local_dispatch(&store).unwrap());
    assert!(
        crate::memory::LocalMemory::admitted_local(other, Uuid::new_v4(), lifetime.clone())
            .is_err()
    );
    let provider = Arc::new(
        crate::memory::LocalMemory::admitted_local(store.clone(), Uuid::new_v4(), lifetime.clone())
            .unwrap(),
    );
    drop(lifetime);
    assert!(store.legacy_publisher_lease().is_err());
    assert!(store
        .set_sync_mode(
            &store.sync_mode_snapshot().unwrap().token,
            Uuid::new_v4(),
            choice(1)
        )
        .is_err());
    let final_provider = provider.clone();
    drop(provider);
    assert!(store.legacy_publisher_lease().is_err());
    drop(final_provider);
    assert!(store.legacy_publisher_lease().is_ok());
    assert!(store
        .set_sync_mode(
            &store.sync_mode_snapshot().unwrap().token,
            Uuid::new_v4(),
            choice(1)
        )
        .is_ok());
}

#[test]
fn ordinary_memory_admits_ready_notebook_without_relaxing_legacy() {
    let fixture = Fixture::new();
    let store = Arc::new(Store::prepare_notebook(fixture.paths()).unwrap());
    assert!(store.legacy_sync_lease().is_err());
    assert!(crate::memory::LocalMemory::new_local(store.clone(), Uuid::new_v4()).is_err());
    let lifetime = Arc::new(admit_local_dispatch(&store).unwrap());
    let memory =
        crate::memory::LocalMemory::admitted_local(store.clone(), Uuid::new_v4(), lifetime)
            .unwrap();
    use crate::memory::Provider;
    assert_eq!(
        memory
            .query(&crate::memory::Query::new("source".into(), 1))
            .unwrap()
            .status,
        crate::memory::Status::CompleteEmpty
    );
    drop(memory);
    let current = fs::read(store.paths.data.join("CURRENT")).unwrap();
    drop(store);
    let opened = Store::open_existing_for_ready_notebook_receiving(fixture.paths()).unwrap();
    assert_eq!(
        fs::read(opened.paths.data.join("CURRENT")).unwrap(),
        current
    );
    drop(opened);
    let legacy = Fixture::new();
    drop(legacy.store());
    let current = fs::read(legacy.paths().data.join("CURRENT")).unwrap();
    assert!(Store::open_existing_for_ready_notebook_receiving(legacy.paths()).is_err());
    assert_eq!(
        fs::read(legacy.paths().data.join("CURRENT")).unwrap(),
        current
    );
}

#[test]
fn ready_receiving_refuses_remote_mode_and_retained_selection_without_repair() {
    for variant in 0..5 {
        let fixture = Fixture::new();
        let mode = if variant < 2 {
            let legacy = fixture.store();
            set(&legacy, choice(variant + 1));
            let path = legacy.paths.data.join("sync/mode.json");
            let bytes = fs::read(&path).unwrap();
            fs::remove_file(path).unwrap();
            drop(legacy);
            Some(bytes)
        } else {
            None
        };
        let store = Arc::new(Store::prepare_notebook(fixture.paths()).unwrap());
        // Deliberately construct an invalid ready-store fixture, without widening
        // the production transition API that correctly refuses generation 4.
        if let Some(bytes) = mode {
            fs::write(store.paths.data.join("sync/mode.json"), bytes).unwrap();
        }
        let generations = store.paths.data.join("generations");
        let generation = fs::read_dir(&generations)
            .unwrap()
            .next()
            .unwrap()
            .unwrap()
            .path();
        if variant == 2 {
            fs::create_dir_all(generation.join("selection-history")).unwrap();
            fs::write(generation.join("selection-history/held.json"), b"{}").unwrap();
        }
        if variant == 3 {
            fs::write(generation.join("notebook-feature.json"), b"{}").unwrap();
        }
        if variant == 4 {
            fs::remove_file(generation.join("notebook-feature.json")).unwrap();
        }
        let current = fs::read(store.paths.data.join("CURRENT")).unwrap();
        let format = fs::read(generation.join("format.json")).unwrap();
        let marker = fs::read(generation.join("notebook-feature.json")).ok();
        drop(store);
        assert!(Store::open_existing_for_ready_notebook_receiving(fixture.paths()).is_err());
        assert_eq!(
            fs::read(fixture.paths().data.join("CURRENT")).unwrap(),
            current
        );
        assert_eq!(fs::read(generation.join("format.json")).unwrap(), format);
        assert_eq!(
            fs::read(generation.join("notebook-feature.json")).ok(),
            marker
        );
        if variant == 2 {
            assert_eq!(
                fs::read(generation.join("selection-history/held.json")).unwrap(),
                b"{}"
            );
        }
    }
}
