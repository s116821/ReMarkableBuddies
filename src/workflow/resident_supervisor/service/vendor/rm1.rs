//! A passive measurement of the original RM1 pair, never an activation lease.
use super::*;
use companion::BrokerOwner;

#[doc(hidden)]
pub mod handoff;
#[cfg(test)]
mod recovery_fixture;
mod restart;

struct OriginalPair {
    editor: ServiceBaseline,
    sync: ServiceBaseline,
    owner: BrokerOwner,
    restart: restart::Risk,
}

const STOCK: &str = "xochitl.service";
const EDITOR: &str = "/usr/bin/xochitl";
const KERNEL: &str = "5.4.70-v1.6.4-rm10x";
const EDITOR_SHA: &str = "2bc210bd4e05b709ea15d7e4f357b816505a40fb1838c02f6b60040ea3c87690";
const SYNC_SHA: &str = "d104dccc4e95a600071a0475da776f07b2604a4df869230a5bf178c1148131a4";
const ARTIFACTS: [(&str, &str); 6] = [
    (EDITOR, EDITOR_SHA),
    (EXE, SYNC_SHA),
    (
        "/usr/lib/systemd/system/xochitl.service",
        "8fe241534a8275fbdba21950a99f13c29a17c42e5484a91a14d0b11700b02727",
    ),
    (
        "/usr/lib/systemd/system/xochitl.service.d/xochitl-service-override.conf",
        "b15560e1dca2f4451b59537c490015aa2f5ea691437bd7ddddc7a65411aaad6e",
    ),
    (
        UNIT_PATH,
        "076675399604b9fdbee7f267900bd4490de88d32ab1cc49a32d8d45a75bcac8f",
    ),
    (
        DROPIN,
        "4d4345a6299448ade99878ddeeb894dd9a1a90de230bc3371a5e44237da7a795",
    ),
];

fn platform(deadline: Instant) -> Result<()> {
    before(deadline)?;
    crate::device::require_rm1_profile()?;
    ensure!(
        resident_platform_current_for("3.29.1.0", KERNEL, 4096)?,
        "unexpected RM1 kernel"
    );
    before(deadline)
}

// The service settings are shared except for the measured stock dependencies.
// No Buddy unit is installed on this device. Never relax the installed policies.
fn original_policy(unit: &str) -> Result<BTreeMap<&'static str, &'static str>> {
    ensure!(matches!(unit, STOCK | UNIT), "unexpected original service");
    let mut fields = policy(unit);
    if unit == STOCK {
        fields.extend([
            ("Wants", UNIT),
            ("Before", "shutdown.target remarkable-shutdown.service remarkable-reboot.service rm-sync.service"),
            ("After", "system.slice systemd-journald.socket dbus.socket factory-reset.service home.mount"),
            ("WatchdogUSec", "1min"),
        ]);
    } else {
        fields.insert("WatchdogUSec", "0");
    }
    // Read this transient counter on every policy sample. Never persist a
    // zero as transferable evidence in the shared service snapshot.
    fields.insert("NRestarts", "0");
    restart::extend_policy(unit, &mut fields);
    Ok(fields)
}

fn check_loaded(
    editor: &ServiceBaseline,
    sync: &ServiceBaseline,
    deadline: Instant,
) -> Result<restart::Risk> {
    let mut risk = restart::Risk::Neutral;
    for (unit, service) in [(STOCK, editor), (UNIT, sync)] {
        let expected = original_policy(unit)?;
        let keys = expected.keys().copied().collect::<Vec<_>>();
        let live = native_bus::observe_loaded(unit, &keys, deadline)?;
        risk = risk.max(restart::checked(&live, &expected, service.original())?);
    }
    Ok(risk)
}

fn verified_owner(
    owner: Option<BrokerOwner>,
    pid: u32,
    previous: Option<&BrokerOwner>,
) -> Result<BrokerOwner> {
    let value = owner.context("missing sync broker owner")?;
    ensure!(
        value.pid == pid && previous.is_none_or(|old| old == &value),
        "sync owner changed"
    );
    Ok(value)
}

// A direct editor restart can leave the older sync active and still owning
// the broker name. Check order even when automatic restart counters are clear.
fn check_start_order(
    (editor_id, editor_start): (&str, u64),
    (sync_id, sync_start): (&str, u64),
) -> Result<()> {
    ensure!(
        editor_id != sync_id && editor_start != 0 && editor_start < sync_start,
        "inconsistent original service starts"
    );
    Ok(())
}

fn capture_loaded(mut stage: impl FnMut(&'static str), deadline: Instant) -> Result<OriginalPair> {
    stage("RM1 platform unavailable");
    platform(deadline)?;
    let mount = Path::new("/sys/fs/cgroup");
    stage("RM1 original editor unavailable");
    let editor = ServiceBaseline::capture_loaded(mount, STOCK, deadline)?;
    stage("RM1 original sync unavailable");
    let sync = ServiceBaseline::capture_loaded(mount, UNIT, deadline)?;
    let pid = sync.group().parent().pid;
    ensure!(pid != editor.group().parent().pid, "shared process");
    stage("RM1 original service starts inconsistent");
    let (e, s) = (editor.original(), sync.original());
    check_start_order(
        (e.invocation(), e.start_micros()),
        (s.invocation(), s.start_micros()),
    )?;
    stage("RM1 original service policy mismatch");
    let restart = check_loaded(&editor, &sync, deadline)?;
    stage("RM1 sync owner unavailable");
    let owner = verified_owner(
        companion::observe_owner(deadline, &mut || before(deadline))?,
        pid,
        None,
    )?;
    Ok(OriginalPair {
        editor,
        sync,
        owner,
        restart,
    })
}

impl OriginalPair {
    fn current_loaded(&self, deadline: Instant) -> Result<()> {
        ensure!(
            check_loaded(&self.editor, &self.sync, deadline)? == self.restart,
            "RM1 completion policy changed"
        );
        verified_owner(
            companion::observe_owner(deadline, &mut || before(deadline))?,
            self.sync.group().parent().pid,
            Some(&self.owner),
        )?;
        self.sync.current_loaded(deadline)?;
        self.editor.current_loaded(deadline)?;
        platform(deadline)
    }
}

/// Retain the loaded pair across one local Reader observation. File pinning
/// stays with inspection and handoff. Each check uses fresh, bounded reads.
pub(crate) fn reader_guard() -> Result<impl Fn() -> Result<()>> {
    let deadline = || Instant::now() + Duration::from_secs(5);
    let initial = deadline();
    let pair = capture_loaded(|_| {}, initial)?;
    pair.current_loaded(initial)?;
    Ok(move || pair.current_loaded(deadline()))
}

fn measure(mut stage: impl FnMut(&'static str), deadline: Instant) -> Result<OriginalPair> {
    let pair = capture_loaded(&mut stage, deadline)?;
    stage("RM1 original files unavailable");
    let pins = ARTIFACTS
        .into_iter()
        .map(|(path, sha)| Pinned::verified(path, digest(sha), deadline))
        .collect::<Result<Vec<_>>>()?;
    stage("RM1 running editor mismatch");
    verify_process(
        pair.editor.group().parent(),
        EDITOR,
        digest(EDITOR_SHA),
        &[EDITOR, "--system"],
        deadline,
    )?;
    stage("RM1 running sync mismatch");
    verify_process(
        pair.sync.group().parent(),
        EXE,
        digest(SYNC_SHA),
        &[EXE],
        deadline,
    )?;
    stage("RM1 original pair changed");
    pair.current_loaded(deadline)?;
    for pin in &pins {
        pin.current()?;
    }
    platform(deadline)?;
    Ok(pair)
}

/// Return a fixed result. No service snapshots, process data or error chains
/// cross the development command boundary.
pub fn inspect() -> Result<&'static str> {
    let mut refusal = "RM1 service inspection unavailable";
    let deadline = Instant::now() + Duration::from_secs(45);
    let pair = measure(|stage| refusal = stage, deadline).map_err(|_| anyhow::anyhow!(refusal))?;
    pair.restart.report(false)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rm1_original_dependencies_are_separate_from_installed_policy() -> Result<()> {
        let stock = original_policy(STOCK)?;
        assert_eq!(stock["Wants"], UNIT);
        assert_eq!(stock["WatchdogUSec"], "1min");
        assert_eq!(original_policy(UNIT)?["WatchdogUSec"], "0");
        assert!(original_policy("reader-buddy.service").is_err());
        for key in ["Before", "After", "Wants"] {
            assert!(check_value(key, policy(STOCK)[key], stock[key]).is_err());
        }
        for (path, sha) in ARTIFACTS {
            assert!(path.starts_with("/usr/"));
            assert_eq!(sha.len(), 64);
            assert_ne!(digest(sha), [0; 32]);
        }
        assert_ne!(
            digest(SYNC_SHA),
            CompanionIdentity::QtEditorPreview.executable().1
        );
        assert_ne!(KERNEL, RM2_QT_PLATFORM.1);
        assert!(platform(Instant::now()).is_err());
        Ok(())
    }

    #[test]
    fn rm1_refuses_a_restarted_editor_with_surviving_sync() -> Result<()> {
        // Monotonic microseconds from an isolated direct-restart rehearsal.
        let sync = ("sync", 2_059_462);
        check_start_order(("editor", 2_055_733), sync)?;
        for editor in [
            ("new-editor", 3_166_488),
            ("editor", sync.1),
            ("editor", 0),
            ("sync", 2_055_733),
        ] {
            assert!(check_start_order(editor, sync).is_err());
        }
        assert!(check_start_order(("editor", 1), ("sync", 0)).is_err());
        Ok(())
    }

    #[test]
    fn rm1_broker_must_still_name_the_same_companion() -> Result<()> {
        let owner = BrokerOwner {
            broker_id: "broker".into(),
            unique_name: ":1.2".into(),
            pid: 11,
        };
        let admit = |value| verified_owner(value, 11, Some(&owner));
        assert_eq!(admit(Some(owner.clone()))?, owner);
        assert!(admit(None).is_err());
        for other in [
            BrokerOwner {
                pid: 12,
                ..owner.clone()
            },
            BrokerOwner {
                broker_id: "other".into(),
                ..owner.clone()
            },
            BrokerOwner {
                unique_name: ":1.3".into(),
                ..owner.clone()
            },
        ] {
            assert!(admit(Some(other)).is_err());
        }
        Ok(())
    }
}
