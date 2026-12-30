//! Explicit Linux child ownership for the resident SDK. Not installed activation.
//! The caller still owns approved profile selection, stock-service takeover and
//! independent stock recovery. Protocol Ready confers no Reader/write capability.
mod read_only;
pub use read_only::{ReadOnlyAdmission, ReadOnlyRequest};
#[cfg(feature = "development-rm1-observation")]
#[doc(hidden)]
pub mod rm1_fixture;

use super::resident_client::{self, ConnectionFailure, ResidentConnection};
use super::resident_request::{self, integrity};
use crate::storage::Store;
use anyhow::{ensure, Context, Result};
use nix::libc;
use remarkable_open_sdk::{
    native_adapter::{ActivationAdmission, ConnectionIdentity, LostRequest, RuntimeIdentity},
    OperationId, Uuid,
};
use sha2::{Digest, Sha256};
use std::os::unix::process::ExitStatusExt;
use std::{
    collections::BTreeMap,
    fs::{self, DirBuilder, File, Metadata, OpenOptions},
    io::{Read, Seek, SeekFrom, Write},
    os::fd::AsRawFd,
    os::unix::fs::{DirBuilderExt, FileExt, MetadataExt, OpenOptionsExt, PermissionsExt},
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    sync::Arc,
    thread,
    time::{Duration, Instant},
};

const POLL: Duration = Duration::from_millis(10);
const CLEANUP: Duration = Duration::from_secs(2);

mod companion;
pub use companion::Profile as CompanionProfile;

// Ordinary Launch fields cannot select the isolated test application.
#[derive(Clone, Copy)]
enum LaunchMode {
    Ordinary,
    #[cfg(feature = "development-rm1-observation")]
    Rm1Fixture,
}

/// Broker queries, draft subscription sends and offer reads use ownership
/// pulses inside the exchange. Both edges and all edit checks stay full.
#[derive(Clone, Copy)]
pub(super) enum ConnectionCheck {
    Session,
    Poll,
}

/// Expected bytes from independently reviewed delivery, never peer assertions.
pub struct Artifact {
    pub path: PathBuf,
    pub sha256: [u8; 32],
}
pub struct Launch {
    pub profile: Artifact,
    pub executable: Artifact,
    pub adapter: Artifact,
    /// Explicit two-process selection. Never inferred from an old profile.
    pub companion: Option<CompanionProfile>,
    /// Fresh absolute path below an existing caller-owned mode0700 directory.
    pub directory: PathBuf,
    /// Explicit approved ordinary values; all ambient environment is discarded.
    pub environment: BTreeMap<String, String>,
    /// Approved argv[1..], preserving exact boundaries without a shell.
    pub arguments: Vec<String>,
    pub operation_budget_ms: u32,
}

#[derive(Debug)]
pub struct Shutdown {
    pub pid: u32,
    pub start_ticks: Option<u64>,
    pub lost: LostRequest,
    pub reaped: bool,
    pub reader_reaped: bool,
    pub reader: Option<ChildShutdown>,
    pub companion: Option<ChildShutdown>,
    pub error: Option<String>,
}
#[derive(Clone, Debug)]
pub struct ChildShutdown {
    pub pid: u32,
    pub start_ticks: Option<u64>,
    pub reaped: bool,
    pub signal_attempts: Vec<SignalAttempt>,
    pub exit_code: Option<i32>,
    pub exit_signal: Option<i32>,
    pub error: Option<String>,
}
#[derive(Clone, Debug)]
pub struct SignalAttempt {
    pub signal: i32,
    pub error: Option<String>,
}
#[derive(Debug)]
pub struct StartupFailure {
    pub directory: PathBuf,
    pub error: anyhow::Error,
    pub shutdown: Option<Box<Shutdown>>,
}
impl std::fmt::Display for StartupFailure {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "resident startup failed: {:#}; evidence: {}",
            self.error,
            self.directory.display()
        )
    }
}
impl std::error::Error for StartupFailure {}

struct PinnedFile {
    file: File,
    path: PathBuf,
    metadata: Metadata,
}
impl PinnedFile {
    fn current(&self) -> Result<()> {
        ensure!(
            same_file(&self.metadata, &self.file.metadata()?)
                && same_file(&self.metadata, &fs::symlink_metadata(&self.path)?),
            "resident file changed"
        );
        Ok(())
    }
}
struct Prepared {
    directory: PinnedFile,
    artifacts: Vec<PinnedFile>,
    admission: PinnedFile,
    admission_bytes: [u8; 168],
    identity: RuntimeIdentity,
    uid: u32,
    command: Command,
    companion: Option<companion::Companion>,
}

/// Retain for the entire session, not one conversation. Dropping stops only this
/// direct child; it does not restore stock or settle any pending native effect.
pub struct ResidentRuntime {
    child: Option<Child>,
    connection: Option<ResidentConnection>,
    prepared: Prepared,
    store: Arc<Store>,
    retired_loss: LostRequest,
}
impl ResidentRuntime {
    pub fn launch(
        store: Arc<Store>,
        input: Launch,
        deadline: Instant,
    ) -> std::result::Result<Self, StartupFailure> {
        Self::launch_inner(store, input, deadline, |_| {})
    }
    fn launch_inner(
        store: Arc<Store>,
        input: Launch,
        deadline: Instant,
        decorate: impl FnOnce(&mut Command),
    ) -> std::result::Result<Self, StartupFailure> {
        Self::launch_checked(store, input, deadline, decorate, |_, _| Ok(()))
    }
    /// Installed admission is repeated after potentially lengthy artifact
    /// preparation, before any child exists, then through socket/Ready waits.
    /// It cannot replace the fixed deadline or disable owned-child cleanup.
    pub fn launch_admitted(
        store: Arc<Store>,
        input: Launch,
        deadline: Instant,
        mut admit: impl FnMut(Instant) -> Result<()>,
    ) -> std::result::Result<Self, StartupFailure> {
        Self::launch_checked(
            store,
            input,
            deadline,
            |_| {},
            |deadline, _| admit(deadline),
        )
    }
    pub fn launch_read_only_admitted(
        store: Arc<Store>,
        input: Launch,
        deadline: Instant,
        admission: &mut dyn ReadOnlyAdmission,
    ) -> std::result::Result<Self, StartupFailure> {
        Self::launch_checked(
            store,
            input,
            deadline,
            |_| {},
            |deadline, full| {
                if full {
                    admission.boundary(deadline)
                } else {
                    admission.pulse(deadline)
                }
            },
        )
    }
    fn launch_checked(
        store: Arc<Store>,
        input: Launch,
        deadline: Instant,
        decorate: impl FnOnce(&mut Command),
        admit: impl FnMut(Instant, bool) -> Result<()>,
    ) -> std::result::Result<Self, StartupFailure> {
        Self::launch_selected(
            store,
            input,
            deadline,
            decorate,
            admit,
            LaunchMode::Ordinary,
        )
    }
    fn launch_selected(
        store: Arc<Store>,
        input: Launch,
        deadline: Instant,
        decorate: impl FnOnce(&mut Command),
        mut admit: impl FnMut(Instant, bool) -> Result<()>,
        mode: LaunchMode,
    ) -> std::result::Result<Self, StartupFailure> {
        let path = input.directory.clone();
        let prepare = || -> Result<Prepared> {
            // Invalid retained effects must refuse before starting another process.
            resident_client::attempts(&store)?;
            #[cfg(feature = "development-native-close")]
            resident_client::ordinary_close::require_unused(&store)?;
            #[cfg(feature = "development-native-close")]
            resident_client::ordinary_reopen::require_unused(&store)?;
            Prepared::new(input, deadline, mode)
        };
        let mut prepared = prepare().map_err(|error| StartupFailure {
            directory: path.clone(),
            error,
            shutdown: None,
        })?;
        // A just-forked owned child can still publish its inherited executable
        // through procfs before the selected Reader exec becomes visible.
        let parent_executable = fs::metadata("/proc/self/exe").map_err(|error| StartupFailure {
            directory: path.clone(),
            error: error.into(),
            shutdown: None,
        })?;
        let inherited_inode = (parent_executable.dev(), parent_executable.ino());
        decorate(&mut prepared.command); // Only tests customize the private fixture launch.
        let spawned = (|| -> Result<Child> {
            prepared.current(false)?;
            before(deadline)?;
            admit(deadline, true)?;
            prepared.current(false)?;
            before(deadline)?;
            prepared.command.spawn().context("spawn resident child")
        })();
        let child = spawned.map_err(|error| StartupFailure {
            directory: path.clone(),
            error,
            shutdown: None,
        })?;
        let mut runtime = Self {
            child: Some(child),
            connection: None,
            prepared,
            store: store.clone(),
            retired_loss: LostRequest::NoPendingMutation,
        };
        let connected = (|| {
            let pid = runtime.child.as_ref().unwrap().id();
            runtime.prepared.identity.pid = pid;
            runtime.prepared.identity.start_ticks = process_start(pid)?;
            wait_reader_exec(
                &mut runtime.child,
                &mut runtime.prepared,
                inherited_inode,
                deadline,
                &mut || admit(deadline, false),
            )?;
            if let Some(companion) = &mut runtime.prepared.companion {
                before(deadline)?;
                admit(deadline, true)?;
                before(deadline)?;
                companion.spawn(deadline)?;
            }
            runtime.connect(store, deadline, &mut admit)
        })();
        match connected {
            Ok(()) => Ok(runtime),
            Err(error) => {
                let shutdown = runtime.stop(Instant::now() + CLEANUP);
                Err(StartupFailure {
                    directory: path,
                    error,
                    shutdown: Some(Box::new(shutdown)),
                })
            }
        }
    }
    fn connect(
        &mut self,
        store: Arc<Store>,
        deadline: Instant,
        admit: &mut dyn FnMut(Instant, bool) -> Result<()>,
    ) -> Result<()> {
        let pid = self.child.as_ref().expect("owned child").id();
        ensure!(
            self.prepared.identity.pid == pid && self.prepared.identity.start_ticks != 0,
            "resident launch identity was not pinned"
        );
        loop {
            before(deadline)?;
            admit(deadline, false)?;
            before(deadline)?;
            ensure!(
                self.child.as_mut().unwrap().try_wait()?.is_none(),
                "resident exited before Ready"
            );
            self.prepared.current(false)?;
            self.check_child()?;
            match fs::symlink_metadata(self.prepared.directory.path.join("sdk.sock")) {
                Ok(_) => break,
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                    thread::sleep(POLL.min(deadline.saturating_duration_since(Instant::now())));
                }
                Err(error) => return Err(error.into()),
            }
        }
        self.check_child()?;
        let scope = ConnectionIdentity {
            runtime: self.prepared.identity.clone(),
            connection: nonce(),
            server_nonce: None,
        };
        let connection = ResidentConnection::connect_with_progress(
            store,
            self.prepared.directory.file.try_clone()?,
            self.prepared.uid,
            scope,
            OperationId(nonce()),
            deadline,
            &mut || {
                admit(deadline, false)?;
                self.prepared.current(false)?;
                self.check_child()?;
                before(deadline)
            },
        )?;
        self.connection = Some(connection);
        admit(deadline, true)?;
        self.prepared.current(true)?;
        self.check_child()?;
        // Both processes already exist. Complete SDK handshake before waiting on
        // companion readiness, avoiding a dependency cycle through reader main.
        self.wait_companion(deadline, &mut |deadline| admit(deadline, false))?;
        admit(deadline, true)?;
        before(deadline)
    }
    fn check_child(&mut self) -> Result<()> {
        check_children(&mut self.child, &mut self.prepared)
    }
    fn sample_companion(
        &mut self,
        deadline: Instant,
        progress: &mut dyn FnMut(ConnectionCheck) -> Result<()>,
    ) -> Result<bool> {
        let Some(mut companion) = self.prepared.companion.take() else {
            return Ok(true);
        };
        let result = companion.observe(deadline, &mut |step| {
            progress(step)?;
            self.prepared.current(false).map_err(integrity)?;
            self.check_child().map_err(integrity)?;
            before(deadline)
        });
        self.prepared.companion = Some(companion);
        result
    }
    fn observe_companion(
        &mut self,
        deadline: Instant,
        progress: &mut dyn FnMut(ConnectionCheck) -> Result<()>,
    ) -> Result<()> {
        let result = self.sample_companion(deadline, progress).and_then(|ready| {
            ensure!(ready, "owned companion is not broker ready");
            Ok(())
        });
        if result.is_err() {
            self.retire_connection();
        }
        result
    }
    fn wait_companion(
        &mut self,
        deadline: Instant,
        admit: &mut dyn FnMut(Instant) -> Result<()>,
    ) -> Result<()> {
        loop {
            before(deadline)?;
            if self.sample_companion(deadline, &mut |_| admit(deadline))? {
                return Ok(());
            }
            thread::sleep(POLL.min(deadline.saturating_duration_since(Instant::now())));
        }
    }
    pub fn connection(&mut self) -> Result<&mut ResidentConnection> {
        ensure!(
            self.prepared.companion.is_none(),
            "two-process requests require with_connection admission and delivery checks"
        );
        self.check_child()?;
        self.prepared.current(true)?;
        self.connection
            .as_mut()
            .context("resident connection absent")
    }
    // Readiness is advisory. Only the fully admitted read can return a draft.
    #[cfg(feature = "installed-resident-output")]
    pub(super) fn draft_ready(&mut self) -> Result<bool> {
        self.connection
            .as_mut()
            .context("Editor wait closed")?
            .draft_ready()
    }

    // The editor wait uses a fresh connection exclusively for a draft and its
    // receipt. Its durable journal reservation is independent of navigation.
    #[cfg(feature = "installed-resident-output")]
    pub(super) fn retire_draft(&mut self) {
        if let Some(mut connection) = self.connection.take() {
            let _ = connection.close();
        }
    }

    pub fn identity(&self) -> &RuntimeIdentity {
        &self.prepared.identity
    }
    #[cfg(feature = "installed-resident-output")]
    pub(super) fn unresolved_operation(&self) -> Option<OperationId> {
        match self.retired_loss {
            LostRequest::Indeterminate { operation, .. } => Some(operation),
            LostRequest::NoPendingMutation => None,
        }
    }
    /// Keep runtime integrity admission active through every SDK progress check.
    pub fn with_connection<T>(
        &mut self,
        deadline: Instant,
        progress: &mut dyn FnMut() -> Result<()>,
        action: impl FnOnce(&mut ResidentConnection, &mut dyn FnMut() -> Result<()>) -> Result<T>,
    ) -> Result<T> {
        self.with_connection_checks(
            deadline,
            false,
            &mut |_| progress(),
            ConnectionCheck::Session,
            action,
        )
    }

    pub(super) fn with_connection_checks<T>(
        &mut self,
        deadline: Instant,
        reconnect: bool,
        progress: &mut dyn FnMut(ConnectionCheck) -> Result<()>,
        during: ConnectionCheck,
        action: impl FnOnce(&mut ResidentConnection, &mut dyn FnMut() -> Result<()>) -> Result<T>,
    ) -> Result<T> {
        // Reconnecting retires the current socket. On an existing connection
        // the broker (if present) and the action already check before use.
        if reconnect {
            progress(ConnectionCheck::Session)?;
            self.reconnect_with_checks(deadline, progress)?;
        }
        self.observe_companion(deadline, progress)?;
        let Self {
            child,
            connection,
            prepared,
            ..
        } = self;
        let mut checked = |step| {
            before(deadline)?;
            progress(step)?;
            prepared.current(true).map_err(integrity)?;
            check_children(child, prepared).map_err(integrity)?;
            before(deadline)
        };
        checked(ConnectionCheck::Session)?;
        let connection = connection
            .as_mut()
            .context("resident connection absent; reconnect explicitly")?;
        let result = action(connection, &mut || checked(during))?;
        // A journal outcome can take time after SDK response completion. Reject
        // stale caller delivery without changing that retained historical result.
        checked(ConnectionCheck::Session)?;
        self.observe_companion(deadline, progress)?;
        Ok(result)
    }
    /// Close only the client socket, retaining original effect uncertainty and
    /// child ownership. This is not native cancellation or permission to replay.
    pub fn retire_connection(&mut self) -> LostRequest {
        if let Some(mut connection) = self.connection.take() {
            let lost = connection.close();
            if self.retired_loss == LostRequest::NoPendingMutation {
                self.retired_loss = lost;
            }
        }
        self.retired_loss.clone()
    }
    /// Explicitly reconnect to this same verified child. The installed owner
    /// must supply lease/group/health admission on each callback. No retry or
    /// child restart follows failure, and unresolved effects stay read-only.
    pub fn reconnect(
        &mut self,
        deadline: Instant,
        progress: &mut dyn FnMut() -> Result<()>,
    ) -> Result<()> {
        self.reconnect_with_checks(deadline, &mut |_| progress())
    }

    pub(super) fn reconnect_with_checks(
        &mut self,
        deadline: Instant,
        progress: &mut dyn FnMut(ConnectionCheck) -> Result<()>,
    ) -> Result<()> {
        self.retire_connection();
        before(deadline)?;
        ensure!(
            deadline.saturating_duration_since(Instant::now()) <= Duration::from_secs(30),
            "resident reconnect bound exceeds 30 seconds"
        );
        self.prepared.current(true).map_err(integrity)?;
        self.check_child().map_err(integrity)?;
        self.observe_companion(deadline, progress)?;
        let scope = ConnectionIdentity {
            runtime: self.prepared.identity.clone(),
            connection: nonce(),
            server_nonce: None,
        };
        let result = ResidentConnection::connect_with_progress(
            self.store.clone(),
            self.prepared.directory.file.try_clone()?,
            self.prepared.uid,
            scope,
            OperationId(nonce()),
            deadline,
            &mut || {
                progress(ConnectionCheck::Session)?;
                self.prepared.current(true).map_err(integrity)?;
                self.check_child().map_err(integrity)?;
                before(deadline)
            },
        );
        let mut connection =
            result.map_err(|error| match error.downcast::<ConnectionFailure>() {
                Ok(mut failure) => {
                    if self.retired_loss != LostRequest::NoPendingMutation {
                        failure.lost = self.retired_loss.clone();
                    }
                    anyhow::Error::new(failure)
                }
                Err(error) => error,
            })?;
        progress(ConnectionCheck::Session)?;
        self.prepared.current(true).map_err(integrity)?;
        self.check_child().map_err(integrity)?;
        self.observe_companion(deadline, progress)?;
        before(deadline)?;
        connection.retain_loss(self.retired_loss.clone());
        self.connection = Some(connection);
        Ok(())
    }
    pub fn evidence_directory(&self) -> &Path {
        &self.prepared.directory.path
    }
    pub fn shutdown(mut self, deadline: Instant) -> Shutdown {
        self.stop(deadline)
    }
    fn stop(&mut self, deadline: Instant) -> Shutdown {
        let deadline = deadline.min(Instant::now() + CLEANUP);
        let lost = self.retire_connection();
        let mut report = Shutdown {
            pid: self.prepared.identity.pid,
            start_ticks: (self.prepared.identity.start_ticks != 0)
                .then_some(self.prepared.identity.start_ticks),
            lost,
            reaped: false,
            reader_reaped: false,
            reader: None,
            companion: None,
            error: None,
        };
        let two_process = self.prepared.companion.is_some();
        let mut companion = self
            .prepared
            .companion
            .as_mut()
            .and_then(companion::Companion::take_child)
            .map(|(child, start)| Stopping::new(child, start));
        let mut reader = self
            .child
            .take()
            .map(|child| Stopping::new(child, report.start_ticks));
        stop_owned(&mut reader, &mut companion, two_process, deadline);
        report.companion = companion.map(|pending| pending.report);
        if let Some(reader) = reader {
            let reader = reader.report;
            report.pid = reader.pid;
            report.reader_reaped = reader.reaped;
            report.error = reader.error.clone();
            report.reader = Some(reader);
        }
        if let Some(companion) = &report.companion {
            if let Some(error) = &companion.error {
                report.error = Some(match report.error.take() {
                    Some(prior) => format!("{prior}; companion: {error}"),
                    None => format!("companion: {error}"),
                });
            }
        }
        report.reaped =
            report.reader_reaped && report.companion.as_ref().is_none_or(|child| child.reaped);
        if !report.reaped && report.error.is_none() {
            report.error = Some("owned child was not reaped before deadline".into());
        }
        // Process diagnostics only; native request evidence remains in Store.
        let record = format!("{report:?}\n");
        if let Err(error) = (|| -> Result<()> {
            // Identity loss may mean the original name now denotes another root.
            // Retain diagnostics through our owned directory descriptor instead.
            let path = PathBuf::from(format!(
                "/proc/self/fd/{}/shutdown.txt",
                self.prepared.directory.file.as_raw_fd()
            ));
            let mut file = create_private(&path)?;
            file.write_all(record.as_bytes())?;
            file.sync_all()?;
            self.prepared.directory.file.sync_all()?;
            Ok(())
        })() {
            log::warn!("Resident shutdown evidence retention failed: {error:#}");
            report.error = Some(match report.error.take() {
                Some(prior) => format!("{prior}; shutdown evidence retention failed: {error:#}"),
                None => format!("shutdown evidence retention failed: {error:#}"),
            });
        }
        report
    }
}
impl Drop for ResidentRuntime {
    fn drop(&mut self) {
        if self.child.is_some() {
            let report = self.stop(Instant::now() + CLEANUP);
            if !report.reaped {
                log::error!("Resident recovery required: {report:?}");
            }
        }
    }
}

impl Prepared {
    fn new(input: Launch, deadline: Instant, mode: LaunchMode) -> Result<Self> {
        before(deadline)?;
        ensure!(
            deadline.saturating_duration_since(Instant::now()) <= Duration::from_secs(60),
            "resident startup bound exceeds 60 seconds"
        );
        let qt_plugin = match mode {
            LaunchMode::Ordinary => input.companion.as_ref().and_then(|profile| {
                use crate::workflow::resident_supervisor::service::vendor::CompanionIdentity;
                (profile.identity == CompanionIdentity::QtEditorPreview).then_some("buddyeditor")
            }),
            #[cfg(feature = "development-rm1-observation")]
            LaunchMode::Rm1Fixture => {
                ensure!(
                    input.companion.is_none()
                        && input.environment.is_empty()
                        && input.arguments.is_empty(),
                    "RM1 fixture requires an isolated launch"
                );
                Some("buddyobserve")
            }
        };
        let environment = environment(&input.environment)?;
        ensure!(
            input.arguments.len() <= 16,
            "resident argument count exceeds bound"
        );
        let argument_bytes = input.arguments.iter().try_fold(0usize, |total, argument| {
            ensure!(!argument.contains('\0'), "resident argument contains NUL");
            total
                .checked_add(argument.len())
                .context("resident argument byte count overflow")
        })?;
        ensure!(
            argument_bytes <= 16 * 1024,
            "resident arguments exceed bound"
        );
        ensure!(
            (1..=30_000).contains(&input.operation_budget_ms),
            "resident operation bound invalid"
        );
        ensure!(
            input.directory.is_absolute()
                && input.directory.as_os_str().as_encoded_bytes().len() + 9 < 108,
            "resident directory must be absolute and fit Unix socket path"
        );
        let directory_bytes = input.directory.as_os_str().as_encoded_bytes();
        ensure!(
            !directory_bytes.ends_with(b"/")
                && !directory_bytes
                    .iter()
                    .any(|byte| byte.is_ascii_whitespace() || matches!(byte, b':' | b'$')),
            "resident directory cannot contain preload separators, loader tokens or a trailing slash"
        );
        ensure!(
            input.directory.components().all(|part| matches!(
                part,
                std::path::Component::RootDir | std::path::Component::Normal(_)
            )),
            "resident directory contains traversal"
        );
        let parent = input.directory.parent().context("resident parent absent")?;
        let uid = unsafe { libc::geteuid() };
        let parent_metadata = fs::symlink_metadata(parent)?;
        ensure!(
            parent_metadata.is_dir()
                && parent_metadata.uid() == uid
                && parent_metadata.mode() & 0o7777 == 0o700
                && fs::canonicalize(parent)? == parent,
            "resident parent is not owned canonical mode0700 directory"
        );
        DirBuilder::new().mode(0o700).create(&input.directory)?;
        let directory = pin(input.directory.clone(), true)?;
        ensure!(
            directory.metadata.uid() == uid && directory.metadata.mode() & 0o7777 == 0o700,
            "resident directory permissions changed"
        );
        // Qt discovers generic plugins below a search root. Give only this
        // editor the new private session directory, never a global plugin path.
        let adapter_path = if let Some(key) = qt_plugin {
            let generic = input.directory.join("generic");
            DirBuilder::new().mode(0o700).create(&generic)?;
            generic.join(format!("lib{key}.so"))
        } else {
            input.directory.join("adapter.so")
        };
        let artifacts = vec![
            copy_artifact(
                &input.profile,
                &input.directory.join("profile.json"),
                64 * 1024,
                0o400,
                uid,
                deadline,
            )?,
            copy_artifact(
                &input.executable,
                &input.directory.join("reader"),
                64 * 1024 * 1024,
                0o500,
                uid,
                deadline,
            )?,
            copy_artifact(
                &input.adapter,
                &adapter_path,
                32 * 1024 * 1024,
                0o400,
                uid,
                deadline,
            )?,
        ];
        let boot = Uuid::parse(read_text("/proc/sys/kernel/random/boot_id")?.trim())
            .context("invalid boot UUID")?;
        before(deadline)?;
        let now = boot_ms()?;
        let remaining = deadline
            .saturating_duration_since(Instant::now())
            .as_millis()
            .min(60_000) as u64;
        let activation = nonce();
        let admission_bytes = ActivationAdmission {
            profile_sha256: input.profile.sha256,
            executable_sha256: input.executable.sha256,
            adapter_sha256: input.adapter.sha256,
            boot,
            activation,
            supervisor_uid: uid,
            supervisor_pid: std::process::id(),
            supervisor_start_ticks: process_start(std::process::id())?,
            expires_boot_ms: now
                .checked_add(remaining)
                .context("boot deadline overflow")?,
            operation_budget_ms: input.operation_budget_ms,
        }
        .encode(now)
        .map_err(|error| anyhow::anyhow!("admission refused: {error:?}"))?;
        let mut admission = create_private(&input.directory.join("admission.bin"))?;
        admission.write_all(&admission_bytes)?;
        admission.sync_all()?;
        let admission = PinnedFile {
            metadata: admission.metadata()?,
            file: admission,
            path: input.directory.join("admission.bin"),
        };
        let stdout = create_private(&input.directory.join("stdout.log"))?;
        let stderr = create_private(&input.directory.join("stderr.log"))?;
        directory.file.sync_all()?;
        File::open(parent)?.sync_all()?;
        let mut command = Command::new(&artifacts[1].path);
        command
            .args(&input.arguments)
            .current_dir("/")
            .env_clear()
            .envs(environment)
            .stdin(Stdio::null())
            .stdout(stdout)
            .stderr(stderr);
        #[cfg(feature = "development-rm1-observation")]
        if matches!(mode, LaunchMode::Rm1Fixture) {
            command
                .stdin(Stdio::piped())
                .arg("--child")
                .env("PATH", "/usr/bin:/bin")
                .env("LANG", "C.UTF-8")
                .env("HOME", parent.join("home"))
                .env("TMPDIR", parent.join("tmp"))
                .env("XDG_RUNTIME_DIR", parent.join("run"))
                .env("QT_QPA_PLATFORM", "offscreen")
                .env("QT_QUICK_BACKEND", "software")
                .env("QML_DISABLE_DISK_CACHE", "1");
        }
        if let Some(key) = qt_plugin {
            let path = input
                .directory
                .to_str()
                .context("invalid Qt session directory")?;
            command
                .env("QT_PLUGIN_PATH", &input.directory)
                .arg("-plugin")
                .arg(format!("{key}:{path}"));
        } else {
            command
                .env("LD_PRELOAD", &artifacts[2].path)
                .env("LD_BIND_NOW", "1")
                .env("RSDK_ACTIVATION_DIRECTORY", &input.directory);
        }
        let identity = RuntimeIdentity {
            profile_sha256: input.profile.sha256,
            executable_sha256: input.executable.sha256,
            adapter_sha256: input.adapter.sha256,
            boot,
            pid: 0,
            start_ticks: 0,
            activation,
        };
        let companion = input
            .companion
            .map(|profile| companion::Companion::prepare(profile, &input.directory, deadline))
            .transpose()?;
        Ok(Self {
            directory,
            artifacts,
            admission,
            admission_bytes,
            identity,
            uid,
            command,
            companion,
        })
    }
    fn current(&mut self, consumed: bool) -> Result<()> {
        // Directory timestamps legitimately change when the child creates files.
        let actual = self.directory.file.metadata()?;
        let named = fs::symlink_metadata(&self.directory.path)?;
        ensure!(
            same_inode(&self.directory.metadata, &actual)
                && same_inode(&actual, &named)
                && actual.mode() == self.directory.metadata.mode()
                && actual.uid() == self.uid
                && actual.nlink() != 0,
            "resident directory changed"
        );
        for artifact in &self.artifacts {
            artifact.current()?;
        }
        self.admission.current()?;
        if consumed {
            let claimed = fs::symlink_metadata(self.directory.path.join("admission.consumed"))?;
            // The admission has a fixed size. Read it in place without seeking
            // or growing a buffer on every input and transport callback.
            let mut actual = [0; 168];
            self.admission.file.read_exact_at(&mut actual, 0)?;
            let original = self.admission.file.metadata()?;
            ensure!(
                same_file(&original, &claimed)
                    && original.size() == actual.len() as u64
                    && original.nlink() == 2
                    && claimed.nlink() == 2,
                "resident admission consumption mismatch"
            );
            ensure!(
                actual == self.admission_bytes,
                "resident admission bytes changed"
            );
        }
        Ok(())
    }
}

fn before(deadline: Instant) -> Result<()> {
    resident_request::before(deadline, "resident startup deadline expired")
}
/// Only launch may wait through the exact inherited parent executable. After
/// selected exec is observed, every ordinary child check remains fail-closed.
fn wait_reader_exec(
    child: &mut Option<Child>,
    prepared: &mut Prepared,
    inherited_inode: (u64, u64),
    deadline: Instant,
    progress: &mut dyn FnMut() -> Result<()>,
) -> Result<()> {
    let expected = &prepared.artifacts[1].metadata;
    let expected_inode = (expected.dev(), expected.ino());
    loop {
        before(deadline)?;
        progress()?;
        before(deadline)?;
        prepared.current(false)?;
        let owned = child.as_mut().context("owned launch child absent")?;
        ensure!(
            owned.try_wait()?.is_none(),
            "resident exited before selected exec"
        );
        ensure!(
            owned.id() == prepared.identity.pid
                && process_start(owned.id())? == prepared.identity.start_ticks,
            "resident incarnation changed before selected exec"
        );
        let actual = fs::metadata(format!("/proc/{}/exe", owned.id()))?;
        let actual_inode = (actual.dev(), actual.ino());
        if actual_inode == expected_inode {
            check_child(child, prepared)?;
            return before(deadline);
        }
        ensure!(
            actual_inode == inherited_inode,
            "resident unexpected executable before selected exec: {actual_inode:?}"
        );
        thread::sleep(POLL.min(deadline.saturating_duration_since(Instant::now())));
    }
}

fn check_child(child: &mut Option<Child>, prepared: &Prepared) -> Result<()> {
    let child = child.as_mut().context("resident already shut down")?;
    ensure!(child.try_wait()?.is_none(), "resident child exited");
    let executable = format!("/proc/{}/exe", child.id());
    let actual = fs::metadata(&executable).map(|value| (value.dev(), value.ino()));
    let expected = &prepared.artifacts[1].metadata;
    // Retain both observations even when the inode check fails. A combined,
    // short-circuiting comparison concealed which identity gate refused native
    // startup. Sampling errors remain failures, never permission to wait/retry.
    let start = process_start(child.id());
    ensure!(
        actual
            .as_ref()
            .is_ok_and(|identity| *identity == (expected.dev(), expected.ino()))
            && start
                .as_ref()
                .is_ok_and(|value| *value == prepared.identity.start_ticks),
        "resident child executable/incarnation changed: pid={} expected_inode=({}, {}) observed_inode={actual:?} expected_start={} observed_start={start:?} executable={:?}",
        child.id(),
        expected.dev(),
        expected.ino(),
        prepared.identity.start_ticks,
        fs::read_link(&executable)
    );
    Ok(())
}
fn check_children(child: &mut Option<Child>, prepared: &mut Prepared) -> Result<()> {
    check_child(child, prepared)?;
    if let Some(companion) = &mut prepared.companion {
        companion.current()?;
    }
    Ok(())
}
struct Stopping {
    child: Child,
    report: ChildShutdown,
    #[cfg(test)]
    fail_signal: Option<i32>,
}
impl Stopping {
    fn new(child: Child, start_ticks: Option<u64>) -> Self {
        let report = ChildShutdown {
            pid: child.id(),
            start_ticks,
            reaped: false,
            signal_attempts: Vec::new(),
            exit_code: None,
            exit_signal: None,
            error: None,
        };
        Self {
            child,
            report,
            #[cfg(test)]
            fail_signal: None,
        }
    }
    fn error(&mut self, message: String) {
        self.report.error = Some(match self.report.error.take() {
            Some(prior) => format!("{prior}; {message}"),
            None => message,
        });
    }
    fn observe(&mut self) -> std::io::Result<bool> {
        if self.report.reaped {
            return Ok(true);
        }
        match self.child.try_wait()? {
            Some(status) => {
                self.report.reaped = true;
                self.report.exit_code = status.code();
                self.report.exit_signal = status.signal();
                Ok(true)
            }
            None => Ok(false),
        }
    }
    fn signal(&mut self, signal: i32) {
        match self.observe() {
            Ok(true) => return,
            Ok(false) => {}
            Err(error) => {
                self.error(format!("observe owned child before signal: {error}"));
                return;
            }
        }
        // This PID is from the still-owned, unreaped Child immediately above.
        // Never dispatch to the historical PID from a report or admission file.
        let sent = self.send(signal);
        let error = sent.err().map(|error| error.to_string());
        self.report.signal_attempts.push(SignalAttempt {
            signal,
            error: error.clone(),
        });
        if let Some(error) = error {
            self.error(format!("signal {signal} to owned child: {error}"));
        }
    }
    fn send(&mut self, signal: i32) -> std::io::Result<()> {
        #[cfg(test)]
        if self.fail_signal == Some(signal) {
            self.fail_signal = None;
            return Err(std::io::Error::new(
                std::io::ErrorKind::PermissionDenied,
                "synthetic owned-child signal failure",
            ));
        }
        if signal == libc::SIGKILL {
            self.child.kill()
        } else {
            debug_assert_eq!(signal, libc::SIGTERM);
            if unsafe { libc::kill(self.child.id() as libc::pid_t, signal) } == 0 {
                Ok(())
            } else {
                Err(std::io::Error::last_os_error())
            }
        }
    }
    fn reap_until(&mut self, deadline: Instant) {
        loop {
            match self.observe() {
                Ok(true) => break,
                Ok(false) => {}
                Err(error) => {
                    self.error(format!("reap owned child: {error}"));
                    break;
                }
            }
            if Instant::now() >= deadline {
                break;
            }
            thread::sleep(POLL.min(deadline.saturating_duration_since(Instant::now())));
        }
    }
    fn finish_report(&mut self) {
        if !self.report.reaped {
            self.error("owned child was not reaped before allocated deadline".into());
        }
    }
    fn graceful(&mut self, grace: Instant, deadline: Instant) {
        if Instant::now() < grace {
            self.signal(libc::SIGTERM);
            self.reap_until(grace);
        }
        // This attempt is not gated on the deadline: every still-owned child
        // must receive forced dispatch even after the budget has been exhausted.
        self.signal(libc::SIGKILL);
        self.reap_until(deadline);
        self.finish_report();
    }
}
fn stop_owned(
    reader: &mut Option<Stopping>,
    companion: &mut Option<Stopping>,
    two_process: bool,
    deadline: Instant,
) {
    if two_process {
        let now = Instant::now();
        let remaining = deadline.saturating_duration_since(now);
        // All boundaries are fixed once. A fast companion frees time for reader
        // grace, but no observation/error can extend any of these deadlines.
        let companion_grace = now + remaining / 4;
        let companion_end = now + remaining / 2;
        let reader_grace = now + remaining * 3 / 4;
        if let Some(companion) = companion {
            companion.graceful(companion_grace, companion_end);
        }
        if let Some(reader) = reader {
            reader.graceful(reader_grace, deadline);
        }
    } else {
        // Preserve the original forced-cleanup policy for old one-process callers.
        for pending in [companion.as_mut(), reader.as_mut()].into_iter().flatten() {
            pending.signal(libc::SIGKILL);
        }
        for pending in [companion.as_mut(), reader.as_mut()].into_iter().flatten() {
            pending.reap_until(deadline);
            pending.finish_report();
        }
    }
}
fn begin_stop(child: Child, start_ticks: Option<u64>) -> Stopping {
    let mut pending = Stopping::new(child, start_ticks);
    pending.signal(libc::SIGKILL);
    pending
}
fn finish_stop(mut pending: Stopping, deadline: Instant) -> ChildShutdown {
    pending.reap_until(deadline);
    pending.finish_report();
    pending.report
}
fn nonce() -> Uuid {
    Uuid::parse(&crate::storage::Uuid::new_v4().to_string()).expect("OS UUID")
}
fn same_inode(a: &Metadata, b: &Metadata) -> bool {
    a.dev() == b.dev() && a.ino() == b.ino()
}
fn same_file(a: &Metadata, b: &Metadata) -> bool {
    // Link-count/ctime change when the admission is legitimately consumed.
    same_inode(a, b)
        && a.mode() == b.mode()
        && a.uid() == b.uid()
        && a.size() == b.size()
        && a.mtime() == b.mtime()
        && a.mtime_nsec() == b.mtime_nsec()
}
fn create_private(path: &Path) -> Result<File> {
    Ok(OpenOptions::new()
        .read(true)
        .write(true)
        .create_new(true)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC)
        .open(path)?)
}
fn pin(path: PathBuf, directory: bool) -> Result<PinnedFile> {
    let flags = libc::O_NOFOLLOW
        | libc::O_CLOEXEC
        | libc::O_NONBLOCK
        | if directory { libc::O_DIRECTORY } else { 0 };
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(flags)
        .open(&path)?;
    Ok(PinnedFile {
        metadata: file.metadata()?,
        file,
        path,
    })
}
fn copy_artifact(
    input: &Artifact,
    path: &Path,
    bound: u64,
    mode: u32,
    uid: u32,
    deadline: Instant,
) -> Result<PinnedFile> {
    ensure!(
        input.sha256 != [0; 32] && input.path.is_absolute(),
        "resident artifact expectation invalid"
    );
    let mut source = pin(input.path.clone(), false)?;
    let info = &source.metadata;
    ensure!(
        info.is_file()
            && (info.uid() == uid || info.uid() == 0)
            && info.mode() & 0o22 == 0
            && info.size() > 0
            && info.size() <= bound,
        "resident artifact metadata refused"
    );
    let mut output = create_private(path)?;
    let mut hash = Sha256::new();
    let mut total = 0u64;
    let mut buffer = [0u8; 65536];
    loop {
        before(deadline)?;
        let count = source.file.read(&mut buffer)?;
        if count == 0 {
            break;
        }
        total += count as u64;
        ensure!(total <= bound, "resident artifact exceeds bound");
        hash.update(&buffer[..count]);
        output.write_all(&buffer[..count])?;
    }
    ensure!(
        total == info.size() && <[u8; 32]>::from(hash.finalize()) == input.sha256,
        "resident artifact bytes mismatch"
    );
    source.current()?;
    output.set_permissions(fs::Permissions::from_mode(mode))?;
    output.sync_all()?;
    // Linux refuses executing an inode held open for writing (ETXTBSY).
    drop(output);
    pin(path.to_owned(), false)
}
fn environment(input: &BTreeMap<String, String>) -> Result<&BTreeMap<String, String>> {
    for (key, value) in input {
        ensure!(
            [
                "HOME",
                "USER",
                "LOGNAME",
                "PATH",
                "LANG",
                "LC_ALL",
                "TZ",
                "XDG_RUNTIME_DIR",
                "QT_QPA_PLATFORM"
            ]
            .contains(&key.as_str())
                && !value.contains('\0')
                && value.len() <= 4096,
            "resident environment variable refused"
        );
        if key == "QT_QPA_PLATFORM" {
            ensure!(
                !value.is_empty()
                    && value
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-'),
                "resident platform must be a simple identifier"
            );
        }
    }
    Ok(input)
}
fn read_text(path: &str) -> Result<String> {
    let mut value = String::new();
    File::open(path)?.take(4097).read_to_string(&mut value)?;
    ensure!(
        value.len() <= 4096,
        "resident process metadata exceeds bound"
    );
    Ok(value)
}
fn process_start(pid: u32) -> Result<u64> {
    let stat = read_text(&format!("/proc/{pid}/stat"))?;
    let value: u64 = stat
        .rsplit_once(')')
        .and_then(|(_, fields)| fields.split_whitespace().nth(19))
        .context("invalid process stat")?
        .parse()?;
    ensure!(value != 0, "empty process incarnation");
    Ok(value)
}
pub(super) fn boot_ms() -> Result<u64> {
    let mut value = libc::timespec {
        tv_sec: 0,
        tv_nsec: 0,
    };
    ensure!(
        unsafe { libc::clock_gettime(libc::CLOCK_BOOTTIME, &mut value) } == 0
            && value.tv_sec >= 0
            && (0..1_000_000_000).contains(&value.tv_nsec),
        "boot clock unavailable"
    );
    (value.tv_sec as u64)
        .checked_mul(1000)
        .and_then(|v| v.checked_add(value.tv_nsec as u64 / 1_000_000))
        .context("boot clock overflow")
}

#[cfg(test)]
pub(crate) mod tests;

/// The page creation receipt is durable even if the next read is interrupted.
#[derive(Debug)]
pub(crate) struct SelectionAfterInsert;

impl std::fmt::Display for SelectionAfterInsert {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("observing selection after insertion")
    }
}

impl ResidentRuntime {
    /// Closed journaled insertion dispatcher. A separately admitted output
    /// backend is required by the caller; no general connection closure escapes.
    pub(crate) fn insert_admitted(
        &mut self,
        conversation: crate::storage::Uuid,
        operation: remarkable_open_sdk::OperationId,
        insertion: remarkable_open_sdk::native_adapter::InsertAfter,
        deadline: std::time::Instant,
        admission: &mut dyn ReadOnlyAdmission,
    ) -> anyhow::Result<remarkable_open_sdk::native_adapter::Reply> {
        self.read_only_boundary(deadline, admission)?;
        let result = self.with_connection(
            deadline,
            &mut || admission.pulse(deadline),
            |connection, pulse| {
                connection
                    .insert_after_with_progress(conversation, operation, insertion, deadline, pulse)
                    .map_err(anyhow::Error::new)
            },
        );
        // A dispatched effect's existing journal owns its original uncertainty.
        // Failure never retries; a closing boundary failure cannot erase dispatch.
        let closing = self.read_only_boundary(deadline, admission);
        match (result, closing) {
            (Err(primary), Err(closing)) => {
                Err(primary.context(format!("closing insertion admission: {closing:#}")))
            }
            (Err(primary), _) => Err(primary),
            (Ok(_), Err(closing)) => Err(closing),
            (Ok(reply), Ok(())) => Ok(reply),
        }
    }
}
