//! Installed service handoff. The product caller still owns qualified source
//! admission/reacquisition. No native page or mutation capability is fabricated.
use super::*;
#[cfg(feature = "installed-resident-output")]
use crate::workflow::resident_runtime::ConnectionCheck;
use crate::{
    device::request_input::RequestInput,
    storage::Store,
    workflow::{
        resident_request::{self, FailureKind, InputProgress, Request, RequestFailure},
        resident_runtime::{Artifact, CompanionProfile, Launch, ResidentRuntime},
        resident_supervisor::{
            health::{ExitOnDrop, ServiceHealth},
            GroupObservation, StockBaseline,
        },
    },
};
use remarkable_open_sdk::{
    native_adapter::{Reply, RuntimeIdentity},
    OperationId,
};
use std::sync::Arc;

const ACTIVATION: Duration = Duration::from_secs(60);

#[derive(Clone, Copy)]
enum ActivationPhase {
    Preparation,
    Protected,
}

#[derive(Debug)]
struct StartupInputBusy;

impl std::fmt::Display for StartupInputBusy {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("Input busy during read-only resident startup preparation")
    }
}

impl std::error::Error for StartupInputBusy {}

fn activation_input_progress(
    input: &mut RequestInput,
    phase: ActivationPhase,
    ordinary_startup: bool,
) -> Result<()> {
    if ordinary_startup && matches!(phase, ActivationPhase::Preparation) {
        if input.poll()? == InputProgress::Canceled {
            return Err(StartupInputBusy.into());
        }
        Ok(())
    } else {
        input.require_quiet()
    }
}

#[cfg(all(
    feature = "development-resident-bootstrap",
    feature = "development-input-diagnostics"
))]
fn ordinary_startup_with<T>(
    health: &mut ServiceHealth,
    deadline: Instant,
    mut open: impl FnMut() -> Result<RequestInput>,
    mut activate: impl FnMut(&mut ServiceHealth, &mut RequestInput) -> Result<T>,
) -> Result<T> {
    let mut waiting = false;
    loop {
        check_deadline(deadline)?;
        health.progress()?;
        let mut input = open()?;
        match activate(health, &mut input) {
            Err(error) if error.is::<StartupInputBusy>() => {
                if !waiting {
                    log::info!("Resident Reader startup waiting for quiet input");
                    waiting = true;
                }
                loop {
                    check_deadline(deadline)?;
                    health.progress()?;
                    if input.sample_quiet()? {
                        break;
                    }
                    thread::sleep(
                        Duration::from_millis(50)
                            .min(deadline.saturating_duration_since(Instant::now())),
                    );
                }
            }
            result => return result,
        }
    }
}

/// Explicit mode in a release-approved, strictly pinned installed profile.
/// This value does not advertise native capability; no approved profile is shipped.
pub struct InstalledReaderSelection {
    digest: [u8; 32],
    #[cfg(test)]
    fixture_profile: Option<FixtureRecoveryProfile>,
    #[cfg(all(
        feature = "development-resident-bootstrap",
        feature = "development-input-diagnostics"
    ))]
    installed_output: bool,
    #[cfg(feature = "installed-resident-output")]
    editor_profile: bool,
}

#[cfg(test)]
struct FixtureRecoveryProfile {
    directory: File,
    original: Metadata,
}

#[cfg(test)]
impl FixtureRecoveryProfile {
    const NAME: &str = "resident-recovery.json";

    fn current_digest(&self, deadline: Instant) -> Result<[u8; 32]> {
        let mut file = open_at(&self.directory, Self::NAME, false, false)?;
        ensure!(
            metadata_equal(&self.original, &file.metadata()?),
            "fixture recovery profile changed"
        );
        let bytes = bounded_bytes(&mut file, 32 * 1024, deadline)?;
        ensure!(
            metadata_equal(
                &self.original,
                &open_at(&self.directory, Self::NAME, false, false)?.metadata()?
            ),
            "fixture recovery profile changed while reading"
        );
        parse_profile(&bytes)?;
        Ok(sha256(&bytes))
    }
}

#[cfg(all(
    feature = "development-resident-bootstrap",
    feature = "development-input-diagnostics"
))]
pub struct InstalledOutput {
    profile: Pinned,
    policy: &'static ApprovedOutput,
    digest: [u8; 32],
    native_profile: [u8; 32],
    adapter: [u8; 32],
    executable: [u8; 32],
}

#[cfg(all(
    feature = "development-resident-bootstrap",
    feature = "development-input-diagnostics"
))]
impl InstalledOutput {
    fn approved_policy(profile: &Profile) -> Result<&'static ApprovedOutput> {
        ensure!(
            profile.installed_output_definition(),
            "installed output selection changed"
        );
        Ok(profile.output_policy())
    }

    #[cfg(feature = "installed-resident-output")]
    pub(crate) fn uses_stock_navigation(&self) -> bool {
        self.policy.stock_navigation
    }

    #[cfg(feature = "installed-resident-output")]
    pub(crate) fn supports_insert_after(&self) -> bool {
        self.policy.supports_insert_after
    }

    fn platform_matches(firmware: &str, model: crate::device::DeviceModel, release: &str) -> bool {
        model == crate::device::DeviceModel::Remarkable2
            && firmware_version(release).is_ok_and(|observed| observed == firmware)
    }

    pub(crate) fn admits_platform(&self, model: crate::device::DeviceModel, release: &str) -> bool {
        Self::platform_matches(self.policy.firmware, model, release)
    }

    pub(crate) fn current(&self) -> Result<()> {
        self.profile.current()
    }

    pub(crate) fn admits(&self, runtime: &RuntimeIdentity) -> bool {
        runtime.profile_sha256 == self.native_profile
            && runtime.adapter_sha256 == self.adapter
            && runtime.executable_sha256 == self.executable
    }

    pub(crate) fn digest(&self) -> [u8; 32] {
        self.digest
    }
}
impl InstalledReaderSelection {
    #[cfg(all(
        feature = "development-resident-bootstrap",
        feature = "development-input-diagnostics"
    ))]
    /// A validated installation with the shared conversation page and Writer receiver.
    pub fn has_installed_output(&self) -> bool {
        self.installed_output
    }

    #[cfg(feature = "installed-resident-output")]
    pub(crate) fn has_installed_editor(&self) -> bool {
        self.has_installed_output() && self.editor_profile
    }
    pub fn load(deadline: Instant) -> Result<Option<Self>> {
        let Some(path) = profile_path()? else {
            return Ok(None);
        };
        let (pin, profile, digest) = read_profile(path, deadline)?;
        let Some(selection) = Self::from_profile(&profile, digest) else {
            pin.current()?;
            check_deadline(deadline)?;
            return Ok(None);
        };
        let installation = Installation::load(deadline)?;
        selection.require_digest(installation.digest)?;
        Self::validate_native(&installation, deadline)?;
        pin.current()?;
        check_deadline(deadline)?;
        Ok(Some(selection))
    }
    #[cfg(test)]
    pub(super) fn declared(bytes: &[u8]) -> Result<Option<Self>> {
        Ok(Self::from_profile(&parse_profile(bytes)?, sha256(bytes)))
    }
    fn from_profile(profile: &Profile, digest: [u8; 32]) -> Option<Self> {
        profile.source_mode.as_ref().map(|_| Self {
            digest,
            #[cfg(test)]
            fixture_profile: None,
            #[cfg(all(
                feature = "development-resident-bootstrap",
                feature = "development-input-diagnostics"
            ))]
            installed_output: profile.installed_output_definition(),
            #[cfg(feature = "installed-resident-output")]
            editor_profile: profile.vendor() == CompanionIdentity::QtEditorPreview,
        })
    }
    pub(super) fn require_digest(&self, digest: [u8; 32]) -> Result<()> {
        ensure!(
            digest == self.digest,
            "Installed resident selection changed"
        );
        Ok(())
    }
    fn check_source_mode(profile: &Profile) -> Result<()> {
        ensure!(
            (profile.version == 3 && profile.source_mode.as_deref() == Some("resident-source-v1"))
                || profile.development_definition()
                || profile.installed_output_definition(),
            "Installed resident source mode unsupported"
        );
        Ok(())
    }
    fn validate_native(installation: &Installation, deadline: Instant) -> Result<()> {
        Self::check_source_mode(&installation.profile)?;
        Pinned::verified(
            installation.profile.layout().native_profile,
            installation.profile.native_profile_sha256,
            deadline,
        )?;
        Pinned::verified(
            installation.profile.layout().adapter,
            installation.profile.adapter_sha256,
            deadline,
        )?;
        check_deadline(deadline)
    }
    #[cfg(all(
        feature = "development-resident-bootstrap",
        feature = "development-input-diagnostics"
    ))]
    pub(crate) fn output(&self, deadline: Instant) -> Result<Option<InstalledOutput>> {
        if !self.installed_output {
            return Ok(None);
        }
        let installation = Installation::load(deadline)?;
        self.require_digest(installation.digest)?;
        let policy = InstalledOutput::approved_policy(&installation.profile)?;
        Self::validate_native(&installation, deadline)?;
        let profile = Pinned::verified(
            installation.profile.layout().recovery,
            self.digest,
            deadline,
        )?;
        Ok(Some(InstalledOutput {
            profile,
            policy,
            digest: self.digest,
            native_profile: installation.profile.native_profile_sha256,
            adapter: installation.profile.adapter_sha256,
            executable: installation.profile.stock_executable_sha256,
        }))
    }
    #[cfg(all(
        feature = "development-resident-bootstrap",
        feature = "development-input-diagnostics"
    ))]
    pub(crate) fn require_development_output(&self, path: &Path, deadline: Instant) -> Result<()> {
        let installation = Installation::load(deadline)?;
        self.require_digest(installation.digest)?;
        ensure!(
            installation.profile.development_definition()
                && path == Path::new(DEVELOPMENT_OUTPUT_PLAN),
            "explicit development output profile/argv required"
        );
        let plan = installation.profile.development_output.as_ref().unwrap();
        let mut pinned = Pinned::verified(&plan.path, plan.sha256, deadline)?;
        let raw = pinned.bytes(16 * 1024, deadline)?;
        let value: serde_json::Value = serde_json::from_slice(&raw)?;
        ensure!(
            value["nonce"].as_str() == Some(plan.nonce.as_str()),
            "development plan/profile nonce mismatch"
        );
        Self::validate_native(&installation, deadline)
    }
    pub(crate) fn current(&self, deadline: Instant) -> Result<()> {
        #[cfg(test)]
        if let Some(profile) = &self.fixture_profile {
            return self.require_digest(profile.current_digest(deadline)?);
        }
        let installation = Installation::load(deadline)?;
        self.require_digest(installation.digest)?;
        Self::validate_native(&installation, deadline)
    }
    #[cfg(test)]
    pub(crate) fn fixture() -> Self {
        Self {
            digest: [17; 32],
            fixture_profile: None,
            #[cfg(all(
                feature = "development-resident-bootstrap",
                feature = "development-input-diagnostics"
            ))]
            installed_output: false,
            #[cfg(feature = "installed-resident-output")]
            editor_profile: false,
        }
    }

    #[cfg(all(test, feature = "installed-resident-output"))]
    pub(crate) fn fixture_with_installed_output() -> Self {
        Self {
            installed_output: true,
            ..Self::fixture()
        }
    }

    #[cfg(all(test, feature = "installed-resident-output"))]
    pub(crate) fn fixture_for_installed_output(
        path: &Path,
        runtime: &RuntimeIdentity,
    ) -> Result<Self> {
        let mut selection = Self::fixture_for_output(path, runtime)?;
        selection.installed_output = true;
        Ok(selection)
    }

    #[cfg(test)]
    pub(crate) fn fixture_for_output(path: &Path, runtime: &RuntimeIdentity) -> Result<Self> {
        use std::{io::Write, os::unix::fs::DirBuilderExt};

        let lease = super::super::tests::Fixture::new().record();
        let mut profile = super::tests::profile(&lease);
        profile.version = 3;
        profile.companion = Some(service::vendor::PROFILE_ID.to_owned());
        profile.source_mode = Some("resident-source-v1".to_owned());
        profile.native_profile_sha256 = runtime.profile_sha256;
        profile.adapter_sha256 = runtime.adapter_sha256;
        profile.stock_executable_sha256 = runtime.executable_sha256;
        let bytes = serde_json::to_vec(&profile)?;
        let mut selection = Self::declared(&bytes)?.context("fixture source mode absent")?;

        // The owned synthetic runtime separately pins its executable, profile and
        // adapter. Keep the recovery declaration private to this output fixture.
        fs::DirBuilder::new().mode(0o700).create(path)?;
        let directory = super::super::private_directory(path)?;
        let mut file = open_at(&directory, FixtureRecoveryProfile::NAME, false, true)?;
        file.write_all(&bytes)?;
        let original = file.metadata()?;
        selection.fixture_profile = Some(FixtureRecoveryProfile {
            directory,
            original,
        });
        Ok(selection)
    }
}

/// Retaining the session retains the ordinary runtime's right to remain alive.
/// Its drop poisons the actual health owner and stops only its native child.
pub struct Session {
    pending: Pending,
    runtime: ResidentRuntime,
}

struct Pending {
    // Dropped first, including unwinding/partial publication/launch failure.
    exit: ExitOnDrop,
    installation: Installation,
    lease: Lease,
    buddy: service::Snapshot,
    helper: service::Snapshot,
    stock: service::Snapshot,
    stock_group: GroupBaseline,
    vendor: Option<service::vendor::OriginalCompanion>,
}

impl Session {
    /// Activation hashes and retains every installation file, including the
    /// native profile and adapter. Check those same descriptors and their
    /// protected paths before output without rereading the entire installation.
    pub(crate) fn check_output_selection(
        &self,
        selection: &InstalledReaderSelection,
        deadline: Instant,
    ) -> Result<()> {
        check_deadline(deadline)?;
        let installed = &self.pending.installation;
        selection.require_digest(installed.digest)?;
        InstalledReaderSelection::check_source_mode(&installed.profile)?;
        installed.profile.check_platform()?;
        installed.current(deadline)
    }

    #[cfg(all(
        feature = "development-resident-bootstrap",
        feature = "development-input-diagnostics"
    ))]
    pub(crate) fn writer_at_release(
        &self,
        released_boot_second: u64,
    ) -> Result<super::super::writer_request::WriterAtRelease> {
        super::super::writer_request::at_release(&self.pending.lease, released_boot_second)
    }

    #[cfg(all(
        feature = "development-resident-bootstrap",
        feature = "development-input-diagnostics"
    ))]
    pub(crate) fn take_writer_request(
        &self,
        document: crate::storage::Uuid,
        page: crate::storage::Uuid,
        selected: Option<&super::super::writer_request::GenerationPin>,
    ) -> Result<Option<super::super::writer_request::InstalledRequest>> {
        self.pending.lease.current()?;
        super::super::writer_request::take(
            self.pending.lease.record().activation(),
            document,
            page,
            selected,
        )
    }

    #[cfg(all(
        feature = "development-resident-bootstrap",
        feature = "development-input-diagnostics"
    ))]
    pub(crate) fn writer_request_for_page(
        &self,
        document: crate::storage::Uuid,
        page: crate::storage::Uuid,
        selected: super::super::writer_request::SelectedRefinement,
        action: super::super::writer_request::SlotAction,
    ) -> Result<Option<crate::writer::Request>> {
        self.pending.lease.current()?;
        super::super::writer_request::request_for_page(
            self.pending.lease.record().activation(),
            document,
            page,
            selected,
            action,
        )
    }

    #[cfg(all(
        feature = "development-resident-bootstrap",
        feature = "development-input-diagnostics"
    ))]
    pub(crate) fn peek_regional_writer(
        &self,
    ) -> Result<Option<super::super::writer_request::RegionalPin>> {
        self.pending.lease.current()?;
        super::super::writer_request::peek(self.pending.lease.record().activation())
    }

    /// Only the installed first-gesture caller may compose this with live source
    /// admission. The input guard supplies no page identity or output authority.
    pub fn activate(
        store: Arc<Store>,
        health: &mut ServiceHealth,
        input: &mut RequestInput,
    ) -> Result<Self> {
        Self::activate_until(store, health, input, Instant::now() + ACTIVATION)
    }
    pub fn activate_until(
        store: Arc<Store>,
        health: &mut ServiceHealth,
        input: &mut RequestInput,
        original_deadline: Instant,
    ) -> Result<Self> {
        Self::activate_selected_until(store, health, input, original_deadline, None)
    }
    pub(crate) fn activate_selected_until(
        store: Arc<Store>,
        health: &mut ServiceHealth,
        input: &mut RequestInput,
        original_deadline: Instant,
        selection: Option<&InstalledReaderSelection>,
    ) -> Result<Self> {
        Self::activate_with_input_mode(
            store,
            health,
            input,
            original_deadline.min(Instant::now() + ACTIVATION),
            selection,
            false,
        )
    }

    #[cfg(all(
        feature = "development-resident-bootstrap",
        feature = "development-input-diagnostics"
    ))]
    pub(crate) fn activate_ordinary_startup(
        store: Arc<Store>,
        health: &mut ServiceHealth,
        selection: &InstalledReaderSelection,
        open: impl FnMut() -> Result<RequestInput>,
    ) -> Result<Self> {
        let deadline = Instant::now() + ACTIVATION;
        ordinary_startup_with(health, deadline, open, |health, input| {
            selection.current(deadline)?;
            Self::activate_with_input_mode(
                store.clone(),
                health,
                input,
                deadline,
                Some(selection),
                true,
            )
        })
    }

    fn activate_with_input_mode(
        store: Arc<Store>,
        health: &mut ServiceHealth,
        input: &mut RequestInput,
        deadline: Instant,
        selection: Option<&InstalledReaderSelection>,
        ordinary_startup: bool,
    ) -> Result<Self> {
        let mut session = Self::activate_with_progress(
            store,
            health,
            &mut |phase| activation_input_progress(input, phase, ordinary_startup),
            deadline,
            selection,
        )?;
        ensure!(
            input.reacquire()? == InputProgress::Quiet,
            "Input canceled resident activation handoff"
        );
        session.current(health, &mut || input.require_quiet(), deadline)?;
        Ok(session)
    }

    fn activate_with_progress(
        store: Arc<Store>,
        health: &mut ServiceHealth,
        progress: &mut dyn FnMut(ActivationPhase) -> Result<()>,
        deadline: Instant,
        selection: Option<&InstalledReaderSelection>,
    ) -> Result<Self> {
        ensure!(
            unsafe { libc::geteuid() } == 0,
            "installed activation requires root"
        );
        progress(ActivationPhase::Preparation)?;
        health.progress()?; // Requires the original READY main-thread owner.
        let mut installation = Installation::load(deadline)?;
        let runtime_directory = installation.profile.runtime_directory()?;
        let identity = installed_directory_identity_at(&runtime_directory)?
            .context("installed lease directory absent")?;
        require_unoccupied(&runtime_directory)?;
        if let Some(selected) = selection {
            selected.require_digest(installation.digest)?;
            InstalledReaderSelection::validate_native(&installation, deadline)?;
        }
        installation.artifacts.push(Pinned::verified(
            installation.profile.layout().native_profile,
            installation.profile.native_profile_sha256,
            deadline,
        )?);
        installation.artifacts.push(Pinned::verified(
            installation.profile.layout().adapter,
            installation.profile.adapter_sha256,
            deadline,
        )?);
        let buddy = service::observe(BUDDY, deadline)?;
        let mount = installation.profile.vendor().mount();
        let group = GroupBaseline::capture(mount, BUDDY)
            .with_context(|| format!("capture Buddy service group under {}", mount.display()))?;
        buddy_state(&buddy, &group, &installation.profile)?;
        verify_process(
            group.parent(),
            installation.profile.layout().app,
            installation.profile.app_sha256,
            &installation.profile.app_argv(),
            deadline,
        )?;
        ensure!(
            buddy == service::observe(BUDDY, deadline)?,
            "Buddy changed during activation admission"
        );
        let helper = service::observe(HELPER, deadline)?;
        idle_helper(&helper, &installation.profile)?;
        let stock = service::observe(STOCK, deadline)?;
        match_policy(&stock.policy(), &installation.profile.stock_policy)?;
        ensure!(
            stock_state(&stock)? == StockState::Ready,
            "stock must already be running"
        );
        let stock_group = GroupBaseline::capture_process(mount, STOCK, stock.main_pid())
            .context("capture stock editor service group")?;
        verify_process(
            stock_group.parent(),
            STOCK_EXE,
            installation.profile.stock_executable_sha256,
            &[STOCK_EXE, "--system"],
            deadline,
        )?;
        ensure!(
            stock == service::observe(STOCK, deadline)?,
            "stock changed during admission"
        );
        let vendor_id = installation.profile.vendor();
        let companion_record = installation
            .profile
            .companion
            .as_ref()
            .map(|_| service::vendor::OriginalCompanion::inspect(vendor_id, deadline))
            .transpose()?;
        let vendor = companion_record
            .as_deref()
            .map(|record| service::vendor::OriginalCompanion::load(vendor_id, record, deadline))
            .transpose()?;
        let record = LeaseRecord::new(
            group,
            buddy.invocation().to_owned(),
            buddy.start_micros(),
            StockBaseline {
                process: stock_group.parent().clone(),
                invocation: stock.invocation().to_owned(),
                executable_sha256: installation.profile.stock_executable_sha256,
                unit_sha256: installation.profile.stock_unit_sha256,
                dropin_sha256: installation.profile.stock_dropin_sha256,
            },
            installation.profile.native_profile_sha256,
            installation.profile.adapter_sha256,
            installation.digest,
        )?;
        let record = if let Some(companion) = companion_record {
            record.with_companion(companion)?
        } else {
            record
        };
        installation.profile.validate(&record)?;
        installation.current(deadline)?;
        ensure!(
            installed_directory_identity_at(&runtime_directory)? == Some(identity),
            "activation directory changed"
        );
        check_deadline(deadline)?;
        progress(ActivationPhase::Preparation)?;
        // Preparation can be abandoned only above. Arm recovery before the
        // first operation that could leave occupied state.
        let mut protected_progress = || progress(ActivationPhase::Protected);
        let progress: &mut dyn FnMut() -> Result<()> = &mut protected_progress;
        let exit = health.exit_on_drop()?;
        let lease = publish_installed_at(record, &runtime_directory, mount)?;
        let pending = Pending {
            exit,
            installation,
            lease,
            buddy,
            helper,
            stock,
            stock_group,
            vendor,
        };
        pending.current(health, progress, deadline)?;
        checked_handoff(
            deadline,
            || {
                progress()?;
                pending.exit.check(health)?;
                pending.original_stock(deadline)?;
                progress()?;
                pending.exit.check(health)
            },
            || service::stop_stock(deadline),
        )?; // Exactly once, no retry after uncertainty.
        loop {
            pending.current(health, progress, deadline)?;
            if pending.stock_stopped(deadline)? {
                break;
            }
            thread::sleep(
                Duration::from_millis(100).min(deadline.saturating_duration_since(Instant::now())),
            );
        }
        pending.current(health, progress, deadline)?;
        ensure!(pending.stock_stopped(deadline)?, "stock no longer stopped");
        let directory = pending
            .installation
            .profile
            .runtime_directory()?
            .join(format!("session-{}", pending.lease.record().activation()));
        let profile = &pending.installation.profile;
        let launch = Launch {
            companion: pending
                .vendor
                .as_ref()
                .map(|_| CompanionProfile::for_vendor(profile.vendor())),
            profile: Artifact {
                path: profile.layout().native_profile.into(),
                sha256: profile.native_profile_sha256,
            },
            executable: Artifact {
                path: STOCK_EXE.into(),
                sha256: profile.stock_executable_sha256,
            },
            adapter: Artifact {
                path: profile.layout().adapter.into(),
                sha256: profile.adapter_sha256,
            },
            directory,
            // Match the observed stock service tool search path and UTF-8 locale;
            // relocated resources still require native qualification before approval.
            environment: BTreeMap::from([
                ("HOME".into(), "/home/root".into()),
                ("USER".into(), "root".into()),
                ("LOGNAME".into(), "root".into()),
                (
                    "PATH".into(),
                    "/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin".into(),
                ),
                ("LANG".into(), "en_US.UTF-8".into()),
            ]),
            arguments: vec!["--system".into()],
            operation_budget_ms: 30_000,
        };
        let runtime = if selection.is_some() {
            ResidentRuntime::launch_read_only_admitted(
                store,
                launch,
                deadline,
                &mut ActivationAdmission {
                    pending: &pending,
                    health,
                    progress,
                },
            )?
        } else {
            ResidentRuntime::launch_admitted(store, launch, deadline, |deadline| {
                pending.current(health, progress, deadline)?;
                ensure!(
                    pending.stock_stopped(deadline)?,
                    "stock returned during launch preparation"
                );
                progress()?;
                pending.exit.check(health)?;
                check_deadline(deadline)
            })?
        };
        let mut session = Self { pending, runtime };
        session.current(health, progress, deadline)?;
        Ok(session)
    }

    /// Execute one request in the installed session. The caller supplies fresh
    /// post-activation input/source admission; historical replies grant no lease.
    pub(crate) fn source_pulse(&mut self, health: &mut ServiceHealth) -> Result<()> {
        let result = self
            .pending
            .pulse(Some(self.runtime.identity()), health)
            .and_then(|()| self.runtime.pulse());
        if result.is_err() {
            self.pending.exit.fail();
        }
        result
    }
    pub(crate) fn source_request(
        &mut self,
        health: &mut ServiceHealth,
        input: &mut RequestInput,
        operation: OperationId,
        request: crate::workflow::resident_runtime::ReadOnlyRequest,
        deadline: Instant,
    ) -> std::result::Result<Reply, RequestFailure> {
        let identity = self.runtime.identity().clone();
        let mut guard = SourceAdmission {
            pending: &self.pending,
            identity,
            health,
            input,
        };
        let result = self
            .runtime
            .request_read_only(operation, request, deadline, &mut guard);
        self.pending
            .exit
            .finish_request(resident_request::finish(&mut self.runtime, result))
    }
    #[cfg(feature = "installed-resident-output")]
    pub(crate) fn read_opening_source(
        &mut self,
        health: &mut ServiceHealth,
        input: &mut RequestInput,
        observation: OperationId,
        capture: OperationId,
        end: Instant,
    ) -> std::result::Result<(Reply, Option<Reply>), RequestFailure> {
        let mut guard = SourceAdmission {
            pending: &self.pending,
            identity: self.runtime.identity().clone(),
            health,
            input,
        };
        let result = self
            .runtime
            .read_opening_source(observation, capture, end, &mut guard);
        self.pending
            .exit
            .finish_request(resident_request::finish(&mut self.runtime, result))
    }
    pub(crate) fn source_reconnect(
        &mut self,
        health: &mut ServiceHealth,
        input: &mut RequestInput,
        deadline: Instant,
    ) -> std::result::Result<(), RequestFailure> {
        let identity = self.runtime.identity().clone();
        let mut guard = SourceAdmission {
            pending: &self.pending,
            identity,
            health,
            input,
        };
        let result = self.runtime.reconnect_read_only(deadline, &mut guard);
        self.pending
            .exit
            .finish_request(resident_request::finish(&mut self.runtime, result))
    }
    pub(crate) fn source_delivery(
        &mut self,
        health: &mut ServiceHealth,
        input: &mut RequestInput,
        deadline: Instant,
    ) -> std::result::Result<(), RequestFailure> {
        let identity = self.runtime.identity().clone();
        let mut guard = SourceAdmission {
            pending: &self.pending,
            identity,
            health,
            input,
        };
        let result = self.runtime.read_only_boundary(deadline, &mut guard);
        self.pending
            .exit
            .finish_request(resident_request::finish(&mut self.runtime, result))
    }

    pub(crate) fn source_insert(
        &mut self,
        health: &mut ServiceHealth,
        input: &mut RequestInput,
        conversation: crate::storage::Uuid,
        operations: (OperationId, Option<OperationId>),
        insertion: remarkable_open_sdk::native_adapter::InsertAfter,
        deadline: Instant,
    ) -> std::result::Result<(Reply, Option<Reply>), RequestFailure> {
        let identity = self.runtime.identity().clone();
        let mut guard = SourceAdmission {
            pending: &self.pending,
            identity,
            health,
            input,
        };
        let result = self.runtime.insert_and_observe(
            conversation,
            operations,
            insertion,
            deadline,
            &mut guard,
        );
        self.pending
            .exit
            .finish_request(resident_request::finish(&mut self.runtime, result))
    }

    pub(in crate::workflow) fn source_runtime(&self) -> &ResidentRuntime {
        &self.runtime
    }
    #[cfg(feature = "installed-resident-output")]
    pub(in crate::workflow) fn draft_ready(&mut self) -> Result<bool> {
        self.runtime.draft_ready()
    }
    #[cfg(feature = "installed-resident-output")]
    pub(in crate::workflow) fn retire_draft(&mut self) {
        self.runtime.retire_draft();
    }

    /// Only a transient visual on the already admitted Reader peer. Reuse
    /// the running request's ownership and input checks without launching a
    /// fresh service inspection or creating a connection to display a label.
    #[cfg(feature = "installed-resident-output")]
    pub(in crate::workflow) fn offer_reader_progress(
        &mut self,
        health: &mut ServiceHealth,
        input: &mut RequestInput,
        operation: OperationId,
        page: remarkable_open_sdk::PageKey,
        deadline: Instant,
    ) -> Result<()> {
        let Self { pending, runtime } = self;
        let identity = runtime.identity().clone();
        let mut pulse = || {
            check_deadline(deadline)?;
            input.require_quiet()?;
            pending.pulse(Some(&identity), health)
        };
        runtime.with_connection(deadline, &mut pulse, |client, progress| {
            client.show_pending(operation, page, deadline, progress)
        })
    }

    #[cfg(feature = "installed-resident-output")]
    pub(in crate::workflow) fn with_editor<T>(
        &mut self,
        health: &mut ServiceHealth,
        start: bool,
        action: impl FnOnce(
            &mut crate::workflow::resident_client::ResidentConnection,
            Instant,
            &mut dyn FnMut() -> Result<()>,
        ) -> Result<T>,
    ) -> Result<T> {
        self.editor_exchange(health, start, ConnectionCheck::Session, None, action)
    }

    /// Subscribing cannot acknowledge or clear a draft. Only the socket
    /// callbacks use pulses. Reconnect and both sides of the send stay full.
    #[cfg(feature = "installed-resident-output")]
    pub(in crate::workflow) fn start_wait_for_draft(
        &mut self,
        health: &mut ServiceHealth,
        operation: OperationId,
        binding: remarkable_open_sdk::native_adapter::DraftBinding,
        show_progress: bool,
        active_until: Option<Instant>,
    ) -> Result<()> {
        self.editor_exchange(
            health,
            true,
            ConnectionCheck::Poll,
            active_until,
            |client, deadline, progress| {
                client.start_wait_for_draft_with_feedback(
                    operation,
                    binding,
                    show_progress,
                    deadline,
                    progress,
                )
            },
        )
    }

    /// Receiving an offer copies text from the existing subscription. It
    /// cannot accept or clear the draft. Those edits still use with_editor.
    #[cfg(feature = "installed-resident-output")]
    pub(in crate::workflow) fn finish_wait_for_draft(
        &mut self,
        health: &mut ServiceHealth,
        active_until: Option<Instant>,
    ) -> Result<Option<Reply>> {
        self.editor_exchange(
            health,
            false,
            ConnectionCheck::Poll,
            active_until,
            |client, deadline, progress| client.finish_wait_for_draft(deadline, progress),
        )
    }

    #[cfg(feature = "installed-resident-output")]
    fn editor_exchange<T>(
        &mut self,
        health: &mut ServiceHealth,
        start: bool,
        during: ConnectionCheck,
        active_until: Option<Instant>,
        action: impl FnOnce(
            &mut crate::workflow::resident_client::ResidentConnection,
            Instant,
            &mut dyn FnMut() -> Result<()>,
        ) -> Result<T>,
    ) -> Result<T> {
        let Self { pending, runtime } = self;
        let identity = runtime.identity().clone();
        // The ordinary editor can wait between requests. During generation,
        // a subscription shares the running request's progress budget.
        let deadline = active_until.unwrap_or_else(|| Instant::now() + Duration::from_secs(10));
        let _timing = crate::measurement::Span::new("resident.editor_exchange");
        let mut check = |step| {
            check_deadline(deadline)?;
            pending.installation.require_selected_profile()?;
            match step {
                // Use the same independent service samples as page reads. Each
                // editor check still brackets ownership with two fresh batches.
                ConnectionCheck::Session => {
                    pending.source_boundary(Some(&identity), health, deadline, &mut || {
                        pending.installation.require_selected_profile()
                    })?;
                    pending.installation.require_selected_profile()?;
                }
                // Socket progress must not recursively query the service manager.
                ConnectionCheck::Poll => pending.pulse(Some(&identity), health)?,
            }
            check_deadline(deadline)
        };
        runtime.with_connection_checks(
            deadline,
            start,
            &mut check,
            during,
            |connection, progress| action(connection, deadline, progress),
        )
    }

    pub(crate) fn finish_source_request(&mut self) {
        self.runtime.retire_connection();
    }

    pub fn request(
        &mut self,
        health: &mut ServiceHealth,
        input: &mut RequestInput,
        operation: OperationId,
        request: Request,
        deadline: Instant,
    ) -> std::result::Result<Reply, RequestFailure> {
        self.with_request(health, deadline, |runtime, authority| {
            resident_request::execute(
                runtime,
                operation,
                request,
                deadline,
                &mut || input.poll(),
                authority,
            )
        })
    }

    pub fn reconnect(
        &mut self,
        health: &mut ServiceHealth,
        input: &mut RequestInput,
        deadline: Instant,
    ) -> std::result::Result<(), RequestFailure> {
        self.with_request(health, deadline, |runtime, authority| {
            resident_request::reconnect(runtime, deadline, &mut || input.poll(), authority)
        })
    }

    fn with_request<T>(
        &mut self,
        health: &mut ServiceHealth,
        deadline: Instant,
        action: impl FnOnce(
            &mut ResidentRuntime,
            &mut dyn FnMut() -> Result<()>,
        ) -> std::result::Result<T, RequestFailure>,
    ) -> std::result::Result<T, RequestFailure> {
        let Self { pending, runtime } = self;
        let result = match pending.exit.check(health) {
            Ok(()) => {
                let identity = runtime.identity().clone();
                action(runtime, &mut || {
                    pending.session_current(&identity, health, &mut || Ok(()), deadline)
                })
            }
            Err(error) => Err(RequestFailure {
                kind: FailureKind::Integrity,
                lost: runtime.retire_connection(),
                error,
            }),
        };
        pending.exit.finish_request(result)
    }

    fn current(
        &mut self,
        health: &mut ServiceHealth,
        progress: &mut dyn FnMut() -> Result<()>,
        deadline: Instant,
    ) -> Result<()> {
        self.pending
            .session_current(self.runtime.identity(), health, progress, deadline)
    }
}

// Keep the action behind the final admission callback and original deadline.
// The private effect seam lets regression tests prove refusal sends no command.
fn checked_handoff<T>(
    deadline: Instant,
    admit: impl FnOnce() -> Result<()>,
    action: impl FnOnce() -> Result<T>,
) -> Result<T> {
    check_deadline(deadline)?;
    admit()?;
    check_deadline(deadline)?;
    action()
}

struct ActivationAdmission<'a> {
    pending: &'a Pending,
    health: &'a mut ServiceHealth,
    progress: &'a mut dyn FnMut() -> Result<()>,
}
impl crate::workflow::resident_runtime::ReadOnlyAdmission for ActivationAdmission<'_> {
    fn pulse(&mut self, deadline: Instant) -> Result<()> {
        check_deadline(deadline)?;
        self.pending.pulse(None, self.health)?;
        (self.progress)()?;
        check_deadline(deadline)
    }
    fn boundary(&mut self, deadline: Instant) -> Result<()> {
        self.pending
            .source_boundary(None, self.health, deadline, self.progress)
    }
}

struct SourceAdmission<'a> {
    pending: &'a Pending,
    identity: RuntimeIdentity,
    health: &'a mut ServiceHealth,
    input: &'a mut RequestInput,
}
impl crate::workflow::resident_runtime::ReadOnlyAdmission for SourceAdmission<'_> {
    fn pulse(&mut self, deadline: Instant) -> Result<()> {
        resident_request::admission(deadline, &mut || self.input.poll(), &mut || {
            self.pending.pulse(Some(&self.identity), self.health)
        })
    }
    fn boundary(&mut self, deadline: Instant) -> Result<()> {
        self.boundary_with_pulse(deadline, &mut || Ok(()))
    }
    fn boundary_with_pulse(
        &mut self,
        deadline: Instant,
        runtime_pulse: &mut dyn FnMut() -> Result<()>,
    ) -> Result<()> {
        // source_boundary brackets the ownership work. Each input-only
        // checkpoint needs just one scan of the devices.
        let mut input = || resident_request::input_checkpoint(deadline, &mut || self.input.poll());
        input()?;
        self.pending
            .source_boundary(Some(&self.identity), self.health, deadline, &mut || {
                runtime_pulse()?;
                input()
            })
            .map_err(resident_request::authority_error)?;
        input()
    }
}

impl Pending {
    fn pulse(&self, identity: Option<&RuntimeIdentity>, health: &mut ServiceHealth) -> Result<()> {
        self.pulse_groups(identity, health).map(|_| ())
    }

    fn pulse_groups(
        &self,
        identity: Option<&RuntimeIdentity>,
        health: &mut ServiceHealth,
    ) -> Result<(GroupObservation, Option<GroupObservation>)> {
        self.exit.check(health)?;
        if identity.is_some() {
            live_pins_current(&self.installation.artifacts)?;
        } else {
            for artifact in &self.installation.artifacts {
                artifact.current()?;
            }
        }
        self.lease.current()?;
        let owner = self.lease.record().group();
        ensure!(
            owner.unit() == BUDDY
                && owner.mount_path == self.installation.profile.vendor().mount()
                && owner.parent.pid == std::process::id(),
            "lease caller mismatch"
        );
        let child = identity.map(|id| ProcessIdentity {
            pid: id.pid,
            start_ticks: id.start_ticks,
        });
        // check_member reads the full process identity, including start ticks,
        // on both sides of the population check for the caller and the child.
        owner.check_member(&owner.parent)?;
        let membership = child.as_ref().map(|p| owner.check_member(p)).transpose()?;
        let (buddy, stock, companion) = if let Some(vendor) = &self.vendor {
            vendor.pins_current()?;
            let [buddy, stock, companion] = GroupBaseline::observe_groups(
                [owner, &self.stock_group, vendor.group()],
                super::super::GroupContext::read,
            )?;
            ensure!(
                companion != GroupObservation::Populated,
                "original companion group returned"
            );
            (buddy, stock, Some(companion))
        } else {
            let [buddy, stock] = GroupBaseline::observe_groups(
                [owner, &self.stock_group],
                super::super::GroupContext::read,
            )?;
            (buddy, stock, None)
        };
        ensure!(
            buddy == GroupObservation::Populated,
            "caller no longer owns populated group"
        );
        ensure!(
            stock != GroupObservation::Populated,
            "original stock group returned"
        );
        owner.check_member(&owner.parent)?;
        if let Some(child) = child {
            ensure!(
                Some(owner.check_member(&child)?) == membership,
                "resident child membership changed"
            );
        }
        Ok((stock, companion))
    }

    fn source_boundary(
        &self,
        identity: Option<&RuntimeIdentity>,
        health: &mut ServiceHealth,
        deadline: Instant,
        pulse: &mut dyn FnMut() -> Result<()>,
    ) -> Result<()> {
        self.pulse(identity, health)?;
        let mut units = vec![BUDDY, HELPER, STOCK];
        if self.vendor.is_some() {
            units.push("rm-sync.service");
        }
        // The live session already checks ownership before, between and after
        // the two batches. Still poll input at every edge, including before
        // validating the batch. Activation and every bus wait check both.
        let sample = |health: &mut ServiceHealth, pulse: &mut dyn FnMut() -> Result<()>| {
            service::observe_phased(&units, deadline, &mut |point| {
                if point.needs_owner_check(identity.is_some()) {
                    self.pulse(identity, health)?;
                }
                pulse()?;
                check_deadline(deadline)
            })
        };
        let first = sample(health, pulse)?;
        let (stock_group, vendor_group) = self.pulse_groups(identity, health)?;
        pulse()?;
        check_deadline(deadline)?;
        let last = sample(health, pulse)?;
        for sample in [&first, &last] {
            let buddy = sample.get(BUDDY)?;
            buddy_state(
                buddy,
                self.lease.record().group(),
                &self.installation.profile,
            )?;
            ensure!(*buddy == self.buddy, "original Buddy invocation changed");
            let helper = sample.get(HELPER)?;
            idle_helper(helper, &self.installation.profile)?;
            ensure!(
                helper.same_observation(&self.helper),
                "recovery helper changed during request"
            );
            let stock = sample.get(STOCK)?;
            match_observed_policy(
                &stock.policy(),
                &self.installation.profile.stock_policy,
                stock.watchdog_observation(stock_group),
            )?;
            ensure!(
                stopped_stock(stock, &self.stock, stock_group)?,
                "stock is competing with resident runtime"
            );
        }
        ensure!(
            first.get(STOCK)?.same_observation(last.get(STOCK)?),
            "stock changed across request admission"
        );
        if let Some(vendor) = &self.vendor {
            let group = vendor_group.context("missing companion group observation")?;
            let stopped = if identity.is_some() {
                // pulse_groups verifies the platform and all companion pins
                // around these reads, including the closing pulse below.
                vendor.stopped_in_session(&first, group, &last, deadline)?
            } else {
                vendor.stopped_batches(&first, group, &last, deadline)?
            };
            ensure!(stopped, "original companion returned");
        }
        self.pulse(identity, health)?;
        check_deadline(deadline)
    }
    fn session_current(
        &self,
        identity: &RuntimeIdentity,
        health: &mut ServiceHealth,
        progress: &mut dyn FnMut() -> Result<()>,
        deadline: Instant,
    ) -> Result<()> {
        self.current(health, progress, deadline)?;
        ensure!(
            self.stock_stopped(deadline)?,
            "stock is competing with resident runtime"
        );
        let child = GroupBaseline::capture_process(
            self.installation.profile.vendor().mount(),
            BUDDY,
            identity.pid,
        )?;
        let parent = self.lease.record().group();
        ensure!(
            child.context == parent.context
                && child.group == parent.group
                && child.parent.start_ticks == identity.start_ticks,
            "resident child left admitted Buddy group"
        );
        self.current(health, progress, deadline)
    }
    fn current(
        &self,
        health: &mut ServiceHealth,
        progress: &mut dyn FnMut() -> Result<()>,
        deadline: Instant,
    ) -> Result<()> {
        check_deadline(deadline)?;
        progress()?;
        self.exit.check(health)?;
        self.installation.current(deadline)?;
        if let Some(vendor) = &self.vendor {
            vendor.policy(deadline)?;
        }
        self.lease.current()?;
        let buddy = service::observe(BUDDY, deadline)?;
        buddy_state(
            &buddy,
            self.lease.record().group(),
            &self.installation.profile,
        )?;
        ensure!(buddy == self.buddy, "original Buddy invocation changed");
        self.lease.record().group().current_caller()?;
        let helper = service::observe(HELPER, deadline)?;
        idle_helper(&helper, &self.installation.profile)?;
        ensure!(
            helper.same_observation(&self.helper),
            "recovery helper changed during activation"
        );
        ensure!(
            buddy == service::observe(BUDDY, deadline)?,
            "Buddy changed across admission"
        );
        self.installation.current(deadline)?;
        self.lease.current()?;
        check_deadline(deadline)
    }

    fn original_stock(&self, deadline: Instant) -> Result<()> {
        let before = service::observe(STOCK, deadline)?;
        ensure!(before == self.stock, "original stock changed before stop");
        self.stock_group.current_process()?;
        if let Some(vendor) = &self.vendor {
            vendor.current(deadline)?;
        }
        ensure!(
            service::observe(STOCK, deadline)? == self.stock,
            "stock changed across stop admission"
        );
        check_deadline(deadline)
    }

    fn stock_stopped(&self, deadline: Instant) -> Result<bool> {
        let before = service::observe(STOCK, deadline)?;
        let group = self.stock_group.observe()?;
        let companion_stopped = self
            .vendor
            .as_ref()
            .map_or(Ok(true), |vendor| vendor.stopped(deadline))?;
        let after = service::observe(STOCK, deadline)?;
        match_observed_policy(
            &before.policy(),
            &self.installation.profile.stock_policy,
            before.watchdog_observation(group),
        )?;
        match_observed_policy(
            &after.policy(),
            &self.installation.profile.stock_policy,
            after.watchdog_observation(group),
        )?;
        let before_stopped = stopped_stock(&before, &self.stock, group)?;
        let after_stopped = stopped_stock(&after, &self.stock, group)?;
        check_deadline(deadline)?;
        // A legitimate shutdown can advance across a read. Wait for a stable
        // terminal bracket; both samples must still satisfy original identity.
        Ok(before.same_observation(&after) && before_stopped && after_stopped && companion_stopped)
    }
}

fn buddy_state(s: &service::Snapshot, group: &GroupBaseline, profile: &Profile) -> Result<()> {
    ensure!(
        group.unit == BUDDY && group.mount_path == profile.vendor().mount(),
        "Buddy group context mismatch"
    );
    match_policy(&s.policy(), &profile.buddy_policy)?;
    for (key, value) in [
        ("Id", BUDDY),
        ("LoadState", "loaded"),
        ("ActiveState", "active"),
        ("SubState", "running"),
        ("ControlPID", "0"),
        ("Job", ""),
    ] {
        ensure!(
            s.property(key) == Some(value),
            "Buddy activation state mismatch: {key}"
        );
    }
    ensure!(
        s.main_pid() == std::process::id()
            && s.main_pid() == group.parent().pid
            && s.property("ExecMainPID") == Some(s.main_pid().to_string().as_str())
            && s.start_micros() != 0
            && s.control_group() == format!("/system.slice/{BUDDY}"),
        "Buddy activation process mismatch"
    );
    validate_invocation(s.invocation())
}

fn idle_helper(s: &service::Snapshot, profile: &Profile) -> Result<()> {
    require(&profile.helper_policy, "WatchdogUSec", "0")?;
    let mut expected = profile.helper_policy.clone();
    if s.unstarted_watchdog() {
        // Only this idle observation can contain systemd's pre-start sentinel.
        // Installation pins the approved zero-watchdog unit; active helper
        // admission still matches the original profile (zero) without changes.
        expected.insert("WatchdogUSec".into(), "infinity".into());
    }
    match_policy(&s.policy(), &expected)?;
    for (key, value) in [
        ("Id", HELPER),
        ("LoadState", "loaded"),
        ("ActiveState", "inactive"),
        ("SubState", "dead"),
        ("MainPID", "0"),
        ("ControlPID", "0"),
        ("Job", ""),
    ] {
        ensure!(
            s.property(key) == Some(value),
            "recovery helper is not idle: {key}"
        );
    }
    Ok(())
}

fn stopped_stock(
    s: &service::Snapshot,
    original: &service::Snapshot,
    group: GroupObservation,
) -> Result<bool> {
    ensure!(
        original.property("Id") == Some(STOCK),
        "original stock unit mismatch"
    );
    Ok(service::baseline::stopped_snapshot(s, original, group)?.is_some())
}

#[cfg(test)]
mod tests;
