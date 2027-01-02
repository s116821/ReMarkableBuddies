//! Explicit mode intent and separately qualified first-group control.
use crate::{
    config::Config,
    storage::{
        self, files,
        maintenance::Refusal,
        sync::{
            isolated_provision, isolated_read,
            mode::{
                self, OrdinaryModeLease, SyncModeLease, SyncModeReceipt, SyncModeSnapshot,
                SyncModeToken,
            },
        },
        Store, Uuid,
    },
};
use anyhow::{ensure, Result};
use serde::{Deserialize, Serialize};
use std::{
    io::{Read, Write},
    path::{Path, PathBuf},
    sync::Arc,
};

#[cfg(target_os = "linux")]
mod download_output;
mod drive_credential;
#[cfg(target_os = "linux")]
pub(crate) use drive_credential::RefreshWriter;
#[cfg(target_os = "linux")]
pub(crate) use drive_credential::{installed_drive_client_id, InstalledDriveRegistration};
#[cfg(target_os = "linux")]
pub(crate) use drive_credential::{observe_live_drive, LiveDriveObservation, LiveDriveRequest};

pub const MAX_INPUT: usize = 16 * 1024;
pub const MAX_OUTPUT: usize = 16 * 1024;

#[derive(Clone, Copy, Debug, PartialEq, Eq, clap::ValueEnum, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum Operation {
    Initialize,
    Inspect,
    Choose,
    CreateGroup,
    ProvisionIsolatedBackup,
    DriveCredential,
    ReadIsolatedBackup,
    DownloadIsolatedBackup,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
enum Status {
    Ok,
    InvalidInput,
    Unsupported,
    Unavailable,
    Busy,
    Conflict,
    Failed,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Expected {
    actor: Uuid,
    sha256: String,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Request {
    operation: Uuid,
    expected: Expected,
    choice: ChoiceInput,
}
// A struct-shaped empty variant rejects extra fields; serde's internally
// tagged unit variant otherwise ignores them even with deny_unknown_fields.
#[derive(Deserialize)]
#[serde(tag = "kind", rename_all = "kebab-case", deny_unknown_fields)]
enum ChoiceInput {
    LocalOnly {},
    IsolatedBackup {
        binding_sha256: String,
    },
    SharedGroup {
        group: Uuid,
        binding_sha256: String,
        root_id: String,
    },
}
impl From<ChoiceInput> for mode::SyncModeChoice {
    fn from(value: ChoiceInput) -> Self {
        match value {
            ChoiceInput::LocalOnly {} => Self::LocalOnly,
            ChoiceInput::IsolatedBackup { binding_sha256 } => {
                Self::IsolatedBackup { binding_sha256 }
            }
            ChoiceInput::SharedGroup {
                group,
                binding_sha256,
                root_id,
            } => Self::SharedGroup {
                group,
                binding_sha256,
                root_id,
            },
        }
    }
}
struct Validated {
    operation: Uuid,
    expected: SyncModeToken,
    choice: mode::SyncModeChoice,
}
impl Request {
    fn validate(self) -> Result<Validated> {
        ensure!(!self.operation.is_nil(), "invalid mode operation");
        let choice = self.choice.into();
        mode::validate_choice(&choice)?;
        Ok(Validated {
            operation: self.operation,
            expected: SyncModeToken::from_maintenance_request(
                self.expected.actor,
                self.expected.sha256,
            )?,
            choice,
        })
    }
}

#[derive(Serialize)]
struct Current {
    device: Option<Uuid>,
    epoch: Option<Uuid>,
    mode: Option<mode::SyncMode>,
    token: SyncModeToken,
}
#[derive(Serialize)]
#[serde(rename_all = "kebab-case")]
enum ReceiptStatus {
    Current,
    Historical,
}
#[derive(Serialize)]
struct Data {
    current_snapshot: Current,
    receipt: Option<SyncModeReceipt>,
    receipt_status: Option<ReceiptStatus>,
    #[serde(skip_serializing_if = "Option::is_none")]
    control: Option<storage::sync::selected::GroupOutcome>,
    #[serde(skip_serializing_if = "Option::is_none")]
    isolated_root: Option<isolated_provision::Outcome>,
}

struct OutputLease {
    _ordinary: Option<OrdinaryModeLease>,
    _explicit: Option<SyncModeLease>,
}
impl OutputLease {
    fn acquire(store: &Arc<Store>, current: &SyncModeSnapshot) -> Result<Self> {
        if matches!(current.mode, None | Some(mode::SyncMode::LocalOnly)) {
            Ok(Self {
                _ordinary: Some(store.ordinary_mode_lease(&current.token)?),
                _explicit: None,
            })
        } else {
            Ok(Self {
                _ordinary: None,
                _explicit: Some(store.sync_mode_lease(&current.token)?),
            })
        }
    }
}

#[derive(Serialize)]
pub struct Report {
    report_version: u32,
    operation: Operation,
    status: Status,
    incomplete: bool,
    activation_performed: bool,
    data: Option<Data>,
    #[serde(skip)]
    _store: Option<Arc<Store>>,
    #[serde(skip)]
    _mode: Option<OutputLease>,
    #[serde(skip)]
    drive_credential: Option<drive_credential::Report>,
    #[serde(skip_serializing_if = "Option::is_none")]
    isolated_backup_read: Option<isolated_read::Report>,
}
impl Report {
    fn new(operation: Operation, status: Status) -> Self {
        Self {
            report_version: 1,
            operation,
            status,
            incomplete: matches!(status, Status::Unavailable | Status::Failed),
            activation_performed: false,
            data: None,
            _store: None,
            _mode: None,
            drive_credential: None,
            isolated_backup_read: None,
        }
    }
    fn encoded(&self) -> Result<Vec<u8>> {
        if let Some(credential) = &self.drive_credential {
            return credential.encoded();
        }
        let mut bytes = serde_json::to_vec(self)?;
        bytes.push(b'\n');
        let limit = if self.operation == Operation::ReadIsolatedBackup {
            isolated_read::MAX_OUTPUT
        } else {
            MAX_OUTPUT
        };
        if bytes.len() <= limit {
            return Ok(bytes);
        }
        let mut bytes = serde_json::to_vec(&Self::new(self.operation, Status::Unavailable))?;
        bytes.push(b'\n');
        Ok(bytes)
    }
    /// Consuming output: no second report or automatic mutation retry on I/O failure.
    pub fn write_to(self, writer: &mut impl Write) -> Result<()> {
        let bytes = self.encoded()?;
        writer.write_all(&bytes)?;
        Ok(())
    }
}

fn read_request(path: &Path, stdin: &mut impl Read) -> Result<Validated> {
    let request: Request = if path.as_os_str() == std::ffi::OsStr::new("-") {
        let mut bytes = Vec::new();
        stdin.take((MAX_INPUT + 1) as u64).read_to_end(&mut bytes)?;
        ensure!(bytes.len() <= MAX_INPUT, "mode input exceeds bound");
        serde_json::from_slice(&bytes)?
    } else {
        files::json(path, MAX_INPUT as u64)?
    };
    request.validate()
}

fn mutation_status(error: &anyhow::Error) -> Status {
    // Exact trusted setter errors only. Never infer a category from a substring.
    match error.to_string().as_str() {
        "stale mode token" | "mode operation collision" => Status::Conflict,
        "invalid mode request actor/operation" | "mode namespace identity collision" => {
            Status::InvalidInput
        }
        "stop existing publisher leases before mode change" => Status::Busy,
        "notebook storage does not support this sync mode transition" => Status::Unsupported,
        _ => Status::Failed,
    }
}

fn finish(
    operation: Operation,
    status: Status,
    store: Arc<Store>,
    receipt: Option<SyncModeReceipt>,
) -> Report {
    let mut report = Report::new(operation, status);
    report._store = Some(store.clone());
    let current = match store.sync_mode_snapshot() {
        Ok(current) => current,
        Err(_) => {
            report.status = Status::Unsupported;
            report.incomplete = true;
            return report;
        }
    };
    let lease = match OutputLease::acquire(&store, &current) {
        Ok(lease) => lease,
        Err(_) => {
            report.status = Status::Unavailable;
            report.incomplete = true;
            return report;
        }
    };
    let receipt_status = receipt.as_ref().map(|receipt| {
        if Some(receipt.epoch) == current.epoch && current.mode.as_ref() == Some(&receipt.mode) {
            ReceiptStatus::Current
        } else {
            ReceiptStatus::Historical
        }
    });
    report._mode = Some(lease);
    report.data = Some(Data {
        current_snapshot: Current {
            device: current.device,
            epoch: current.epoch,
            mode: current.mode,
            token: current.token,
        },
        receipt,
        receipt_status,
        control: None,
        isolated_root: None,
    });
    report
}

fn choose(store: Arc<Store>, request: Validated) -> Report {
    match store.set_sync_mode(&request.expected, request.operation, request.choice) {
        Ok(receipt) => finish(Operation::Choose, Status::Ok, store, Some(receipt)),
        Err(error) => finish(Operation::Choose, mutation_status(&error), store, None),
    }
}

pub fn run(
    operation: Operation,
    input: Option<&Path>,
    config_path: Option<PathBuf>,
    stdin: &mut impl Read,
) -> Report {
    if operation == Operation::DriveCredential {
        return drive_credential::run(input, config_path, stdin);
    }
    if matches!(
        operation,
        Operation::ReadIsolatedBackup | Operation::DownloadIsolatedBackup
    ) {
        // This dispatcher only writes reports. Linux download streams enter
        // through write_backup_cli_with; other callers still validate input.
        let eligible =
            operation == Operation::ReadIsolatedBackup && isolated_provision::installed_eligible();
        let admitted =
            match admit_isolated_backup_read(operation, input, config_path, stdin, eligible) {
                Ok(admitted) => admitted,
                Err(report) => return *report,
            };
        return admitted.read(storage::drive::GoogleDrive::open_installed_isolated);
    }
    run_with_provision(
        operation,
        input,
        config_path,
        stdin,
        isolated_provision::run,
    )
}

pub fn write_cli(
    operation: Operation,
    input: Option<&Path>,
    config_path: Option<PathBuf>,
    stdin: &mut impl Read,
    stdout: &mut std::io::StdoutLock<'_>,
) -> Result<()> {
    #[cfg(target_os = "linux")]
    if matches!(
        operation,
        Operation::ReadIsolatedBackup | Operation::DownloadIsolatedBackup
    ) {
        return write_backup_cli_with(
            operation,
            input,
            config_path,
            stdin,
            stdout,
            isolated_provision::installed_eligible(),
            storage::drive::GoogleDrive::open_installed_isolated,
        );
    }
    run(operation, input, config_path, stdin).write_to(stdout)
}

#[cfg(target_os = "linux")]
pub(crate) fn write_backup_cli_with(
    operation: Operation,
    input: Option<&Path>,
    config_path: Option<PathBuf>,
    stdin: &mut impl Read,
    stdout: &mut (impl Write + std::os::fd::AsFd),
    eligible: bool,
    open_drive: impl FnOnce(&Store, &Path) -> Result<storage::drive::GoogleDrive>,
) -> Result<()> {
    let admitted = match admit_isolated_backup_read(operation, input, config_path, stdin, eligible)
    {
        Ok(admitted) => admitted,
        Err(report) => return report.write_to(stdout),
    };
    match operation {
        Operation::ReadIsolatedBackup => admitted.read(open_drive).write_to(stdout),
        Operation::DownloadIsolatedBackup => {
            download_output::write(admitted, stdout.as_fd(), |admitted, output| {
                isolated_read::download_with(
                    &admitted.store,
                    &admitted.config,
                    &admitted.path,
                    &admitted.request,
                    admitted.deadline,
                    output,
                    || open_drive(&admitted.store, &admitted.path),
                )
            })
        }
        _ => unreachable!("only wired backup readers use this output path"),
    }
}

struct IsolatedReadAdmission {
    operation: Operation,
    request: isolated_read::Request,
    deadline: std::time::Instant,
    path: PathBuf,
    config: Config,
    store: Arc<Store>,
    lease: OutputLease,
}

impl IsolatedReadAdmission {
    fn read(
        self,
        open_drive: impl FnOnce(&Store, &Path) -> Result<storage::drive::GoogleDrive>,
    ) -> Report {
        match isolated_read::read_with(
            &self.store,
            &self.config,
            &self.path,
            &self.request,
            self.deadline,
            || open_drive(&self.store, &self.path),
        ) {
            Ok(outcome) => {
                let mut report = Report::new(self.operation, Status::Ok);
                report._store = Some(self.store);
                report._mode = Some(self.lease);
                report.isolated_backup_read = Some(self.request.report(outcome));
                report
            }
            Err(failure) => self.refusal(failure),
        }
    }

    fn refusal(&self, failure: isolated_read::Failure) -> Report {
        use isolated_read::Failure;
        let status = match failure {
            Failure::Conflict => Status::Conflict,
            Failure::Unsupported => Status::Unsupported,
            Failure::Unavailable | Failure::AuthorizationRequired => Status::Unavailable,
        };
        let mut report = Report::new(self.operation, status);
        if matches!(failure, Failure::AuthorizationRequired) {
            report.isolated_backup_read = Some(
                self.request
                    .report(isolated_read::Outcome::AuthorizationRequired),
            );
        }
        report
    }
}

fn admit_isolated_backup_read(
    operation: Operation,
    input: Option<&Path>,
    config_path: Option<PathBuf>,
    stdin: &mut impl Read,
    eligible: bool,
) -> std::result::Result<IsolatedReadAdmission, Box<Report>> {
    let started = std::time::Instant::now();
    let refuse = |status| Box::new(Report::new(operation, status));
    let mut bytes = Vec::new();
    if input != Some(Path::new("-"))
        || stdin
            .take((MAX_INPUT + 1) as u64)
            .read_to_end(&mut bytes)
            .is_err()
        || bytes.len() > MAX_INPUT
    {
        return Err(refuse(Status::InvalidInput));
    }
    let Ok(request) = isolated_read::Request::parse(&bytes) else {
        return Err(refuse(Status::InvalidInput));
    };
    if request.is_download() != (operation == Operation::DownloadIsolatedBackup) {
        return Err(refuse(Status::InvalidInput));
    }
    let deadline = request.deadline(started);
    if !eligible {
        let mut report = Report::new(operation, Status::Unsupported);
        report.isolated_backup_read =
            Some(request.report(isolated_read::Outcome::ProviderBindingUnqualified));
        return Err(Box::new(report));
    }
    let Some(path) = config_path else {
        return Err(refuse(Status::Unavailable));
    };
    let Ok(config) = Config::load(Some(path.clone())) else {
        return Err(refuse(Status::Unavailable));
    };
    let store = match Store::open_existing_for_mode(config.paths.clone()) {
        Ok(store) => Arc::new(store),
        Err(Refusal::Busy) => return Err(refuse(Status::Busy)),
        Err(Refusal::Unsupported) => return Err(refuse(Status::Unsupported)),
        Err(Refusal::Unavailable) => return Err(refuse(Status::Unavailable)),
    };
    let Ok(snapshot) = store.sync_mode_snapshot() else {
        return Err(refuse(Status::Unavailable));
    };
    let Ok(lease) = OutputLease::acquire(&store, &snapshot) else {
        return Err(refuse(Status::Busy));
    };
    Ok(IsolatedReadAdmission {
        operation,
        request,
        deadline,
        path,
        config,
        store,
        lease,
    })
}

fn run_with_provision(
    operation: Operation,
    input: Option<&Path>,
    config_path: Option<PathBuf>,
    stdin: &mut impl Read,
    provision: impl FnOnce(
        Arc<Store>,
        isolated_provision::Request,
        &Path,
    ) -> std::result::Result<
        isolated_provision::Outcome,
        isolated_provision::Failure,
    >,
) -> Report {
    let group_request = if operation == Operation::CreateGroup {
        let Some(path) = input else {
            return Report::new(operation, Status::InvalidInput);
        };
        if path.as_os_str() != std::ffi::OsStr::new("-") {
            return Report::new(operation, Status::InvalidInput);
        }
        let mut bytes = Vec::new();
        if stdin
            .take((MAX_INPUT + 1) as u64)
            .read_to_end(&mut bytes)
            .is_err()
            || bytes.len() > MAX_INPUT
        {
            return Report::new(operation, Status::InvalidInput);
        }
        let request: storage::sync::selected::CreateGroupRequest =
            match serde_json::from_slice(&bytes) {
                Ok(request) => request,
                Err(_) => return Report::new(operation, Status::InvalidInput),
            };
        if request.validate().is_err() {
            return Report::new(operation, Status::InvalidInput);
        }
        Some(request)
    } else {
        None
    };
    let provision_request = if operation == Operation::ProvisionIsolatedBackup {
        if input.is_none_or(|path| path.as_os_str() != std::ffi::OsStr::new("-")) {
            return Report::new(operation, Status::InvalidInput);
        }
        let mut bytes = Vec::new();
        if stdin
            .take((MAX_INPUT + 1) as u64)
            .read_to_end(&mut bytes)
            .is_err()
            || bytes.len() > MAX_INPUT
        {
            return Report::new(operation, Status::InvalidInput);
        }
        match isolated_provision::Request::parse(&bytes) {
            Ok(value) => Some(value),
            Err(_) => return Report::new(operation, Status::InvalidInput),
        }
    } else {
        None
    };
    let request = match (operation, input) {
        (Operation::CreateGroup | Operation::ProvisionIsolatedBackup, _) => None,
        (Operation::Choose, Some(path)) => match read_request(path, stdin) {
            Ok(request) => Some(request),
            Err(_) => return Report::new(operation, Status::InvalidInput),
        },
        (Operation::Choose, None) => return Report::new(operation, Status::InvalidInput),
        (_, Some(_)) => return Report::new(operation, Status::InvalidInput),
        (_, None) => None,
    };
    let Some(path) = config_path else {
        return Report::new(operation, Status::Unavailable);
    };
    let config = match Config::load(Some(path.clone())) {
        Ok(config) => config,
        Err(_) => return Report::new(operation, Status::Unavailable),
    };
    if operation != Operation::Inspect && config.sync.enabled {
        return Report::new(operation, Status::Unsupported);
    }
    if provision_request.is_some()
        && (config.reader.selection.is_some() || config.memory.selection.is_some())
    {
        return Report::new(operation, Status::Unsupported);
    }
    let store = if operation == Operation::Initialize {
        match Store::open(config.paths) {
            Ok(store) => store,
            Err(error) => {
                return Report::new(
                    operation,
                    if error.to_string() == "store is owned by another process" {
                        Status::Busy
                    } else {
                        Status::Unavailable
                    },
                )
            }
        }
    } else {
        match Store::open_existing_for_mode(config.paths) {
            Ok(store) => store,
            Err(refusal) => {
                return Report::new(
                    operation,
                    match refusal {
                        Refusal::Busy => Status::Busy,
                        Refusal::Unsupported => Status::Unsupported,
                        Refusal::Unavailable => Status::Unavailable,
                    },
                )
            }
        }
    };
    let store = Arc::new(store);
    if store.unavailable_commits().ok() != Some(0) {
        let mut report = Report::new(operation, Status::Unavailable);
        report._store = Some(store);
        return report;
    }
    if let Some(request) = provision_request {
        use isolated_provision::{Failure, State};
        match provision(store.clone(), request, &path) {
            Ok(outcome) => {
                let status = match outcome.outcome {
                    State::RootVerified => Status::Ok,
                    State::AuthorizationRequired | State::RetryLater | State::OutcomeUnknown => {
                        Status::Unavailable
                    }
                    State::RecoveryRequired => Status::Failed,
                    State::ProviderBindingUnqualified => Status::Unsupported,
                };
                let mut report = finish(operation, status, store, None);
                if let Some(data) = &mut report.data {
                    data.isolated_root = Some(outcome);
                }
                report
            }
            Err(failure) => finish(
                operation,
                match failure {
                    Failure::Conflict => Status::Conflict,
                    Failure::Unsupported => Status::Unsupported,
                    Failure::Recovery => Status::Failed,
                },
                store,
                None,
            ),
        }
    } else if let Some(request) = group_request {
        // Production qualification is deliberately closed. Keep the actual
        // control dispatch, but refuse before any credential read or mutation.
        match storage::sync::selected::create_group(store.clone(), request) {
            Ok(outcome) => {
                let mut report = finish(
                    operation,
                    Status::Ok,
                    store,
                    Some(outcome.mode_receipt.clone()),
                );
                if let Some(data) = &mut report.data {
                    data.control = Some(outcome);
                }
                report
            }
            Err(error) => finish(
                operation,
                if error.to_string() == "shared provider application binding is not qualified" {
                    Status::Unsupported
                } else {
                    mutation_status(&error)
                },
                store,
                None,
            ),
        }
    } else if let Some(request) = request {
        choose(store, request)
    } else {
        finish(operation, Status::Ok, store, None)
    }
}

/// Real ordinary-runtime lifetime, not a snapshot-only startup decision.
pub struct OrdinaryLifetime {
    _mode: OrdinaryModeLease,
    _data: storage::LegacySyncLease,
}

pub(crate) struct LocalDispatchLifetime {
    store: Arc<Store>,
    _mode: LocalDispatchMode,
    _data: storage::LocalDomainLease,
}

enum LocalDispatchMode {
    Ordinary { _mode: OrdinaryModeLease },
    Isolated { _mode: SyncModeLease },
}

impl LocalDispatchLifetime {
    pub(crate) fn admits_store(&self, store: &Arc<Store>) -> bool {
        Arc::ptr_eq(&self.store, store)
    }
}

pub(crate) fn admit_local_dispatch(store: &Arc<Store>) -> Result<LocalDispatchLifetime> {
    let current = store.sync_mode_snapshot()?;
    Ok(LocalDispatchLifetime {
        store: store.clone(),
        _mode: LocalDispatchMode::Ordinary {
            _mode: store.ordinary_mode_lease(&current.token)?,
        },
        _data: store.local_domain_lease()?,
    })
}
pub(crate) fn admit_isolated_local_dispatch(
    store: &Arc<Store>,
    config: &Config,
) -> Result<LocalDispatchLifetime> {
    ensure!(
        !config.sync.enabled
            && config.reader.selection.is_none()
            && config.memory.selection.is_none(),
        "isolated ordinary runtime requires local Reader and memory configuration"
    );
    let current = store.sync_mode_snapshot()?;
    ensure!(
        matches!(current.mode, Some(mode::SyncMode::IsolatedBackup { .. })),
        "isolated mode required"
    );
    let lease = store.sync_mode_lease(&current.token)?;
    ensure!(
        store.ordinary_isolated_family()?,
        "isolated ordinary runtime requires an admitted ordinary generation"
    );
    Ok(LocalDispatchLifetime {
        store: store.clone(),
        _mode: LocalDispatchMode::Isolated { _mode: lease },
        _data: store.local_domain_lease()?,
    })
}
pub fn admit_ordinary(store: &Arc<Store>, legacy_sync_enabled: bool) -> Result<OrdinaryLifetime> {
    let current = store.sync_mode_snapshot()?;
    let lease = store.ordinary_mode_lease(&current.token)?;
    ensure!(
        !(current.mode.is_some() && legacy_sync_enabled),
        "explicit local mode requires legacy sync disabled"
    );
    let data = store.legacy_sync_lease()?;
    Ok(OrdinaryLifetime {
        _mode: lease,
        _data: data,
    })
}

#[cfg(test)]
mod tests;
