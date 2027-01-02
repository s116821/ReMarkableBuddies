//! One supervised observation of the SDK's synthetic offscreen application.
use super::*;
use crate::{device::require_rm1_profile, storage::StorePaths};
use remarkable_open_sdk::{
    native_adapter::{ReaderFacts, Reply},
    PageKey,
};

// Reviewed Qt 6.10.3 ARM build of the SDK fixture at d2a547c7. The staged
// directory and its checksum list are never authorities for these identities.
const PROFILE: &str = "74fa8fe0587e1f43c7d864f84a6614e98626bd90be196a935aec15a154c9df6b";
const APPLICATION: &str = "84188241e57d0192095fc9a47155a607ee6225e128b5baac587f0a4c8a25036e";
const PLUGIN: &str = "ed799c834f9fe50393196dea6df4ae3a18a70b1dfc57ac90853e9181e4da51e0";

fn stage_path(executable: &Path) -> Result<&Path> {
    let suffix = executable
        .to_str()
        .and_then(|path| path.strip_prefix("/home/root/rem62-qt-"))
        .and_then(|path| path.strip_suffix("/rm1_qt_observation"))
        .context("unexpected fixture location")?;
    ensure!(
        suffix.len() == 20
            && suffix
                .bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b)),
        "invalid fixture stage"
    );
    executable.parent().context("missing fixture stage")
}

fn launch(stage: &Path) -> Launch {
    let artifact = |name: &str, hash: &str| Artifact {
        path: stage.join(name),
        sha256: std::array::from_fn(|i| {
            u8::from_str_radix(&hash[2 * i..2 * i + 2], 16).expect("reviewed fixture digest")
        }),
    };
    Launch {
        profile: artifact("profile.json", PROFILE),
        executable: artifact("fixture", APPLICATION),
        adapter: artifact("generic/libbuddyobserve.so", PLUGIN),
        directory: stage.join("work/session"),
        companion: None,
        arguments: Vec::new(),
        environment: BTreeMap::new(),
        operation_budget_ms: 5000,
    }
}

fn scratch_store(stage: &Path) -> Result<Arc<Store>> {
    let work = stage.join("work");
    // Exclusive creation also refuses reuse of an earlier admission or store.
    DirBuilder::new().mode(0o700).create(&work)?;
    for name in ["home", "tmp", "run", "store"] {
        DirBuilder::new().mode(0o700).create(work.join(name))?;
    }
    let root = work.join("store");
    Ok(Arc::new(Store::open(StorePaths {
        data: root.join("data"),
        cache: root.join("cache"),
        credentials: root.join("credentials"),
    })?))
}

struct Admission;
impl ReadOnlyAdmission for Admission {
    fn pulse(&mut self, deadline: Instant) -> Result<()> {
        before(deadline)
    }
    fn boundary(&mut self, deadline: Instant) -> Result<()> {
        before(deadline)?;
        require_rm1_profile()?;
        before(deadline)
    }
}

const READY: &[u8] = b"ready\n";

fn acknowledged(bytes: &[u8]) -> Result<bool> {
    ensure!(
        READY.starts_with(bytes),
        "unexpected fixture acknowledgement"
    );
    Ok(bytes == READY)
}

fn focused(log: &PinnedFile) -> Result<bool> {
    let named = fs::symlink_metadata(&log.path)?;
    ensure!(
        same_inode(&named, &log.metadata)
            && named.is_file()
            && named.nlink() == 1
            && named.uid() == unsafe { libc::geteuid() }
            && named.mode() & 0o7777 == 0o600
            && named.len() <= READY.len() as u64,
        "invalid fixture acknowledgement file"
    );
    let mut bytes = [0; READY.len() + 1];
    let count = log.file.read_at(&mut bytes, 0)?;
    acknowledged(&bytes[..count])
}

fn expected() -> ReaderFacts {
    // The C++ fixture uses decimal, zero-padded suffixes, including page 18.
    let id =
        |n: u32| Uuid::parse(&format!("10000000-0000-4000-8000-{n:012}")).expect("synthetic UUID");
    ReaderFacts::new(
        PageKey {
            document: id(100),
            page: id(18),
        },
        (1..=20).map(id).collect(),
    )
    .expect("synthetic selection and order")
}

fn verify_reply(reply: Reply) -> Result<()> {
    ensure!(
        reply == Reply::Observed(expected()),
        "unverified synthetic observation"
    );
    Ok(())
}

fn pause(deadline: Instant) -> Result<()> {
    before(deadline)?;
    thread::sleep(POLL.min(deadline.saturating_duration_since(Instant::now())));
    before(deadline)
}

fn clean(report: &Shutdown) -> bool {
    report.reaped
        && report.reader_reaped
        && report.companion.is_none()
        && report.error.is_none()
        && report.lost == LostRequest::NoPendingMutation
        && report.reader.as_ref().is_some_and(|child| {
            child.pid == report.pid
                && child.start_ticks == report.start_ticks
                && child.start_ticks.is_some_and(|ticks| ticks > 0)
                && child.reaped
                && child.exit_code == Some(0)
                && child.exit_signal.is_none()
                && child.signal_attempts.is_empty()
                && child.error.is_none()
        })
}

fn rehearse() -> Result<()> {
    let deadline = Instant::now() + Duration::from_secs(30);
    let mut admission = Admission;
    admission.boundary(deadline)?;
    ensure!(std::env::args_os().len() == 1, "fixture takes no arguments");
    let executable = std::env::current_exe()?;
    let stage = stage_path(&executable)?;
    let metadata = fs::symlink_metadata(stage)?;
    ensure!(
        metadata.is_dir()
            && metadata.uid() == unsafe { libc::geteuid() }
            && metadata.mode() & 0o7777 == 0o700
            && fs::canonicalize(stage)? == stage
            && same_inode(
                &fs::symlink_metadata(&executable)?,
                &fs::metadata("/proc/self/exe")?
            )
            && fs::symlink_metadata(stage.join("generic"))?.is_dir(),
        "unverified fixture stage"
    );
    let mut runtime = ResidentRuntime::launch_selected(
        scratch_store(stage)?,
        launch(stage),
        deadline,
        |_| {},
        |deadline, full| {
            if full {
                admission.boundary(deadline)
            } else {
                admission.pulse(deadline)
            }
        },
        LaunchMode::Rm1Fixture,
    )?;

    // The SDK handshake may finish while Qt is still acquiring focus.
    let log = pin(runtime.evidence_directory().join("stdout.log"), false)?;
    let focus_deadline = deadline.min(Instant::now() + Duration::from_secs(5));
    while !focused(&log)? {
        runtime.pulse()?;
        pause(focus_deadline)?;
    }
    before(focus_deadline)?;
    let reply = runtime.request_read_only(
        OperationId(nonce()),
        ReadOnlyRequest::Observe,
        deadline.min(Instant::now() + Duration::from_secs(6)),
        &mut admission,
    )?;
    verify_reply(reply)?;
    ensure!(focused(&log)?, "fixture acknowledgement changed");

    // Q asks the child to verify unchanged selection and order before exiting.
    // Every early return keeps the runtime's bounded owned-child cleanup.
    runtime.read_only_boundary(deadline, &mut admission)?;
    ensure!(
        runtime.retire_connection() == LostRequest::NoPendingMutation,
        "unexpected pending request"
    );
    let child = runtime.child.as_mut().context("missing fixture child")?;
    child
        .stdin
        .as_mut()
        .context("missing fixture control")?
        .write_all(b"Q")?;
    let exit_deadline = deadline.min(Instant::now() + Duration::from_secs(5));
    while child.try_wait()?.is_none() {
        pause(exit_deadline)?;
    }
    before(exit_deadline)?;
    runtime.prepared.current(true)?;
    let report = runtime.shutdown(deadline);
    ensure!(
        clean(&report) && focused(&log)?,
        "uncertain fixture retirement"
    );
    admission.boundary(deadline)
}

/// No diagnostic chain, connection or page facts leave the private rehearsal.
pub fn run() -> Result<()> {
    rehearse().map_err(|_| anyhow::anyhow!("RM1 synthetic observation unavailable"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_reviewed_stage_and_launch_shape_are_accepted() {
        let path = "/home/root/rem62-qt-0123456789abcdef0123/rm1_qt_observation";
        let stage = stage_path(Path::new(path)).unwrap();
        let input = launch(stage);
        assert!(
            input.companion.is_none() && input.environment.is_empty() && input.arguments.is_empty()
        );
        assert_eq!(input.directory, stage.join("work/session"));
        assert_eq!(input.adapter.path, stage.join("generic/libbuddyobserve.so"));
        for other in [
            path.replace("/home/root", "/tmp"),
            path.replace("abc", "ABC"),
            path.replace("abc", "ab"),
            path.replace("abc", "../"),
            path.replace("rm1_qt_observation", "reader-buddy"),
        ] {
            assert!(stage_path(Path::new(&other)).is_err());
        }
    }

    #[test]
    fn only_one_complete_focus_acknowledgement_is_ready() {
        for end in 0..READY.len() {
            assert!(!acknowledged(&READY[..end]).unwrap());
        }
        assert!(acknowledged(READY).unwrap());
        assert!(acknowledged(b"ready\nready\n").is_err());
        assert!(acknowledged(b"ready\r\n").is_err());
        assert!(pause(Instant::now()).is_err());
    }

    #[test]
    fn complete_decimal_order_and_selection_are_required() {
        let facts = expected();
        assert_eq!(
            facts.page().document.to_string(),
            "10000000-0000-4000-8000-000000000100"
        );
        assert_eq!(
            facts.page().page.to_string(),
            "10000000-0000-4000-8000-000000000018"
        );
        assert_eq!(facts.order().len(), 20);
        assert_eq!(facts.order()[17], facts.page().page);
        assert_eq!(
            facts.order()[19].to_string(),
            "10000000-0000-4000-8000-000000000020"
        );
        verify_reply(Reply::Observed(facts.clone())).unwrap();
        let mut other = facts.order().to_vec();
        other.swap(0, 1);
        assert!(verify_reply(Reply::Observed(
            ReaderFacts::new(facts.page(), other).unwrap()
        ))
        .is_err());
        let changed = PageKey {
            page: facts.order()[0],
            ..facts.page()
        };
        assert!(verify_reply(Reply::Observed(
            ReaderFacts::new(changed, facts.order().to_vec()).unwrap()
        ))
        .is_err());
    }

    #[test]
    fn a_signal_or_uncertain_retirement_overrides_a_zero_exit() {
        let child = ChildShutdown {
            pid: 100,
            start_ticks: Some(42),
            reaped: true,
            signal_attempts: Vec::new(),
            exit_code: Some(0),
            exit_signal: None,
            error: None,
        };
        let mut report = Shutdown {
            pid: child.pid,
            start_ticks: child.start_ticks,
            lost: LostRequest::NoPendingMutation,
            reaped: true,
            reader_reaped: true,
            reader: Some(child),
            companion: None,
            error: None,
        };
        assert!(clean(&report));
        report.reaped = false;
        assert!(!clean(&report));
        report.reaped = true;
        report
            .reader
            .as_mut()
            .unwrap()
            .signal_attempts
            .push(SignalAttempt {
                signal: libc::SIGKILL,
                error: None,
            });
        assert!(!clean(&report));
        report.reader = None;
        assert!(!clean(&report));
    }
}
