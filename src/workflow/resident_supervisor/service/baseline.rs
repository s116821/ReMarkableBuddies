//! Read-only original-service evidence, not a service lease or start authority.
use super::*;
use crate::workflow::resident_supervisor::GroupBaseline;
use serde::{Deserialize, Serialize};
use std::path::Path;

const RECORD_LIMIT: usize = 64 * 1024;

/// The caller must protect/bind serialized records, qualify deletion semantics,
/// and exclude migration/concurrent starts before using terminal observations.
pub struct ServiceBaseline {
    original: Snapshot,
    group: GroupBaseline,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Record {
    version: u32,
    snapshot: String,
    group: GroupBaseline,
}

#[cfg(feature = "development-rm1-observation")]
fn loaded_snapshot(unit: &str, deadline: Instant) -> Result<Snapshot> {
    observe_with(unit, deadline, native_bus::observe_loaded)
}

impl ServiceBaseline {
    pub fn capture(mount: &Path, unit: &str, deadline: Instant) -> Result<Self> {
        Self::capture_with(mount, unit, deadline, observe)
    }

    #[cfg(feature = "development-rm1-observation")]
    pub(in crate::workflow::resident_supervisor) fn capture_loaded(
        mount: &Path,
        unit: &str,
        deadline: Instant,
    ) -> Result<Self> {
        Self::capture_with(mount, unit, deadline, loaded_snapshot)
    }

    fn capture_with(
        mount: &Path,
        unit: &str,
        deadline: Instant,
        read: fn(&str, Instant) -> Result<Snapshot>,
    ) -> Result<Self> {
        before(deadline)?;
        let original = read(unit, deadline)?;
        let group = GroupBaseline::capture_process(mount, unit, original.main_pid())?;
        let result = Self { original, group };
        // Keep the same lookup policy on both sides of the process check.
        result.current_with(deadline, read)?;
        Ok(result)
    }

    pub fn original(&self) -> &Snapshot {
        &self.original
    }

    pub fn group(&self) -> &GroupBaseline {
        &self.group
    }

    /// Preserve the selected bytes after verifying the same service/process and
    /// group context. Only duplicate-free dependency permutations are ignored.
    /// This is comparison, never freshness or independent restoration authority.
    #[cfg(any(test, feature = "development-resident-bootstrap"))]
    pub(super) fn selected_record(&self, selected: &str) -> Result<String> {
        self.validate()?;
        let expected = Self::decode(selected.as_bytes())?;
        ensure!(
            self.original.same_observation(&expected.original) && self.group == expected.group,
            "selected service incarnation changed"
        );
        Ok(selected.to_owned())
    }

    pub fn current(&self, deadline: Instant) -> Result<()> {
        self.current_with(deadline, observe)
    }

    #[cfg(feature = "development-rm1-observation")]
    pub(in crate::workflow::resident_supervisor) fn current_loaded(
        &self,
        deadline: Instant,
    ) -> Result<()> {
        self.current_with(deadline, loaded_snapshot)
    }

    fn current_with(
        &self,
        deadline: Instant,
        read: fn(&str, Instant) -> Result<Snapshot>,
    ) -> Result<()> {
        self.validate()?;
        before(deadline)?;
        ensure!(
            read(self.group.unit(), deadline)?.same_observation(&self.original),
            "original service changed"
        );
        self.group.current_process()?;
        ensure!(
            read(self.group.unit(), deadline)?.same_observation(&self.original),
            "service changed across process observation"
        );
        before(deadline)
    }

    /// None means the original incarnation or its group is still stopping. A returned
    /// observation requires the caller's independent policy/ownership admission.
    pub fn stopped(&self, deadline: Instant) -> Result<Option<RecoveryObservation>> {
        self.validate()?;
        before(deadline)?;
        let first = observe(self.group.unit(), deadline)?;
        let group = self.group.observe()?;
        let last = observe(self.group.unit(), deadline)?;
        let result = stopped_bracket(&self.original, &first, group, &last, deadline)?;
        before(deadline)?;
        Ok(result)
    }

    pub fn stopped_samples(
        &self,
        first: &Snapshot,
        group: GroupObservation,
        last: &Snapshot,
        deadline: Instant,
    ) -> Result<Option<RecoveryObservation>> {
        self.validate()?;
        stopped_bracket_checked(&self.original, first, group, last, || {
            crate::workflow::resident_request::before(
                deadline,
                "source service bracket deadline expired",
            )
        })
    }

    pub fn encode(&self) -> Result<Vec<u8>> {
        self.validate()?;
        let record = Record {
            version: 1,
            snapshot: self
                .original
                .fields
                .iter()
                .map(|(k, v)| format!("{k}={v}\n"))
                .collect(),
            group: self.group.clone(),
        };
        let bytes = serde_json::to_vec(&record)?;
        ensure!(bytes.len() <= RECORD_LIMIT, "service record exceeds bound");
        Ok(bytes)
    }

    /// Structural validation only. This does not authenticate supplied bytes or
    /// turn a historical observation into current process/restore authority.
    pub fn decode(bytes: &[u8]) -> Result<Self> {
        ensure!(bytes.len() <= RECORD_LIMIT, "service record exceeds bound");
        let record: Record = serde_json::from_slice(bytes)?;
        ensure!(record.version == 1, "unsupported service record version");
        let result = Self {
            original: Snapshot::parse(record.snapshot.as_bytes(), record.group.unit())?,
            group: record.group,
        };
        result.validate()?;
        Ok(result)
    }

    fn validate(&self) -> Result<()> {
        self.group.validate()?;
        let s = &self.original;
        for (key, value) in [
            ("Id", self.group.unit()),
            ("LoadState", "loaded"),
            ("ActiveState", "active"),
            ("SubState", "running"),
            ("ControlPID", "0"),
            ("Job", ""),
        ] {
            ensure!(
                s.property(key) == Some(value),
                "original service state mismatch: {key}"
            );
        }
        validate_invocation(s.invocation())?;
        ensure!(
            s.main_pid() == self.group.parent().pid
                && s.property("ExecMainPID") == Some(s.main_pid().to_string().as_str())
                && s.start_micros() != 0
                && s.control_group() == format!("/system.slice/{}", self.group.unit()),
            "original service/process/group mismatch"
        );
        Ok(())
    }
}

fn before(deadline: Instant) -> Result<()> {
    ensure!(
        Instant::now() < deadline,
        "service baseline deadline expired"
    );
    Ok(())
}

fn stopped_bracket(
    original: &Snapshot,
    first: &Snapshot,
    group: GroupObservation,
    last: &Snapshot,
    deadline: Instant,
) -> Result<Option<RecoveryObservation>> {
    stopped_bracket_checked(original, first, group, last, || before(deadline))
}
fn stopped_bracket_checked(
    original: &Snapshot,
    first: &Snapshot,
    group: GroupObservation,
    last: &Snapshot,
    check: impl FnOnce() -> Result<()>,
) -> Result<Option<RecoveryObservation>> {
    let a = stopped_snapshot(first, original, group)?;
    let b = stopped_snapshot(last, original, group)?;
    check()?;
    Ok(match (a, b) {
        (Some(a), Some(b)) if a == b && first.same_observation(last) => Some(RecoveryObservation {
            identity: a,
            group,
            policy: first.policy(),
            watchdog: first.watchdog_observation(group),
        }),
        _ => None,
    })
}

pub(in crate::workflow::resident_supervisor) fn stopped_snapshot(
    s: &Snapshot,
    original: &Snapshot,
    group: GroupObservation,
) -> Result<Option<TerminalIdentity>> {
    let unit = original
        .property("Id")
        .context("missing original service Id")?;
    validate_unit(unit)?;
    validate_invocation(original.invocation())?;
    ensure!(
        original.main_pid() > 1
            && original.start_micros() != 0
            && original.property("ExecMainPID") == Some(original.main_pid().to_string().as_str()),
        "invalid original service incarnation"
    );
    ensure!(
        s.property("Id") == Some(unit) && s.property("LoadState") == Some("loaded"),
        "unit changed during stop"
    );
    ensure!(
        s.policy()
            .matches_observed(&original.policy(), s.watchdog_observation(group)),
        "service policy changed during stop"
    );
    let retained = s.invocation() == original.invocation()
        && s.property("ExecMainPID") == Some(original.main_pid().to_string().as_str())
        && s.start_micros() == original.start_micros();
    let cleared = s.invocation().is_empty()
        && s.property("ExecMainPID") == Some("0")
        && s.start_micros() == 0;
    ensure!(
        retained || cleared,
        "service incarnation changed during stop"
    );
    let active = s.property("ActiveState");
    let sub = s.property("SubState");
    if retained && (active == Some("active") || active == Some("deactivating")) {
        ensure!(
            s.main_pid() == 0 || s.main_pid() == original.main_pid(),
            "service main PID changed"
        );
        ensure!(
            s.control_group() == original.control_group(),
            "service control group changed"
        );
        return Ok(None);
    }
    ensure!(
        s.main_pid() == 0 && s.property("ControlPID") == Some("0") && s.property("Job") == Some(""),
        "service is not terminal"
    );
    ensure!(
        (active == Some("inactive") && sub == Some("dead"))
            || (retained && active == Some("failed") && sub == Some("failed")),
        "unexpected service terminal state"
    );
    // PID1 may clear ControlGroup while the pinned original group is still
    // populated, or after it becomes empty but before deletion. Both are
    // pending teardown, never evidence that the service has stopped. Identity,
    // policy and terminal state were checked above; retain the original deadline.
    if s.control_group().is_empty()
        && matches!(
            group,
            GroupObservation::EmptyOriginal | GroupObservation::Populated
        )
    {
        return Ok(None);
    }
    ensure!(
        s.control_group() == original.control_group()
            || (s.control_group().is_empty() && group == GroupObservation::OriginalAbsent),
        "service group changed: actual={:?} original={:?} observation={group:?}",
        s.control_group(),
        original.control_group()
    );
    ensure!(
        retained || group == GroupObservation::OriginalAbsent,
        "cleared service needs original group deletion"
    );
    // PID1's terminal snapshot and the intervening cgroup sample need not
    // become terminal together. This is still pending, never empty evidence.
    // Validate identity/policy/group above before allowing another bounded poll.
    if group == GroupObservation::Populated {
        return Ok(None);
    }
    Ok(Some(if retained {
        TerminalIdentity::Retained
    } else {
        TerminalIdentity::Cleared
    }))
}

#[cfg(all(test, feature = "development-rm1-observation"))]
#[test]
fn loaded_capture_refuses_unrelated_units_and_expired_samples_before_inspection() {
    let mount = Path::new("/sys/fs/cgroup");
    let deadline = Instant::now() + Duration::from_secs(1);
    assert!(matches!(
        ServiceBaseline::capture_loaded(mount, "reader-buddy.service", deadline),
        Err(error) if error.to_string() == "unexpected RM1 observation unit"
    ));
    for unit in ["xochitl.service", "rm-sync.service"] {
        assert!(matches!(
            ServiceBaseline::capture_loaded(mount, unit, Instant::now()),
            Err(error) if error.to_string() == "service baseline deadline expired"
        ));
    }
}

#[cfg(test)]
mod tests;
