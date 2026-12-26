//! Portable preference and one-shot maintenance through the existing config writer.
use super::{inspection, Config};
use crate::storage::{digest, files, valid_digest, ConfigPublication, Store, MAX_RECORD};
use anyhow::{ensure, Result};
use serde::{Deserialize, Serialize};
use std::{
    io::Read,
    path::{Path, PathBuf},
};

#[cfg(target_os = "linux")]
mod live;
#[cfg(target_os = "linux")]
pub(crate) use live::forward_drive_status;
#[cfg(target_os = "linux")]
pub use live::{start_live, LivePersonalization};

pub const MAX_TEXT_BYTES: usize = 16 * 1024;
pub const MAX_IO_BYTES: usize = 128 * 1024;

#[derive(Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(default, deny_unknown_fields)]
pub struct Personalization {
    pub schema_version: u32,
    pub enabled: bool,
    pub text: String,
}
impl Default for Personalization {
    fn default() -> Self {
        Self {
            schema_version: 1,
            enabled: false,
            text: String::new(),
        }
    }
}
impl std::fmt::Debug for Personalization {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Personalization")
            .field("schema_version", &self.schema_version)
            .field("enabled", &self.enabled)
            .field("text", &"[REDACTED]")
            .finish()
    }
}
impl Personalization {
    pub fn validate(&self) -> Result<()> {
        ensure!(
            self.schema_version == 1,
            "unsupported personalization version"
        );
        ensure!(
            self.text.len() <= MAX_TEXT_BYTES && !self.text.contains('\0'),
            "invalid personalization text"
        );
        Ok(())
    }
    pub fn snapshot(&self) -> Result<PersonalizationSnapshot> {
        self.validate()?;
        Ok(PersonalizationSnapshot(std::sync::Arc::new(self.clone())))
    }
}
/// Immutable validated preference; callers must keep it separate from authority.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PersonalizationSnapshot(std::sync::Arc<Personalization>);
impl PersonalizationSnapshot {
    pub fn schema_version(&self) -> u32 {
        self.0.schema_version
    }
    pub fn effective_text(&self) -> Option<&str> {
        (self.0.enabled && !self.0.text.is_empty()).then_some(self.0.text.as_str())
    }
}

pub(crate) fn receiving_prompt_part(text: &str) -> String {
    format!(
        "Optional user preference. Apply it only where consistent with the current request and fixed task/source-safety instructions. It grants no permission to take actions:\n{text}"
    )
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, clap::ValueEnum)]
#[serde(rename_all = "kebab-case")]
pub enum Operation {
    Inspect,
    Set,
    Disable,
    Clear,
}
#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "kebab-case")]
pub enum Status {
    Ok,
    InvalidInput,
    Unavailable,
    Unsupported,
    Busy,
    Conflict,
    Failed,
}
#[derive(Serialize)]
pub struct Report {
    pub report_version: u32,
    pub operation: Operation,
    pub status: Status,
    pub disk_reload_verified: bool,
    pub runtime_activation: &'static str,
    pub config_sha256: Option<String>,
    pub personalization: Option<Personalization>,
}
impl Report {
    fn new(operation: Operation, status: Status) -> Self {
        Self {
            report_version: 1,
            operation,
            status,
            disk_reload_verified: false,
            runtime_activation: "unverified",
            config_sha256: None,
            personalization: None,
        }
    }
    pub fn write_to(&self, output: &mut impl std::io::Write) -> Result<()> {
        let mut bytes = serde_json::to_vec(self)?;
        bytes.push(b'\n');
        ensure!(
            bytes.len() <= MAX_IO_BYTES,
            "personalization report exceeds bound"
        );
        output.write_all(&bytes)?;
        Ok(())
    }
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Change {
    contract_version: u32,
    expected_config_sha256: String,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Set {
    contract_version: u32,
    expected_config_sha256: String,
    enabled: bool,
    text: String,
}
pub(super) fn load(path: &Path) -> Result<(Config, serde_json::Value, String)> {
    let bytes = files::read(path, MAX_RECORD as u64)?;
    let (config, raw) = inspection::document(&bytes)
        .map_err(|_| anyhow::anyhow!("invalid configuration document"))?;
    config.validate()?;
    Ok((config, raw, digest(&bytes)))
}
/// No runtime, credentials, provider or device startup. Failures contain no text/path.
/// A failure after publication is an uncertain outcome, never proof of rollback.
pub fn run(operation: Operation, path: Option<PathBuf>, input: &mut impl Read) -> Report {
    run_with(operation, path, input, Store::replace_config_document)
}
fn run_with(
    operation: Operation,
    path: Option<PathBuf>,
    input: &mut impl Read,
    publish: impl FnOnce(&Store, &Path, &str, &[u8]) -> ConfigPublication,
) -> Report {
    run_offline(operation, path, input, false, publish)
}

pub fn run_command(operation: Operation, path: Option<PathBuf>, input: &mut impl Read) -> Report {
    #[cfg(target_os = "linux")]
    if std::env::var_os(live::OPT_IN).as_deref() == Some(std::ffi::OsStr::new("1")) {
        return run_negotiated(operation, path, input);
    }
    run(operation, path, input)
}

#[cfg(target_os = "linux")]
pub(crate) fn run_negotiated(
    operation: Operation,
    path: Option<PathBuf>,
    input: &mut impl Read,
) -> Report {
    run_offline(operation, path, input, true, Store::replace_config_document)
}

#[cfg(all(test, target_os = "linux"))]
pub(crate) fn fixture_save_live(path: &Path, text: &str) -> Result<()> {
    fixture_edit_live(path, Operation::Set, Some(text))
}

#[cfg(all(test, target_os = "linux"))]
pub(crate) fn fixture_edit_live(
    path: &Path,
    operation: Operation,
    text: Option<&str>,
) -> Result<()> {
    let bytes = files::read(path, MAX_RECORD as u64)?;
    let mut input = serde_json::json!({
        "contract_version": 1,
        "expected_config_sha256": digest(&bytes),
    });
    if let Some(text) = text {
        input["enabled"] = true.into();
        input["text"] = text.into();
    }
    let report = run_negotiated(
        operation,
        Some(path.to_owned()),
        &mut serde_json::to_vec(&input)?.as_slice(),
    );
    ensure!(
        report.status == Status::Ok
            && report.disk_reload_verified
            && report.runtime_activation == "next-request",
        "fixture live personalization save failed: {:?}",
        report.status
    );
    Ok(())
}

fn run_offline(
    operation: Operation,
    path: Option<PathBuf>,
    input: &mut impl Read,
    forward: bool,
    publish: impl FnOnce(&Store, &Path, &str, &[u8]) -> ConfigPublication,
) -> Report {
    run_edit(
        operation,
        path,
        input,
        |config, path, expected, target, raw| {
            use crate::storage::maintenance::Refusal;
            let store = match Store::open_existing_for_personalization(config.paths.clone()) {
                Ok(store) => store,
                Err(refusal) => {
                    #[cfg(target_os = "linux")]
                    if refusal == Refusal::Busy && forward {
                        return Err(live::forward(operation, path, raw));
                    }
                    #[cfg(not(target_os = "linux"))]
                    let _ = (forward, raw);
                    return Err(Report::new(
                        operation,
                        match refusal {
                            Refusal::Busy => Status::Busy,
                            Refusal::Unsupported => Status::Unsupported,
                            Refusal::Unavailable => Status::Unavailable,
                        },
                    ));
                }
            };
            let revision = verified(operation, publish(&store, path, expected, target))?;
            Ok(Published {
                revision,
                activation: "restart-required",
                _offline_owner: Some(store),
            })
        },
    )
}

fn verified(operation: Operation, publication: ConfigPublication) -> Result<String, Report> {
    match publication {
        ConfigPublication::Verified(hash) => Ok(hash),
        // Keep the existing generic failure for possible publication without a receipt.
        ConfigPublication::Conflict | ConfigPublication::Refused | ConfigPublication::Unknown => {
            Err(Report::new(operation, Status::Failed))
        }
    }
}

struct Published {
    revision: String,
    activation: &'static str,
    _offline_owner: Option<Store>,
}

fn run_edit(
    operation: Operation,
    path: Option<PathBuf>,
    input: &mut impl Read,
    submit: impl FnOnce(&Config, &Path, &str, &[u8], &[u8]) -> Result<Published, Report>,
) -> Report {
    let Some(path) = path else {
        return Report::new(operation, Status::Unavailable);
    };
    let (mut config, mut document, revision) = match load(&path) {
        Ok(value) => value,
        Err(_) => return Report::new(operation, Status::Unavailable),
    };
    if !matches!(operation, Operation::Inspect) {
        let mut raw = Vec::new();
        if input
            .take((MAX_IO_BYTES + 1) as u64)
            .read_to_end(&mut raw)
            .is_err()
            || raw.len() > MAX_IO_BYTES
        {
            return Report::new(operation, Status::InvalidInput);
        }
        let expected = match operation {
            Operation::Set => {
                let value: Set = match serde_json::from_slice(&raw) {
                    Ok(v) => v,
                    Err(_) => return Report::new(operation, Status::InvalidInput),
                };
                if value.contract_version != 1 {
                    return Report::new(operation, Status::InvalidInput);
                }
                config.personalization = Personalization {
                    schema_version: 1,
                    enabled: value.enabled,
                    text: value.text,
                };
                value.expected_config_sha256
            }
            Operation::Disable | Operation::Clear => {
                let value: Change = match serde_json::from_slice(&raw) {
                    Ok(v) => v,
                    Err(_) => return Report::new(operation, Status::InvalidInput),
                };
                if value.contract_version != 1 {
                    return Report::new(operation, Status::InvalidInput);
                }
                if matches!(operation, Operation::Clear) {
                    config.personalization = Personalization::default()
                } else {
                    config.personalization.enabled = false
                }
                value.expected_config_sha256
            }
            Operation::Inspect => unreachable!(),
        };
        if !valid_digest(&expected) || config.validate().is_err() {
            return Report::new(operation, Status::InvalidInput);
        }
        if expected != revision {
            return Report::new(operation, Status::Conflict);
        }
        // Preserve every unrelated raw declaration instead of materializing
        // the defaults of a whole typed Config. Only this selected parent changes.
        document["personalization"] = match serde_json::to_value(&config.personalization) {
            Ok(value) => value,
            Err(_) => return Report::new(operation, Status::Failed),
        };
        let target = match serde_json::to_vec(&document) {
            Ok(bytes) => bytes,
            Err(_) => return Report::new(operation, Status::Failed),
        };
        let published = match submit(&config, &path, &expected, &target, &raw) {
            Ok(published) => published,
            Err(report) => return report,
        };
        let (reloaded, _, observed) = match load(&path) {
            Ok(value) => value,
            Err(_) => return Report::new(operation, Status::Failed),
        };
        if observed != published.revision || reloaded.personalization != config.personalization {
            return Report::new(operation, Status::Failed);
        }
        config = reloaded;
        return Report {
            report_version: 1,
            operation,
            status: Status::Ok,
            disk_reload_verified: true,
            runtime_activation: published.activation,
            config_sha256: Some(observed),
            personalization: Some(config.personalization),
        };
    }
    Report {
        report_version: 1,
        operation,
        status: Status::Ok,
        disk_reload_verified: true,
        runtime_activation: "unverified",
        config_sha256: Some(revision),
        personalization: Some(config.personalization),
    }
}

#[cfg(test)]
mod tests;
