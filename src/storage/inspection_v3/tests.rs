use super::*;
use serde_json::Value;

#[test]
fn decimal_byte_totals_preserve_large_values_and_null_only_the_overflow() {
    use super::report::{Bytes, Count};
    assert_eq!(
        serde_json::to_string(&Count(u64::MAX)).unwrap(),
        "\"18446744073709551615\""
    );
    let mut bytes = Bytes::default();
    bytes.add(9_007_199_254_740_993);
    assert_eq!(
        serde_json::to_string(&bytes).unwrap(),
        "\"9007199254740993\""
    );
    bytes.add(u64::MAX);
    assert_eq!(serde_json::to_string(&bytes).unwrap(), "null");
    assert_eq!(serde_json::to_string(&Count(2)).unwrap(), "\"2\"");
}

#[cfg(not(target_os = "linux"))]
#[test]
fn unsupported_platform_does_not_inspect_or_initialize_roots() {
    let root = std::env::temp_dir().join(format!("report3-absent-{}", uuid::Uuid::new_v4()));
    let paths = StorePaths {
        data: root.join("data"),
        cache: root.join("cache"),
        credentials: root.join("credentials"),
    };
    let mut bytes = vec![];
    inspect_owned_data(&paths).write_to(&mut bytes).unwrap();
    let v: Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(v["status"], "unsupported");
    assert_eq!(v["lease_identity_check"], "unavailable");
    assert!(!root.exists());
}

#[cfg(target_os = "linux")]
mod linux_controls {
    use super::*;
    use crate::storage::{self, Store, Uuid};
    use std::{
        collections::BTreeMap,
        fs,
        io::{self, Write},
        path::{Path, PathBuf},
    };
    struct Fixture(PathBuf);
    impl Fixture {
        fn new() -> Self {
            Self(std::env::temp_dir().join(format!("report3-{}", Uuid::new_v4())))
        }
        fn paths(&self) -> StorePaths {
            StorePaths {
                data: self.0.join("data"),
                cache: self.0.join("cache"),
                credentials: self.0.join("credentials"),
            }
        }
        fn generation(&self) -> PathBuf {
            let id: Uuid = storage::files::json(&self.paths().data.join("CURRENT"), 128).unwrap();
            self.paths().data.join("generations").join(id.to_string())
        }
        fn report(&self) -> Value {
            let mut bytes = vec![];
            inspect_owned_data(&self.paths())
                .write_to(&mut bytes)
                .unwrap();
            assert!(bytes.len() <= 32768 && bytes.ends_with(b"\n"));
            let v: Value = serde_json::from_slice(&bytes).unwrap();
            assert_eq!(v.as_object().unwrap().len(), 26);
            v
        }
        fn snapshot(&self) -> BTreeMap<PathBuf, Vec<u8>> {
            fn visit(path: &Path, all: &mut BTreeMap<PathBuf, Vec<u8>>) {
                if path.exists() {
                    for entry in fs::read_dir(path).unwrap() {
                        let path = entry.unwrap().path();
                        if path.is_dir() {
                            visit(&path, all);
                        } else {
                            all.insert(path.clone(), fs::read(&path).unwrap());
                        }
                    }
                }
            }
            let mut all = BTreeMap::new();
            visit(&self.0, &mut all);
            all
        }
    }
    impl Drop for Fixture {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }
    #[test]
    fn complete_empty_legacy_and_notebook_are_distinct_and_read_only() {
        let f = Fixture::new();
        drop(Store::open(f.paths()).unwrap());
        let before = f.snapshot();
        let legacy = f.report();
        assert_eq!(f.snapshot(), before);
        assert_eq!(legacy["status"], "complete");
        assert_eq!(legacy["current_generation_format"], 1);
        assert_eq!(legacy["observed_domains"].as_object().unwrap().len(), 6);
        assert_eq!(legacy["storage"].as_object().unwrap().len(), 8);
        assert_eq!(
            legacy["observed_notebook_records"]
                .as_object()
                .unwrap()
                .len(),
            3
        );
        drop(Store::prepare_notebook(f.paths()).unwrap());
        let before = f.snapshot();
        let notebook = f.report();
        assert_eq!(f.snapshot(), before);
        assert_eq!(notebook["status"], "complete");
        assert_eq!(notebook["current_generation_format"], 4);
        assert_eq!(
            notebook["complete_apparent_bytes"],
            notebook["observed_apparent_bytes"]
        );
        let old = storage::inspection::inspect_owned_data(&f.paths());
        assert_eq!(serde_json::to_value(old).unwrap()["status"], "unsupported");
    }
    #[test]
    fn source_target_accounting_requires_a_complete_ordinary_preparation() {
        use crate::conversation::{target_source, Ledger};
        use std::sync::Arc;

        for upgrade in [false, true] {
            let f = Fixture::new();
            if upgrade {
                let store = Store::open(f.paths()).unwrap();
                store
                    .set_sync_mode(
                        &store.sync_mode_snapshot().unwrap().token,
                        Uuid::new_v4(),
                        storage::sync::mode::SyncModeChoice::LocalOnly,
                    )
                    .unwrap();
                drop(store);
                drop(Store::prepare_notebook(f.paths()).unwrap());
            }
            let config = crate::config::Config {
                paths: f.paths(),
                ..Default::default()
            };
            let store = Store::open_source_target_startup(&config).unwrap();
            let ledger = Ledger::new(Arc::new(store));
            target_source::tests::populate(&ledger);
            drop(ledger);

            let before = f.snapshot();
            let report = f.report();
            assert_eq!(f.snapshot(), before);
            assert_eq!(report["status"], "complete", "{report}");
            assert_eq!(report["current_generation_format"], 6);
            let bytes: usize = before
                .iter()
                .filter(|(p, _)| {
                    p.starts_with(&config.paths.data) || p.starts_with(&config.paths.cache)
                })
                .map(|(_, contents)| contents.len())
                .sum();
            assert_eq!(report["complete_apparent_bytes"], bytes.to_string());
            for domain in ["conversation", "source"] {
                let count = &report["observed_domains"][domain]["observed_record_files"];
                assert!(count.as_str().unwrap().parse::<u64>().unwrap() > 0);
            }

            let path = f.generation().join("source-target-preparation.json");
            if upgrade {
                // The old notebook keeps its own preparation after CURRENT moves.
                let next = Uuid::new_v4();
                Store::create_generation(&config.paths.data, next).unwrap();
                storage::files::atomic_json(&config.paths.data.join("CURRENT"), &next).unwrap();
                drop(Store::open(f.paths()).unwrap());
                let retained = f.report();
                assert_eq!(retained["status"], "complete", "{retained}");
                assert_eq!(
                    retained["retained_generation_formats"],
                    serde_json::json!([6])
                );
            }
            let mut original: Value = serde_json::from_slice(&before[&path]).unwrap();
            original["complete"] = false.into();
            storage::files::atomic_json(&path, &original).unwrap();
            let interrupted = f.snapshot();
            let report = f.report();
            assert_ne!(report["status"], "complete");
            assert!(report["complete_apparent_bytes"].is_null());
            assert_eq!(f.snapshot(), interrupted);
        }
    }
    #[test]
    fn isolated_checkpoint_inventory_is_bounded_and_does_not_follow_links() {
        let f = Fixture::new();
        let store = Store::open(f.paths()).unwrap();
        store
            .set_sync_mode(
                &store.sync_mode_snapshot().unwrap().token,
                Uuid::new_v4(),
                storage::sync::mode::SyncModeChoice::IsolatedBackup {
                    binding_sha256: storage::digest(b"fixture grant"),
                },
            )
            .unwrap();
        let Some(storage::sync::mode::SyncMode::IsolatedBackup { backup, .. }) =
            store.sync_mode_snapshot().unwrap().mode
        else {
            panic!("isolated mode absent")
        };
        drop(store);
        let baseline = f.report();
        let parent = f.paths().data.join("sync/isolated");
        let root = parent.join(backup.to_string());
        storage::files::directory(&root).unwrap();
        fs::write(root.join("publisher.json"), b"PRIVATE_PROVIDER_ID").unwrap();
        fs::write(root.join("publisher.lock"), b"").unwrap();
        fs::write(root.join(format!(".stage-{}", Uuid::new_v4())), b"staged").unwrap();
        let report = f.report();
        assert_eq!(report["status"], "complete");
        assert_eq!(
            report["observed_files"]
                .as_str()
                .unwrap()
                .parse::<u64>()
                .unwrap(),
            baseline["observed_files"]
                .as_str()
                .unwrap()
                .parse::<u64>()
                .unwrap()
                + 3
        );
        assert!(!report.to_string().contains("PRIVATE_PROVIDER_ID"));
        assert!(!report.to_string().contains(&backup.to_string()));
        let foreign = root.join("unexpected");
        fs::create_dir(&foreign).unwrap();
        fs::write(foreign.join("publisher.json"), b"foreign contents").unwrap();
        std::os::unix::fs::symlink(&root, parent.join(Uuid::new_v4().to_string())).unwrap();
        let other = parent.join(Uuid::new_v4().to_string());
        fs::create_dir(&other).unwrap();
        std::os::unix::fs::symlink(root.join("publisher.json"), other.join("publisher.json"))
            .unwrap();
        let report_with_foreign = f.report();
        assert_eq!(report_with_foreign["status"], "partial");
        assert_eq!(report_with_foreign["issues"]["unexpected-entry"], "1");
        assert_eq!(report_with_foreign["issues"]["unsafe-entry"], "2");
        assert_eq!(
            report_with_foreign["observed_files"],
            report["observed_files"]
        );
    }
    #[test]
    fn retained_notebook_and_feedback_inside_current_four_have_independent_bindings() {
        use crate::{conversation::AttemptReason, unassociated_feedback::Feedback};
        let f = Fixture::new();
        let feedback = Feedback::prepare(f.paths()).unwrap();
        feedback
            .retain(Uuid::new_v4(), 1, AttemptReason::Canceled, false)
            .unwrap();
        drop(feedback);
        drop(Store::prepare_notebook(f.paths()).unwrap());
        let v = f.report();
        assert_eq!(v["status"], "complete");
        assert_eq!(
            v["observed_domains"]["unassociated-feedback"]["observed_record_files"],
            "1"
        );
        let legacy = Uuid::new_v4();
        Store::create_generation(&f.paths().data, legacy).unwrap();
        storage::files::atomic_json(&f.paths().data.join("CURRENT"), &legacy).unwrap();
        let before = f.snapshot();
        let v = f.report();
        assert_eq!(v["status"], "complete");
        assert_eq!(v["current_generation_format"], 1);
        assert_eq!(v["retained_generation_formats"], serde_json::json!([4]));
        assert_eq!(f.snapshot(), before);
    }
    fn initialize_selected_metadata(store: &Store, root: &Path) {
        use storage::{
            digest,
            selection::{self, SelectionChange, SelectionScope},
            Envelope, Kind, Namespace, Scope,
        };
        let generation = store.inner.lock().unwrap().generation;
        selection::prepare_generation(root, store.actor_id, generation).unwrap();
        let record = Envelope {
            envelope_version: 1,
            namespace: Namespace::SubjectMemory,
            domain_schema_version: 1,
            record_id: Uuid::new_v4(),
            revision_id: Uuid::new_v4(),
            parents: Default::default(),
            operation_id: Uuid::new_v4(),
            actor_id: store.actor_id,
            kind: Kind::Value,
            payload: serde_json::json!({"fixture":"selected-metadata"}),
            media_descriptors: vec![],
        };
        let (mut selected, objects) =
            Store::ordinary_transaction(vec![record], BTreeMap::new()).unwrap();
        selected.scope = Scope::SelectedRecords;
        store
            .initialize_selected(
                &SelectionScope {
                    group: Uuid::new_v4(),
                    key_sha256: digest(b"fixture-key"),
                    binding_sha256: digest(b"fixture-binding"),
                },
                SelectionChange {
                    operation: Uuid::new_v4(),
                    accepted_base_sha256: digest(b"fixture-base"),
                    selected,
                    retained: vec![],
                },
                objects,
            )
            .unwrap();
    }
    #[test]
    fn new_v3_observes_current_two_and_three_with_real_selected_feedback_composition() {
        use crate::{conversation::AttemptReason, unassociated_feedback::Feedback};
        for feedback_feature in [false, true] {
            let f = Fixture::new();
            if feedback_feature {
                let feedback = Feedback::prepare(f.paths()).unwrap();
                feedback
                    .retain(Uuid::new_v4(), 1, AttemptReason::Canceled, false)
                    .unwrap();
                drop(feedback);
                let standalone = f.report();
                assert_eq!(standalone["status"], "complete");
                assert_eq!(standalone["current_generation_format"], 3);
            }
            let store = Store::open(f.paths()).unwrap();
            initialize_selected_metadata(&store, &f.generation());
            drop(store);
            let before = f.snapshot();
            let v = f.report();
            assert_eq!(f.snapshot(), before);
            assert_eq!(v["status"], "complete");
            assert_eq!(
                v["current_generation_format"],
                if feedback_feature { 3 } else { 2 }
            );
            // The selected pointer and its accepted history reference the same
            // immutable metadata object: it is one observed record, not two.
            assert_eq!(
                v["observed_domains"]["subject-memory"]["observed_record_files"],
                "1"
            );
            assert!(v["issues"].as_object().unwrap().is_empty());
            assert_eq!(v["complete_apparent_bytes"], v["observed_apparent_bytes"]);
            if feedback_feature {
                assert_eq!(
                    v["observed_domains"]["unassociated-feedback"]["observed_record_files"],
                    "1"
                );
            }
        }
    }
    #[test]
    fn new_v3_observes_the_supported_empty_selected_and_feedback_features_inside_four() {
        let f = Fixture::new();
        drop(crate::unassociated_feedback::Feedback::prepare(f.paths()).unwrap());
        let store = Store::open(f.paths()).unwrap();
        let generation = store.inner.lock().unwrap().generation;
        storage::selection::prepare_generation(&f.generation(), store.actor_id, generation)
            .unwrap();
        drop(store);
        drop(Store::prepare_notebook(f.paths()).unwrap());
        let before = f.snapshot();
        let v = f.report();
        assert_eq!(f.snapshot(), before);
        assert_eq!(v["status"], "complete");
        assert_eq!(v["current_generation_format"], 4);
        assert_eq!(v["observed_notebook_records"].as_object().unwrap().len(), 3);
        // Existing adoption supports an empty bound selection feature; this
        // does not claim support for activating selected notebook history.
        assert!(f.generation().join("selection-feature.json").is_file());
        assert!(f.generation().join("feedback-feature.json").is_file());
        assert!(v["issues"].as_object().unwrap().is_empty());
    }
    fn inject_tombstone(f: &Fixture, namespace: storage::Namespace) {
        use storage::{Envelope, Kind};
        let identity: Value =
            storage::files::json(&f.paths().data.join("identity.json"), 4096).unwrap();
        let envelope = Envelope {
            envelope_version: 1,
            namespace,
            domain_schema_version: 1,
            record_id: Uuid::new_v4(),
            revision_id: Uuid::new_v4(),
            parents: Default::default(),
            operation_id: Uuid::new_v4(),
            actor_id: serde_json::from_value(identity["actor"].clone()).unwrap(),
            kind: Kind::Tombstone,
            payload: Value::Null,
            media_descriptors: vec![],
        };
        inject_envelope(f, &envelope);
    }
    fn inject_envelope(f: &Fixture, envelope: &storage::Envelope) -> (PathBuf, PathBuf) {
        use storage::{digest, Coverage, Manifest, ObjectRef, Scope};
        envelope.validate().unwrap();
        let bytes = serde_json::to_vec(envelope).unwrap();
        let hash = digest(&bytes);
        let transaction_id = Uuid::new_v4();
        let manifest = Manifest {
            format: 1,
            transaction_id,
            scope: Scope::LocalTransaction,
            records: vec![ObjectRef {
                sha256: hash.clone(),
                bytes: bytes.len() as u64,
            }],
            record_namespaces: BTreeMap::from([(hash.clone(), envelope.namespace)]),
            media: envelope
                .media_descriptors
                .iter()
                .map(|m| ObjectRef {
                    sha256: m.sha256.clone(),
                    bytes: m.bytes,
                })
                .collect(),
            media_coverage: envelope
                .media_descriptors
                .iter()
                .map(|m| Coverage::Included {
                    sha256: m.sha256.clone(),
                })
                .collect(),
        };
        manifest.validate().unwrap();
        let object_path = f.generation().join("objects").join(hash);
        let manifest_path = f
            .generation()
            .join("commits")
            .join(format!("{transaction_id}.json"));
        fs::write(&object_path, bytes).unwrap();
        fs::write(&manifest_path, serde_json::to_vec(&manifest).unwrap()).unwrap();
        (object_path, manifest_path)
    }
    #[test]
    fn feedback_tombstones_refuse_with_or_without_feature_but_generic_tombstones_remain_valid() {
        for feature in [false, true] {
            let f = Fixture::new();
            if feature {
                drop(crate::unassociated_feedback::Feedback::prepare(f.paths()).unwrap());
            }
            drop(Store::prepare_notebook(f.paths()).unwrap());
            inject_tombstone(&f, storage::Namespace::UnassociatedFeedback);
            let before = f.snapshot();
            let v = f.report();
            assert_eq!(v["status"], "partial");
            assert!(v["issues"]["invalid-reference"].is_string());
            assert_eq!(f.snapshot(), before);
        }
        for namespace in [storage::Namespace::Source, storage::Namespace::Conversation] {
            let f = Fixture::new();
            drop(Store::open(f.paths()).unwrap());
            inject_tombstone(&f, namespace);
            let v = f.report();
            assert_eq!(v["status"], "complete");
        }
    }
    #[test]
    fn retained_unknown_object_matches_the_explicit_unclassified_physical_bucket() {
        let f = Fixture::new();
        drop(Store::prepare_notebook(f.paths()).unwrap());
        let retained = f.generation();
        let legacy = Uuid::new_v4();
        Store::create_generation(&f.paths().data, legacy).unwrap();
        storage::files::atomic_json(&f.paths().data.join("CURRENT"), &legacy).unwrap();
        let unknown = b"PRIVATE_UNCLASSIFIED_OBJECT";
        fs::write(retained.join("objects").join("a".repeat(64)), unknown).unwrap();
        let before = f.snapshot();
        let v = f.report();
        assert_eq!(v["status"], "partial");
        assert_eq!(v["storage"]["unclassified-object"]["files"], "1");
        assert_eq!(
            v["storage"]["unclassified-object"]["apparent_bytes"],
            unknown.len().to_string()
        );
        assert!(!v.to_string().contains("PRIVATE_UNCLASSIFIED_OBJECT"));
        assert_eq!(f.snapshot(), before);
    }
    #[test]
    fn unknown_stage_prefix_never_becomes_recognized_staging() {
        let f = Fixture::new();
        drop(Store::open(f.paths()).unwrap());
        for parent in [
            f.paths().data,
            f.generation(),
            f.generation().join("objects"),
            f.generation().join("commits"),
        ] {
            let path = parent.join(".stage-not-an-id");
            fs::write(&path, b"PRIVATE_UNKNOWN").unwrap();
            let before = f.snapshot();
            let v = f.report();
            assert_eq!(v["status"], "partial");
            assert!(v["issues"]["unexpected-entry"].is_string());
            assert_eq!(f.snapshot(), before);
            fs::remove_file(path).unwrap();
        }
        let path = f.paths().data.join(format!(".stage-{}", Uuid::new_v4()));
        fs::write(path, b"owned interrupted stage").unwrap();
        let v = f.report();
        assert_eq!(v["status"], "complete");
        assert_eq!(v["storage"]["staging"]["files"], "1");
    }
    #[test]
    fn custody_is_held_through_output_and_released_on_prefix_failure() {
        let f = Fixture::new();
        drop(Store::open(f.paths()).unwrap());
        let before = f.snapshot();
        struct Prefix<'a> {
            f: &'a Fixture,
            writes: usize,
        }
        impl Write for Prefix<'_> {
            fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
                assert!(Store::open_existing(self.f.paths()).is_err());
                self.writes += 1;
                if self.writes == 1 {
                    Ok(bytes.len().min(7))
                } else {
                    Err(io::Error::other("synthetic prefix failure"))
                }
            }
            fn flush(&mut self) -> io::Result<()> {
                Ok(())
            }
        }
        let mut writer = Prefix { f: &f, writes: 0 };
        assert!(inspect_owned_data(&f.paths())
            .write_to(&mut writer)
            .is_err());
        assert_eq!(writer.writes, 2);
        assert_eq!(f.snapshot(), before);
        drop(Store::open_existing(f.paths()).unwrap());
    }
    #[test]
    fn consumed_inspection_unlocks_even_while_a_fork_inherits_its_descriptor() {
        use std::{
            io::Read,
            os::{fd::AsRawFd, unix::net::UnixStream},
        };
        let f = Fixture::new();
        drop(Store::open(f.paths()).unwrap());
        let inspection = inspect_owned_data(&f.paths());
        let probe = fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open(f.paths().data.join("store.lock"))
            .unwrap();
        assert!(matches!(
            probe.try_lock(),
            Err(fs::TryLockError::WouldBlock)
        ));
        let (parent, child) = UnixStream::pair().unwrap();
        let parent_fd = parent.as_raw_fd();
        let child_fd = child.as_raw_fd();
        // The child uses only async-signal-safe syscalls before _exit: no Rust
        // allocator, mutex, destructor or provider call after a multithreaded fork.
        let pid = unsafe { nix::libc::fork() };
        assert!(pid >= 0);
        if pid == 0 {
            unsafe {
                nix::libc::close(parent_fd);
                let mut byte = 1u8;
                if nix::libc::write(child_fd, (&byte as *const u8).cast(), 1) != 1 {
                    nix::libc::_exit(2);
                }
                loop {
                    let n = nix::libc::read(child_fd, (&mut byte as *mut u8).cast(), 1);
                    if n == 1 {
                        nix::libc::_exit(0);
                    }
                    if n == 0 {
                        nix::libc::_exit(3);
                    }
                    if *nix::libc::__errno_location() != nix::libc::EINTR {
                        nix::libc::_exit(4);
                    }
                }
            }
        }
        drop(child);
        struct Child {
            pid: nix::libc::pid_t,
            stream: UnixStream,
        }
        impl Drop for Child {
            fn drop(&mut self) {
                let _ = self.stream.write_all(&[1]);
                let mut status = 0;
                loop {
                    let result = unsafe { nix::libc::waitpid(self.pid, &mut status, 0) };
                    if result == self.pid {
                        break;
                    }
                    if result != -1
                        || io::Error::last_os_error().raw_os_error() != Some(nix::libc::EINTR)
                    {
                        break;
                    }
                }
            }
        }
        let mut child = Child {
            pid,
            stream: parent,
        };
        child
            .stream
            .set_read_timeout(Some(std::time::Duration::from_secs(5)))
            .unwrap();
        child.stream.read_exact(&mut [0]).unwrap();
        let mut bytes = vec![];
        inspection.write_to(&mut bytes).unwrap();
        let report: Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(report["status"], "complete");
        // The child is still blocked and holds inherited descriptors here.
        // Closing parent copies alone would leave this distinct open blocked.
        probe.try_lock().unwrap();
        probe.unlock().unwrap();
        drop(child);
        drop(Store::open_existing(f.paths()).unwrap());
    }
    #[test]
    fn busy_and_changed_witness_never_become_complete() {
        let f = Fixture::new();
        let store = Store::open(f.paths()).unwrap();
        assert_eq!(f.report()["status"], "busy");
        drop(store);
        let inspection = inspect_owned_data(&f.paths());
        fs::write(f.paths().data.join("CURRENT"), b"null").unwrap();
        let mut bytes = vec![];
        assert!(inspection.write_to(&mut bytes).is_err());
        let v: Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(v["status"], "partial");
        assert!(v["complete_apparent_bytes"].is_null());
    }
    #[test]
    fn renamed_root_ancestor_with_retained_handles_refuses_output_completion() {
        let f = Fixture::new();
        drop(Store::open(f.paths()).unwrap());
        let inspection = inspect_owned_data(&f.paths());
        let moved = f.0.with_extension("moved");
        fs::rename(&f.0, &moved).unwrap();
        let mut output = vec![];
        let result = inspection.write_to(&mut output);
        fs::rename(&moved, &f.0).unwrap();
        assert!(result.is_err());
        let v: Value = serde_json::from_slice(&output).unwrap();
        assert_eq!(v["status"], "partial");
        assert!(v["complete_apparent_bytes"].is_null());
    }
    #[test]
    fn nofollow_fifo_unknown_objects_and_foreign_feature_refuse_without_reads_or_repair() {
        let f = Fixture::new();
        drop(Store::prepare_notebook(f.paths()).unwrap());
        let unknown = f.generation().join("objects").join("a".repeat(64));
        fs::write(&unknown, b"PRIVATE_OBJECT_PAYLOAD").unwrap();
        let before = f.snapshot();
        let v = f.report();
        assert_eq!(v["status"], "partial");
        assert!(v["issues"]["unclassified-object"].is_string());
        assert!(!v.to_string().contains("PRIVATE_OBJECT_PAYLOAD"));
        assert_eq!(f.snapshot(), before);
        fs::remove_file(unknown).unwrap();
        let marker = f.generation().join("notebook-feature.json");
        let mut feature: Value = storage::files::json(&marker, 4096).unwrap();
        feature["actor"] = serde_json::json!(Uuid::new_v4());
        fs::write(&marker, serde_json::to_vec(&feature).unwrap()).unwrap();
        let before = f.snapshot();
        assert_eq!(f.report()["status"], "unsupported");
        assert_eq!(f.snapshot(), before);
        let fresh = Fixture::new();
        drop(Store::open(fresh.paths()).unwrap());
        let lock = fresh.paths().data.join("store.lock");
        fs::remove_file(&lock).unwrap();
        assert!(std::process::Command::new("mkfifo")
            .arg(&lock)
            .status()
            .unwrap()
            .success());
        assert_ne!(fresh.report()["status"], "complete");
        fs::remove_file(&lock).unwrap();
        std::os::unix::fs::symlink("/dev/zero", &lock).unwrap();
        assert_ne!(fresh.report()["status"], "complete");
    }
    #[test]
    fn notebook_archive_descriptor_counts_metadata_without_reading_media_payload() {
        use crate::{
            conversation::{
                notebook::{
                    ArchivedNormalizedSource, NotebookPlan, NotebookStage, NotebookStageKind,
                },
                Record, TextScope,
            },
            retrieval::{NormalizedDocument, SourceFormat, SourceUnit},
            writer::notebook::ValidatedNotebook,
        };
        use storage::{digest, Envelope, Kind, Namespace};
        let f = Fixture::new();
        let store = Store::prepare_notebook(f.paths()).unwrap();
        let document = NormalizedDocument {
            document: Uuid::new_v4(),
            format: SourceFormat::Notebook,
            source_sha256: "a".repeat(64),
            extractor_revision: "fixture-v1".into(),
            units: vec![SourceUnit {
                page: Some(1),
                section: None,
                text: "PRIVATE_ARCHIVED_TEXT".into(),
            }],
        };
        let raw = serde_json::to_vec(&document).unwrap();
        let source = ValidatedNotebook::from_bytes(&raw, &digest(&raw)).unwrap();
        let archive = ArchivedNormalizedSource::from_notebook(
            Uuid::new_v4(),
            Uuid::new_v4(),
            &source,
            TextScope::SuppliedNotebook,
            None,
        )
        .unwrap();
        let media = archive.media.clone();
        let envelope = Envelope {
            envelope_version: 1,
            namespace: Namespace::Source,
            domain_schema_version: 3,
            record_id: archive.id,
            revision_id: Uuid::new_v4(),
            parents: Default::default(),
            operation_id: Uuid::new_v4(),
            actor_id: store.actor_id,
            kind: Kind::Value,
            payload: serde_json::to_value(Record::ArchivedNormalizedSource(Box::new(
                archive.clone(),
            )))
            .unwrap(),
            media_descriptors: vec![media.clone()],
        };
        let mut foreign_envelope = envelope.clone();
        let source_revision = digest(&serde_json::to_vec(&envelope).unwrap());
        store
            .commit(
                vec![envelope],
                BTreeMap::from([(media.sha256.clone(), source.canonical_bytes().to_vec())]),
            )
            .unwrap();
        let operation = Uuid::new_v4();
        let mut plan = NotebookPlan {
            id: NotebookPlan::identity(operation),
            conversation: archive.conversation,
            operation,
            archive_id: archive.id,
            source_revision: source_revision.clone(),
            source_identity_digest: archive.identity_digest().unwrap(),
            request: "PRIVATE_NOTE_REQUEST".into(),
            guidance: None,
            personalization_digest: digest(b"preference"),
            history_digest: digest(b"history"),
            prior: None,
            caller_max_model_calls: 2,
            chunks: source
                .coverage(&TextScope::SuppliedNotebook, 2)
                .unwrap()
                .chunks()
                .to_vec(),
            core_digest: String::new(),
            map_input_digests: vec![digest(b"map input")],
            reducer_prefix_digest: digest(b"reducer"),
            reducer_reserved_bytes: 8192,
        };
        plan.core_digest = plan.core_identity().unwrap();
        let plan_envelope = Envelope {
            envelope_version: 1,
            namespace: Namespace::Conversation,
            domain_schema_version: 3,
            record_id: plan.id,
            revision_id: Uuid::new_v4(),
            parents: Default::default(),
            operation_id: Uuid::new_v4(),
            actor_id: store.actor_id,
            kind: Kind::Value,
            payload: serde_json::to_value(Record::NotebookPlan(Box::new(plan.clone()))).unwrap(),
            media_descriptors: vec![],
        };
        let stage = NotebookStage {
            id: NotebookStage::identity(operation, NotebookStageKind::Map, 0),
            conversation: archive.conversation,
            operation,
            plan_id: plan.id,
            core_digest: plan.core_digest.clone(),
            plan_revision: digest(&serde_json::to_vec(&plan_envelope).unwrap()),
            kind: NotebookStageKind::Map,
            ordinal: 0,
            archive_id: archive.id,
            source_revision,
            input_digest: plan.map_input_digests[0].clone(),
            predecessors: vec![],
            prepared_revision: None,
            outcome: None,
            invoked: None,
            output: None,
            observed_output_digest: None,
            observed_output_bytes: None,
            failure: None,
        };
        let stage_envelope = Envelope {
            envelope_version: 1,
            namespace: Namespace::Conversation,
            domain_schema_version: 3,
            record_id: stage.id,
            revision_id: Uuid::new_v4(),
            parents: Default::default(),
            operation_id: Uuid::new_v4(),
            actor_id: store.actor_id,
            kind: Kind::Value,
            payload: serde_json::to_value(Record::NotebookStage(Box::new(stage))).unwrap(),
            media_descriptors: vec![],
        };
        store
            .commit(vec![plan_envelope, stage_envelope], BTreeMap::new())
            .unwrap();
        let shared = Envelope {
            envelope_version: 1,
            namespace: Namespace::SubjectMemory,
            domain_schema_version: 1,
            record_id: Uuid::new_v4(),
            revision_id: Uuid::new_v4(),
            parents: Default::default(),
            operation_id: Uuid::new_v4(),
            actor_id: store.actor_id,
            kind: Kind::Value,
            payload: serde_json::json!({"fixture":"shared-owned-reference"}),
            media_descriptors: vec![media.clone()],
        };
        store.commit(vec![shared], BTreeMap::new()).unwrap();
        drop(store);
        // Same-length corruption is deliberately invisible: this observer sizes
        // the owned media file and never claims to hash/decode its payload.
        fs::write(
            f.generation().join("objects").join(&media.sha256),
            vec![b'x'; media.bytes as usize],
        )
        .unwrap();
        let before = f.snapshot();
        let media_path = f.generation().join("objects").join(&media.sha256);
        use std::os::unix::fs::PermissionsExt;
        let original_permissions = fs::metadata(&media_path).unwrap().permissions();
        fs::set_permissions(&media_path, fs::Permissions::from_mode(0o0)).unwrap();
        let denied_media_read = fs::File::open(&media_path).is_err();
        let v = f.report();
        fs::set_permissions(&media_path, original_permissions).unwrap();
        // Privileged manual runners cannot establish permission-denied reads.
        if unsafe { nix::libc::geteuid() } != 0 {
            assert!(denied_media_read);
        }
        assert_eq!(v["status"], "complete");
        assert_eq!(
            v["observed_notebook_records"]["archived-normalized-source"]["files"],
            "1"
        );
        assert_eq!(v["media_content_verified"], false);
        assert_eq!(v["shared_media_files"], "1");
        assert_eq!(
            v["observed_notebook_records"]["notebook-plan"]["files"],
            "1"
        );
        assert_eq!(
            v["observed_notebook_records"]["notebook-stage"]["files"],
            "1"
        );
        assert!(!v.to_string().contains("PRIVATE_NOTE_REQUEST"));
        assert!(!v.to_string().contains("PRIVATE_ARCHIVED_TEXT"));
        assert_eq!(f.snapshot(), before);
        foreign_envelope.actor_id = Uuid::new_v4();
        foreign_envelope.revision_id = Uuid::new_v4();
        foreign_envelope.operation_id = Uuid::new_v4();
        let (foreign_object, foreign_manifest) = inject_envelope(&f, &foreign_envelope);
        let v = f.report();
        assert_eq!(v["status"], "partial");
        assert!(v["issues"]["invalid-reference"].is_string());
        assert_eq!(
            v["observed_notebook_records"]["archived-normalized-source"]["files"],
            "1"
        );
        fs::remove_file(foreign_manifest).unwrap();
        fs::remove_file(foreign_object).unwrap();
        fs::remove_file(f.generation().join("objects").join(media.sha256)).unwrap();
        let v = f.report();
        assert_eq!(v["status"], "partial");
        assert_eq!(v["observed_domains"]["source"]["missing_references"], "1");
    }
}
