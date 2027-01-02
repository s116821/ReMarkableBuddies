//! Bounded PID1 observations and fixed stock activation and recovery requests.
use super::{validate_invocation, validate_unit, GroupObservation, Lease, LeaseRecord};
use anyhow::{ensure, Context, Result};
use std::{
    collections::BTreeMap,
    thread,
    time::{Duration, Instant},
};

pub mod baseline;
mod batch;
pub(super) use batch::observe_phased;
pub use batch::{observe_many, ServiceBatch};
#[cfg(feature = "development-resident-bootstrap")]
pub mod bootstrap;
pub mod companion;
mod native_bus;
pub(super) use native_bus::SamplePoint;
mod properties;
pub mod vendor;

const LIMIT: usize = 16 * 1024;
const POLL: Duration = Duration::from_millis(5);
pub(super) const STATE: &[&str] = &[
    "Id",
    "LoadState",
    "ActiveState",
    "SubState",
    "MainPID",
    "ControlPID",
    "ExecMainPID",
    "ExecMainStartTimestampMonotonic",
    "InvocationID",
    "Job",
    "ControlGroup",
];
pub(super) const POLICY: &[&str] = &[
    "Type",
    "NeedDaemonReload",
    "KillMode",
    "Delegate",
    "Restart",
    "RestartMode",
    "RestartForceExitStatus",
    "FragmentPath",
    "DropInPaths",
    "OnSuccess",
    "OnFailure",
    "OnSuccessJobMode",
    "OnFailureJobMode",
    "Conflicts",
    "After",
    "DefaultDependencies",
    "SendSIGKILL",
    "WatchdogUSec",
    "TimeoutStopUSec",
    "TimeoutStartUSec",
];

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Snapshot {
    fields: BTreeMap<String, String>,
}

/// Exact selected policy values. The installed profile must independently verify
/// them and the unit/executable bytes; copying a live snapshot is not approval.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PolicySnapshot(BTreeMap<String, String>);
impl PolicySnapshot {
    pub fn property(&self, key: &str) -> Option<&str> {
        self.0.get(key).map(String::as_str)
    }
    /// Compare policy meaning without rewriting raw sampled/encoded values.
    #[cfg(any(test, feature = "development-resident-bootstrap"))]
    pub(super) fn matches(&self, expected: &Self) -> bool {
        self.matches_observed(expected, WatchdogObservation::Runtime)
    }
    pub(super) fn matches_observed(&self, expected: &Self, watchdog: WatchdogObservation) -> bool {
        self.0.len() == expected.0.len()
            && self.0.iter().all(|(key, got)| {
                expected.property(key).is_some_and(|wanted| {
                    if key == "WatchdogUSec" {
                        watchdog.matches(got, wanted)
                    } else {
                        same_property(key, got, wanted)
                    }
                })
            })
    }
}

fn same_property(key: &str, got: &str, wanted: &str) -> bool {
    if matches!(key, "After" | "Conflicts") {
        policy_unit_tokens(got)
            .is_ok_and(|actual| policy_unit_tokens(wanted).is_ok_and(|expected| actual == expected))
    } else {
        got == wanted
    }
}

pub(super) fn policy_unit_tokens(value: &str) -> Result<Vec<&str>> {
    let mut result: Vec<_> = value.split_whitespace().collect();
    result.sort_unstable();
    ensure!(
        !result.windows(2).any(|w| w[0] == w[1]),
        "duplicate policy unit"
    );
    Ok(result)
}

/// A sampled runtime-property distinction, never configured-policy or mutation
/// authority. ClearedUninitialized additionally requires observed group absence.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum WatchdogObservation {
    Runtime,
    ClearedUninitialized,
}
impl WatchdogObservation {
    pub(super) fn matches(self, got: &str, wanted: &str) -> bool {
        got == wanted
            || (self == Self::ClearedUninitialized && got == "infinity" && !wanted.is_empty())
    }
}

impl Snapshot {
    /// Compare already-qualified observations without rewriting raw evidence.
    /// Reloaded units may enumerate dependencies in a different order. This
    /// supplies no state/group proof and permits no other property difference.
    pub(super) fn same_observation(&self, other: &Self) -> bool {
        self.fields.len() == other.fields.len()
            && self.fields.iter().all(|(key, value)| {
                other
                    .property(key)
                    .is_some_and(|got| same_property(key, value, got))
            })
    }

    /// Read-only sampled state, never independent process/group ownership proof.
    pub fn property(&self, key: &str) -> Option<&str> {
        self.fields.get(key).map(String::as_str)
    }
    /// systemd 255 exposes an uninitialized runtime watchdog interval before a
    /// service's first start. This is a state predicate, not disabled-watchdog
    /// authority: callers must also pin a zero-watchdog unit and reject drop-ins.
    pub(super) fn unstarted_watchdog(&self) -> bool {
        self.property("Type") == Some("oneshot") && self.uninitialized_watchdog()
    }
    pub(super) fn uninitialized_watchdog(&self) -> bool {
        self.property("WatchdogUSec") == Some("infinity") && self.cleared_runtime()
    }
    fn cleared_runtime(&self) -> bool {
        [
            ("ActiveState", "inactive"),
            ("SubState", "dead"),
            ("MainPID", "0"),
            ("ControlPID", "0"),
            ("ExecMainPID", "0"),
            ("ExecMainStartTimestampMonotonic", "0"),
            ("InvocationID", ""),
            ("ControlGroup", ""),
            ("Job", ""),
        ]
        .iter()
        .all(|(key, value)| self.property(key) == Some(*value))
    }
    pub(super) fn watchdog_observation(&self, group: GroupObservation) -> WatchdogObservation {
        if group == GroupObservation::OriginalAbsent && self.uninitialized_watchdog() {
            WatchdogObservation::ClearedUninitialized
        } else {
            WatchdogObservation::Runtime
        }
    }
    pub(super) fn parse(bytes: &[u8], unit: &str) -> Result<Self> {
        validate_unit(unit)?;
        ensure!(bytes.len() <= LIMIT, "service output exceeds bound");
        let input = std::str::from_utf8(bytes)?;
        ensure!(
            !input.bytes().any(|c| c.is_ascii_control() && c != b'\n'),
            "control byte in service output"
        );
        let mut fields = BTreeMap::new();
        for line in input.lines() {
            let (key, value) = line.split_once('=').context("invalid service property")?;
            ensure!(
                fields.insert(key.to_owned(), value.to_owned()).is_none(),
                "duplicate service property"
            );
        }
        Self::from_fields(fields, unit)
    }

    fn from_fields(fields: BTreeMap<String, String>, unit: &str) -> Result<Self> {
        ensure!(
            fields.len() == STATE.len() + POLICY.len()
                && STATE
                    .iter()
                    .chain(POLICY)
                    .all(|key| fields.contains_key(*key)),
            "unknown or missing service property"
        );
        ensure!(fields["Id"] == unit, "service identity mismatch");
        for key in ["MainPID", "ControlPID", "ExecMainPID"] {
            let value = fields[key].parse::<u32>()?;
            ensure!(value.to_string() == fields[key], "noncanonical service PID");
        }
        let start = fields["ExecMainStartTimestampMonotonic"].parse::<u64>()?;
        ensure!(
            start.to_string() == fields["ExecMainStartTimestampMonotonic"],
            "noncanonical service timestamp"
        );
        if !fields["InvocationID"].is_empty() {
            validate_invocation(&fields["InvocationID"])?;
        }
        Ok(Self { fields })
    }
    pub fn policy(&self) -> PolicySnapshot {
        PolicySnapshot(
            POLICY
                .iter()
                .map(|key| ((*key).to_owned(), self.fields[*key].clone()))
                .collect(),
        )
    }
    pub fn main_pid(&self) -> u32 {
        self.fields["MainPID"].parse().expect("parsed PID")
    }
    pub fn invocation(&self) -> &str {
        &self.fields["InvocationID"]
    }
    pub fn start_micros(&self) -> u64 {
        self.fields["ExecMainStartTimestampMonotonic"]
            .parse()
            .expect("parsed timestamp")
    }
    pub fn control_group(&self) -> &str {
        &self.fields["ControlGroup"]
    }

    fn terminal(&self, record: &LeaseRecord, group: GroupObservation) -> Result<TerminalIdentity> {
        record.validate()?;
        let f = &self.fields;
        ensure!(
            f["Id"] == record.group.unit && f["LoadState"] == "loaded",
            "original loaded Buddy unit required"
        );
        ensure!(
            f["MainPID"] == "0" && f["ControlPID"] == "0" && f["Job"].is_empty(),
            "Buddy still running or has pending job"
        );
        ensure!(
            f["KillMode"] == "control-group"
                && f["Delegate"] == "no"
                && f["Restart"] == "no"
                && f["RestartForceExitStatus"].is_empty()
                && f["SendSIGKILL"] == "yes"
                && f["DefaultDependencies"] == "yes",
            "unsafe recovery service policy"
        );
        let original = format!("/system.slice/{}", record.group.unit);
        ensure!(
            f["ControlGroup"] == original
                || (f["ControlGroup"].is_empty() && group == GroupObservation::OriginalAbsent),
            "service control group changed"
        );
        ensure!(
            group != GroupObservation::Populated,
            "original group still populated"
        );
        if self.invocation() == record.buddy_invocation
            && f["ExecMainPID"] == record.group.parent.pid.to_string()
            && self.start_micros() == record.buddy_start_micros
        {
            ensure!(
                (f["ActiveState"] == "inactive" && f["SubState"] == "dead")
                    || (f["ActiveState"] == "failed" && f["SubState"] == "failed"),
                "Buddy not terminal"
            );
            return Ok(TerminalIdentity::Retained);
        }
        ensure!(
            self.invocation().is_empty()
                && f["ExecMainPID"] == "0"
                && self.start_micros() == 0
                && f["ActiveState"] == "inactive"
                && f["SubState"] == "dead"
                && group == GroupObservation::OriginalAbsent,
            "service incarnation changed or incompletely cleared"
        );
        Ok(TerminalIdentity::Cleared)
    }
}

/// Still requires independently qualified deletion semantics, an enforced common
/// activation latch, verified installed policy and the recovery helper's context.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum TerminalIdentity {
    Retained,
    Cleared,
}

pub struct RecoveryObservation {
    pub identity: TerminalIdentity,
    pub group: GroupObservation,
    /// Compare these exact bracketed values with the verified installed profile.
    pub policy: PolicySnapshot,
    pub(super) watchdog: WatchdogObservation,
}

/// Read only. Service sampling and the group lookup share the caller deadline.
/// No result from this function grants permission to start stock by itself.
pub fn observe_recovery(lease: &Lease, deadline: Instant) -> Result<RecoveryObservation> {
    lease.current()?;
    let before = observe(lease.record().group().unit(), deadline)?;
    let group = lease.record().group().observe()?;
    let after = observe(lease.record().group().unit(), deadline)?;
    ensure!(
        Instant::now() < deadline,
        "recovery observation deadline expired"
    );
    lease.current()?;
    let identity = bracket(lease.record(), &before, group, &after)?;
    ensure!(
        Instant::now() < deadline,
        "recovery observation deadline expired"
    );
    Ok(RecoveryObservation {
        identity,
        group,
        policy: before.policy(),
        watchdog: before.watchdog_observation(group),
    })
}

fn bracket(
    record: &LeaseRecord,
    before: &Snapshot,
    group: GroupObservation,
    after: &Snapshot,
) -> Result<TerminalIdentity> {
    let first = before.terminal(record, group)?;
    let last = after.terminal(record, group)?;
    ensure!(
        before.same_observation(after) && first == last,
        "service changed across group observation"
    );
    Ok(first)
}

pub fn observe(unit: &str, deadline: Instant) -> Result<Snapshot> {
    observe_with(unit, deadline, native_bus::observe)
}

fn observe_with(
    unit: &str,
    deadline: Instant,
    read: impl FnOnce(&str, &[&'static str], Instant) -> Result<Vec<u8>>,
) -> Result<Snapshot> {
    validate_unit(unit)?;
    let keys = STATE.iter().chain(POLICY).copied().collect::<Vec<_>>();
    let bytes = read(unit, &keys, deadline)?;
    Snapshot::parse(&bytes, unit)
}

/// Maintenance can inspect only the installed Buddy unit. The caller still
/// requires a loaded, inactive, dead service with no main process.
pub(crate) fn observe_buddy_state(deadline: Instant) -> Result<Vec<u8>> {
    let fields = native_bus::observe(
        "reader-buddy.service",
        &["LoadState", "ActiveState", "SubState", "MainPID"],
        deadline,
    )?;
    ensure!(fields.len() <= 4096, "oversized Buddy service state");
    Ok(fields)
}

/// Only installed recovery may start stock. A failed request can still have
/// queued a job. Never retry it here or treat acceptance as a running service.
pub(super) fn start_stock(deadline: Instant) -> Result<()> {
    native_bus::Job::Start.submit("xochitl.service", deadline)
}

/// Only installed activation may stop stock. Independent recovery observes
/// the outcome if activation exits before receiving the acknowledgment.
pub(super) fn stop_stock(deadline: Instant) -> Result<()> {
    native_bus::Job::Stop.submit("xochitl.service", deadline)
}

#[cfg(test)]
mod tests;
