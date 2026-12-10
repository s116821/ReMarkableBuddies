//! Real selected Workflow source route. Historical pixels confer no output lease.
#[cfg(test)]
use super::resident_runtime::ReadOnlyAdmission;
use super::{
    resident_request::{FailureKind, RequestFailure},
    resident_runtime::{ReadOnlyRequest as Request, ResidentRuntime},
    resident_supervisor::{
        health::ServiceHealth,
        recovery::activation::{InstalledReaderSelection, Session},
    },
};
use crate::{
    conversation::ResidentSourceCapture,
    device::request_input::{InputProgress, ReleasedReaderInput, RequestInput, ResidentGesture},
    storage::Store,
};
use anyhow::{ensure, Context, Result};
use remarkable_open_sdk::{
    native_adapter::{Reply, RuntimeIdentity},
    OperationId, Uuid,
};
use std::{
    sync::Arc,
    time::{Duration, Instant},
};

pub(super) const ACQUISITION: Duration = Duration::from_secs(90);
fn operation() -> OperationId {
    OperationId(Uuid::parse(&uuid::Uuid::new_v4().to_string()).expect("OS UUID"))
}
fn before(deadline: Instant) -> Result<()> {
    super::resident_request::before(deadline, "resident source acquisition expired")
}
fn admitted_progress(deadline: Instant, progress: impl FnOnce() -> Result<()>) -> Result<()> {
    before(deadline)?;
    progress()?;
    before(deadline)
}

trait SourceSession {
    fn pulse(&mut self, health: &mut ServiceHealth) -> Result<()>;
    fn delivery(
        &mut self,
        health: &mut ServiceHealth,
        input: &mut RequestInput,
        deadline: Instant,
    ) -> std::result::Result<(), RequestFailure>;
    fn runtime(&self) -> &ResidentRuntime;
    fn identity(&self) -> RuntimeIdentity {
        self.runtime().identity().clone()
    }
    #[cfg(all(
        feature = "development-resident-bootstrap",
        feature = "development-input-diagnostics"
    ))]
    fn take_writer_request(
        &self,
        _document: crate::storage::Uuid,
        _page: crate::storage::Uuid,
    ) -> Result<Option<crate::writer::Request>> {
        Ok(None)
    }
    fn reconnect(
        &mut self,
        health: &mut ServiceHealth,
        input: &mut RequestInput,
        deadline: Instant,
    ) -> std::result::Result<(), RequestFailure>;
    fn request(
        &mut self,
        health: &mut ServiceHealth,
        input: &mut RequestInput,
        operation: OperationId,
        request: Request,
        deadline: Instant,
    ) -> std::result::Result<Reply, RequestFailure>;
    fn insert(
        &mut self,
        _health: &mut ServiceHealth,
        _input: &mut RequestInput,
        _conversation: crate::storage::Uuid,
        _operation: OperationId,
        _insertion: remarkable_open_sdk::native_adapter::InsertAfter,
        _deadline: Instant,
    ) -> std::result::Result<Reply, RequestFailure> {
        Err(RequestFailure {
            kind: FailureKind::Refused,
            lost: remarkable_open_sdk::native_adapter::LostRequest::NoPendingMutation,
            error: anyhow::anyhow!("resident insertion backend unavailable"),
        })
    }
    fn finish(&mut self);
    #[cfg(test)]
    fn companion_pid(&self) -> Option<u32> {
        None
    }
}
impl SourceSession for Session {
    fn pulse(&mut self, health: &mut ServiceHealth) -> Result<()> {
        self.source_pulse(health)
    }
    fn delivery(
        &mut self,
        health: &mut ServiceHealth,
        input: &mut RequestInput,
        deadline: Instant,
    ) -> std::result::Result<(), RequestFailure> {
        self.source_delivery(health, input, deadline)
    }
    fn runtime(&self) -> &ResidentRuntime {
        self.source_runtime()
    }
    #[cfg(all(
        feature = "development-resident-bootstrap",
        feature = "development-input-diagnostics"
    ))]
    fn take_writer_request(
        &self,
        document: crate::storage::Uuid,
        page: crate::storage::Uuid,
    ) -> Result<Option<crate::writer::Request>> {
        Session::take_writer_request(self, document, page)
    }
    fn reconnect(
        &mut self,
        health: &mut ServiceHealth,
        input: &mut RequestInput,
        deadline: Instant,
    ) -> std::result::Result<(), RequestFailure> {
        Session::source_reconnect(self, health, input, deadline)
    }
    fn request(
        &mut self,
        health: &mut ServiceHealth,
        input: &mut RequestInput,
        operation: OperationId,
        request: Request,
        deadline: Instant,
    ) -> std::result::Result<Reply, RequestFailure> {
        Session::source_request(self, health, input, operation, request, deadline)
    }
    fn insert(
        &mut self,
        health: &mut ServiceHealth,
        input: &mut RequestInput,
        conversation: crate::storage::Uuid,
        operation: OperationId,
        insertion: remarkable_open_sdk::native_adapter::InsertAfter,
        deadline: Instant,
    ) -> std::result::Result<Reply, RequestFailure> {
        self.source_insert(health, input, conversation, operation, insertion, deadline)
    }
    fn finish(&mut self) {
        self.finish_source_request();
    }
}
trait Factory {
    fn activate(
        &mut self,
        selection: &InstalledReaderSelection,
        store: Arc<Store>,
        health: &mut ServiceHealth,
        input: &mut RequestInput,
        deadline: Instant,
    ) -> Result<Box<dyn SourceSession>>;
}
struct InstalledFactory;
impl Factory for InstalledFactory {
    fn activate(
        &mut self,
        selection: &InstalledReaderSelection,
        store: Arc<Store>,
        health: &mut ServiceHealth,
        input: &mut RequestInput,
        deadline: Instant,
    ) -> Result<Box<dyn SourceSession>> {
        selection.current(deadline)?;
        Ok(Box::new(Session::activate_selected_until(
            store,
            health,
            input,
            deadline,
            Some(selection),
        )?))
    }
}

#[derive(Clone)]
struct PlacedOutput {
    target: remarkable_open_sdk::native_adapter::ReaderFacts,
    runtime: RuntimeIdentity,
    newly_created: bool,
}

struct OpenedReaderPage {
    placement: PlacedOutput,
    binding: crate::conversation::HistoricalPageAssociation,
}

pub(super) struct ResidentSourceOwner {
    selection: InstalledReaderSelection,
    store: Arc<Store>,
    factory: Box<dyn Factory>,
    session: Option<Box<dyn SourceSession>>,
    input: Option<RequestInput>,
    gesture: Option<ResidentGesture>,
    deadline: Option<Instant>,
    reconnect: bool,
    canceled: bool,
    fatal: bool,
    captured_source: Option<remarkable_open_sdk::native_adapter::ReaderFacts>,
    #[cfg(feature = "installed-resident-output")]
    opened_reader: Option<OpenedReaderPage>,
    #[cfg(all(
        feature = "development-resident-bootstrap",
        feature = "development-input-diagnostics"
    ))]
    development_diagnostics: Option<std::path::PathBuf>,
}
impl ResidentSourceOwner {
    pub(super) fn new(selection: InstalledReaderSelection, store: Arc<Store>) -> Self {
        Self {
            selection,
            store,
            factory: Box::new(InstalledFactory),
            session: None,
            input: None,
            gesture: None,
            deadline: None,
            reconnect: false,
            canceled: false,
            fatal: false,
            captured_source: None,
            #[cfg(feature = "installed-resident-output")]
            opened_reader: None,
            #[cfg(all(
                feature = "development-resident-bootstrap",
                feature = "development-input-diagnostics"
            ))]
            development_diagnostics: None,
        }
    }
    #[cfg(all(
        feature = "development-resident-bootstrap",
        feature = "development-input-diagnostics"
    ))]
    pub(super) fn require_development_output(&mut self, path: &std::path::Path) -> Result<()> {
        self.selection
            .require_development_output(path, Instant::now() + Duration::from_secs(10))?;
        self.development_diagnostics = Some(
            path.parent()
                .context("development plan parent")?
                .to_path_buf(),
        );
        Ok(())
    }

    #[cfg(all(
        feature = "development-resident-bootstrap",
        feature = "development-input-diagnostics"
    ))]
    pub(super) fn installed_output(
        &self,
    ) -> Result<Option<super::resident_supervisor::recovery::activation::InstalledOutput>> {
        self.selection
            .output(Instant::now() + Duration::from_secs(10))
    }

    #[cfg(all(
        feature = "development-resident-bootstrap",
        feature = "development-input-diagnostics"
    ))]
    pub(super) fn activate_at_ordinary_startup(
        &mut self,
        corner: crate::device::touch::TriggerCorner,
        health: &mut ServiceHealth,
    ) -> Result<()> {
        ensure!(
            !self.fatal && self.session.is_none() && self.input.is_none(),
            "resident startup activation requires an unused owner"
        );
        let mut session = Session::activate_ordinary_startup(
            self.store.clone(),
            health,
            &self.selection,
            || RequestInput::new(corner.clone(), None),
        )?;
        session.finish_source_request();
        self.session = Some(Box::new(session));
        self.reconnect = true;
        log::info!("Resident Reader activated before the first request");
        Ok(())
    }

    #[cfg(all(
        feature = "development-resident-bootstrap",
        feature = "development-input-diagnostics"
    ))]
    pub(super) fn activate_at_startup(
        &mut self,
        corner: crate::device::touch::TriggerCorner,
        health: &mut ServiceHealth,
    ) -> Result<()> {
        ensure!(
            !self.fatal && self.session.is_none() && self.input.is_none(),
            "resident startup activation requires an unused owner"
        );
        // Startup observes quiet input without creating a released Reader request.
        let mut input = RequestInput::new(corner, None)?;
        input.require_quiet()?;
        let mut session = self.factory.activate(
            &self.selection,
            self.store.clone(),
            health,
            &mut input,
            Instant::now() + ACQUISITION,
        )?;
        session.finish();
        self.session = Some(session);
        self.reconnect = true;
        log::info!("Resident Reader activated before the first request");
        Ok(())
    }
    pub(super) fn fail_idle(&mut self, health: &ServiceHealth) {
        self.fatal = true;
        health.poison();
    }
    pub(super) fn fatal(&self) -> bool {
        self.fatal
    }
    pub(super) fn canceled(&self) -> bool {
        self.canceled
    }
    pub(super) fn blank_start_requested(&self) -> bool {
        self.gesture == Some(ResidentGesture::BlankStart)
    }

    #[cfg(feature = "installed-resident-output")]
    pub(super) fn installed_output_selected(&self) -> bool {
        self.selection.has_installed_output()
    }

    /// An unbound final page has no successor to reuse. The original
    /// operation can block insertion even when it belongs to another notebook.
    #[cfg(feature = "installed-resident-output")]
    pub(super) fn blocked_unbound_insertion(&self) -> Option<OperationId> {
        let source = self.captured_source.as_ref()?;
        if self.installed_output_selected() && source.order().last() == Some(&source.page().page) {
            return self.session.as_ref()?.runtime().unresolved_operation();
        }
        None
    }

    #[cfg(all(
        feature = "development-resident-bootstrap",
        feature = "development-input-diagnostics"
    ))]
    pub(super) fn take_installed_writer(
        &self,
        capture: &ResidentSourceCapture,
    ) -> Result<Option<super::resident_output::SelectedConversationRequest>> {
        if self.gesture != Some(ResidentGesture::Reader) || !self.selection.has_installed_output() {
            return Ok(None);
        }
        let session = self
            .session
            .as_ref()
            .context("resident Writer session absent")?;
        Ok(session
            .take_writer_request(capture.document(), capture.page())?
            .map(
                |request| super::resident_output::SelectedConversationRequest::WriterRefinement {
                    request,
                    require_current_draft: true,
                },
            ))
    }
    pub(super) fn begin(
        &mut self,
        released: ReleasedReaderInput,
        health: &mut ServiceHealth,
    ) -> Result<()> {
        ensure!(
            !self.fatal && self.input.is_none(),
            "Resident source request cannot restart"
        );
        self.deadline = Some(released.released_at + ACQUISITION);
        self.input = Some(released.input);
        self.gesture = Some(released.gesture);
        self.canceled = false;
        self.captured_source = None;
        self.progress(health)?;
        let deadline = self.deadline.unwrap();
        before(deadline)?;
        let input = self.input.as_mut().unwrap();
        if self.session.is_none() {
            match self.factory.activate(
                &self.selection,
                self.store.clone(),
                health,
                input,
                deadline,
            ) {
                Ok(session) => self.session = Some(session),
                Err(error) => {
                    self.fatal = true;
                    return Err(error);
                }
            }
        } else if self.reconnect {
            let end = deadline.min(Instant::now() + Duration::from_secs(30));
            let result = self.session.as_mut().unwrap().reconnect(health, input, end);
            if let Err(error) = result {
                return self.failure(health, error);
            }
            self.reconnect = false;
        }
        before(deadline)?;
        self.progress(health)
    }
    fn failure<T>(&mut self, health: &ServiceHealth, error: RequestFailure) -> Result<T> {
        self.canceled |= error.kind == FailureKind::Canceled;
        self.fatal |= error.kind == FailureKind::Integrity;
        if self.fatal {
            health.poison();
        }
        self.reconnect = true;
        Err(anyhow::Error::new(error))
    }
    pub(super) fn progress(&mut self, health: &mut ServiceHealth) -> Result<()> {
        ensure!(!self.fatal, "Resident source integrity lost");
        if let Err(error) = health.progress() {
            self.fatal = true;
            return Err(error);
        }
        if let Some(session) = &mut self.session {
            if let Err(error) = session.pulse(health) {
                self.fatal = true;
                health.poison();
                return Err(error);
            }
        }
        if let Some(input) = &mut self.input {
            match input.poll() {
                Ok(InputProgress::Quiet) => {}
                Ok(InputProgress::Canceled) => self.canceled = true,
                Err(error) => {
                    self.fatal = true;
                    health.poison();
                    return Err(error);
                }
            }
        }
        ensure!(!self.canceled, "Resident source request canceled");
        Ok(())
    }
    pub(super) fn acquisition_current(&mut self, health: &mut ServiceHealth) -> Result<()> {
        let deadline = self
            .deadline
            .context("Resident source requires a released gesture")?;
        admitted_progress(deadline, || self.progress(health))
    }
    pub(super) fn acquire(&mut self, health: &mut ServiceHealth) -> Result<ResidentSourceCapture> {
        self.acquisition_current(health)?;
        let deadline = self.deadline.unwrap();
        let observation = operation();
        let capture = operation();
        let session = self.session.as_mut().context("Resident Session absent")?;
        let runtime = session.identity();
        let input = self.input.as_mut().unwrap();
        let observed = session.request(
            health,
            input,
            observation,
            Request::Observe,
            deadline.min(Instant::now() + Duration::from_secs(10)),
        );
        let facts = match observed {
            Ok(Reply::Observed(facts)) => facts,
            Ok(other) => {
                #[cfg(all(
                    feature = "development-resident-bootstrap",
                    feature = "development-input-diagnostics"
                ))]
                if let Some(directory) = &self.development_diagnostics {
                    // Explicit installed development profile only. A visual sample
                    // permits fixture setup inspection, never page authority.
                    let visual = session.request(
                        health,
                        input,
                        operation(),
                        Request::CaptureVisual,
                        deadline.min(Instant::now() + Duration::from_secs(10)),
                    );
                    if let Ok(Reply::VisualCaptured(image)) = visual {
                        use std::{io::Write, os::unix::fs::OpenOptionsExt};
                        let path = directory.join(format!("setup-{}.png", uuid::Uuid::new_v4()));
                        let mut file = std::fs::OpenOptions::new()
                            .write(true)
                            .create_new(true)
                            .mode(0o600)
                            .open(&path)?;
                        file.write_all(image.png())?;
                        file.sync_all()?;
                        log::info!(
                            "Development setup image: {} sha256={}",
                            path.display(),
                            crate::storage::digest(image.png())
                        );
                    }
                }
                session.finish();
                self.reconnect = true;
                anyhow::bail!("Resident source observation refused: {other:?}")
            }
            Err(error) => {
                session.finish();
                return self.failure(health, error);
            }
        };
        before(deadline)?;
        let reply = session.request(
            health,
            input,
            capture,
            Request::CaptureSource(facts.clone()),
            deadline.min(Instant::now() + Duration::from_secs(10)),
        );
        // End only this socket/request. Native Session/child remains owned.
        session.finish();
        self.reconnect = true;
        let historical = match reply {
            Ok(Reply::Captured(value)) => value,
            Ok(other) => anyhow::bail!("Resident source capture refused: {other:?}"),
            Err(error) => return self.failure(health, error),
        };
        self.acquisition_current(health)?;
        self.captured_source = Some(facts.clone());
        // Retain only information actually supplied/validated by this route.
        match ResidentSourceCapture::from_session(&runtime, observation, capture, facts, historical)
        {
            Ok(value) => Ok(value),
            Err(error) => {
                self.fatal = true;
                Err(error)
            }
        }
    }
    pub(super) fn deliver(&mut self, health: &mut ServiceHealth) -> Result<()> {
        self.acquisition_current(health)?;
        let deadline = self.deadline.unwrap();
        let result = self
            .session
            .as_mut()
            .context("Resident Session absent at delivery")?
            .delivery(
                health,
                self.input
                    .as_mut()
                    .context("Resident input absent at delivery")?,
                deadline,
            );
        if let Err(error) = result {
            return self.failure(health, error);
        }
        #[cfg(feature = "installed-resident-output")]
        if let Some(opened) = &self.opened_reader {
            let target = opened.placement.target.clone();
            let observed = self.output_observe(health, deadline)?;
            super::resident_output::exact(&observed, &target)?;
        }
        self.acquisition_current(health)?;
        self.deadline = None;
        Ok(())
    }
    pub(super) fn finish(&mut self, health: &mut ServiceHealth) -> Result<()> {
        let result = self.progress(health);
        if let Some(session) = &mut self.session {
            session.finish();
            self.reconnect = true;
        }
        self.input = None;
        self.gesture = None;
        self.deadline = None;
        self.captured_source = None;
        #[cfg(feature = "installed-resident-output")]
        {
            self.opened_reader = None;
        }
        self.canceled = false;
        // The old guard is gone, never renewed. Cancellation stayed sticky
        // throughout its request; only a distinct release can begin another.
        result
    }
}

fn unsettled_output_insertion(
    ledger: &crate::conversation::Ledger,
    facts: &remarkable_open_sdk::native_adapter::ReaderFacts,
    conversation: crate::storage::Uuid,
    reader_boot: Option<Uuid>,
) -> Result<Option<Uuid>> {
    use crate::conversation::HistoricalPageAssociationInspection::HistoricalCandidate;
    use crate::storage::Uuid as StoredUuid;

    let page = facts.page();
    let document = StoredUuid::from_bytes(*page.document.as_bytes());
    for attempt in super::resident_client::attempts(ledger.store())? {
        let Some(insertion) = attempt.possible_insertion() else {
            continue;
        };
        let source = insertion.source.page();
        if source.document != page.document
            || (source.page != page.page && insertion.target != page.page)
        {
            continue;
        }
        // A terminated boot cannot complete its old request against this live order.
        // Preserve the historical receipt and apply this evidence only to independent Reader output.
        if attempt.conversation != conversation
            && matches!(attempt.reply, Some(Reply::Indeterminate))
            && reader_boot.is_some_and(|boot| boot != attempt.request.frame().scope.runtime.boot)
            && facts == &insertion.source
            && !facts.order().contains(&insertion.target)
        {
            continue;
        }
        // A request can select a new conversation after an interrupted binding.
        // The historical target must already be bound and still next to its source.
        let adjacent = facts
            .order()
            .windows(2)
            .any(|pair| pair == [source.page, insertion.target]);
        if !adjacent || !matches!(attempt.reply, Some(Reply::InsertionObserved { .. })) {
            return Ok(Some(insertion.target));
        }
        let target = StoredUuid::from_bytes(*insertion.target.as_bytes());
        let binding = ledger.inspect_page_association(attempt.conversation, document, target)?;
        if !matches!(binding, HistoricalCandidate(association)
            if association.receipt().source.document == document
                && association.receipt().source.page.as_bytes() == source.page.as_bytes())
        {
            return Ok(Some(insertion.target));
        }
    }
    Ok(None)
}

impl ResidentSourceOwner {
    fn output_observe(
        &mut self,
        health: &mut ServiceHealth,
        end: Instant,
    ) -> Result<remarkable_open_sdk::native_adapter::ReaderFacts> {
        admitted_progress(end, || self.progress(health))?;
        let result = self
            .session
            .as_mut()
            .context("resident output Session absent")?
            .request(
                health,
                self.input
                    .as_mut()
                    .context("resident output guard absent")?,
                operation(),
                Request::Observe,
                end.min(Instant::now() + Duration::from_secs(10)),
            );
        match result {
            Ok(Reply::Observed(facts)) => {
                admitted_progress(end, || self.progress(health))?;
                Ok(facts)
            }
            Ok(reply) => anyhow::bail!("resident output observation refused: {reply:?}"),
            Err(error) => self.failure(health, error),
        }
    }
    fn output_capture(
        &mut self,
        health: &mut ServiceHealth,
        expected: &remarkable_open_sdk::native_adapter::ReaderFacts,
        end: Instant,
    ) -> Result<remarkable_open_sdk::native_adapter::HistoricalCapture> {
        let result = self
            .session
            .as_mut()
            .context("resident output Session absent")?
            .request(
                health,
                self.input
                    .as_mut()
                    .context("resident output guard absent")?,
                operation(),
                Request::CaptureSource(expected.clone()),
                end.min(Instant::now() + Duration::from_secs(10)),
            );
        let image = match result {
            Ok(Reply::Captured(image)) => image,
            Ok(other) => anyhow::bail!("resident target capture refused: {other:?}"),
            Err(error) => return self.failure(health, error),
        };
        ensure!(
            image.before() == expected && image.after() == expected,
            "target capture changed source/order"
        );
        admitted_progress(end, || self.progress(health))?;
        Ok(image)
    }
    #[allow(clippy::too_many_arguments)]
    fn output_role(
        &mut self,
        health: &mut ServiceHealth,
        backend: &mut dyn super::resident_output::ResidentOutputBackend,
        ledger: &crate::conversation::Ledger,
        conversation: crate::storage::Uuid,
        expected: &remarkable_open_sdk::native_adapter::ReaderFacts,
        blank_start_source: bool,
        retained: Option<&remarkable_open_sdk::native_adapter::HistoricalCapture>,
        end: Instant,
    ) -> Result<super::resident_output::PageUse> {
        let runtime = self.session.as_ref().unwrap().identity();
        let fresh;
        let image = if let Some(image) = retained {
            ensure!(
                image.before() == expected && image.after() == expected,
                "retained source capture does not match the current placement source"
            );
            image
        } else {
            fresh = self.output_capture(health, expected, end)?;
            &fresh
        };
        backend.classify(
            ledger,
            conversation,
            &runtime,
            expected,
            image,
            blank_start_source,
            end,
            &mut || admitted_progress(end, || self.progress(health)),
        )
    }
    fn output_navigate(
        &mut self,
        health: &mut ServiceHealth,
        backend: &mut dyn super::resident_output::ResidentOutputBackend,
        direction: remarkable_open_sdk::navigation::LogicalDirection,
        end: Instant,
        before_effect: &mut dyn FnMut() -> Result<()>,
    ) -> Result<()> {
        admitted_progress(end, || self.progress(health))?;
        before_effect()?;
        admitted_progress(end, || self.progress(health))?;
        let runtime = self.session.as_ref().unwrap().identity();
        let old = self
            .input
            .take()
            .context("resident navigation guard absent")?;
        let result = backend.navigate(old, direction, &runtime, end, &mut || {
            admitted_progress(end, || self.progress(health))
        });
        match result {
            Ok(input) => self.input = Some(input),
            Err(error) => {
                self.fatal = true;
                health.poison();
                return Err(error);
            }
        }
        admitted_progress(end, || self.progress(health))
    }
    #[allow(clippy::too_many_arguments)]
    fn place_output(
        &mut self,
        health: &mut ServiceHealth,
        backend: &mut dyn super::resident_output::ResidentOutputBackend,
        ledger: &crate::conversation::Ledger,
        conversation: crate::storage::Uuid,
        association: Option<&crate::conversation::HistoricalPageAssociation>,
        reader_output: bool,
        retained: Option<&remarkable_open_sdk::native_adapter::HistoricalCapture>,
        before_effect: &mut dyn FnMut() -> Result<()>,
        end: Instant,
    ) -> Result<Result<PlacedOutput, super::resident_output::ResidentOutputOutcome>> {
        use super::resident_output::{exact, PageUse, ResidentOutputOutcome as Outcome};
        use remarkable_open_sdk::{
            native_adapter::{InsertAfter, ReaderFacts},
            navigation::LogicalDirection,
            PageKey,
        };
        self.selection.current(end)?;
        admitted_progress(end, || self.progress(health))?;
        let original = self
            .captured_source
            .clone()
            .context("no resident source for output")?;
        let runtime = self
            .session
            .as_ref()
            .context("resident output Session absent")?
            .identity();
        backend.admit(&runtime, association, end)?;
        #[cfg(feature = "development-resident-bootstrap")]
        if let Some(keyboard) = backend.owned_keyboard()? {
            self.input
                .as_mut()
                .context("resident output guard absent")?
                .bind_owned_keyboard(&keyboard)?;
        }

        admitted_progress(end, || self.progress(health))?;
        if self.reconnect {
            let reconnect_end = end.min(Instant::now() + Duration::from_secs(30));
            let result = self.session.as_mut().unwrap().reconnect(
                health,
                self.input
                    .as_mut()
                    .context("resident output guard absent")?,
                reconnect_end,
            );
            if let Err(error) = result {
                return self.failure(health, error);
            }
            self.reconnect = false;
        }
        let fresh = self.output_observe(health, end)?;
        exact(&fresh, &original)?;
        let reader_boot = reader_output.then_some(runtime.boot);
        if let Some(target) = unsettled_output_insertion(ledger, &fresh, conversation, reader_boot)?
        {
            log::info!("Resident output requires reconciliation for historical insertion {target}");
            return Ok(Err(Outcome::Unresolved));
        }
        let association_current = || -> Result<bool> {
            let Some(expected) = association else {
                return Ok(true);
            };
            let receipt = expected.receipt();
            Ok(matches!(
                ledger.inspect_page_association(conversation, receipt.observed_document, receipt.observed_page)?,
                crate::conversation::HistoricalPageAssociationInspection::HistoricalCandidate(current)
                    if current.binding_revision() == expected.binding_revision()
            ))
        };
        if !association_current()? {
            return Ok(Err(Outcome::Unresolved));
        }
        let blank_start_source = self.blank_start_requested();
        let current = self.output_role(
            health,
            backend,
            ledger,
            conversation,
            &original,
            blank_start_source,
            retained,
            end,
        )?;
        let mut newly_created = false;
        let target = if current == PageUse::RelevantBuddy {
            original.clone() // current-first reuse: do not inspect a successor
        } else {
            if current != PageUse::ConfirmedNonBuddy {
                return Ok(Err(Outcome::Unresolved));
            }
            let source_index = original
                .order()
                .iter()
                .position(|id| *id == original.page().page)
                .unwrap();
            let mut reuse = None;
            if let Some(next) = original.order().get(source_index + 1).copied() {
                self.output_navigate(health, backend, LogicalDirection::Next, end, before_effect)?;
                let expected = ReaderFacts::new(
                    PageKey {
                        document: original.page().document,
                        page: next,
                    },
                    original.order().to_vec(),
                )
                .map_err(|error| anyhow::anyhow!("target facts: {error:?}"))?;
                let observed = self.output_observe(health, end)?;
                exact(&observed, &expected)?;
                let role = self.output_role(
                    health,
                    backend,
                    ledger,
                    conversation,
                    &expected,
                    false,
                    None,
                    end,
                )?;
                if role == PageUse::RelevantBuddy {
                    reuse = Some(expected);
                } else {
                    // The inspected neighbor may be unrelated or unresolved.
                    // Restore the original only from the exact observed neighbor.
                    let observed = self.output_observe(health, end)?;
                    exact(&observed, &expected)?;
                    self.output_navigate(
                        health,
                        backend,
                        LogicalDirection::Previous,
                        end,
                        before_effect,
                    )?;
                    let observed = self.output_observe(health, end)?;
                    exact(&observed, &original)?;
                    if role != PageUse::ConfirmedNonBuddy || association.is_some() {
                        log::info!(
                            "Resident output refused after restoring source {}",
                            original.page().page
                        );
                        return Ok(Err(Outcome::Unresolved));
                    }
                }
            }
            if let Some(existing) = reuse {
                existing
            } else {
                if association.is_some() {
                    return Ok(Err(Outcome::Unresolved));
                }
                ensure!(original.order().len() <= 16, "native insertion order bound");
                let observed = self.output_observe(health, end)?;
                exact(&observed, &original)?;
                let target = Uuid::parse(&uuid::Uuid::new_v4().to_string()).expect("OS UUID");
                let insertion = InsertAfter {
                    source: original.clone(),
                    target,
                };
                let after_order = insertion.expected_after_order();
                // Existing resident_client persists canonical intent and uncertainty
                // before dispatch; a refusal/error never dispatches a replacement.
                before_effect()?;
                let result = self.session.as_mut().unwrap().insert(
                    health,
                    self.input.as_mut().unwrap(),
                    conversation,
                    operation(),
                    insertion,
                    end.min(Instant::now() + Duration::from_secs(30)),
                );
                match result {
                    Ok(Reply::InsertionObserved {
                        target: actual,
                        after_order: order,
                    }) => {
                        ensure!(actual==PageKey{document:original.page().document,page:target} && order==after_order,
                            "insertion result does not match original source/allocated target/order");
                        log::info!("Resident insertion observed on {target}");
                    }
                    Ok(Reply::Rejected(reason)) => {
                        log::info!("Resident page insertion refused: {reason:?}");
                        return Ok(Err(Outcome::InsertionRefused));
                    }
                    Ok(other) => {
                        anyhow::bail!("resident insertion unresolved; no retry: {other:?}")
                    }
                    Err(error) => return self.failure(health, error),
                }
                newly_created = true;
                let expected = ReaderFacts::new(
                    PageKey {
                        document: original.page().document,
                        page: target,
                    },
                    after_order.clone(),
                )
                .map_err(|error| anyhow::anyhow!("inserted target facts: {error:?}"))?;
                let observed = self.output_observe(health, end)?;
                if observed != expected {
                    let source_after =
                        ReaderFacts::new(original.page(), after_order).map_err(|error| {
                            anyhow::anyhow!("source facts after insertion: {error:?}")
                        })?;
                    exact(&observed, &source_after)?;
                    self.output_navigate(
                        health,
                        backend,
                        LogicalDirection::Next,
                        end,
                        before_effect,
                    )?;
                    let observed = self.output_observe(health, end)?;
                    exact(&observed, &expected)?;
                }
                expected
            }
        };
        if let Some(expected) = association {
            if expected.receipt().observed_page.as_bytes() != target.page().page.as_bytes()
                || !association_current()?
            {
                return Ok(Err(Outcome::Unresolved));
            }
        }
        Ok(Ok(PlacedOutput {
            target,
            runtime,
            newly_created,
        }))
    }

    #[cfg(feature = "installed-resident-output")]
    pub(super) fn open_reader_page(
        &mut self,
        health: &mut ServiceHealth,
        backend: &mut dyn super::resident_output::ResidentOutputBackend,
        ledger: &crate::conversation::Ledger,
        conversation: crate::storage::Uuid,
        association: Option<&crate::conversation::HistoricalPageAssociation>,
        retained: &remarkable_open_sdk::native_adapter::HistoricalCapture,
    ) -> Result<crate::conversation::HistoricalPageAssociation> {
        use crate::conversation::HistoricalPageAssociationInspection::HistoricalCandidate;

        ensure!(self.opened_reader.is_none(), "Reader page already opened");
        self.acquisition_current(health)?;
        let end = self.deadline.context("Reader acquisition absent")?;
        let placement = self
            .place_output(
                health,
                backend,
                ledger,
                conversation,
                association,
                true,
                Some(retained),
                &mut || Ok(()),
                end,
            )?
            .map_err(|outcome| anyhow::anyhow!("Reader page opening: {outcome:?}"))?;
        if placement.newly_created {
            backend.bind_opened_page(ledger, conversation, &placement.target)?;
        }
        let document =
            crate::storage::Uuid::from_bytes(*placement.target.page().document.as_bytes());
        let page = crate::storage::Uuid::from_bytes(*placement.target.page().page.as_bytes());
        let HistoricalCandidate(binding) =
            ledger.inspect_page_association(conversation, document, page)?
        else {
            anyhow::bail!("opened Reader page binding unavailable");
        };
        self.acquisition_current(health)?;
        self.opened_reader = Some(OpenedReaderPage {
            placement,
            binding: (*binding).clone(),
        });
        Ok(*binding)
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn render_answer(
        &mut self,
        health: &mut ServiceHealth,
        backend: &mut dyn super::resident_output::ResidentOutputBackend,
        ledger: &crate::conversation::Ledger,
        conversation: crate::storage::Uuid,
        text: super::resident_output::ResidentOutputText<'_>,
        association: Option<&crate::conversation::HistoricalPageAssociation>,
        before_effect: &mut dyn FnMut() -> Result<()>,
    ) -> Result<super::resident_output::ResidentOutputOutcome> {
        use super::resident_output::{exact, ResidentOutputOutcome as Outcome, ResidentOutputText};
        let placement_started = Instant::now();
        let end = placement_started + Duration::from_secs(90);
        let feedback = matches!(text, ResidentOutputText::ReaderFeedback { .. });
        let reader_output = feedback || matches!(text, ResidentOutputText::Reader { .. });
        #[cfg(feature = "installed-resident-output")]
        let saved = self.opened_reader.as_ref().filter(|_| reader_output);
        #[cfg(not(feature = "installed-resident-output"))]
        let saved: Option<&OpenedReaderPage> = None;
        if feedback && saved.is_none() {
            return Ok(Outcome::Unavailable);
        }
        let opened_binding = saved.map(|opened| opened.binding.clone());
        let opened_answer = opened_binding.is_some() && !feedback;
        let PlacedOutput {
            target,
            runtime,
            newly_created,
        } = if let Some(opened) = saved {
            ensure!(
                opened.binding.receipt().conversation == conversation,
                "Reader conversation changed"
            );
            opened.placement.clone()
        } else {
            match self.place_output(
                health,
                backend,
                ledger,
                conversation,
                association,
                reader_output,
                None,
                before_effect,
                end,
            )? {
                Ok(placed) => placed,
                Err(outcome) => return Ok(outcome),
            }
        };
        if text.is_empty() && !newly_created {
            return Ok(Outcome::ReusedWithoutWrite);
        }
        let target_ready = Instant::now();
        // Fresh full service/broker admission plus a second exact Observe before
        // requesting a live render lease. Historical Insert/PNG are not that lease.
        let delivery =
            self.session
                .as_mut()
                .unwrap()
                .delivery(health, self.input.as_mut().unwrap(), end);
        if let Err(error) = delivery {
            return self.failure(health, error);
        }
        let observed = self.output_observe(health, end)?;
        exact(&observed, &target)?;
        if !opened_answer {
            before_effect()?;
        }
        admitted_progress(end, || self.progress(health))?;
        let mut renderer = backend.renderer(
            ledger,
            conversation,
            &runtime,
            &target,
            newly_created,
            end,
            &mut || admitted_progress(end, || self.progress(health)),
        )?;
        admitted_progress(end, || self.progress(health))?;
        // Non-cloneable scoped lease borrows the REAL retained owner and guard.
        // Every lower effect takes full admission + fresh native Observe before
        // contact and checks owned input/runtime/deadline throughout and after.
        let final_admission = self.session.as_mut().unwrap().delivery(
            health,
            self.input.as_mut().context("target input absent")?,
            end,
        );
        if let Err(error) = final_admission {
            return self.failure(health, error);
        }
        let final_target = self.output_observe(health, end)?;
        exact(&final_target, &target)?;
        if let Some(binding) = &opened_binding {
            use crate::conversation::HistoricalPageAssociationInspection::HistoricalCandidate;
            let receipt = binding.receipt();
            ensure!(
                matches!(
                    ledger.inspect_page_association(conversation, receipt.observed_document, receipt.observed_page)?,
                    HistoricalCandidate(current) if current.binding_revision() == binding.binding_revision()
                ),
                "opened Reader binding changed"
            );
        }
        admitted_progress(end, || self.progress(health))?;
        let mut lease = DevelopmentTargetLease {
            owner: self,
            health,
            target,
            runtime,
            end,
            steps: 0,
            before_first_input: opened_answer.then_some(before_effect),
        };
        let render_started = Instant::now();
        renderer.render_output(text, &mut lease)?;
        let render_finished = Instant::now();
        log::info!(
            "Resident page text input finished: placement_ms={} render_setup_ms={} text_input_ms={}",
            target_ready.duration_since(placement_started).as_millis(),
            render_started.duration_since(target_ready).as_millis(),
            render_finished.duration_since(render_started).as_millis(),
        );
        lease.current()?;
        let rendered_target = lease.target.clone();
        let rendered_runtime = lease.runtime.clone();
        drop(lease);
        drop(renderer);
        let rendered = self.output_capture(health, &rendered_target, end)?;
        backend.record_rendered(&rendered_runtime, &rendered_target, &rendered)?;
        log::info!(
            "Resident answer submitted; persistence remains unverified; post_render_ms={}",
            render_finished.elapsed().as_millis(),
        );
        Ok(Outcome::SubmittedUnverified)
    }
}

/// Explicit development authority, NOT SDK PageObservation or durable permission.
/// No public constructor, Clone, serialization or saved-fact conversion exists.
/// The owner can mint it only after its real full boundary and fresh target Observe.
pub struct DevelopmentTargetLease<'a> {
    owner: &'a mut ResidentSourceOwner,
    health: &'a mut ServiceHealth,
    target: remarkable_open_sdk::native_adapter::ReaderFacts,
    runtime: RuntimeIdentity,
    end: Instant,
    steps: usize,
    before_first_input: Option<&'a mut dyn FnMut() -> Result<()>>,
}
impl DevelopmentTargetLease<'_> {
    pub fn current(&mut self) -> Result<()> {
        ensure!(
            self.owner
                .session
                .as_ref()
                .context("target Session absent")?
                .identity()
                == self.runtime,
            "target runtime changed"
        );
        admitted_progress(self.end, || self.owner.progress(self.health))
    }
    /// At most512 semantic lower effects in ONE original90s operation; a failed
    /// step remains consumed and no replacement/retry token can be issued.
    pub fn step(
        &mut self,
        action: impl FnOnce(&mut dyn FnMut() -> Result<()>) -> Result<()>,
    ) -> Result<()> {
        ensure!(self.steps < 512, "development render step bound");
        // An already-open answer can fail formatting before any input. Record the
        // pending write only when the renderer actually asks for its first step.
        if let Some(before_input) = self.before_first_input.as_mut() {
            before_input()?;
            self.before_first_input = None;
        }
        self.current()?;
        let result = self.owner.session.as_mut().unwrap().delivery(
            self.health,
            self.owner.input.as_mut().context("target input absent")?,
            self.end,
        );
        if let Err(error) = result {
            return self.owner.failure(self.health, error);
        }
        let observed = self.owner.output_observe(self.health, self.end)?;
        super::resident_output::exact(&observed, &self.target)?;
        self.current()?;
        self.steps += 1;
        let result = action(&mut || self.current());
        let closing = self.current();
        match (result, closing) {
            (Err(primary), Err(closing)) => {
                Err(primary.context(format!("target closing check: {closing:#}")))
            }
            (Err(primary), _) => Err(primary),
            (Ok(()), Err(closing)) => Err(closing),
            (Ok(()), Ok(())) => Ok(()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::workflow::resident_runtime::tests::Fixture;
    use crate::workflow::{
        resident_client,
        resident_output::{
            PageUse, ResidentOutputBackend, ResidentOutputOutcome, ResidentRenderer,
        },
    };
    use crate::{
        conversation::{HistoricalPageAssociation, Ledger, Outcome, Record},
        storage::{Namespace, StorePaths, Uuid as ConversationId},
        workflow::{orchestrator::Orchestrator, Workflow},
    };
    use nix::libc;
    use remarkable_open_sdk::{
        native_adapter::{
            Command, ConnectionIdentity, Frame, HistoricalCapture, InsertAfter, Message,
            ReaderFacts,
        },
        navigation::LogicalDirection,
    };
    use std::{
        cell::{Cell, RefCell},
        os::unix::net::UnixDatagram,
        path::PathBuf,
        rc::Rc,
    };
    type Events = Rc<RefCell<Vec<&'static str>>>;
    struct OwnedSession {
        runtime: ResidentRuntime,
        _fixture: Fixture,
        events: Events,
        delivery_fault: bool,
    }
    struct OwnedAdmission<'a> {
        health: &'a mut ServiceHealth,
        input: &'a mut RequestInput,
        policy_fault: bool,
    }
    impl ReadOnlyAdmission for OwnedAdmission<'_> {
        fn pulse(&mut self, deadline: Instant) -> Result<()> {
            super::super::resident_request::admission(
                deadline,
                &mut || self.input.poll(),
                &mut || self.health.progress(),
            )
        }
        fn boundary(&mut self, deadline: Instant) -> Result<()> {
            self.pulse(deadline)?;
            if self.policy_fault {
                return Err(super::super::resident_request::authority_error(
                    anyhow::anyhow!("delivery loaded policy changed"),
                ));
            }
            Ok(())
        }
    }
    impl SourceSession for OwnedSession {
        fn companion_pid(&self) -> Option<u32> {
            self.runtime.fixture_companion_pid()
        }
        fn pulse(&mut self, health: &mut ServiceHealth) -> Result<()> {
            health.progress()?;
            self.runtime.pulse()
        }
        fn delivery(
            &mut self,
            health: &mut ServiceHealth,
            input: &mut RequestInput,
            deadline: Instant,
        ) -> std::result::Result<(), RequestFailure> {
            let result = self.runtime.read_only_boundary(
                deadline,
                &mut OwnedAdmission {
                    health,
                    input,
                    policy_fault: self.delivery_fault,
                },
            );
            super::super::resident_request::finish(&mut self.runtime, result)
        }
        fn runtime(&self) -> &ResidentRuntime {
            &self.runtime
        }
        fn reconnect(
            &mut self,
            health: &mut ServiceHealth,
            input: &mut RequestInput,
            deadline: Instant,
        ) -> std::result::Result<(), RequestFailure> {
            assert!(deadline.saturating_duration_since(Instant::now()) <= Duration::from_secs(30));
            self.events.borrow_mut().push("reconnect");
            let result = self.runtime.reconnect_read_only(
                deadline,
                &mut OwnedAdmission {
                    health,
                    input,
                    policy_fault: false,
                },
            );
            super::super::resident_request::finish(&mut self.runtime, result)
        }
        fn request(
            &mut self,
            health: &mut ServiceHealth,
            input: &mut RequestInput,
            operation: OperationId,
            request: Request,
            deadline: Instant,
        ) -> std::result::Result<Reply, RequestFailure> {
            assert!(deadline.saturating_duration_since(Instant::now()) <= Duration::from_secs(10));
            self.events.borrow_mut().push(match &request {
                Request::Observe => "observe",
                Request::CaptureSource(_) => "capture",
                _ => panic!("effect request"),
            });
            let result = self.runtime.request_read_only(
                operation,
                request,
                deadline,
                &mut OwnedAdmission {
                    health,
                    input,
                    policy_fault: false,
                },
            );
            super::super::resident_request::finish(&mut self.runtime, result)
        }
        fn insert(
            &mut self,
            health: &mut ServiceHealth,
            input: &mut RequestInput,
            conversation: ConversationId,
            operation: OperationId,
            insertion: InsertAfter,
            deadline: Instant,
        ) -> std::result::Result<Reply, RequestFailure> {
            self.events.borrow_mut().push("insert");
            let result = self.runtime.insert_admitted(
                conversation,
                operation,
                insertion,
                deadline,
                &mut OwnedAdmission {
                    health,
                    input,
                    policy_fault: false,
                },
            );
            super::super::resident_request::finish(&mut self.runtime, result)
        }
        fn finish(&mut self) {
            self.runtime.retire_connection();
        }
    }
    struct OwnedFactory {
        events: Events,
        mode: &'static str,
        delay: Duration,
    }
    impl Factory for OwnedFactory {
        fn activate(
            &mut self,
            _: &InstalledReaderSelection,
            store: Arc<Store>,
            health: &mut ServiceHealth,
            input: &mut RequestInput,
            deadline: Instant,
        ) -> Result<Box<dyn SourceSession>> {
            self.events.borrow_mut().push("activate");
            assert!(deadline.saturating_duration_since(Instant::now()) <= ACQUISITION);
            input.require_quiet()?;
            health.progress()?;
            std::thread::sleep(self.delay);
            before(deadline)?;
            let fixture = Fixture::new();
            let runtime = if self.mode == "source-handoff-companion" {
                fixture.start_source_companion_with_store(
                    store,
                    Duration::from_secs(5).min(deadline.saturating_duration_since(Instant::now())),
                )?
            } else {
                fixture.start_with_store(
                    store,
                    self.mode,
                    Duration::from_secs(5).min(deadline.saturating_duration_since(Instant::now())),
                )?
            };
            before(deadline)?;
            self.events.borrow_mut().push("spawn");
            Ok(Box::new(OwnedSession {
                runtime,
                _fixture: fixture,
                events: self.events.clone(),
                delivery_fault: self.mode == "reconnect-source-handoff-delivery-policy",
            }))
        }
    }
    fn quiet_guard() -> RequestInput {
        // Finite scripted supply. Exhaustion remains an invariant failure in
        // InputObserver; do not globally turn unexpected polls into quiet input.
        RequestInput::scripted((0..4096).map(|_| Ok(vec![])).collect())
    }
    fn released(at: Instant) -> ReleasedReaderInput {
        ReleasedReaderInput {
            released_at: at,
            gesture: ResidentGesture::Reader,
            input: quiet_guard(),
        }
    }
    fn workflow(
        mode: &'static str,
        releases: Vec<ReleasedReaderInput>,
        delay: Duration,
    ) -> (Workflow, Arc<Store>, PathBuf, Events, UnixDatagram) {
        let base = std::env::temp_dir().join(format!("resident-workflow-{}", uuid::Uuid::new_v4()));
        let store = Arc::new(
            Store::open(StorePaths {
                data: base.join("data"),
                cache: base.join("cache"),
                credentials: base.join("credentials"),
            })
            .unwrap(),
        );
        let events = Rc::new(RefCell::new(vec![]));
        let backend =
            super::super::selected_backend::RefusingBackend::with_resident_releases(releases);
        let mut workflow = Workflow::with_device(Box::new(backend), false);
        let (socket, receiver) = UnixDatagram::pair().unwrap();
        workflow
            .enable_service_health(ServiceHealth::fixture(socket))
            .unwrap();
        workflow
            .configure_resident_source(InstalledReaderSelection::fixture(), store.clone())
            .unwrap();
        workflow.resident_source.as_mut().unwrap().factory = Box::new(OwnedFactory {
            events: events.clone(),
            mode,
            delay,
        });
        (workflow, store, base, events, receiver)
    }
    struct Provider {
        calls: Rc<Cell<usize>>,
        batches: Rc<RefCell<Vec<Vec<String>>>>,
        images: Vec<String>,
        payload_delay: Duration,
        kill_pid: Option<u32>,
        selection_subject: Option<&'static str>,
    }
    impl crate::LLMEngine for Provider {
        fn add_text_content(&mut self, _: &str) {}
        fn add_image_content(&mut self, image: &str) {
            self.images.push(image.into());
            std::thread::sleep(self.payload_delay);
        }
        fn clear_content(&mut self) {
            self.images.clear();
        }
        fn execute(&mut self) -> Result<String> {
            if let Some(pid) = self.kill_pid.take() {
                kill_owned(pid);
            }
            let index = self.calls.get();
            self.calls.set(index + 1);
            self.batches.borrow_mut().push(self.images.clone());
            let Some(subject) = self.selection_subject else {
                return Ok("NONE".into());
            };
            Ok(if index.is_multiple_of(2) {
                format!("QUESTION: why?\nQUESTION_BOX: 130,35,200,50\nSELECTION_CENTER: 385,230\nSELECTION_SUBJECT: {subject}\n---\nANSWER: Because the model fixture says so.")
            } else {
                "TRANSCRIPTION: why?".into()
            })
        }
    }
    #[test]
    fn selected_workflow_two_requests_reuse_actual_peer_and_deliver_only_stored_provider_images() {
        let (workflow, store, base, events, _notify) = workflow(
            "reconnect-source-handoff",
            vec![released(Instant::now()), released(Instant::now())],
            Duration::ZERO,
        );
        let calls = Rc::new(Cell::new(0));
        let batches = Rc::new(RefCell::new(vec![]));
        let model = Provider {
            calls: calls.clone(),
            batches: batches.clone(),
            images: vec![],
            payload_delay: Duration::ZERO,
            kill_pid: None,
            selection_subject: Some("24 / 6"),
        };
        let mut reader = Orchestrator::new(workflow, model, Ledger::new(store.clone()));
        reader.run_iteration().unwrap();
        reader.run_iteration().unwrap();
        assert_eq!(calls.get(), 4);
        assert_eq!(
            &*events.borrow(),
            &[
                "activate",
                "spawn",
                "observe",
                "capture",
                "reconnect",
                "observe",
                "capture"
            ]
        );
        let stored = store
            .snapshot_heads_matching(&[Namespace::Source], 10, |_| true)
            .unwrap();
        assert_eq!(stored.len(), 2);
        use base64::Engine;
        for value in stored {
            let Record::ResidentCapture(evidence) =
                serde_json::from_value::<Record>(value.payload).unwrap()
            else {
                panic!("wrong historical origin")
            };
            let ledger = Ledger::new(store.clone());
            let actual = ledger.stored_resident_images(evidence.id).unwrap();
            let images = actual
                .images
                .iter()
                .map(|bytes| base64::engine::general_purpose::STANDARD.encode(bytes))
                .collect::<Vec<_>>();
            assert!(
                batches
                    .borrow()
                    .iter()
                    .filter(|batch| **batch == images)
                    .count()
                    >= 2
            );
            let history = ledger.inspect(evidence.conversation, false).unwrap();
            assert!(history.iter().any(|r| matches!(r, Record::Turn(t) if t.role == crate::conversation::Role::Assistant && t.text.is_some())));
            assert!(!history.iter().any(|r| matches!(
                r,
                Record::Binding(_)
                    | Record::Capture(_)
                    | Record::DevelopmentCapture(_)
                    | Record::LegacyCapture(_)
            )));
            assert!(history
                .iter()
                .all(|r| !matches!(r, Record::Turn(t) if t.outcome == Outcome::Completed)));
        }
        drop(reader);
        drop(store);
        std::fs::remove_dir_all(base).unwrap();
    }
    #[derive(Default)]
    struct RecognitionProbe {
        conversation: Option<ConversationId>,
        confirmed_source: bool,
        #[cfg(feature = "installed-resident-output")]
        opening: Option<ReaderOpeningProbe>,
    }

    #[cfg(feature = "installed-resident-output")]
    struct ReaderOpeningProbe {
        document: ConversationId,
        source: ConversationId,
        position: PathBuf,
        written: Rc<RefCell<Vec<String>>>,
        render_uncertain: Rc<Cell<bool>>,
        native_root: Option<PathBuf>,
        scene_save: Option<SceneSave>,
    }

    #[cfg(feature = "installed-resident-output")]
    #[derive(Clone, Copy, Debug)]
    enum SceneSave {
        Absent,
        BeforeBinding(&'static [u8]),
        BeforeInput(&'static [u8]),
    }

    #[cfg(feature = "installed-resident-output")]
    impl ReaderOpeningProbe {
        fn bind(
            &self,
            ledger: &Ledger,
            conversation: ConversationId,
            target: ConversationId,
            acquisition: crate::conversation::BindingAcquisition,
        ) -> Result<()> {
            let operation = ConversationId::new_v4();
            let order = vec![self.source, target];
            let revision = if let Some(root) = &self.native_root {
                use remarkable_open_sdk::{PageKey, Uuid};

                ensure!(
                    acquisition.is_inserted(),
                    "scene fixture requires a newly inserted page"
                );
                let facts = ReaderFacts::new(
                    PageKey {
                        document: Uuid::parse(&self.document.to_string()).unwrap(),
                        page: Uuid::parse(&target.to_string()).unwrap(),
                    },
                    order
                        .iter()
                        .map(|id| Uuid::parse(&id.to_string()).unwrap())
                        .collect(),
                )
                .map_err(|error| anyhow::anyhow!("fixture target facts: {error:?}"))?;
                std::fs::write(
                    root.join(format!("{}.content", self.document)),
                    serde_json::to_vec(&serde_json::json!({
                        "fileType": "notebook",
                        "orientation": "portrait",
                        "zoomMode": "bestFit",
                        "cPages": { "pages": [
                            { "id": self.source, "template": { "value": "Blank" } },
                            { "id": target, "template": { "value": "Blank" } }
                        ] },
                    }))?,
                )?;
                if let Some(SceneSave::BeforeBinding(bytes)) = self.scene_save {
                    std::fs::write(
                        root.join(self.document.to_string())
                            .join(format!("{target}.rm")),
                        bytes,
                    )?;
                }
                super::super::resident_output::development::test_opened_target_revision(
                    root, &facts,
                )?
            } else {
                "modeled-target-revision".into()
            };
            let receipt = crate::conversation::BindingReceipt {
                operation,
                conversation,
                request_fingerprint: "modeled-reader-opening".into(),
                adapter_fingerprint: crate::storage::digest(b"adapter"),
                source: crate::conversation::SourceObservation {
                    document: self.document,
                    page: self.source,
                    session: "modeled-session".into(),
                    visit: "modeled-visit".into(),
                    content_revision: None,
                    order_revision: None,
                    capability_revision: crate::storage::digest(b"profile"),
                    evidence_procedure: "modeled-reader-opening".into(),
                },
                intended_target: Some(target),
                observed_document: self.document,
                observed_page: target,
                expected_order: if acquisition.is_inserted() {
                    vec![self.source]
                } else {
                    order.clone()
                },
                observed_order: order,
                persisted_revision: revision,
                observed_ms: 2,
                evidence_origin: "installed-native-guarded-v1".into(),
                acquisition,
            };
            ledger.bind(
                operation,
                ledger.expected(Namespace::Conversation, conversation)?,
                ledger.expected(
                    Namespace::Conversation,
                    Ledger::binding_id(self.document, target),
                )?,
                receipt,
            )?;
            Ok(())
        }
    }

    #[cfg(feature = "installed-resident-output")]
    struct ReaderOpeningFixture {
        workflow: Workflow,
        store: Arc<Store>,
        base: PathBuf,
        events: Events,
        _notify: UnixDatagram,
        observed: PathBuf,
        position: PathBuf,
        written: Rc<RefCell<Vec<String>>>,
        render_uncertain: Rc<Cell<bool>>,
        native_root: Option<PathBuf>,
        document: ConversationId,
        source: ConversationId,
    }

    #[cfg(feature = "installed-resident-output")]
    const FIRST_SCENE_SOURCE_INK: &[u8] =
        include_bytes!("../../tests/fixtures/notebook-ink/pens-small.rm");

    #[cfg(feature = "installed-resident-output")]
    const INDEPENDENT_SCENE_EDIT: &[u8] =
        include_bytes!("../../tests/fixtures/native-history/applied.rm");

    #[cfg(feature = "installed-resident-output")]
    use crate::device::native_text::EMPTY_FIRST_SCENE;

    #[cfg(feature = "installed-resident-output")]
    fn installed_opening_fixture(
        mode: &'static str,
        existing: Option<ConversationId>,
        scene_save: Option<SceneSave>,
    ) -> ReaderOpeningFixture {
        let (mut workflow, store, base, events, notify) = workflow(mode, vec![], Duration::ZERO);
        let fixture = Fixture::new();
        let document = ConversationId::new_v4();
        let source = ConversationId::new_v4();
        let (position, observed) = fixture.reader_opening(document, source, existing);
        let runtime = fixture
            .start_with_store(store.clone(), mode, Duration::from_secs(5))
            .unwrap();
        let native_root = scene_save.map(|_| {
            let root = base.join("first-save-notebook");
            std::fs::create_dir_all(root.join(document.to_string())).unwrap();
            std::fs::write(
                root.join(format!("{document}.metadata")),
                br#"{"type":"DocumentType","deleted":false}"#,
            )
            .unwrap();
            std::fs::write(
                root.join(document.to_string()).join(format!("{source}.rm")),
                FIRST_SCENE_SOURCE_INK,
            )
            .unwrap();
            root
        });
        let opening = ReaderOpeningProbe {
            document,
            source,
            position: position.clone(),
            written: Rc::new(RefCell::new(vec![])),
            render_uncertain: Rc::new(Cell::new(false)),
            native_root: native_root.clone(),
            scene_save,
        };
        let written = opening.written.clone();
        let render_uncertain = opening.render_uncertain.clone();
        if let Some(target) = existing {
            let ledger = Ledger::new(store.clone());
            let conversation = ConversationId::new_v4();
            ledger
                .create(conversation, ConversationId::new_v4(), 1)
                .unwrap();
            opening
                .bind(
                    &ledger,
                    conversation,
                    target,
                    crate::conversation::BindingAcquisition::ExistingAdjacent,
                )
                .unwrap();
        }
        let owner = workflow.resident_source.as_mut().unwrap();
        owner.selection = InstalledReaderSelection::fixture_for_installed_output(
            &base.join("installed-output-profile"),
            runtime.identity(),
        )
        .unwrap();
        owner.session = Some(Box::new(OwnedSession {
            runtime,
            _fixture: fixture,
            events: events.clone(),
            delivery_fault: false,
        }));
        workflow.device = Box::new(
            super::super::selected_backend::RefusingBackend::with_resident_releases(vec![
                released(Instant::now()),
            ])
            .with_test_output(Box::new(RecognitionProbe {
                opening: Some(opening),
                ..RecognitionProbe::default()
            })),
        );
        ReaderOpeningFixture {
            workflow,
            store,
            base,
            events,
            _notify: notify,
            observed,
            position,
            written,
            render_uncertain,
            native_root,
            document,
            source,
        }
    }

    #[cfg(feature = "installed-resident-output")]
    #[test]
    fn installed_reader_reopens_literal_history_with_the_original_overview_target() {
        assert_installed_reader_subject_history("24 / 6", Some("24 / 6"));
    }

    #[cfg(feature = "installed-resident-output")]
    #[test]
    fn installed_reader_keeps_an_uncertain_subject_out_of_history() {
        assert_installed_reader_subject_history("NONE", None);
    }

    #[cfg(feature = "installed-resident-output")]
    fn assert_installed_reader_subject_history(
        proposed_subject: &'static str,
        retained_subject: Option<&str>,
    ) {
        use crate::conversation::{receiving::answer::follow_up, ContextBudget, Role};

        #[derive(Default)]
        struct Continuation {
            payload: serde_json::Value,
            images: Vec<String>,
            observed: Option<(serde_json::Value, Vec<String>)>,
        }
        impl crate::LLMEngine for Continuation {
            fn add_text_content(&mut self, text: &str) {
                if let Ok(payload) = serde_json::from_str(text) {
                    self.payload = payload;
                }
            }
            fn add_image_content(&mut self, image: &str) {
                self.images.push(image.into());
            }
            fn clear_content(&mut self) {
                self.payload = serde_json::Value::Null;
                self.images.clear();
            }
            fn execute(&mut self) -> Result<String> {
                self.observed = Some((self.payload.clone(), self.images.clone()));
                Ok("follow-up fixture".into())
            }
        }

        let ReaderOpeningFixture {
            workflow,
            store,
            base,
            _notify,
            ..
        } = installed_opening_fixture("reconnect-source-handoff-open-first", None, None);
        let batches = Rc::new(RefCell::new(vec![]));
        let calls = Rc::new(Cell::new(0));
        let provider = Provider {
            calls: calls.clone(),
            batches: batches.clone(),
            images: vec![],
            payload_delay: Duration::ZERO,
            kill_pid: None,
            selection_subject: Some(proposed_subject),
        };
        let paths = store.paths.clone();
        let mut reader = Orchestrator::new(workflow, provider, Ledger::new(store.clone()));
        reader.run_iteration().unwrap();
        let entries = store
            .snapshot_heads_matching(&[Namespace::Source], 2, |_| true)
            .unwrap();
        let [entry] = entries.as_slice() else {
            panic!("expected the original capture")
        };
        let Record::ResidentCapture(capture) = Ledger::decode(entry).unwrap() else {
            panic!("resident capture")
        };
        let target = capture.reader_target.unwrap();
        assert!((target[0] - 385.0 / 768.0).abs() < 1e-12);
        assert!((target[1] - 230.0 / 1024.0).abs() < 1e-12);
        assert_eq!(
            capture.schema,
            if retained_subject.is_some() { 3 } else { 2 }
        );
        assert_eq!(calls.get(), 2);
        assert_eq!(
            capture
                .reader_subject
                .as_ref()
                .map(crate::analysis::ReaderSourceSubject::as_str),
            retained_subject
        );
        drop(reader);
        drop(store);
        let ledger = Ledger::new(Arc::new(Store::open(paths).unwrap()));
        let records = ledger.inspect(capture.conversation, false).unwrap();
        let turns = records
            .iter()
            .filter_map(|record| match record {
                Record::Turn(turn) => Some(turn),
                _ => None,
            })
            .collect::<Vec<_>>();
        let [question, answer] = turns.as_slice() else {
            panic!("expected separate role turns")
        };
        assert_eq!(question.role, Role::User);
        assert_eq!(question.text.as_deref(), Some("why?"));
        assert_eq!(answer.role, Role::Assistant);
        assert_eq!(
            answer.text.as_deref(),
            Some("Because the model fixture says so.")
        );
        assert_eq!(question.sources, vec![capture.id]);
        assert_eq!(answer.sources, question.sources);
        assert_eq!(answer.outcome, Outcome::ReconcileRequired);
        let context = ledger
            .context(
                capture.conversation,
                &ContextBudget {
                    max_text_bytes: 16 * 1024,
                    max_turns: 64,
                    provider_token_limit: Some(16 * 1024),
                },
                |_| Ok(10),
            )
            .unwrap();
        let mut continuation = Continuation::default();
        follow_up(
            &ledger,
            &mut continuation,
            &context,
            "Why again?",
            &crate::config::Personalization::default()
                .snapshot()
                .unwrap(),
            None,
            &mut || Ok(()),
        )
        .unwrap();
        let (payload, images) = continuation.observed.unwrap();
        assert_eq!(payload["history"], serde_json::json!([question]));
        assert_eq!(images, batches.borrow()[0]);
        let images = payload["historical_images"].as_array().unwrap();
        assert_eq!(images.len(), 4);
        assert_eq!(images[0]["dimensions"], serde_json::json!([768, 1024]));
        assert_eq!(images[0]["source"], serde_json::json!(capture.id));
        assert_eq!(images[0]["sha256"], capture.images[0].media.sha256);
        let mut expected_target = serde_json::json!({
            "turn": question.id,
            "document": capture.before.document,
            "page": capture.before.page,
            "normalized": target,
        });
        if let Some(subject) = retained_subject {
            expected_target["subject"] = serde_json::json!(subject);
        }
        assert_eq!(images[0]["reader_target"], expected_target);
        assert!(images[1..]
            .iter()
            .all(|image| image.get("reader_target").is_none()));
        drop(ledger);
        std::fs::remove_dir_all(base).unwrap();
    }

    impl ResidentOutputBackend for RecognitionProbe {
        #[cfg(feature = "installed-resident-output")]
        fn bind_opened_page(
            &mut self,
            ledger: &Ledger,
            conversation: ConversationId,
            target: &ReaderFacts,
        ) -> Result<()> {
            self.opening.as_ref().context("no modeled opening")?.bind(
                ledger,
                conversation,
                ConversationId::from_bytes(*target.page().page.as_bytes()),
                crate::conversation::BindingAcquisition::Inserted,
            )
        }

        fn admit(
            &mut self,
            _: &RuntimeIdentity,
            _: Option<&HistoricalPageAssociation>,
            _: Instant,
        ) -> Result<()> {
            Ok(())
        }

        fn classify(
            &mut self,
            _ledger: &Ledger,
            conversation: ConversationId,
            _: &RuntimeIdentity,
            _facts: &ReaderFacts,
            _: &HistoricalCapture,
            _: bool,
            _: Instant,
            _: &mut dyn FnMut() -> Result<()>,
        ) -> Result<PageUse> {
            #[cfg(feature = "installed-resident-output")]
            if let Some(opening) = &self.opening {
                assert!(
                    _ledger
                        .store()
                        .snapshot_heads_matching(&[Namespace::Source], 2, |_| true)?
                        .is_empty(),
                    "provider images were prepared before opening"
                );
                let page = ConversationId::from_bytes(*_facts.page().page.as_bytes());
                if page == opening.source {
                    return Ok(PageUse::ConfirmedNonBuddy);
                }
                return Ok(
                    if matches!(
                    _ledger.inspect_page_association(conversation, opening.document, page)?,
                    crate::conversation::HistoricalPageAssociationInspection::HistoricalCandidate(_)
                ) {
                        PageUse::RelevantBuddy
                    } else {
                        PageUse::Unresolved
                    },
                );
            }
            assert!(self.conversation.replace(conversation).is_none());
            Ok(if self.confirmed_source {
                PageUse::ConfirmedNonBuddy
            } else {
                PageUse::Unresolved
            })
        }

        fn navigate(
            &mut self,
            _input: RequestInput,
            _direction: LogicalDirection,
            _: &RuntimeIdentity,
            _: Instant,
            _progress: &mut dyn FnMut() -> Result<()>,
        ) -> Result<RequestInput> {
            #[cfg(feature = "installed-resident-output")]
            if let Some(opening) = &self.opening {
                assert_eq!(_direction, LogicalDirection::Next);
                assert!(!opening.position.exists());
                std::fs::write(&opening.position, [])?;
                _progress()?;
                return Ok(_input);
            }
            panic!("unexpected navigation");
        }

        fn renderer(
            &mut self,
            _: &Ledger,
            _: ConversationId,
            _: &RuntimeIdentity,
            _target: &ReaderFacts,
            _new_page: bool,
            _: Instant,
            _: &mut dyn FnMut() -> Result<()>,
        ) -> Result<Box<dyn ResidentRenderer + '_>> {
            #[cfg(feature = "installed-resident-output")]
            if let Some(opening) = &self.opening {
                struct RecordAnswer {
                    writes: Rc<RefCell<Vec<String>>>,
                    uncertain: Rc<Cell<bool>>,
                    new_page: bool,
                    first_scene: Option<(PathBuf, ReaderFacts, bool)>,
                }
                impl ResidentRenderer for RecordAnswer {
                    fn render_output(
                        &mut self,
                        text: super::super::resident_output::ResidentOutputText<'_>,
                        lease: &mut DevelopmentTargetLease<'_>,
                    ) -> Result<()> {
                        let text = super::super::resident_output::development::test_keyboard_text(
                            self.new_page,
                            text,
                        )?;
                        self.render(&text, lease)
                    }

                    fn render(
                        &mut self,
                        text: &str,
                        lease: &mut DevelopmentTargetLease<'_>,
                    ) -> Result<()> {
                        lease.step(|_| {
                            if let Some((root, target, saved_at_binding)) = &self.first_scene {
                                super::super::resident_output::development::test_require_blank_scene(
                                    root, target, *saved_at_binding,
                                )?;
                            }
                            self.writes.borrow_mut().push(text.to_owned());
                            ensure!(
                                !self.uncertain.get(),
                                "modeled output acknowledgement missing"
                            );
                            Ok(())
                        })
                    }
                }
                if let Some(SceneSave::BeforeInput(bytes)) = opening.scene_save {
                    let root = opening
                        .native_root
                        .as_ref()
                        .context("no notebook scene fixture")?;
                    let page = _target.page();
                    std::fs::write(
                        root.join(page.document.to_string())
                            .join(format!("{}.rm", page.page)),
                        bytes,
                    )?;
                }
                return Ok(Box::new(RecordAnswer {
                    writes: opening.written.clone(),
                    uncertain: opening.render_uncertain.clone(),
                    new_page: _new_page,
                    first_scene: opening.native_root.clone().map(|root| {
                        let saved_at_binding =
                            matches!(opening.scene_save, Some(SceneSave::BeforeBinding(_)));
                        (root, _target.clone(), saved_at_binding)
                    }),
                }));
            }
            panic!("unexpected renderer request");
        }
    }

    #[cfg(feature = "installed-resident-output")]
    #[test]
    fn stable_installed_reader_opens_the_bound_page_before_provider() {
        struct PageFirst {
            provider: Provider,
            observed: PathBuf,
            expected: Option<ConversationId>,
            events: Events,
        }
        impl crate::LLMEngine for PageFirst {
            fn add_text_content(&mut self, text: &str) {
                self.provider.add_text_content(text);
            }
            fn add_image_content(&mut self, image: &str) {
                self.provider.add_image_content(image);
            }
            fn clear_content(&mut self) {
                self.provider.clear_content();
            }
            fn execute(&mut self) -> Result<String> {
                let observed =
                    ConversationId::parse_str(&std::fs::read_to_string(&self.observed)?)?;
                assert!(self.expected.is_none_or(|page| page == observed));
                let first_call = self.provider.calls.get() == 0;
                if first_call {
                    let captures = self
                        .events
                        .borrow()
                        .iter()
                        .filter(|&&event| event == "capture")
                        .count();
                    assert_eq!(captures, 1 + usize::from(self.expected.is_some()));
                }
                let mut reply = self.provider.execute()?;
                if first_call {
                    reply.push_str("\r\n\r\nA second paragraph.\rA third.");
                }
                Ok(reply)
            }
        }

        use SceneSave::{Absent, BeforeBinding, BeforeInput};

        for (case, existing, scene_save, expected_calls, refusal) in [
            ("no scene", None, Some(Absent), 2, None),
            (
                "empty scene before input",
                None,
                Some(BeforeInput(EMPTY_FIRST_SCENE)),
                2,
                None,
            ),
            (
                "empty scene before binding",
                None,
                Some(BeforeBinding(EMPTY_FIRST_SCENE)),
                2,
                None,
            ),
            (
                "ink before binding",
                None,
                Some(BeforeBinding(FIRST_SCENE_SOURCE_INK)),
                0,
                Some("contains content"),
            ),
            (
                "text before binding",
                None,
                Some(BeforeBinding(INDEPENDENT_SCENE_EDIT)),
                0,
                Some("contains content"),
            ),
            (
                "ink before input",
                None,
                Some(BeforeInput(FIRST_SCENE_SOURCE_INK)),
                2,
                Some("contains content"),
            ),
            (
                "text before input",
                None,
                Some(BeforeInput(INDEPENDENT_SCENE_EDIT)),
                2,
                Some("contains content"),
            ),
            (
                "existing neighbor",
                Some(ConversationId::new_v4()),
                None,
                2,
                None,
            ),
            (
                "rejected insertion",
                None,
                None,
                0,
                Some("InsertionRefused"),
            ),
        ] {
            let mode = if refusal == Some("InsertionRefused") {
                "reconnect-source-handoff-current-rejected"
            } else {
                "reconnect-source-handoff-open-first"
            };
            let ReaderOpeningFixture {
                workflow,
                store,
                base,
                events,
                observed,
                written,
                _notify,
                native_root,
                document,
                source,
                ..
            } = installed_opening_fixture(mode, existing, scene_save);
            let calls = Rc::new(Cell::new(0));
            let model = PageFirst {
                provider: Provider {
                    calls: calls.clone(),
                    batches: Rc::new(RefCell::new(vec![])),
                    images: vec![],
                    payload_delay: Duration::ZERO,
                    kill_pid: None,
                    selection_subject: Some("24 / 6"),
                },
                observed: observed.clone(),
                expected: existing,
                events: events.clone(),
            };
            let ledger = Ledger::new(store.clone());
            let mut reader = Orchestrator::new(workflow, model, Ledger::new(store.clone()));
            let result = reader.run_iteration();
            assert_eq!(calls.get(), expected_calls, "{case}: {result:?}");
            assert_eq!(
                events
                    .borrow()
                    .iter()
                    .filter(|&&event| event == "insert")
                    .count(),
                usize::from(existing.is_none()),
                "{case}"
            );
            match refusal {
                Some(reason) => {
                    let error = result.expect_err("the page or operation must be refused");
                    assert!(format!("{error:#}").contains(reason), "{case}: {error:#}");
                    assert!(written.borrow().is_empty(), "{case}");
                }
                None => {
                    result.unwrap();
                    let text = written.borrow();
                    assert_eq!(text.len(), 1, "{case}");
                    assert!(
                        text[0].contains("why?")
                            && text[0].contains(
                                "A: Because the model fixture says so.\n\nA second paragraph.\nA third."
                            ),
                        "{case}: {:?}",
                        text[0]
                    );
                }
            }

            let captures = store
                .snapshot_heads_matching(&[Namespace::Source], 2, |_| true)
                .unwrap();
            if expected_calls == 0 {
                assert!(captures.is_empty(), "{case}");
            } else {
                let [entry] = captures.as_slice() else {
                    panic!("{case}: expected exactly one prepared source capture");
                };
                let Record::ResidentCapture(capture) = Ledger::decode(entry).unwrap() else {
                    panic!("{case}: wrong prepared source kind");
                };
                if refusal.is_none() {
                    let records = ledger.inspect(capture.conversation, false).unwrap();
                    assert!(records.iter().any(|record| matches!(record, Record::Turn(turn)
                        if turn.role == crate::conversation::Role::Assistant
                            && turn.text.as_deref() == Some(
                                "Because the model fixture says so.\r\n\r\nA second paragraph.\rA third."
                            )
                    )), "{case}: original provider paragraphs were not retained");
                }
                let target =
                    ConversationId::parse_str(&std::fs::read_to_string(&observed).unwrap())
                        .unwrap();
                assert_ne!(capture.before.page, target);
                assert!(matches!(
                    ledger
                        .inspect_page_association(
                            capture.conversation,
                            capture.before.document,
                            target
                        )
                        .unwrap(),
                    crate::conversation::HistoricalPageAssociationInspection::HistoricalCandidate(
                        _
                    )
                ));
            }
            if let Some(root) = native_root {
                let target =
                    ConversationId::parse_str(&std::fs::read_to_string(&observed).unwrap())
                        .unwrap();
                let document_dir = root.join(document.to_string());
                assert_eq!(
                    std::fs::read(document_dir.join(format!("{source}.rm"))).unwrap(),
                    FIRST_SCENE_SOURCE_INK,
                    "{case}"
                );
                let target_scene = document_dir.join(format!("{target}.rm"));
                match scene_save.unwrap() {
                    BeforeBinding(bytes) | BeforeInput(bytes) => {
                        assert_eq!(std::fs::read(target_scene).unwrap(), bytes, "{case}");
                    }
                    Absent => assert!(!target_scene.exists(), "{case}"),
                }
                if expected_calls == 0 {
                    let bindings = store
                        .snapshot_heads_matching(&[Namespace::Conversation], 10, |entry| {
                            entry.record_id == Ledger::binding_id(document, target)
                        })
                        .unwrap();
                    assert!(bindings.is_empty(), "{case}");
                }
            } else if expected_calls == 0 {
                assert!(!observed.exists(), "{case}");
            }
            drop(reader);
            drop(ledger);
            drop(store);
            std::fs::remove_dir_all(base).unwrap();
        }
    }

    #[cfg(feature = "installed-resident-output")]
    #[test]
    fn installed_reader_orphan_cleanup_checks_the_exact_prior_submission_and_live_tombstone() {
        use crate::conversation::AttemptReason;
        use crate::conversation_maintenance::tests::{
            assert_installed_orphan_cleanup, InstalledCleanupCase,
        };

        for uncertain in [false, true] {
            let ReaderOpeningFixture {
                workflow,
                store,
                base,
                observed,
                _notify,
                render_uncertain,
                ..
            } = installed_opening_fixture("reconnect-source-handoff-open-first", None, None);
            render_uncertain.set(uncertain);
            let calls = Rc::new(Cell::new(0));
            let mut reader = Orchestrator::new(
                workflow,
                Provider {
                    calls: calls.clone(),
                    batches: Rc::new(RefCell::new(vec![])),
                    images: vec![],
                    payload_delay: Duration::ZERO,
                    kill_pid: None,
                    selection_subject: Some("24 / 6"),
                },
                Ledger::new(store.clone()),
            );
            let result = reader.run_iteration();
            assert_eq!(result.is_err(), uncertain, "{result:?}");
            assert_eq!(calls.get(), 2);
            let target =
                ConversationId::parse_str(&std::fs::read_to_string(observed).unwrap()).unwrap();
            let captures = store
                .snapshot_heads_matching(&[Namespace::Source], 2, |_| true)
                .unwrap();
            let [entry] = captures.as_slice() else {
                panic!("expected one original Reader capture");
            };
            let Record::ResidentCapture(capture) = Ledger::decode(entry).unwrap() else {
                panic!("expected installed Reader capture");
            };
            let ledger = Ledger::new(store.clone());
            let records = ledger.inspect(capture.conversation, false).unwrap();
            let (reason, case) = if uncertain {
                (
                    AttemptReason::DeviceUncertain,
                    InstalledCleanupCase::DeviceUncertain,
                )
            } else {
                (
                    AttemptReason::SubmittedUnverified,
                    InstalledCleanupCase::SubmittedUnverified,
                )
            };
            assert!(records
                .iter()
                .any(|record| matches!(record, Record::OutcomeFact(fact)
                if fact.outcome == Outcome::ReconcileRequired && fact.reason == reason)));
            assert!(records
                .iter()
                .any(|record| matches!(record, Record::Turn(turn)
                if turn.outcome == Outcome::ReconcileRequired
                    && turn.text.as_deref() == Some("Because the model fixture says so."))));
            let paths = store.paths.clone();
            drop((reader, ledger, store));
            assert_installed_orphan_cleanup(
                paths,
                capture.conversation,
                capture.before.document,
                capture.before.page,
                target,
                case,
            )
            .unwrap();
            std::fs::remove_dir_all(base).unwrap();
        }
    }

    #[cfg(feature = "installed-resident-output")]
    #[test]
    fn stable_installed_reader_retains_and_displays_one_fixed_failure_reply() {
        use crate::conversation::{AttemptReason, ContextBudget, Role};
        use crate::workflow::exchange_history::{project, PageOwner};
        use std::collections::VecDeque;

        const PROPOSAL: &str = "QUESTION: why?\nQUESTION_BOX: 130,35,200,50\nSELECTION_CENTER: 385,230\n---\nANSWER: draft that must not be displayed";
        const PROVIDER_DETAIL: &str = "private provider response detail";

        struct ScriptedFailure {
            replies: VecDeque<Option<String>>,
            observed: PathBuf,
            return_to_source: Option<PathBuf>,
            calls: Rc<Cell<usize>>,
        }
        impl crate::LLMEngine for ScriptedFailure {
            fn add_text_content(&mut self, _: &str) {}
            fn add_image_content(&mut self, _: &str) {}
            fn clear_content(&mut self) {}
            fn execute(&mut self) -> Result<String> {
                assert!(
                    self.observed.is_file(),
                    "provider called before page opening"
                );
                self.calls.set(self.calls.get() + 1);
                if let Some(path) = self.return_to_source.take() {
                    std::fs::remove_file(path)?;
                }
                self.replies
                    .pop_front()
                    .expect("unexpected additional provider call")
                    .context(PROVIDER_DETAIL)
            }
        }

        let long_proposal = PROPOSAL.replace("draft that must not be displayed", &"a".repeat(550));
        let unsupported_proposal =
            PROPOSAL.replace("draft that must not be displayed", "An octopus: \u{1f419}");
        for (replies, reason, question, reused, moved, uncertain, returns_error) in [
            (
                vec![Some("NONE")],
                AttemptReason::NoSelection,
                None,
                false,
                false,
                false,
                false,
            ),
            (
                vec![Some(PROPOSAL), Some("TRANSCRIPTION: a different question?")],
                AttemptReason::TranscriptionDisagreement,
                None,
                false,
                false,
                false,
                false,
            ),
            (
                vec![Some(PROPOSAL), None],
                AttemptReason::ProviderFailure,
                None,
                true,
                false,
                false,
                false,
            ),
            (
                vec![None],
                AttemptReason::ProviderFailure,
                None,
                false,
                false,
                false,
                true,
            ),
            (
                vec![Some(PROPOSAL), Some("TRANSCRIPTION: why?"), None],
                AttemptReason::ProviderFailure,
                Some("why?"),
                false,
                false,
                false,
                true,
            ),
            (
                vec![None],
                AttemptReason::ProviderFailure,
                None,
                false,
                true,
                false,
                true,
            ),
            (
                vec![Some("NONE")],
                AttemptReason::NoSelection,
                None,
                false,
                false,
                true,
                false,
            ),
            (
                vec![Some(long_proposal.as_str()), Some("TRANSCRIPTION: why?")],
                AttemptReason::NativeOutputUnavailable,
                Some("why?"),
                false,
                false,
                false,
                false,
            ),
            (
                vec![
                    Some(unsupported_proposal.as_str()),
                    Some("TRANSCRIPTION: why?"),
                ],
                AttemptReason::NativeOutputUnavailable,
                Some("why?"),
                true,
                false,
                true,
                false,
            ),
        ] {
            let existing = reused.then(ConversationId::new_v4);
            let ReaderOpeningFixture {
                workflow,
                store,
                base,
                events,
                observed,
                position,
                written,
                render_uncertain,
                _notify,
                ..
            } = installed_opening_fixture("reconnect-source-handoff-open-first", existing, None);
            render_uncertain.set(uncertain);
            let calls = Rc::new(Cell::new(0));
            let expected_calls = replies.len();
            let retained_answer = (reason == AttemptReason::NativeOutputUnavailable)
                .then(|| replies[0].unwrap().split_once("ANSWER: ").unwrap().1);
            let mut reader = Orchestrator::new(
                workflow,
                ScriptedFailure {
                    replies: replies
                        .into_iter()
                        .map(|reply| reply.map(str::to_owned))
                        .collect(),
                    observed: observed.clone(),
                    return_to_source: moved.then_some(position),
                    calls: calls.clone(),
                },
                Ledger::new(store.clone()),
            );
            if question.is_some() && reason == AttemptReason::ProviderFailure {
                reader.set_personalization(
                    crate::config::Personalization {
                        enabled: true,
                        text: "Use ordinary wording.".into(),
                        ..Default::default()
                    }
                    .snapshot()
                    .unwrap(),
                );
            }
            let result = reader.run_iteration();
            assert_eq!(result.is_err(), returns_error, "{result:?}");
            assert_eq!(calls.get(), expected_calls);
            assert_eq!(
                events
                    .borrow()
                    .iter()
                    .filter(|&&event| event == "insert")
                    .count(),
                usize::from(!reused)
            );
            let target =
                ConversationId::parse_str(&std::fs::read_to_string(observed).unwrap()).unwrap();
            let paths = store.paths.clone();
            drop(reader);
            drop(store);

            let ledger = Ledger::new(Arc::new(Store::open(paths).unwrap()));
            let captures = ledger
                .store()
                .snapshot_heads_matching(&[Namespace::Source], 2, |_| true)
                .unwrap();
            let [entry] = captures.as_slice() else {
                panic!("expected retained source");
            };
            let Record::ResidentCapture(capture) = Ledger::decode(entry).unwrap() else {
                panic!("expected Reader capture");
            };
            let records = ledger.inspect(capture.conversation, false).unwrap();
            let turns: Vec<_> = records
                .iter()
                .filter_map(|record| match record {
                    Record::Turn(turn) => Some(turn),
                    _ => None,
                })
                .collect();
            let (user, reply, failed_turn) = match (turns.as_slice(), retained_answer) {
                ([user, reply], None) => {
                    assert_eq!(user.outcome, Outcome::Failed);
                    (*user, *reply, user.id)
                }
                ([user, draft, reply], Some(answer)) => {
                    assert_eq!(user.outcome, Outcome::Interpreted);
                    assert_eq!(draft.role, Role::Assistant);
                    assert_eq!(draft.outcome, Outcome::Failed);
                    assert_eq!(draft.text.as_deref(), Some(answer));
                    assert_eq!(draft.exchange, user.exchange);
                    assert!(!records.iter().any(|record| matches!(record, Record::OutcomeFact(fact)
                        if fact.turn == draft.id && matches!(fact.reason, AttemptReason::OutputPending | AttemptReason::DeviceUncertain | AttemptReason::SubmittedUnverified))));
                    (*user, *reply, draft.id)
                }
                _ => panic!("unexpected exchange for {reason:?}"),
            };
            assert_eq!(user.role, Role::User);
            assert_eq!(user.text.as_deref(), question);
            assert!(records
                .iter()
                .any(|record| matches!(record, Record::OutcomeFact(fact)
                if fact.turn == failed_turn && fact.reason == reason)));
            assert_eq!(reply.exchange, user.exchange);
            assert!(crate::conversation_feedback::is_opened_reply(reply));
            let message = crate::conversation_feedback::opened_reader_message(&reason);
            assert_eq!(reply.text.as_deref(), Some(message));
            let projection = project(
                &ledger,
                capture.conversation,
                &PageOwner {
                    document: capture.before.document,
                    page: target,
                    visit: "test-reopen".into(),
                    session: "test-reopen".into(),
                },
                "",
            )
            .unwrap();
            assert_eq!(projection.exchanges.len(), 1);
            assert_eq!(
                projection.exchanges[0].turns[0].text,
                question.unwrap_or_default()
            );
            assert_eq!(projection.exchanges[0].turns[1].text, message);
            let context = ledger
                .context(
                    capture.conversation,
                    &ContextBudget {
                        max_text_bytes: 1024,
                        max_turns: 16,
                        provider_token_limit: Some(1024),
                    },
                    |_| Ok(0),
                )
                .unwrap();
            let expected_context: Vec<_> = retained_answer.map(|_| user.id).into_iter().collect();
            assert_eq!(
                context.turns.iter().map(|turn| turn.id).collect::<Vec<_>>(),
                expected_context
            );
            if moved {
                assert!(
                    written.borrow().is_empty(),
                    "a different foreground page was written"
                );
            } else {
                let expected =
                    crate::workflow::resident_output::format_reader_feedback(question, message);
                let heading = if reused {
                    String::new()
                } else {
                    format!("{}\n\n", crate::conversation_layout::CONVERSATION_TITLE)
                };
                assert_eq!(&*written.borrow(), &[format!("{heading}{expected}")]);
            }
            let paths = ledger.store().paths.clone();
            drop(ledger);
            if reason == AttemptReason::ProviderFailure && question.is_some() && !moved {
                crate::conversation_maintenance::tests::assert_installed_orphan_cleanup(
                    paths,
                    capture.conversation,
                    capture.before.document,
                    capture.before.page,
                    target,
                    crate::conversation_maintenance::tests::InstalledCleanupCase::Settled,
                )
                .unwrap();
            }
            std::fs::remove_dir_all(base).unwrap();
        }
    }

    #[test]
    fn reader_records_the_original_insertion_reply_on_the_generated_answer() {
        use crate::conversation::{AttemptReason, Role};
        use crate::workflow::selected_backend::RefusingBackend;
        use remarkable_open_sdk::native_adapter::Rejection;

        for (mode, reply, outcome, reason) in [
            (
                "reconnect-source-handoff-current-rejected",
                Reply::Rejected(Rejection::ExecutorBeforeMutation),
                Outcome::Failed,
                AttemptReason::NoSuccessor,
            ),
            (
                "reconnect-source-handoff-current-indeterminate",
                Reply::Indeterminate,
                Outcome::ReconcileRequired,
                AttemptReason::DeviceUncertain,
            ),
        ] {
            let (mut workflow, store, base, events, _notify) =
                workflow(mode, vec![], Duration::ZERO);
            let fixture = Fixture::new();
            let runtime = fixture
                .start_with_store(store.clone(), mode, Duration::from_secs(5))
                .unwrap();
            let owner = workflow.resident_source.as_mut().unwrap();
            owner.selection = InstalledReaderSelection::fixture_for_output(
                &base.join("output-profile"),
                runtime.identity(),
            )
            .unwrap();
            owner.session = Some(Box::new(OwnedSession {
                runtime,
                _fixture: fixture,
                events: events.clone(),
                delivery_fault: false,
            }));
            let source = RecognitionProbe {
                confirmed_source: true,
                ..RecognitionProbe::default()
            };
            workflow.device = Box::new(
                RefusingBackend::with_resident_releases(vec![released(Instant::now())])
                    .with_test_output(Box::new(source)),
            );
            let calls = Rc::new(Cell::new(0));
            let model = Provider {
                calls: calls.clone(),
                batches: Rc::new(RefCell::new(vec![])),
                images: vec![],
                payload_delay: Duration::ZERO,
                kill_pid: None,
                selection_subject: Some("24 / 6"),
            };
            let ledger = Ledger::new(store.clone());
            let mut reader = Orchestrator::new(workflow, model, Ledger::new(store.clone()));
            let result = reader.run_iteration();
            if reply == Reply::Indeterminate {
                assert!(result.unwrap_err().to_string().contains("Indeterminate"));
            } else {
                result.unwrap();
            }
            assert_eq!(calls.get(), 2);
            assert_eq!(
                events.borrow().iter().filter(|e| **e == "insert").count(),
                1
            );
            let attempts = resident_client::attempts(&store).unwrap();
            assert_eq!(attempts.len(), 1);
            assert_eq!(attempts[0].reply.as_ref(), Some(&reply));
            let records = ledger.inspect(attempts[0].conversation, false).unwrap();
            let answer = records
                .iter()
                .find_map(|record| match record {
                    Record::Turn(turn) if turn.role == Role::Assistant => Some(turn),
                    _ => None,
                })
                .unwrap();
            assert_eq!(answer.outcome, outcome);
            assert!(answer
                .text
                .as_deref()
                .unwrap()
                .contains("Because the model fixture says so."));
            assert!(records.iter().any(|record| matches!(record,
                Record::OutcomeFact(fact) if fact.turn == answer.id && fact.outcome == outcome && fact.reason == reason
            )));
            assert!(!records
                .iter()
                .any(|record| matches!(record, Record::Binding(_))));
            drop(reader);
            drop(ledger);
            drop(store);
            std::fs::remove_dir_all(base).unwrap();
        }
    }

    #[test]
    fn resident_reader_rechecks_indeterminate_insertion_before_independent_placement() {
        use super::super::resident_output::ResidentOutputText;

        #[derive(Clone, Copy, Debug, PartialEq, Eq)]
        enum Prior {
            None,
            ExactEarlierBoot,
            SameBoot,
            ChangedOrder,
            PresentTarget,
            Reserved,
            SameConversation,
            Writer,
        }
        for case in [
            Prior::None,
            Prior::ExactEarlierBoot,
            Prior::SameBoot,
            Prior::ChangedOrder,
            Prior::PresentTarget,
            Prior::Reserved,
            Prior::SameConversation,
            Prior::Writer,
        ] {
            let mode = if case == Prior::PresentTarget {
                "reconnect-source-handoff-indeterminate-successor"
            } else {
                "reconnect-source-handoff-current-rejected"
            };
            let (mut workflow, store, base, events, _notify) =
                workflow(mode, vec![], Duration::ZERO);
            let owner = workflow.resident_source.as_mut().unwrap();
            let health = workflow.service_health.as_mut().unwrap();
            owner.begin(released(Instant::now()), health).unwrap();
            owner.acquire(health).unwrap();
            owner.deliver(health).unwrap();
            let runtime = owner.session.as_ref().unwrap().identity();
            owner.selection = InstalledReaderSelection::fixture_for_output(
                &base.join("output-recovery"),
                &runtime,
            )
            .unwrap();

            let ledger = Ledger::new(store.clone());
            let prior = ConversationId::new_v4();
            let next = ConversationId::new_v4();
            for conversation in [prior, next] {
                ledger
                    .create(conversation, ConversationId::new_v4(), 1)
                    .unwrap();
            }
            let journal = store.paths.data.join("native-insertion-attempts-v1.json");
            let original_journal = if case != Prior::None {
                let current = owner.captured_source.clone().unwrap();
                let mut order = current.order().to_vec();
                let target = if case == Prior::PresentTarget {
                    order.pop().unwrap()
                } else {
                    operation().0
                };
                if case == Prior::ChangedOrder {
                    order.push(operation().0);
                }
                let source = ReaderFacts::new(current.page(), order).unwrap();
                assert!(!source.order().contains(&target));
                let request = Frame {
                    scope: ConnectionIdentity {
                        runtime: RuntimeIdentity {
                            boot: if case == Prior::SameBoot {
                                runtime.boot
                            } else {
                                operation().0
                            },
                            ..runtime
                        },
                        connection: operation().0,
                        server_nonce: Some(operation().0),
                    },
                    sequence: 1,
                    operation: operation(),
                    message: Message::Request(Command::InsertAfter(InsertAfter { source, target })),
                };
                let reply_received = case != Prior::Reserved;
                resident_client::seed_unresolved_insertion(&store, prior, &request, reply_received)
                    .unwrap();
                let attempts = resident_client::attempts(&store).unwrap();
                assert_eq!(attempts.len(), 1);
                assert_eq!(attempts[0].conversation, prior);
                assert_eq!(
                    attempts[0].reply,
                    reply_received.then_some(Reply::Indeterminate)
                );
                Some(std::fs::read(&journal).unwrap())
            } else {
                assert!(!journal.exists());
                None
            };
            let conversation_state = || {
                [prior, next]
                    .map(|id| serde_json::to_value(ledger.inspect(id, false).unwrap()).unwrap())
            };
            let original_state = conversation_state();
            events.borrow_mut().clear();
            let mut backend = RecognitionProbe {
                confirmed_source: case == Prior::ExactEarlierBoot,
                ..RecognitionProbe::default()
            };
            let mut effects = 0;
            let conversation = if case == Prior::SameConversation {
                prior
            } else {
                next
            };
            let text = if case == Prior::Writer {
                ResidentOutputText::Plain("New draft")
            } else {
                ResidentOutputText::Reader {
                    question: "What is the answer to this?",
                    answer: "4",
                    center: crate::analysis::SelectionCenter::from_pixels(0.0, 0.0, 1, 1).unwrap(),
                    subject: None,
                }
            };

            let outcome = owner
                .render_answer(
                    health,
                    &mut backend,
                    &ledger,
                    conversation,
                    text,
                    None,
                    &mut || {
                        effects += 1;
                        Ok(())
                    },
                )
                .unwrap();

            if case == Prior::ExactEarlierBoot {
                assert_eq!(outcome, ResidentOutputOutcome::InsertionRefused);
                assert_eq!(
                    &*events.borrow(),
                    &["reconnect", "observe", "capture", "observe", "insert"]
                );
                assert_eq!(backend.conversation, Some(next));
                assert_eq!(effects, 1);
                let old: serde_json::Value =
                    serde_json::from_slice(&original_journal.unwrap()).unwrap();
                let new: serde_json::Value =
                    serde_json::from_slice(&std::fs::read(&journal).unwrap()).unwrap();
                assert_eq!(new["attempts"][0], old["attempts"][0]);
                let history = resident_client::attempts(&store).unwrap();
                assert_eq!(history.len(), 2);
                assert_eq!(history[1].conversation, next);
                assert_ne!(
                    history[1].request.frame().operation,
                    history[0].request.frame().operation
                );
                let new_insertion = match &history[1].request.frame().message {
                    Message::Request(Command::InsertAfter(insertion)) => insertion,
                    _ => panic!("expected a new insertion"),
                };
                assert_eq!(
                    &new_insertion.source,
                    owner.captured_source.as_ref().unwrap()
                );
            } else {
                assert_eq!(outcome, ResidentOutputOutcome::Unresolved, "{case:?}");
                assert_eq!(effects, 0, "{case:?}");
                if let Some(bytes) = original_journal {
                    assert_eq!(&*events.borrow(), &["reconnect", "observe"], "{case:?}");
                    assert_eq!(backend.conversation, None);
                    assert_eq!(std::fs::read(&journal).unwrap(), bytes);
                } else {
                    assert_eq!(&*events.borrow(), &["reconnect", "observe", "capture"]);
                    assert_eq!(backend.conversation, Some(next));
                    assert!(!journal.exists());
                }
            }
            assert_eq!(conversation_state(), original_state);

            drop(workflow);
            drop(ledger);
            drop(store);
            std::fs::remove_dir_all(base).unwrap();
        }
    }

    #[cfg(feature = "installed-resident-output")]
    #[test]
    fn reader_checks_original_insert_loss_before_paying_for_a_different_notebook() {
        use remarkable_open_sdk::{native_adapter::Rejection, PageKey};

        for (mode, prior_reply, blocked) in [
            (
                "reconnect-source-handoff-indeterminate",
                Reply::Indeterminate,
                true,
            ),
            (
                "reconnect-source-handoff-indeterminate-last-page",
                Reply::Indeterminate,
                true,
            ),
            (
                "reconnect-source-handoff-rejected",
                Reply::Rejected(Rejection::Unsupported),
                false,
            ),
            (
                "reconnect-source-handoff-indeterminate-successor",
                Reply::Indeterminate,
                false,
            ),
        ] {
            let mut releases = vec![released(Instant::now())];
            if blocked {
                releases.push(ReleasedReaderInput {
                    gesture: ResidentGesture::BlankStart,
                    ..released(Instant::now())
                });
            }
            let (mut workflow, store, base, events, _notify) =
                workflow(mode, releases, Duration::ZERO);
            let fixture = Fixture::new();
            let mut runtime = fixture
                .start_with_store(store.clone(), mode, Duration::from_secs(5))
                .unwrap();
            let source = PageKey {
                document: operation().0,
                page: operation().0,
            };
            let original = operation();
            let prior = ConversationId::new_v4();
            let insertion = InsertAfter {
                source: ReaderFacts::new(source, vec![source.page]).unwrap(),
                target: operation().0,
            };
            assert_eq!(
                runtime
                    .connection()
                    .unwrap()
                    .insert_after(
                        prior,
                        original,
                        insertion,
                        Instant::now() + Duration::from_secs(3)
                    )
                    .unwrap(),
                prior_reply
            );
            runtime.retire_connection();
            let journal = store.paths.data.join("native-insertion-attempts-v1.json");
            let bytes = std::fs::read(&journal).unwrap();
            let history = resident_client::attempts(&store).unwrap();
            assert_eq!(history.len(), 1);
            assert_eq!(history[0].conversation, prior);
            assert_eq!(history[0].request.frame().operation, original);
            assert_eq!(history[0].reply.as_ref(), Some(&prior_reply));
            let owner = workflow.resident_source.as_mut().unwrap();
            owner.selection = InstalledReaderSelection::fixture_with_installed_output();
            owner.session = Some(Box::new(OwnedSession {
                runtime,
                _fixture: fixture,
                events: events.clone(),
                delivery_fault: false,
            }));
            owner.reconnect = true;
            let calls = Rc::new(Cell::new(0));
            let model = Provider {
                calls: calls.clone(),
                batches: Rc::new(RefCell::new(vec![])),
                images: vec![],
                payload_delay: Duration::ZERO,
                kill_pid: None,
                selection_subject: None,
            };
            let mut reader = Orchestrator::new(workflow, model, Ledger::new(store.clone()));
            let result = reader.run_iteration();
            if blocked {
                assert!(result
                    .unwrap_err()
                    .to_string()
                    .contains(&original.0.to_string()));
                assert_eq!(calls.get(), 0);
            } else {
                assert!(result
                    .unwrap_err()
                    .to_string()
                    .contains("installed Reader output absent"));
                assert_eq!(calls.get(), 0);
            }
            assert_eq!(&*events.borrow(), &["reconnect", "observe", "capture"]);
            assert_eq!(std::fs::read(&journal).unwrap(), bytes);
            let entries = store
                .snapshot_heads_matching(&[Namespace::Source], 2, |_| true)
                .unwrap();
            assert!(
                entries.is_empty(),
                "refused opening staged provider evidence"
            );
            if blocked {
                let saved_heads = || {
                    store
                        .snapshot_heads_matching(
                            &[Namespace::Conversation, Namespace::Source],
                            crate::storage::MAX_ITEMS,
                            |_| true,
                        )
                        .unwrap()
                };
                let before = saved_heads();
                let error = reader.run_iteration().unwrap_err();
                assert!(error.to_string().contains(&original.0.to_string()));
                assert!(
                    saved_heads() == before,
                    "blocked blank start changed Buddy history"
                );
                assert_eq!(calls.get(), 0);
                assert_eq!(std::fs::read(&journal).unwrap(), bytes);
                assert_eq!(
                    &*events.borrow(),
                    &[
                        "reconnect",
                        "observe",
                        "capture",
                        "reconnect",
                        "observe",
                        "capture"
                    ]
                );
            }
            drop(reader);
            drop(store);
            std::fs::remove_dir_all(base).unwrap();
        }
    }

    #[test]
    fn resident_selection_refusal_leaves_no_native_insertion_attempt() {
        use crate::conversation::AttemptReason;

        let (workflow, store, base, events, _notify) = workflow(
            "reconnect-source-handoff",
            vec![released(Instant::now())],
            Duration::ZERO,
        );
        let calls = Rc::new(Cell::new(0));
        let model = Provider {
            calls: calls.clone(),
            batches: Rc::new(RefCell::new(vec![])),
            images: vec![],
            payload_delay: Duration::ZERO,
            kill_pid: None,
            selection_subject: None,
        };
        let mut reader = Orchestrator::new(workflow, model, Ledger::new(store.clone()));

        reader.run_iteration().unwrap();
        assert_eq!(calls.get(), 1);
        assert_eq!(
            &*events.borrow(),
            &["activate", "spawn", "observe", "capture"]
        );
        assert!(super::super::resident_client::attempts(&store)
            .unwrap()
            .is_empty());

        let stored = store
            .snapshot_heads_matching(&[Namespace::Source], 10, |_| true)
            .unwrap();
        let [entry] = stored.as_slice() else {
            panic!("expected one resident source capture");
        };
        let Record::ResidentCapture(evidence) =
            serde_json::from_value::<Record>(entry.payload.clone()).unwrap()
        else {
            panic!("wrong historical origin");
        };
        let history = Ledger::new(store.clone())
            .inspect(evidence.conversation, false)
            .unwrap();
        let outcomes = history
            .iter()
            .filter_map(|record| match record {
                Record::OutcomeFact(fact) => Some((&fact.outcome, &fact.reason)),
                _ => None,
            })
            .collect::<Vec<_>>();
        assert_eq!(outcomes, [(&Outcome::Failed, &AttemptReason::NoSelection)]);
        assert!(!history.iter().any(|record| matches!(
            record,
            Record::Binding(_)
                | Record::Turn(crate::conversation::Turn {
                    role: crate::conversation::Role::Assistant,
                    ..
                })
        )));

        drop(reader);
        drop(store);
        std::fs::remove_dir_all(base).unwrap();
    }

    #[test]
    fn selected_acquisition_without_release_or_after_original_expiry_never_dispatches() {
        for fault in ["no-release", "expired", "activation-cost", "corrupt"] {
            let old = if fault == "expired" {
                Instant::now() - ACQUISITION - Duration::from_secs(1)
            } else if fault == "activation-cost" {
                Instant::now() - ACQUISITION + Duration::from_millis(20)
            } else {
                Instant::now()
            };
            let releases = if fault == "no-release" {
                vec![]
            } else {
                vec![released(old)]
            };
            let (mut workflow, store, base, events, _notify) = workflow(
                if fault == "corrupt" {
                    "reconnect-source-handoff-corrupt"
                } else {
                    "reconnect-source-handoff"
                },
                releases,
                if fault == "activation-cost" {
                    Duration::from_secs(2)
                } else {
                    Duration::ZERO
                },
            );
            if fault == "activation-cost" {
                // Start the short remaining budget after fixture construction.
                workflow.device = Box::new(
                    super::super::selected_backend::RefusingBackend::with_resident_releases(vec![
                        released(Instant::now() - ACQUISITION + Duration::from_secs(1)),
                    ]),
                );
            }
            let result = workflow
                .wait_for_reader()
                .and_then(|()| workflow.acquire_reader_evidence());
            assert!(result.is_err(), "{fault}");
            let expected: &[&str] = match fault {
                "activation-cost" => &["activate"],
                "corrupt" => &["activate", "spawn", "observe", "capture"],
                _ => &[],
            };
            assert_eq!(events.borrow().as_slice(), expected, "{fault}");
            assert!(store
                .snapshot_heads_matching(&[Namespace::Source], 10, |_| true)
                .unwrap()
                .is_empty());
            drop(workflow);
            drop(store);
            std::fs::remove_dir_all(base).unwrap();
        }
    }
    #[test]
    fn unapproved_unsupervised_selection_never_reaches_factory_or_legacy_dismissal() {
        let base =
            std::env::temp_dir().join(format!("resident-unapproved-{}", uuid::Uuid::new_v4()));
        let store = Arc::new(
            Store::open(StorePaths {
                data: base.join("data"),
                cache: base.join("cache"),
                credentials: base.join("credentials"),
            })
            .unwrap(),
        );
        let backend = super::super::selected_backend::RefusingBackend::new();
        let mut workflow = Workflow::with_device(Box::new(backend), false);
        assert!(workflow
            .configure_resident_source(InstalledReaderSelection::fixture(), store.clone())
            .is_err());
        assert!(workflow.resident_source.is_none());
        assert!(workflow.acquire_reader_evidence().is_err());
        drop(workflow);
        drop(store);
        std::fs::remove_dir_all(base).unwrap();
    }
    #[test]
    fn selected_workflow_canceled_request_then_new_release_reconnects_same_child_without_reactivation(
    ) {
        use crate::device::interaction::Interaction;
        let mut polls = (0..5).map(|_| Ok(vec![])).collect::<Vec<_>>();
        polls.push(Ok(vec![Interaction::Invalidated]));
        polls.extend((0..4096).map(|_| Ok(vec![])));
        let first = ReleasedReaderInput {
            released_at: Instant::now(),
            gesture: ResidentGesture::Reader,
            input: RequestInput::scripted(polls),
        };
        let (mut workflow, store, base, events, _notify) = workflow(
            "reconnect-source-handoff",
            vec![first, released(Instant::now())],
            Duration::ZERO,
        );
        workflow.wait_for_reader().unwrap();
        let pid = workflow
            .resident_source
            .as_ref()
            .unwrap()
            .session
            .as_ref()
            .unwrap()
            .identity()
            .pid;
        assert!(workflow.acquire_reader_evidence().is_err());
        assert!(workflow.input_failed());
        assert!(!workflow.runtime_failed());
        assert!(workflow.finish_request().is_err());
        workflow.wait_for_reader().unwrap();
        let acquisition = workflow.acquire_reader_evidence().unwrap();
        let ledger = Ledger::new(store.clone());
        let attempt =
            crate::workflow::reader_attempt::Attempt::prepare(&ledger, acquisition).unwrap();
        let images = attempt.images(&ledger).unwrap();
        assert_eq!(images.len(), 4);
        workflow.deliver_reader_acquisition().unwrap();
        workflow.finish_request().unwrap();
        assert_eq!(
            workflow
                .resident_source
                .as_ref()
                .unwrap()
                .session
                .as_ref()
                .unwrap()
                .identity()
                .pid,
            pid
        );
        assert_eq!(
            &*events.borrow(),
            &[
                "activate",
                "spawn",
                "observe",
                "reconnect",
                "observe",
                "capture"
            ]
        );
        assert!(crate::workflow::resident_client::attempts(&store)
            .unwrap()
            .is_empty());
        drop(attempt);
        drop(ledger);
        drop(workflow);
        drop(store);
        std::fs::remove_dir_all(base).unwrap();
    }
    #[test]
    fn original_acquisition_budget_includes_stored_readback_encoding_and_model_payload() {
        let (workflow, store, base, events, _notify) = workflow(
            "reconnect-source-handoff",
            vec![released(
                Instant::now() - ACQUISITION + Duration::from_secs(5),
            )],
            Duration::ZERO,
        );
        let calls = Rc::new(Cell::new(0));
        let batches = Rc::new(RefCell::new(vec![]));
        let model = Provider {
            calls: calls.clone(),
            batches,
            images: vec![],
            payload_delay: Duration::from_millis(1500),
            kill_pid: None,
            selection_subject: Some("24 / 6"),
        };
        let mut reader = Orchestrator::new(workflow, model, Ledger::new(store.clone()));
        let error = reader.run_iteration().unwrap_err();
        assert!(format!("{error:#}").contains("acquisition expired"));
        assert_eq!(calls.get(), 0, "late provider dispatch");
        assert_eq!(
            &*events.borrow(),
            &["activate", "spawn", "observe", "capture"]
        );
        assert_eq!(
            store
                .snapshot_heads_matching(&[Namespace::Source], 10, |_| true)
                .unwrap()
                .len(),
            1,
            "late acknowledgment preserves retained historical evidence"
        );
        drop(reader);
        drop(store);
        std::fs::remove_dir_all(base).unwrap();
    }
    #[test]
    fn closing_input_health_poll_cannot_discharge_an_expired_acquisition_deadline() {
        let deadline = Instant::now() + Duration::from_millis(20);
        let mut provider = false;
        let result = admitted_progress(deadline, || {
            std::thread::sleep(
                deadline.saturating_duration_since(Instant::now()) + Duration::from_millis(2),
            );
            Ok(())
        })
        .map(|()| provider = true);
        assert!(result.is_err());
        assert!(!provider);
    }
    fn kill_owned(pid: u32) {
        assert_eq!(unsafe { libc::kill(pid as i32, libc::SIGKILL) }, 0);
        let end = Instant::now() + Duration::from_secs(1);
        while Instant::now() < end {
            let stat = std::fs::read_to_string(format!("/proc/{pid}/stat"));
            if stat.is_err()
                || stat
                    .unwrap()
                    .split(") ")
                    .nth(1)
                    .is_some_and(|s| s.starts_with('Z'))
            {
                return;
            }
            std::thread::sleep(Duration::from_millis(1));
        }
        panic!("owned test child did not terminate");
    }
    #[test]
    #[ignore = "owned companion contract requires root; run explicitly in an owned Linux container"]
    fn retained_reader_or_companion_death_poison_actual_provider_and_idle_owner() {
        for companion in [false, true] {
            for during_provider in [false, true] {
                let (mut workflow, store, base, events, _notify) = workflow(
                    if companion {
                        "source-handoff-companion"
                    } else {
                        "reconnect-source-handoff"
                    },
                    vec![released(Instant::now()), released(Instant::now())],
                    Duration::ZERO,
                );
                workflow.wait_for_reader().unwrap();
                let failed = workflow.service_health.as_ref().unwrap().failure_witness();
                let session = workflow
                    .resident_source
                    .as_ref()
                    .unwrap()
                    .session
                    .as_ref()
                    .unwrap();
                let pid = if companion {
                    session.companion_pid().expect("actual owned companion")
                } else {
                    session.identity().pid
                };
                if during_provider {
                    let calls = Rc::new(Cell::new(0));
                    let model = Provider {
                        calls: calls.clone(),
                        batches: Rc::new(RefCell::new(vec![])),
                        images: vec![],
                        payload_delay: Duration::ZERO,
                        kill_pid: Some(pid),
                        selection_subject: Some("24 / 6"),
                    };
                    let mut reader = Orchestrator::new(workflow, model, Ledger::new(store.clone()));
                    reader.set_trigger_enabled(false); // The real release was already consumed above.
                    assert!(reader.run_iteration().is_err());
                    assert_eq!(calls.get(), 1, "no verification/delivery after owned death");
                    assert!(failed.load(std::sync::atomic::Ordering::Acquire));
                    drop(reader);
                } else {
                    workflow.finish_request().unwrap();
                    kill_owned(pid);
                    assert!(
                        workflow.wait_for_reader().is_err(),
                        "actual idle callback must check retained child"
                    );
                    assert!(workflow.runtime_failed());
                    assert!(failed.load(std::sync::atomic::Ordering::Acquire));
                    assert_eq!(
                        events.borrow().iter().filter(|e| **e == "activate").count(),
                        1
                    );
                    drop(workflow);
                }
                drop(store);
                std::fs::remove_dir_all(base).unwrap();
            }
        }
    }
    #[test]
    fn full_delivery_boundary_policy_loss_refuses_actual_first_provider() {
        let (workflow, store, base, _events, _notify) = workflow(
            "reconnect-source-handoff-delivery-policy",
            vec![released(Instant::now())],
            Duration::ZERO,
        );
        let failed = workflow.service_health.as_ref().unwrap().failure_witness();
        let calls = Rc::new(Cell::new(0));
        let model = Provider {
            calls: calls.clone(),
            batches: Rc::new(RefCell::new(vec![])),
            images: vec![],
            payload_delay: Duration::ZERO,
            kill_pid: None,
            selection_subject: Some("24 / 6"),
        };
        let mut reader = Orchestrator::new(workflow, model, Ledger::new(store.clone()));
        assert!(reader.run_iteration().is_err());
        assert_eq!(calls.get(), 0);
        assert!(failed.load(std::sync::atomic::Ordering::Acquire));
        assert_eq!(
            store
                .snapshot_heads_matching(&[Namespace::Source], 10, |_| true)
                .unwrap()
                .len(),
            1
        );
        drop(reader);
        drop(store);
        std::fs::remove_dir_all(base).unwrap();
    }
    #[test]
    fn caught_selected_idle_observer_loss_cannot_recreate_input_around_retained_session() {
        let (mut workflow, store, base, events, _notify) = workflow(
            "reconnect-source-handoff",
            vec![released(Instant::now())],
            Duration::ZERO,
        );
        workflow.wait_for_reader().unwrap();
        workflow.finish_request().unwrap();
        let failed = workflow.service_health.as_ref().unwrap().failure_witness();
        workflow.device = Box::new(super::super::selected_backend::RefusingBackend::new());
        assert!(workflow.wait_for_reader().is_err());
        assert!(workflow.runtime_failed());
        assert!(failed.load(std::sync::atomic::Ordering::Acquire));
        workflow.device = Box::new(
            super::super::selected_backend::RefusingBackend::with_resident_releases(vec![
                released(Instant::now()),
            ]),
        );
        assert!(
            workflow.wait_for_reader().is_err(),
            "catching failure cannot renew idle input/session"
        );
        assert!(workflow.acquire_reader_evidence().is_err());
        assert_eq!(events.borrow().as_slice(), ["activate", "spawn"]);
        drop(workflow);
        drop(store);
        std::fs::remove_dir_all(base).unwrap();
    }
}
