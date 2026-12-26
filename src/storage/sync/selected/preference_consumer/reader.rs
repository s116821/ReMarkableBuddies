//! Reader retains one preference snapshot across multiple guarded stages.
use super::*;
mod target_startup;
use crate::memory::catalog::{Identity, Registration};
use std::cell::Cell;

const RESULT_WINDOW: Duration = Duration::from_secs(60);

pub(crate) struct ReaderPreferences {
    inner: RequestPreferences,
    catalog: SelectedAdmission,
    identity: Identity,
    registration: Registration,
    entry: Entry,
    root: String,
    publication_elapsed: Cell<Duration>,
    context_only: bool,
    response_at: Cell<Option<Instant>>,
}

#[derive(Clone, Copy)]
pub(crate) enum ReaderPhase {
    Acquisition,
    Submission,
    Result,
}

impl ReaderPreferences {
    #[cfg(all(target_os = "linux", test, feature = "installed-resident-output"))]
    pub(crate) fn fixture_reopener(
        &self,
    ) -> impl FnOnce(&SelectedAdmission) -> Result<(Self, SelectionToken)> + use<> {
        let binding = self.inner.binding.clone();
        let path = self.config_path().to_owned();
        move |reader| {
            Self::from_binding(
                reader.writer_store().clone(),
                path,
                reader,
                Instant::now(),
                binding,
                |_| panic!("shared return unexpectedly opened a transport"),
            )
        }
    }

    #[cfg(all(target_os = "linux", test))]
    pub(crate) fn cap_fixture_windows(&mut self, acquisition: Duration, parent: Duration) {
        let now = Instant::now();
        self.inner.deadline = self.inner.deadline.min(now + parent);
        self.inner.admission_deadline = self
            .inner
            .admission_deadline
            .min(now + acquisition)
            .min(self.inner.deadline);
    }
    #[cfg(target_os = "linux")]
    pub(crate) fn open(
        store: Arc<Store>,
        path: PathBuf,
        reader: &SelectedAdmission,
        started: Instant,
    ) -> Result<(Self, SelectionToken)> {
        let binding = Self::live_binding(&store)?;
        Self::from_binding(store, path, reader, started, binding, Self::drive)
    }

    #[cfg(all(target_os = "linux", feature = "installed-resident-output"))]
    pub(crate) fn open_editor(
        store: Arc<Store>,
        path: PathBuf,
        reader: &SelectedAdmission,
        started: Instant,
    ) -> Result<(Self, SelectionToken)> {
        let binding = Self::live_binding(&store)?;
        Self::from_editor_binding(store, path, reader, started, binding, Self::drive)
    }

    #[cfg(target_os = "linux")]
    fn drive(store: &Store) -> Result<GoogleDrive> {
        GoogleDrive::open(store.paths.credentials.join("drive.json"))
    }

    #[cfg(target_os = "linux")]
    fn live_binding(store: &Store) -> Result<Binding> {
        ensure!(
            !store.ordinary_reader_family()?,
            "selected Reader requires format 5"
        );
        let current = store.sync_mode_snapshot()?;
        Binding::qualified(current.mode.as_ref().context("shared Reader mode absent")?)
    }

    pub(in crate::storage::sync::selected) fn from_binding(
        store: Arc<Store>,
        path: PathBuf,
        reader: &SelectedAdmission,
        started: Instant,
        binding: Binding,
        transport: impl FnOnce(&Store) -> Result<GoogleDrive>,
    ) -> Result<(Self, SelectionToken)> {
        Self::admit(
            store,
            path,
            reader,
            started,
            binding,
            transport,
            Config::reader_enabled,
        )
    }

    #[cfg(all(target_os = "linux", feature = "installed-resident-output"))]
    fn editor_enabled(config: &Config) -> bool {
        config.reader_enabled() || config.admits_writer(false)
    }

    #[cfg(all(target_os = "linux", feature = "installed-resident-output"))]
    pub(crate) fn admits_editor(&self) -> bool {
        Self::editor_enabled(self.config())
    }

    #[cfg(all(target_os = "linux", feature = "installed-resident-output"))]
    pub(in crate::storage::sync::selected) fn from_editor_binding(
        store: Arc<Store>,
        path: PathBuf,
        reader: &SelectedAdmission,
        started: Instant,
        binding: Binding,
        transport: impl FnOnce(&Store) -> Result<GoogleDrive>,
    ) -> Result<(Self, SelectionToken)> {
        Self::admit(
            store,
            path,
            reader,
            started,
            binding,
            transport,
            Self::editor_enabled,
        )
    }

    // Evaluate only the resolved shared settings, with the same document and
    // request budget as Reader. The editor does not authorize a Reader release.
    fn admit(
        store: Arc<Store>,
        path: PathBuf,
        reader: &SelectedAdmission,
        started: Instant,
        binding: Binding,
        transport: impl FnOnce(&Store) -> Result<GoogleDrive>,
        enabled: fn(&Config) -> bool,
    ) -> Result<(Self, SelectionToken)> {
        let lifetime = Duration::from_secs(420);
        let inner = RequestPreferences::from_binding_at(
            store,
            path,
            binding,
            transport,
            (started + Duration::from_secs(90), started + lifetime),
            RequestReads::for_lifetime(lifetime, 16, MAX_MEDIA * 16, true)?,
        )?;
        inner.require_writer(reader)?;
        ensure!(
            enabled(&inner.effective)
                && inner.effective.reader.selection.as_ref() == Some(reader.scope()),
            "effective selected Reader disabled or document changed"
        );
        let mut reads = inner
            .reads
            .admission
            .lock()
            .map_err(|_| anyhow::anyhow!("Reader admission allowance unavailable"))?;
        let initial = command::checkpoint(
            &inner.store,
            &inner.binding,
            inner.guard.mode_epoch,
            &mut reads,
        )?
        .context("Reader accepted catalog absent")?;
        let initial =
            catalog_view(&inner.binding, &initial)?.context("Reader catalog root absent")?;
        let identity = Identity {
            group: inner.binding.group,
            profile: initial.root.profile,
            binding_sha256: inner.binding.digest.clone(),
        };
        let catalog = SelectedAdmission::new(inner.store.clone(), identity.scope()?)?;
        let (registration, entry, token, context_only) =
            SelectedAdmission::with_gates(&[reader, &catalog, &inner.admission], |store| {
                inner.verify_locked(store, &mut reads)?;
                let (registration, entry, snapshot, context_only) = Self::registered(
                    &inner,
                    &identity,
                    reader,
                    store,
                    &initial.root_sha,
                    &mut reads,
                )?;
                Ok((registration, entry, snapshot.token, context_only))
            })?;
        drop(reads);
        Ok((
            Self {
                inner,
                catalog,
                identity,
                registration,
                entry,
                root: initial.root_sha,
                publication_elapsed: Cell::new(Duration::ZERO),
                context_only,
                response_at: Cell::new(None),
            },
            token,
        ))
    }

    fn registered(
        inner: &RequestPreferences,
        identity: &Identity,
        reader: &SelectedAdmission,
        store: &Store,
        root: &str,
        reads: &mut SelectedReadBudget,
    ) -> Result<(
        Registration,
        Entry,
        crate::storage::selection::SelectedSnapshot,
        bool,
    )> {
        Self::registered_bound(
            &inner.binding,
            inner.guard.mode_epoch,
            identity,
            reader.scope(),
            store,
            root,
            reads,
        )
    }
    fn registered_bound(
        binding: &Binding,
        epoch: Uuid,
        identity: &Identity,
        scope: &SelectionScope,
        store: &Store,
        root: &str,
        reads: &mut SelectedReadBudget,
    ) -> Result<(
        Registration,
        Entry,
        crate::storage::selection::SelectedSnapshot,
        bool,
    )> {
        let (registration, entry, snapshot) = RequestPreferences::registered_document_bound(
            binding, epoch, identity, scope, store, root, reads,
        )?;
        let crate::memory::catalog::Owner::Document { document } = registration.owner else {
            anyhow::bail!("Reader registration owner changed");
        };
        #[cfg(all(target_os = "linux", feature = "installed-resident-output"))]
        let context_only = crate::conversation::reader_uncertainty::reader_discovery(
            store, &snapshot, document, reads,
        )?;
        #[cfg(not(all(target_os = "linux", feature = "installed-resident-output")))]
        let context_only = {
            crate::conversation::reader_uncertainty::validate_document_with_reads(
                store,
                &snapshot,
                document,
                None,
                Some(reads),
            )?;
            false
        };
        Ok((registration, entry, snapshot, context_only))
    }

    #[cfg(target_os = "linux")]
    pub(crate) fn require_unfenced_document(&self) -> Result<()> {
        ensure!(
            !self.context_only,
            "earlier active pending intent unresolved"
        );
        Ok(())
    }

    #[cfg(all(target_os = "linux", feature = "installed-resident-output"))]
    pub(crate) fn writer_preferences(&self) -> &RequestPreferences {
        &self.inner
    }

    #[cfg(all(target_os = "linux", feature = "installed-resident-output"))]
    pub(crate) fn config_path(&self) -> &std::path::Path {
        &self.inner.capture.path
    }

    #[cfg(all(target_os = "linux", feature = "installed-resident-output"))]
    pub(crate) fn saved_config_revision(&self) -> crate::config::SavedRevision {
        let capture = &self.inner.capture;
        crate::config::SavedRevision::from_observed_digest(
            capture.path.clone(),
            capture.sha.clone(),
        )
    }

    pub(crate) fn config(&self) -> &Config {
        self.inner.config()
    }

    /// Identity already admitted from the registered selected document.
    #[cfg(target_os = "linux")]
    pub(crate) fn admitted_document(&self) -> Result<Uuid> {
        match self.registration.owner {
            crate::memory::catalog::Owner::Document { document } => Ok(document),
            _ => anyhow::bail!("Reader registration owner changed"),
        }
    }

    #[cfg(any(target_os = "linux", test))]
    pub(crate) fn capture_handwriting(
        &self,
        reader: &SelectedAdmission,
        token: &SelectionToken,
        targets: &BTreeSet<String>,
    ) -> Result<Option<crate::handwriting::SelectedCapture>> {
        let config = &self.config().handwriting;
        if !config.enabled {
            return Ok(None);
        }
        let profile = config
            .profile
            .context("selected handwriting profile absent")?;
        let mut reads = self.reads(ReaderPhase::Acquisition)?;
        let [catalog, preferences] = self.gates();
        SelectedContextOwner::capture_profile(
            &self.inner.store,
            &self.inner.binding,
            profile,
            targets,
            &[reader, catalog, preferences],
            &mut reads,
            |store, reads| self.verify_locked(store, reader, token, reads),
        )
        .map(Some)
    }

    #[cfg(all(target_os = "linux", feature = "installed-resident-output"))]
    pub(crate) fn save_handwriting(
        &self,
        reader: &SelectedAdmission,
        claimed: &SelectionToken,
        input: crate::handwriting::ValidatedInput,
        transport: impl FnOnce(&Store) -> Result<GoogleDrive>,
    ) -> Result<crate::handwriting::Report> {
        let settings = &self.config().handwriting;
        ensure!(
            settings.enabled && settings.profile == Some(input.request().profile()),
            "Handwriting profile changed"
        );
        self.require_result_time()?;
        Ok(corrections::command::admitted_with_source(
            self.inner.store.clone(),
            self.config().sync.clone(),
            self.inner.binding.clone(),
            input,
            || transport(&self.inner.store),
            &[reader, &self.inner.admission],
            |store, reads| {
                self.require_result_time()?;
                self.verify_locked(store, reader, claimed, reads)
            },
        ))
    }

    pub(crate) fn deadline(&self) -> Instant {
        self.inner.deadline
    }

    pub(crate) fn mode_token(&self) -> &mode::SyncModeToken {
        &self.inner.mode.snapshot().token
    }

    pub(crate) fn gates(&self) -> [&SelectedAdmission; 2] {
        [&self.catalog, &self.inner.admission]
    }

    pub(crate) fn reads(
        &self,
        phase: ReaderPhase,
    ) -> Result<std::sync::MutexGuard<'_, SelectedReadBudget>> {
        self.require_phase_time(phase)?;
        let reads = match phase {
            ReaderPhase::Acquisition => &self.inner.reads.admission,
            ReaderPhase::Submission => &self.inner.reads.handoff,
            ReaderPhase::Result => &self.inner.reads.finish,
        };
        reads
            .lock()
            .map_err(|_| anyhow::anyhow!("Reader allowance unavailable"))
    }

    pub(crate) fn require_phase_time(&self, phase: ReaderPhase) -> Result<()> {
        match phase {
            ReaderPhase::Acquisition => self.require_acquisition_time(),
            ReaderPhase::Submission => Ok(()),
            ReaderPhase::Result => self.require_result_time(),
        }
    }

    pub(crate) fn verify_locked(
        &self,
        store: &Store,
        reader: &SelectedAdmission,
        expected: &SelectionToken,
        reads: &mut SelectedReadBudget,
    ) -> Result<()> {
        self.verify_snapshot_locked(store, reader, expected, reads)?;
        Ok(())
    }

    /// Consume the verified snapshot only within the gates held by this caller.
    pub(crate) fn verify_snapshot_locked(
        &self,
        store: &Store,
        reader: &SelectedAdmission,
        expected: &SelectionToken,
        reads: &mut SelectedReadBudget,
    ) -> Result<crate::storage::selection::SelectedSnapshot> {
        self.inner.require_writer(reader)?;
        self.inner.verify_locked(store, reads)?;
        let (registration, entry, snapshot, context_only) = Self::registered(
            &self.inner,
            &self.identity,
            reader,
            store,
            &self.root,
            reads,
        )?;
        ensure!(
            registration == self.registration
                && entry == self.entry
                && snapshot.token == *expected
                && context_only == self.context_only,
            "Reader registered document changed"
        );
        ensure!(Instant::now() < self.deadline(), "Reader request expired");
        Ok(snapshot)
    }

    pub(crate) fn require_acquisition_time(&self) -> Result<()> {
        ensure!(
            Instant::now() < self.acquisition_deadline(),
            "Reader acquisition expired"
        );
        Ok(())
    }

    pub(crate) fn acquisition_deadline(&self) -> Instant {
        self.inner.admission_deadline
    }

    fn result_elapsed(&self) -> Duration {
        self.publication_elapsed.get()
            + self
                .response_at
                .get()
                .map_or(Duration::ZERO, |at| at.elapsed())
    }

    pub(crate) fn require_result_time(&self) -> Result<()> {
        ensure!(
            self.result_elapsed() < RESULT_WINDOW,
            "Reader result time exhausted"
        );
        Ok(())
    }

    #[cfg(all(target_os = "linux", feature = "installed-resident-output"))]
    pub(crate) fn result_deadline(&self) -> Instant {
        self.deadline()
            .min(Instant::now() + RESULT_WINDOW.saturating_sub(self.result_elapsed()))
    }

    pub(crate) fn start_model_wait(&self) -> Result<()> {
        let elapsed = self.result_elapsed();
        ensure!(elapsed < RESULT_WINDOW, "Reader result time exhausted");
        self.publication_elapsed.set(elapsed);
        self.response_at.set(None);
        Ok(())
    }

    pub(crate) fn finish_model_wait(&self) {
        self.response_at.set(Some(Instant::now()));
    }

    pub(crate) fn check_progress(
        &self,
        reader: &SelectedAdmission,
        expected: &SelectionToken,
    ) -> Result<()> {
        self.inner.check_joined_progress(Some((reader, expected)))
    }
}

impl ReaderPreferences {
    /// Retain the original OS lease while temporary policy/mode/domain owners
    /// are removed. This consumes the qualified witness and every remaining
    /// request allowance; it never opens another ReaderPreferences or does GET.
    pub(crate) fn promote_targets(
        self,
        store: Arc<Store>,
        reader: Arc<SelectedAdmission>,
        token: SelectionToken,
    ) -> Result<(Arc<Store>, Arc<SelectedAdmission>, Self, SelectionToken)> {
        self.promote_targets_with_hook(store, reader, token, |_| Ok(()))
    }
    pub(crate) fn promote_targets_with_hook(
        self,
        store: Arc<Store>,
        reader: Arc<SelectedAdmission>,
        token: SelectionToken,
        mut hook: impl FnMut(crate::storage::target_generation::Stage) -> Result<()>,
    ) -> Result<(Arc<Store>, Arc<SelectedAdmission>, Self, SelectionToken)> {
        ensure!(reader.uses_store(&store), "target startup Store differs");
        if store.source_target_generation()?.is_some() {
            return Ok((store, reader, self, token));
        }
        ensure!(
            !self.context_only,
            "earlier active pending intent unresolved"
        );
        let Self {
            inner,
            catalog,
            identity,
            registration,
            entry,
            root,
            publication_elapsed,
            context_only,
            response_at,
        } = self;
        ensure!(
            !inner.handoff_used.load(Ordering::Acquire) && !inner.submitted.load(Ordering::Acquire),
            "target startup already submitted"
        );
        let scope = reader.scope().clone();
        let detached = inner.detach();
        drop(catalog);
        drop(reader);
        let mut store = Arc::try_unwrap(store)
            .map_err(|_| anyhow::anyhow!("target startup requires unique Store ownership"))?;
        {
            let mut reads =
                detached.reads.admission.lock().map_err(|_| {
                    anyhow::anyhow!("original target startup allowance unavailable")
                })?;
            let verify = |reads: &mut SelectedReadBudget| -> Result<()> {
                detached.verify_locked(&store, reads)?;
                let (r, e, snapshot, pending) = Self::registered_bound(
                    &detached.binding,
                    detached.guard.mode_epoch,
                    &identity,
                    &scope,
                    &store,
                    &root,
                    reads,
                )?;
                ensure!(
                    r == registration
                        && e == entry
                        && snapshot.token == token
                        && pending == context_only,
                    "target startup catalog/registration/token changed"
                );
                Ok(())
            };
            verify(&mut reads)?;
        }
        let (pin, operation) = target_startup::freeze(
            &store,
            &detached,
            &identity,
            &registration,
            &entry,
            &root,
            &token,
        )?;
        hook(crate::storage::target_generation::Stage::Policy)?;
        crate::storage::target_generation::prepare_selected_original(
            &mut store, &pin, operation, hook,
        )?;
        {
            let mut reads =
                detached.reads.admission.lock().map_err(|_| {
                    anyhow::anyhow!("original target startup allowance unavailable")
                })?;
            detached.verify_locked(&store, &mut reads)?;
            let (r, e, snapshot, pending) = Self::registered_bound(
                &detached.binding,
                detached.guard.mode_epoch,
                &identity,
                &scope,
                &store,
                &root,
                &mut reads,
            )?;
            ensure!(
                r == registration
                    && e == entry
                    && snapshot.token == token
                    && pending == context_only,
                "target promotion changed original custody"
            );
        }
        let store = Arc::new(store);
        let reader = Arc::new(SelectedAdmission::new(store.clone(), scope)?);
        let inner = detached.attach(store.clone())?;
        let catalog = SelectedAdmission::new(store.clone(), identity.scope()?)?;
        Ok((
            store,
            reader,
            Self {
                inner,
                catalog,
                identity,
                registration,
                entry,
                root,
                publication_elapsed,
                context_only,
                response_at,
            },
            token,
        ))
    }
}

impl ReaderPreferences {
    pub(crate) fn resume_target_preparation(store: &mut Store, config: &Config) -> Result<bool> {
        target_startup::resume(store, config)
    }
}

#[cfg(test)]
impl ReaderPreferences {
    pub(in crate::storage::sync::selected) fn target_wall_clock_fixture(now: u64) -> impl Drop {
        target_startup::fixture_clock(now)
    }
    pub(in crate::storage::sync::selected) fn advance_target_wall_clock_fixture(now: u64) {
        target_startup::advance_fixture_clock(now)
    }
}
