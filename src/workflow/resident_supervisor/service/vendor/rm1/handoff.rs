//! Verify an unchanged stock pair across two independent, bounded invocations.
//! No unit control, automatic restart or recovery authorization is provided.
mod stage;

use super::{before, measure, platform, OriginalPair};
use crate::workflow::resident_runtime::boot_ms;
use anyhow::{ensure, Context, Result};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use stage::Stage;
use std::{
    fs,
    time::{Duration, Instant},
};

const LIMIT: u64 = 256 * 1024;
const MAX_AGE_MS: u64 = 180_000;
const MATCH: &str = r#"{"observation":"original-pair-unchanged"}"#;

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Record {
    version: u32,
    nonce: String,
    started_ms: u64,
    recorder_pid: u32,
    editor: String,
    sync: String,
    broker_id: String,
    unique_name: String,
    owner_pid: u32,
}

impl Record {
    fn capture(pair: OriginalPair, nonce: &str, started_ms: u64) -> Result<Self> {
        Ok(Self {
            version: 1,
            nonce: nonce.to_owned(),
            started_ms,
            recorder_pid: std::process::id(),
            editor: String::from_utf8(pair.editor.encode()?)?,
            sync: String::from_utf8(pair.sync.encode()?)?,
            broker_id: pair.owner.broker_id,
            unique_name: pair.owner.unique_name,
            owner_pid: pair.owner.pid,
        })
    }

    fn validate(&self, nonce: &str, now: u64) -> Result<()> {
        ensure!(
            self.version == 1
                && self.nonce == nonce
                && self.recorder_pid > 1
                && self.started_ms != 0
                && now
                    .checked_sub(self.started_ms)
                    .is_some_and(|age| age < MAX_AGE_MS),
            "stale or unrelated original pair"
        );
        Ok(())
    }

    fn compare(&self, current: &OriginalPair) -> Result<()> {
        // selected_record parses both strict baselines and compares the full
        // group (including boot and namespaces), process and loaded policy.
        current.editor.selected_record(&self.editor)?;
        current.sync.selected_record(&self.sync)?;
        ensure!(
            self.broker_id == current.owner.broker_id
                && self.unique_name == current.owner.unique_name
                && self.owner_pid == current.owner.pid,
            "different sync broker owner"
        );
        Ok(())
    }
}

fn checksum(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}

fn decode(bytes: &[u8], expected: &str) -> Result<Record> {
    ensure!(
        bytes.len() as u64 <= LIMIT && checksum(bytes) == expected,
        "unexpected handoff bytes"
    );
    let record: Record = serde_json::from_slice(bytes)?;
    ensure!(
        serde_json::to_vec(&record)? == bytes,
        "noncanonical handoff"
    );
    Ok(record)
}

fn capture(stage: &Stage, deadline: Instant) -> Result<String> {
    let started = boot_ms()?;
    let pair = measure(|_| {}, deadline)?;
    let record = Record::capture(pair, stage.nonce(), started)?;
    let bytes = serde_json::to_vec(&record)?;
    before(deadline)?;
    stage.publish(&bytes)?;
    let (pin, published) = stage.read(deadline)?;
    ensure!(published == bytes, "handoff changed during publication");
    record.validate(stage.nonce(), boot_ms()?)?;
    pin.current()?;
    stage.current()?;
    before(deadline)?;
    Ok(checksum(&bytes))
}

fn verify(stage: &Stage, expected: &str, deadline: Instant) -> Result<String> {
    let (pin, bytes) = stage.read(deadline)?;
    let record = decode(&bytes, expected)?;
    record.validate(stage.nonce(), boot_ms()?)?;
    // Require a completed handoff. Even a recycled recorder PID is refused.
    ensure!(
        matches!(fs::symlink_metadata(format!("/proc/{}", record.recorder_pid)),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound),
        "recorder still present"
    );
    let current = measure(|_| {}, deadline)?;
    record.compare(&current)?;
    pin.current()?;
    stage.current()?;
    record.validate(stage.nonce(), boot_ms()?)?;
    before(deadline)?;
    Ok(MATCH.into())
}

fn dispatch() -> Result<String> {
    let deadline = Instant::now() + Duration::from_secs(60);
    platform(deadline)?;
    let mut args = std::env::args_os().skip(1);
    let command = args.next().context("missing operation")?;
    let expected = args.next();
    ensure!(args.next().is_none(), "unexpected argument");
    let stage = Stage::open()?;
    match (command.to_str(), expected.as_deref()) {
        (Some("capture"), None) => capture(&stage, deadline),
        (Some("verify"), Some(value)) => {
            verify(&stage, value.to_str().context("invalid digest")?, deadline)
        }
        _ => anyhow::bail!("invalid operation"),
    }
}

/// Only an opaque digest or fixed status may leave the supervised rehearsal.
pub fn run() -> Result<String> {
    dispatch().map_err(|_| anyhow::anyhow!("RM1 service handoff unavailable"))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample() -> Record {
        Record {
            version: 1,
            nonce: "stage".into(),
            started_ms: 1000,
            recorder_pid: 12,
            editor: "editor".into(),
            sync: "sync".into(),
            broker_id: "bus".into(),
            unique_name: ":1.3".into(),
            owner_pid: 3,
        }
    }

    #[test]
    fn handoff_window_is_not_renewed_and_rejects_clock_and_owner_mismatch() {
        let mut record = sample();
        record.validate("stage", 1000).unwrap();
        record.validate("stage", 1000 + MAX_AGE_MS - 1).unwrap();
        assert!(record.validate("stage", 999).is_err());
        assert!(record.validate("stage", 1000 + MAX_AGE_MS).is_err());
        assert!(record.validate("other", 1001).is_err());
        record.recorder_pid = 1;
        assert!(record.validate("stage", 1001).is_err());
        record.recorder_pid = 12;
        record.version = 2;
        assert!(record.validate("stage", 1001).is_err());
    }

    #[test]
    fn exact_external_digest_and_bounded_canonical_record_are_required() {
        let bytes = serde_json::to_vec(&sample()).unwrap();
        let expected = checksum(&bytes);
        decode(&bytes, &expected).unwrap();
        assert!(decode(&bytes, &checksum(b"other")).is_err());
        let mut longer = bytes.clone();
        longer.push(b' ');
        for invalid in [
            bytes[..bytes.len() - 1].to_vec(),
            longer,
            vec![0u8; LIMIT as usize + 1],
        ] {
            assert!(decode(&invalid, &expected).is_err());
            assert!(decode(&invalid, &checksum(&invalid)).is_err());
        }
        let raw = String::from_utf8(bytes).unwrap();
        for field in [r#""version":1,"#, r#""extra":1,"#] {
            let invalid = raw.replacen('{', &format!("{{{field}"), 1);
            assert!(decode(invalid.as_bytes(), &checksum(invalid.as_bytes())).is_err());
        }
    }
}
