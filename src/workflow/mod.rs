pub(crate) mod erase_plan;
pub mod exchange_history;
pub mod history;
pub mod indicator;
mod navigation;
pub mod orchestrator;
#[cfg(all(target_os = "linux", feature = "development-rm1-observation"))]
pub(crate) use orchestrator::stock_reader::prepare_rm1_inputs;
#[cfg(all(target_os = "linux", feature = "installed-resident-output"))]
pub(crate) use orchestrator::stock_reader::run_selected_stock_reader;
#[cfg(all(test, target_os = "linux", feature = "installed-resident-output"))]
pub(crate) use orchestrator::stock_reader::{
    run_selected_stock_fixture, selected_stock_note_fixture, stock_recognition_inputs,
    stock_writer_fixture,
};
#[cfg(all(target_os = "linux", feature = "installed-resident-output"))]
pub use orchestrator::stock_reader::{SharedStockReader, SharedStockSave};
#[cfg(all(
    test,
    target_os = "linux",
    feature = "development-resident-bootstrap",
    feature = "development-input-diagnostics"
))]
pub(crate) use resident_source::tests::assert_selected_policy_boundaries;
mod reader_attempt;
#[cfg(target_os = "linux")]
pub(crate) use reader_attempt::ResearchContext;
// The researched receiver joins parsed readings to its own selected admission.
#[allow(dead_code)]
mod reader_intent;
pub mod resident_client;
#[cfg(target_os = "linux")]
pub mod resident_output;
#[cfg(target_os = "linux")]
pub mod resident_request;
#[cfg(target_os = "linux")]
pub mod resident_runtime;
#[cfg(target_os = "linux")]
pub(crate) mod resident_source;
#[cfg(all(test, target_os = "linux", feature = "installed-resident-output"))]
pub(crate) use resident_source::original_pdf::assert_ordinary_pdf_reuse;
#[cfg(all(target_os = "linux", feature = "development-resident-bootstrap"))]
#[doc(hidden)]
pub use resident_source::original_pdf::development_original_pdf;
#[cfg(all(target_os = "linux", feature = "installed-resident-output"))]
pub use resident_source::original_pdf::saved_notebook;
#[cfg(all(
    test,
    target_os = "linux",
    feature = "development-resident-bootstrap",
    feature = "development-input-diagnostics"
))]
pub(crate) use resident_source::tests::fresh_receiver_fixture;
#[cfg(all(test, target_os = "linux", feature = "installed-resident-output"))]
pub(crate) use resident_source::tests::{
    bound_writer_fixture, bound_writer_fixture_using, ordinary_pdf_receiver_fixture,
    stock_first_fixture, FirstAnswerFixture, OrdinaryPdfFixtureRounds, StockFirstFixture,
};

#[cfg(target_os = "linux")]
pub mod resident_supervisor;
pub mod sdk_acquisition;
pub mod sdk_buddy_decision;
pub mod selected_buddy;
#[cfg(target_os = "linux")]
pub(crate) mod selected_resident_reader;
#[cfg(test)]
pub(crate) use reader_attempt::assert_attachment_behavior;
#[cfg(test)]
pub(crate) use reader_attempt::assert_selected_retry_control;
pub mod conversation_dispatch;
pub(crate) mod selected_backend;
pub mod symbol_pool;
pub mod xochitl_integration;

pub use navigation::ReturnOutcome;

use anyhow::Result;
use log::{debug, info};

use crate::device::backend::{DeviceBackend, Frame, RealDevice};
use crate::device::screenshot::{SCREENSHOT_VIRTUAL_HEIGHT, SCREENSHOT_VIRTUAL_WIDTH};

/// Result of checking if a page is valid for rendering answers
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum AnswerPageType {
    /// Page is blank - needs header to be rendered
    Blank,
    /// Page is not valid for answers
    Invalid,
}
pub enum AcquiredEvidence {
    Legacy {
        images: Vec<Vec<u8>>,
    },
    Sdk {
        batch: Box<remarkable_open_sdk::capture::CapturedBatch>,
        marked_source: Option<Box<crate::device::backend::MarkedSourceBinding>>,
        destination: Option<exchange_history::UserPresentationTarget>,
    },
    Development(Box<remarkable_open_sdk::development_capture::ReadOnlyDevelopmentCapture>),
    ResidentHistorical(Box<crate::conversation::ResidentSourceCapture>),
}

// Image comparison mask constants - skip UI elements that can change between screenshots
// These are in virtual coordinates (768x1024) and work for all devices since screenshots are normalized
/// Skip left toolbar area during image comparisons
pub const MASK_LEFT_OFFSET: u32 = 298;
/// Skip right side during image comparisons (scrollbar, UI elements)
pub const MASK_RIGHT_OFFSET: u32 = 125;
/// Skip top area during image comparisons (toolbar can be docked at top)
pub const MASK_TOP_OFFSET: u32 = 70;
/// Skip bottom HUD area during image comparisons
pub const MASK_BOTTOM_OFFSET: u32 = 70;

/// Default sampling rate for image comparisons (every Nth pixel)
const DEFAULT_SAMPLE_RATE: u32 = 5;
/// Sampling rate for blank page detection (more accurate, every 2nd pixel)
const BLANK_PAGE_SAMPLE_RATE: u32 = 2;

/// Main workflow coordinator
pub struct Workflow {
    device: Box<dyn DeviceBackend>,
    selected: Option<selected_backend::SelectedBackendFacade>,
    development_non_output: bool,
    frame: Frame,
    debug_dump: bool,
    iteration_count: u32,
    failure_attempted: bool,
    input_failed: bool,
    #[cfg(target_os = "linux")]
    service_health: Option<resident_supervisor::health::ServiceHealth>,
    #[cfg(target_os = "linux")]
    resident_source: Option<resident_source::ResidentSourceOwner>,
    history: history::History,
}

impl Workflow {
    /// Explicit executable selected mode. Unsupported transport never opens a
    /// RealDevice or converts historical membership into live effect authority.
    pub(crate) fn selected_runtime(
        admission: std::sync::Arc<crate::conversation::SelectedAdmission>,
        debug_dump: bool,
    ) -> Self {
        let facade = selected_backend::SelectedBackendFacade::new(
            admission,
            Box::new(selected_backend::RefusingBackend::new()),
        );
        Self::with_selected(facade, debug_dump)
    }

    #[cfg(test)]
    pub(crate) fn selected_owned_reader_fixture(
        admission: std::sync::Arc<crate::conversation::SelectedAdmission>,
    ) -> Self {
        let mut workflow = Self::selected_runtime(admission, false);
        workflow.device = Box::new(selected_backend::RefusingBackend::with_owned_fixture());
        workflow
    }
    pub fn new(
        no_draw: bool,
        trigger_corner: crate::device::touch::TriggerCorner,
        debug_dump: bool,
    ) -> Result<Self> {
        Ok(Self::with_device(
            Box::new(RealDevice::new(no_draw, trigger_corner, debug_dump)?),
            debug_dump,
        ))
    }

    #[cfg(all(target_os = "linux", feature = "installed-resident-output"))]
    pub(crate) fn selected_stock_runtime(
        admission: std::sync::Arc<crate::conversation::SelectedAdmission>,
        corner: crate::device::touch::TriggerCorner,
        debug_dump: bool,
    ) -> Result<Self> {
        let mut workflow = Self::new(false, corner, debug_dump)?;
        workflow.selected = Some(selected_backend::SelectedBackendFacade::new(
            admission,
            Box::new(selected_backend::RefusingBackend::new()),
        ));
        Ok(workflow)
    }

    pub fn with_device(device: Box<dyn DeviceBackend>, debug_dump: bool) -> Self {
        Self {
            device,
            selected: None,
            development_non_output: false,
            frame: Frame::default(),
            debug_dump,
            iteration_count: 0,
            failure_attempted: false,
            input_failed: false,
            #[cfg(target_os = "linux")]
            service_health: None,
            #[cfg(target_os = "linux")]
            resident_source: None,
            history: history::History::default(),
        }
    }

    pub(crate) fn with_selected(
        facade: selected_backend::SelectedBackendFacade,
        debug_dump: bool,
    ) -> Self {
        let mut workflow = Self::with_device(
            Box::new(selected_backend::RefusingBackend::new()),
            debug_dump,
        );
        workflow.selected = Some(facade);
        workflow
    }
    /// Source-only transport of an already-owned capture; no production bootstrap,
    /// native freshness, trigger setup or output capability follows from this.
    #[cfg(test)]
    pub(crate) fn with_selected_development_capture(
        facade: selected_backend::SelectedBackendFacade,
        capture: remarkable_open_sdk::development_capture::ReadOnlyDevelopmentCapture,
        debug_dump: bool,
    ) -> Self {
        let mut workflow = Self::with_device(
            Box::new(selected_backend::RefusingBackend::with_capture(capture)),
            debug_dump,
        );
        workflow.selected = Some(facade);
        workflow.development_non_output = true;
        workflow
    }
    pub(crate) fn is_selected(&self) -> bool {
        self.selected.is_some()
    }
    pub(super) fn selected_admission(
        &self,
    ) -> Result<std::sync::Arc<crate::conversation::SelectedAdmission>> {
        self.selected
            .as_ref()
            .map(|selected| selected.admission())
            .ok_or_else(|| anyhow::anyhow!("selected Workflow absent"))
    }
    #[cfg(test)]
    pub(crate) fn dispatch_reader(
        &mut self,
        context: Option<&crate::conversation::ReaderContext>,
        ordinal: usize,
        handoff: &crate::conversation::ReaderHandoff,
    ) -> Result<()> {
        anyhow::ensure!(
            !self.development_non_output,
            "Development Workflow cannot dispatch Reader effects"
        );
        let facade = self
            .selected
            .as_mut()
            .ok_or_else(|| anyhow::anyhow!("Unbound Workflow cannot adopt selected context"))?;
        let context =
            context.ok_or_else(|| anyhow::anyhow!("Selected effect missing Reader context"))?;
        facade.dispatch(context, ordinal, handoff)
    }

    /// Attach once after ordinary initialization, on the main-loop thread.
    #[cfg(target_os = "linux")]
    pub fn enable_service_health(
        &mut self,
        mut health: resident_supervisor::health::ServiceHealth,
    ) -> Result<()> {
        anyhow::ensure!(
            self.service_health.is_none(),
            "Service health already attached"
        );
        health.ready()?;
        self.service_health = Some(health);
        Ok(())
    }

    /// Explicit startup selection only; this performs no activation or input.
    #[cfg(target_os = "linux")]
    pub fn configure_resident_source(
        &mut self,
        selection: resident_supervisor::recovery::activation::InstalledReaderSelection,
        store: std::sync::Arc<crate::storage::Store>,
    ) -> Result<()> {
        anyhow::ensure!(
            self.service_health.is_some() && self.resident_source.is_none(),
            "Resident source requires the supervised health owner and one selection"
        );
        self.resident_source = Some(resident_source::ResidentSourceOwner::new(selection, store));
        Ok(())
    }

    #[cfg(all(
        target_os = "linux",
        feature = "development-resident-bootstrap",
        feature = "development-input-diagnostics"
    ))]
    pub fn configure_installed_resident_output(&mut self) -> Result<()> {
        use anyhow::Context;

        let owner = self
            .resident_source
            .as_mut()
            .context("resident source selection absent")?;
        if let Some(pin) = owner.installed_output()? {
            let health = self
                .service_health
                .as_mut()
                .context("resident health owner absent")?;
            let corner = self.device.configure_installed_resident_output(pin)?;
            owner.activate_at_ordinary_startup(corner, health)?;
        }
        Ok(())
    }

    #[cfg(all(
        target_os = "linux",
        feature = "development-resident-bootstrap",
        feature = "development-input-diagnostics"
    ))]
    pub fn configure_development_resident_output(&mut self, plan: &std::path::Path) -> Result<()> {
        use anyhow::Context;

        let owner = self
            .resident_source
            .as_mut()
            .context("development output requires retained supervised source selection")?;
        let health = self
            .service_health
            .as_mut()
            .context("development output requires the supervised health owner")?;
        owner.require_development_output(plan)?;
        if let Some(corner) = self.device.configure_development_resident_output(plan)? {
            owner.activate_at_startup(corner, health, None, || Ok(()))?;
        }
        Ok(())
    }

    pub(super) fn runtime_failed(&self) -> bool {
        #[cfg(target_os = "linux")]
        if self
            .resident_source
            .as_ref()
            .is_some_and(|owner| owner.fatal())
        {
            return true;
        }
        #[cfg(target_os = "linux")]
        if self
            .service_health
            .as_ref()
            .is_some_and(|health| health.failed())
        {
            return true;
        }
        self.input_failed
    }

    pub fn delay(&mut self, duration: std::time::Duration) {
        self.device.delay(duration);
    }

    pub(super) fn uses_installed_reader_history(&self) -> bool {
        #[cfg(all(target_os = "linux", feature = "installed-resident-output"))]
        {
            self.resident_source
                .as_ref()
                .is_some_and(|owner| owner.installed_output_selected())
        }
        #[cfg(not(all(target_os = "linux", feature = "installed-resident-output")))]
        false
    }

    #[cfg(all(target_os = "linux", feature = "installed-resident-output"))]
    pub(super) fn open_installed_submission(
        &mut self,
        ledger: &crate::conversation::Ledger,
        capture: &crate::conversation::ResidentSourceCapture,
        fresh_conversation: crate::storage::Uuid,
        heading_mode: Option<crate::conversation::Mode>,
    ) -> Result<()> {
        if !self.uses_installed_reader_history() {
            return Ok(());
        }
        let Some(backend) = self.device.resident_output_backend() else {
            return Ok(());
        };
        if !backend.opens_submission_page() {
            return Ok(());
        }
        let _timing = crate::measurement::Span::new("reader.open_conversation");
        let owner = self
            .resident_source
            .as_mut()
            .expect("installed owner absent");
        let health = self
            .service_health
            .as_mut()
            .expect("installed health absent");
        owner.open_submission_page(
            health,
            backend,
            ledger,
            fresh_conversation,
            capture,
            heading_mode,
        )
    }

    #[cfg(all(target_os = "linux", feature = "installed-resident-output"))]
    pub(super) fn opened_submission(
        &self,
    ) -> Option<&crate::conversation::HistoricalPageAssociation> {
        self.resident_source.as_ref()?.opened_association()
    }

    #[cfg(all(target_os = "linux", feature = "installed-resident-output"))]
    pub(super) fn opened_reader_ascii_answer_space(
        &self,
        question: &str,
        center: crate::analysis::SelectionCenter,
    ) -> Option<usize> {
        let owner = self.resident_source.as_ref()?;
        let binding = owner.opened_association()?.receipt();
        if let Some(shown) = owner.displayed_reader_question() {
            if shown != question {
                return None;
            }
            let empty_reply = resident_output::format_answer_after_question("");
            return resident_output::development::unified_ascii_answer_space(
                binding,
                false,
                resident_output::ResidentOutputText::Plain(&empty_reply),
            );
        }
        // The renderer can omit an optional About label to fit the complete answer.
        let empty_answer = resident_output::ResidentOutputText::Reader {
            question,
            answer: "",
            center,
            about: None,
        };
        resident_output::development::unified_ascii_answer_space(
            binding,
            owner.opened_page_is_new(),
            empty_answer,
        )
    }

    #[cfg(all(target_os = "linux", feature = "installed-resident-output"))]
    pub(super) fn installed_source_association(
        &self,
        ledger: &crate::conversation::Ledger,
        capture: &crate::conversation::ResidentSourceCapture,
    ) -> Result<Option<crate::conversation::HistoricalPageAssociation>> {
        match self.opened_submission() {
            Some(opened) => Ok(Some(opened.clone())),
            None => ledger.resident_answer_association(capture),
        }
    }

    /// Read-only request checks replace source-page progress drawing.
    #[cfg(target_os = "linux")]
    pub(super) fn selected_resident_conversation(
        &mut self,
        acquired: &AcquiredEvidence,
        writer_enabled: bool,
    ) -> Result<Option<resident_output::SelectedConversationRequest>> {
        if self
            .resident_source
            .as_ref()
            .is_some_and(|owner| owner.blank_start_requested())
        {
            return Ok(Some(
                resident_output::SelectedConversationRequest::BlankStart(None),
            ));
        }
        if !writer_enabled {
            return Ok(None);
        }
        #[cfg(all(
            feature = "development-resident-bootstrap",
            feature = "development-input-diagnostics"
        ))]
        if let (Some(owner), AcquiredEvidence::ResidentHistorical(capture)) =
            (&self.resident_source, acquired)
        {
            if let Some(request) = owner.installed_writer_for_page(
                capture,
                resident_supervisor::writer_request::SlotAction::Inspect,
            )? {
                return Ok(Some(
                    resident_output::SelectedConversationRequest::WriterRefinement {
                        request,
                        require_current_draft: true,
                    },
                ));
            }
            if let Some(request) = owner.take_installed_writer(capture)? {
                return Ok(Some(request));
            }
        }
        #[cfg(not(all(
            feature = "development-resident-bootstrap",
            feature = "development-input-diagnostics"
        )))]
        let _ = acquired;
        let Some(backend) = self.device.resident_output_backend() else {
            return Ok(None);
        };
        backend.selected_conversation_request()
    }

    #[cfg(target_os = "linux")]
    pub(super) fn place_resident_writer_export(
        &mut self,
        ledger: &crate::conversation::Ledger,
        conversation: crate::storage::Uuid,
        full: &str,
        receipt: &str,
        association: Option<&crate::conversation::HistoricalPageAssociation>,
        expected: &crate::conversation::ExpectedHeads,
    ) -> Result<()> {
        use resident_output::ResidentOutputText::WriterSourceDraft;

        let backend = self
            .device
            .resident_output_backend()
            .ok_or_else(|| anyhow::anyhow!("resident output backend unavailable"))?;
        #[cfg(feature = "installed-resident-output")]
        let new = self
            .resident_source
            .as_ref()
            .is_some_and(|owner| owner.opened_page_is_new());
        #[cfg(not(feature = "installed-resident-output"))]
        let new = false;
        let draft = WriterSourceDraft(full);
        let output = if backend.supports_page_text(draft, false)?
            && ((!new && association.is_some()) || backend.supports_page_text(draft, true)?)
        {
            draft
        } else {
            WriterSourceDraft(receipt)
        };
        self.place_resident_writer_output(
            ledger,
            conversation,
            output,
            Some(full),
            association,
            expected,
        )
    }

    #[cfg(target_os = "linux")]
    pub(super) fn place_resident_writer_draft(
        &mut self,
        ledger: &crate::conversation::Ledger,
        conversation: crate::storage::Uuid,
        text: resident_output::ResidentOutputText<'_>,
        association: Option<&crate::conversation::HistoricalPageAssociation>,
        expected: &crate::conversation::ExpectedHeads,
    ) -> Result<()> {
        let draft = match text {
            resident_output::ResidentOutputText::WriterSourceDraft(full) => Some(full),
            _ => None,
        };
        self.place_resident_writer_output(ledger, conversation, text, draft, association, expected)
    }

    #[cfg(target_os = "linux")]
    fn place_resident_writer_output(
        &mut self,
        ledger: &crate::conversation::Ledger,
        conversation: crate::storage::Uuid,
        text: resident_output::ResidentOutputText<'_>,
        draft: Option<&str>,
        association: Option<&crate::conversation::HistoricalPageAssociation>,
        expected: &crate::conversation::ExpectedHeads,
    ) -> Result<()> {
        use resident_output::ResidentOutputOutcome;

        let backend = self
            .device
            .resident_output_backend()
            .ok_or_else(|| anyhow::anyhow!("resident output backend unavailable"))?;
        // The editor can insert a complete note even when the keyboard can
        // only type a receipt. Keep both until the previous text is known.
        #[cfg(feature = "installed-resident-output")]
        let can_insert = self.resident_source.as_ref().is_some_and(|owner| {
            !owner.opened_page_is_new() && owner.output_editor_available(backend)
        });
        #[cfg(not(feature = "installed-resident-output"))]
        let can_insert = false;
        let draft = draft.filter(|_| can_insert);
        anyhow::ensure!(
            draft.is_some() || backend.supports_page_text(text, false)?,
            "Writer draft cannot be typed on the tablet"
        );
        // The binding was opened before generation. Only the revision that
        // authorized this result can establish the next composer boundary.
        #[cfg(feature = "installed-resident-output")]
        let text = if self.opened_submission().is_some() {
            anyhow::ensure!(
                expected.0.len() == 1,
                "Writer result has no unique revision"
            );
            resident_source::ResidentReply::Retained {
                text,
                draft,
                root: *expected.0.first().expect("one Writer revision"),
            }
        } else {
            text.into()
        };
        #[cfg(not(feature = "installed-resident-output"))]
        let _ = expected;
        match self.render_resident_answer(
            ledger,
            conversation,
            text,
            association,
            &mut || Ok(()),
        )? {
            ResidentOutputOutcome::SubmittedUnverified => {
                info!("Writer draft submitted to the resident page");
            }
            ResidentOutputOutcome::Unavailable => {
                anyhow::bail!("Writer draft saved. Page output is unavailable.");
            }
            ResidentOutputOutcome::InsertionRefused => {
                anyhow::bail!("Writer draft generated, but page insertion was refused");
            }
            ResidentOutputOutcome::Unresolved | ResidentOutputOutcome::ReusedWithoutWrite => {
                anyhow::bail!("Writer draft generated but native placement is unresolved");
            }
        }
        Ok(())
    }

    #[cfg(target_os = "linux")]
    /// Selected resident output uses retained Session plus an explicit qualified
    /// native backend; it never downgrades to the ordinary legacy renderer.
    pub(super) fn render_resident_answer<'a>(
        &mut self,
        ledger: &crate::conversation::Ledger,
        conversation: crate::storage::Uuid,
        text: impl Into<resident_source::ResidentReply<'a>>,
        association: Option<&crate::conversation::HistoricalPageAssociation>,
        before_effect: &mut dyn FnMut() -> Result<()>,
    ) -> Result<resident_output::ResidentOutputOutcome> {
        let Some(owner) = self.resident_source.as_mut() else {
            return Ok(resident_output::ResidentOutputOutcome::Unavailable);
        };
        let Some(backend) = self.device.resident_output_backend() else {
            return Ok(resident_output::ResidentOutputOutcome::Unavailable);
        };
        owner.render_answer(
            self.service_health.as_mut().expect("resident health owner"),
            backend,
            ledger,
            conversation,
            text,
            association,
            before_effect,
        )
    }

    fn ensure_runtime_active(&self) -> Result<()> {
        anyhow::ensure!(
            !self.runtime_failed(),
            "Runtime health or input lost; further activity stopped"
        );
        Ok(())
    }

    pub fn check_request_progress(&mut self) -> Result<()> {
        self.ensure_runtime_active()?;
        #[cfg(target_os = "linux")]
        if let Some(owner) = &mut self.resident_source {
            return owner.progress(self.service_health.as_mut().expect("selected health owner"));
        }
        self.check_device_progress()
    }

    fn check_device_progress(&mut self) -> Result<()> {
        if let Err(error) = self.device.check_request_guard() {
            self.input_failed = true;
            return Err(error);
        }
        #[cfg(target_os = "linux")]
        if let Some(health) = self.service_health.as_mut() {
            health.progress()?;
        }
        Ok(())
    }

    #[cfg(all(target_os = "linux", feature = "installed-resident-output"))]
    fn show_reused_progress(&mut self) {
        if let (Some(owner), Some(health)) =
            (self.resident_source.as_mut(), self.service_health.as_mut())
        {
            owner.show_reused_progress(health);
        }
    }

    #[cfg(all(target_os = "linux", feature = "installed-resident-output"))]
    fn finish_recognition_feedback(&mut self) {
        if let Some(owner) = self.resident_source.as_mut() {
            owner.finish_recognition_feedback();
        }
    }

    fn check_captured_reader_progress(&mut self) -> Result<()> {
        #[cfg(all(target_os = "linux", feature = "installed-resident-output"))]
        if self.opened_submission().is_some() {
            anyhow::ensure!(!self.runtime_failed(), "Reader service stopped");
            let owner = self.resident_source.as_mut().expect("opened source owner");
            owner
                .captured_progress(self.service_health.as_mut().expect("selected health owner"))?;
            owner.observe_saved_reader_prefix();
            return Ok(());
        }
        self.check_request_progress()
    }

    #[cfg(all(target_os = "linux", feature = "installed-resident-output"))]
    fn check_captured_selected_answer_progress(&mut self) -> Result<()> {
        use anyhow::Context as _;
        anyhow::ensure!(!self.runtime_failed(), "Reader service stopped");
        let owner = self
            .resident_source
            .as_mut()
            .context("selected source owner absent")?;
        let health = self
            .service_health
            .as_mut()
            .context("selected service health absent")?;
        owner.captured_progress(health)
    }

    pub fn finish_request(&mut self) -> Result<()> {
        #[cfg(target_os = "linux")]
        if let Some(owner) = &mut self.resident_source {
            return owner.finish(self.service_health.as_mut().expect("selected health owner"));
        }
        self.check_request_progress()?;
        if let Err(error) = self.device.finish_request_guard() {
            self.input_failed = true;
            return Err(error);
        }
        Ok(())
    }

    pub fn input_failed(&self) -> bool {
        #[cfg(target_os = "linux")]
        if self
            .resident_source
            .as_ref()
            .is_some_and(|owner| owner.canceled())
        {
            return true;
        }
        self.input_failed
    }

    fn request_canceled(&self) -> bool {
        #[cfg(all(target_os = "linux", feature = "installed-resident-output"))]
        if let Some(owner) = self
            .resident_source
            .as_ref()
            .filter(|owner| owner.opened_association().is_some())
        {
            return !self.runtime_failed()
                && owner.canceled()
                && !owner.opened_foreground_interrupted();
        }
        self.input_failed()
    }

    pub(super) fn invalidate_captured_viewport(&mut self) {
        self.input_failed = true;
    }

    pub fn begin_iteration(&mut self) -> Result<()> {
        self.check_request_progress()?;
        self.invalidate_history();
        self.failure_attempted = false;
        Ok(())
    }

    fn capture_clean(&mut self) -> Result<()> {
        self.check_request_progress()?;
        match self.device.capture() {
            Ok(frame) => self.frame = frame,
            Err(error) => {
                self.input_failed = true;
                return Err(error);
            }
        }
        Ok(())
    }

    pub fn detail_images_base64(&self) -> Result<Vec<String>> {
        self.device.detail_images()
    }
    /// Pure transport availability for startup; no request guard or acquisition.
    pub(crate) fn reader_acquisition_kind(&self) -> crate::device::backend::AcquisitionKind {
        self.device.acquisition_kind()
    }

    #[cfg(all(target_os = "linux", feature = "installed-resident-output"))]
    pub(super) fn acquire_reader_evidence_for_opening(&mut self) -> Result<AcquiredEvidence> {
        if self.uses_installed_reader_history()
            && self
                .device
                .resident_output_backend()
                .is_some_and(|backend| backend.opens_submission_page())
        {
            // Both resident capture paths poll input and session health at
            // acquisition_current, inside the gesture deadline and before Observe.
            self.ensure_runtime_active()?;
            let owner = self
                .resident_source
                .as_mut()
                .expect("installed owner absent");
            let health = self
                .service_health
                .as_mut()
                .expect("installed health absent");
            return Ok(AcquiredEvidence::ResidentHistorical(Box::new(
                owner.acquire_for_opening(health)?,
            )));
        }
        self.acquire_reader_evidence()
    }

    #[cfg(all(target_os = "linux", feature = "installed-resident-output"))]
    pub(super) fn retire_capture_peer(&mut self) {
        if let Some(owner) = &mut self.resident_source {
            owner.retire_capture_peer();
        }
    }

    /// Select first, acquire once, freeze all actual provider bytes under the guard.
    pub fn acquire_reader_evidence(&mut self) -> Result<AcquiredEvidence> {
        use crate::device::backend::AcquisitionKind;
        use base64::{engine::general_purpose::STANDARD, Engine};
        self.ensure_runtime_active()?;
        #[cfg(target_os = "linux")]
        if let Some(owner) = &mut self.resident_source {
            return Ok(AcquiredEvidence::ResidentHistorical(Box::new(
                owner.acquire(self.service_health.as_mut().expect("selected health owner"))?,
            )));
        }
        self.check_device_progress()?;
        match self.reader_acquisition_kind() {
            AcquisitionKind::Unsupported => anyhow::bail!("Reader acquisition unsupported"),
            AcquisitionKind::LegacyUnqualified => {
                let (_, png) = self.capture_screenshot_with_data()?;
                let details = self.device.detail_images()?;
                self.check_request_progress()?;
                anyhow::ensure!(details.len() < 15, "legacy provider-image bound");
                let mut images = vec![png];
                let mut total = images[0].len();
                for detail in details {
                    anyhow::ensure!(detail.len() <= 44_739_244, "legacy encoded detail bound");
                    let bytes = STANDARD.decode(detail)?;
                    anyhow::ensure!(bytes.len() <= 32 * 1024 * 1024, "legacy image bound");
                    total = total
                        .checked_add(bytes.len())
                        .ok_or_else(|| anyhow::anyhow!("legacy batch overflow"))?;
                    anyhow::ensure!(total <= 64 * 1024 * 1024, "legacy batch bound");
                    images.push(bytes);
                }
                Ok(AcquiredEvidence::Legacy { images })
            }
            AcquisitionKind::Development => {
                let capture = self.device.capture_development()?;
                self.check_request_progress()?;
                // The original PNG is not a legacy 768x1024 overview. Attempt prepares
                // provider images once through the shared pure Reader recipe.
                self.frame = Frame::default();
                Ok(AcquiredEvidence::Development(Box::new(capture)))
            }
            AcquisitionKind::Sdk => {
                let (batch, marked_source) = self.device.capture_sdk_with_marked_source()?;
                self.check_request_progress()?;
                let overview = batch
                    .images()
                    .first()
                    .ok_or_else(|| anyhow::anyhow!("SDK overview absent"))?;
                anyhow::ensure!(
                    overview.role() == remarkable_open_sdk::capture::ImageRole::Overview,
                    "SDK provider order mismatch"
                );
                self.frame = Frame {
                    png: overview.bytes().to_vec(),
                    details: vec![],
                };
                Ok(AcquiredEvidence::Sdk {
                    batch: Box::new(batch),
                    marked_source: marked_source.map(Box::new),
                    destination: self.device.marked_question_destination(),
                })
            }
        }
    }

    pub(super) fn present_marked_question(
        &mut self,
        ledger: &crate::conversation::Ledger,
        user: &crate::conversation::Turn,
        fresh: crate::conversation::marked_question::FreshMarkedQuestion,
        source: Option<&crate::device::backend::MarkedSourceBinding>,
        target: exchange_history::UserPresentationTarget,
    ) -> Result<()> {
        use crate::conversation::HistoricalPageAssociationInspection;
        use exchange_history::OutcomeStatus;

        let head = fresh.presentation_head();
        let HistoricalPageAssociationInspection::HistoricalCandidate(binding) =
            ledger.inspect_page_association(target.conversation, target.document, target.page)?
        else {
            anyhow::bail!("marked question presentation binding unavailable");
        };
        anyhow::ensure!(
            self.device.marked_question_destination() == Some(target)
                && target.conversation == user.conversation
                && binding.root_revision() == head.0,
            "marked question presentation destination unavailable"
        );
        self.check_request_progress()?;
        let erase = fresh
            .erase(ledger, &mut *self.device, source)
            .map_err(|error| error.context("marked question erase refused before acceptance"))?;
        self.navigate_after_marked_erase(erase)?;
        let backend = self
            .device
            .exchange_page_backend()
            .ok_or_else(|| anyhow::anyhow!("marked question Buddy page owner unavailable"))?;
        match exchange_history::present_user(
            ledger,
            backend,
            target,
            user,
            head,
            binding.binding_revision(),
        )? {
            OutcomeStatus::Applied => Ok(()),
            OutcomeStatus::ReconcileRequired => {
                anyhow::bail!("marked question presentation is uncertain")
            }
            _ => anyhow::bail!("marked question presentation refused"),
        }
    }

    fn navigate_after_marked_erase(
        &mut self,
        erase: crate::conversation::marked_question::EraseDisposition,
    ) -> Result<()> {
        use crate::conversation::marked_question::EraseDisposition;
        use crate::device::backend::NavigationCompletion;
        info!("Marked question erase: {erase:?}");
        if erase == EraseDisposition::Uncertain {
            self.invalidate_captured_viewport();
            anyhow::bail!("marked question erase is uncertain");
        }
        self.check_request_progress()?;
        anyhow::ensure!(
            self.navigate_to_next_page()? == NavigationCompletion::Settled,
            "marked question Buddy destination did not settle"
        );
        self.check_request_progress()
    }

    pub(super) fn marked_answer_binding(
        &self,
        ledger: &crate::conversation::Ledger,
        target: exchange_history::UserPresentationTarget,
        root: crate::storage::Uuid,
    ) -> Result<Option<crate::storage::Uuid>> {
        if self.device.marked_answer_destination() != Some(target) {
            return Ok(None);
        }
        use crate::conversation::HistoricalPageAssociationInspection::HistoricalCandidate;
        match ledger.inspect_page_association(target.conversation, target.document, target.page)? {
            HistoricalCandidate(binding) if binding.root_revision() == root => {
                Ok(Some(binding.binding_revision()))
            }
            _ => anyhow::bail!("marked answer binding changed"),
        }
    }

    pub(super) fn present_marked_answer(
        &mut self,
        ledger: &crate::conversation::Ledger,
        user: &crate::conversation::Turn,
        prepared: crate::conversation::marked_question::MarkedAnswer,
        source: Option<&crate::device::backend::MarkedSourceBinding>,
    ) -> Result<()> {
        use crate::conversation::{AttemptReason, Outcome};
        use exchange_history::PairPresentation;

        self.check_request_progress()?;
        if self.device.marked_answer_destination() != Some(prepared.target()) {
            return prepared.refuse_output(ledger);
        }
        let (erase, output) = prepared.erase(ledger, &mut *self.device, source)?;
        self.navigate_after_marked_erase(erase)?;
        let mut output =
            output.ok_or_else(|| anyhow::anyhow!("marked answer output unavailable"))?;
        let Some(backend) = self.device.exchange_page_backend() else {
            return output.record_uncompleted(
                ledger,
                Outcome::Failed,
                AttemptReason::NativeOutputUnavailable,
            );
        };
        match exchange_history::present_answer(ledger, backend, &mut output, user)
            .map_err(|error| error.context("marked answer pair refused before acceptance"))?
        {
            PairPresentation::Refused => output.record_uncompleted(
                ledger,
                Outcome::Failed,
                AttemptReason::NativeOutputUnavailable,
            ),
            PairPresentation::Uncertain => {
                self.input_failed = true;
                output.record_uncompleted(
                    ledger,
                    Outcome::ReconcileRequired,
                    AttemptReason::DeviceUncertain,
                )?;
                anyhow::bail!("marked answer presentation is uncertain")
            }
            PairPresentation::Verified(receipt) => {
                let page = receipt.page().clone();
                let operation = receipt.operation();
                let draft = output.revisions().draft;
                if !backend.observe().is_ok_and(|current| current == page) {
                    self.input_failed = true;
                    output.record_uncompleted(
                        ledger,
                        Outcome::ReconcileRequired,
                        AttemptReason::DeviceUncertain,
                    )?;
                    anyhow::bail!("marked answer presentation changed before completion");
                }
                let completed = match output.complete_answer(ledger, receipt) {
                    Ok(completed) => completed,
                    Err(error) => {
                        self.input_failed = true;
                        return Err(error.context("marked answer completion is uncertain"));
                    }
                };
                if !completed.bind_metadata(ledger, |revision| {
                    backend.bind_completed_answer(operation, &page, draft, revision)
                }) {
                    log::warn!(
                        "Marked answer completed without current presentation revision metadata"
                    );
                }
                Ok(())
            }
        }
    }

    pub(super) fn deliver_reader_acquisition(&mut self) -> Result<()> {
        #[cfg(target_os = "linux")]
        if let Some(owner) = &mut self.resident_source {
            return owner.deliver(self.service_health.as_mut().expect("selected health owner"));
        }
        self.check_request_progress()
    }
    pub fn current_image_base64(&self) -> String {
        self.frame.base64()
    }

    /// Wait for user to trigger the workflow (touch in corner)
    pub fn wait_for_trigger(&mut self) -> Result<()> {
        #[cfg(target_os = "linux")]
        if self.resident_source.is_some() {
            return self.wait_for_reader();
        }
        info!("Waiting for trigger...");
        anyhow::ensure!(
            !self.runtime_failed(),
            "Prior runtime failure blocks trigger"
        );
        #[cfg(target_os = "linux")]
        let health = &mut self.service_health;
        self.device.wait_for_trigger_with_progress(&mut || {
            #[cfg(target_os = "linux")]
            if let Some(health) = health.as_mut() {
                health.progress()?;
            }
            Ok(())
        })?;
        self.prepare_reader_trigger()
    }

    fn prepare_reader_trigger(&mut self) -> Result<()> {
        {
            let _release = crate::measurement::Span::new("reader.trigger_release_observed");
        }
        anyhow::ensure!(
            !self.runtime_failed(),
            "Prior runtime failure blocks Reader trigger"
        );
        let result = self.device.prepare_reader_trigger();
        if result.is_err() {
            self.input_failed = true;
        }
        result
    }

    /// Use the same released-gesture input guard without native resident activation.
    #[cfg(all(target_os = "linux", feature = "installed-resident-output"))]
    pub(super) fn wait_for_stock_reader(
        &mut self,
        mut on_idle: impl FnMut(),
    ) -> Result<crate::device::request_input::ReleasedReaderInput> {
        self.check_request_progress()?;
        let health = &mut self.service_health;
        self.device
            .wait_for_resident_reader(false, Some(true), false, &mut || {
                if let Some(health) = health {
                    health.progress()?;
                }
                on_idle();
                Ok(())
            })
    }

    /// Stay idle without clearing the last Q&A. Cross-device event order is
    /// unknown, so any loss of ownership wins over history gestures in a batch.
    pub fn wait_for_reader(&mut self) -> Result<()> {
        self.wait_for_reader_until(None)
    }

    /// Bounded offline diagnostics use the exact production idle dispatcher.
    pub fn wait_for_reader_bounded(&mut self, seconds: u64) -> Result<()> {
        anyhow::ensure!((1..=120).contains(&seconds), "Invalid observation duration");
        self.wait_for_reader_until(Some(
            std::time::Instant::now() + std::time::Duration::from_secs(seconds),
        ))
    }

    fn wait_for_reader_until(&mut self, deadline: Option<std::time::Instant>) -> Result<()> {
        while !self.wait_for_idle_batch(deadline, None)? {}
        Ok(())
    }

    pub(super) fn wait_for_idle_batch(
        &mut self,
        deadline: Option<std::time::Instant>,
        config: Option<&crate::config::Config>,
    ) -> Result<bool> {
        #[cfg(target_os = "linux")]
        if self.resident_source.is_some() {
            anyhow::ensure!(
                deadline.is_none(),
                "Bounded legacy observation cannot select resident source"
            );
            self.invalidate_history();
            anyhow::ensure!(!self.runtime_failed(), "Resident source health failed");
            #[cfg(feature = "installed-resident-output")]
            if self.has_editor_successor() {
                return Ok(true);
            }
            let health = self.service_health.as_mut().expect("selected health owner");
            let owner = self.resident_source.as_mut().unwrap();
            let writer_enabled = config.is_none_or(|settings| settings.admits_writer(false));
            #[cfg(feature = "installed-resident-output")]
            let history = owner.installed_output_selected()
                && config.is_some_and(|settings| {
                    use conversation_dispatch::RuntimeRoute;
                    RuntimeRoute::for_config(settings) == RuntimeRoute::OrdinaryLocal
                });
            #[cfg(not(feature = "installed-resident-output"))]
            let history = false;
            let released = match self.device.wait_for_resident_activity(
                writer_enabled,
                None,
                history,
                &mut |idle| {
                    owner.progress_idle(health)?;
                    #[cfg(feature = "installed-resident-output")]
                    if let Some(settings) = config.filter(|settings| {
                        use conversation_dispatch::RuntimeRoute;
                        RuntimeRoute::for_config(settings) == RuntimeRoute::OrdinaryLocal
                    }) {
                        return owner.check_editor(health, settings.reader_enabled(), idle);
                    }
                    if let Some(input) = idle {
                        input.wait_for_input(crate::device::request_input::INPUT_POLL_INTERVAL)?;
                    }
                    Ok(())
                },
            ) {
                Ok(released) => released,
                #[cfg(feature = "installed-resident-output")]
                Err(error) if error.is::<resident_source::editor::Submitted>() => return Ok(true),
                Err(error) => {
                    owner.fail_idle(health);
                    return Err(error);
                }
            };
            if matches!(
                released.gesture,
                crate::device::request_input::ResidentGesture::Undo
                    | crate::device::request_input::ResidentGesture::Redo
            ) {
                #[cfg(feature = "installed-resident-output")]
                if history {
                    owner.handle_exchange_history(health, released, None);
                }
                return Ok(false);
            }
            match owner.admits_release(&released, config) {
                Ok(true) => {}
                Ok(false) => return Ok(false),
                Err(error) => {
                    owner.progress(health)?;
                    log::warn!(
                        "Could not select a pending Writer request for this gesture: {error:#}"
                    );
                    if config.is_some_and(|settings| !settings.reader_enabled()) {
                        return Ok(false);
                    }
                }
            }
            return match owner.begin(released, health) {
                Ok(()) => Ok(true),
                Err(error) if owner.fatal() => Err(error),
                Err(error) => {
                    log::info!("Resident source handoff ended without acquisition: {error:#}");
                    let _ = owner.finish(health);
                    if owner.fatal() {
                        return Err(error);
                    }
                    Ok(false)
                }
            };
        }

        use crate::device::interaction::Interaction;
        let timeout =
            deadline.map(|limit| limit.saturating_duration_since(std::time::Instant::now()));
        anyhow::ensure!(
            !self.runtime_failed(),
            "Prior runtime failure blocks idle input"
        );
        #[cfg(target_os = "linux")]
        let health = &mut self.service_health;
        let events = self
            .device
            .wait_for_interactions_with_progress(timeout, &mut || {
                #[cfg(target_os = "linux")]
                if let Some(health) = health.as_mut() {
                    health.progress()?;
                }
                Ok(())
            })?;
        let invalidated = events.contains(&Interaction::Invalidated);
        if invalidated {
            self.invalidate_history();
        }
        if events.contains(&Interaction::Reader) {
            self.invalidate_history();
            let admitted = config.is_none_or(|settings| {
                conversation_dispatch::RuntimeRoute::for_config(settings)
                    .reader_trigger(settings, &events)
            });
            if admitted {
                self.prepare_reader_trigger()?;
            }
            return Ok(admitted);
        }
        if !invalidated {
            for event in events {
                let action = match event {
                    Interaction::Undo => history::Action::Undo,
                    Interaction::Redo => history::Action::Redo,
                    _ => continue,
                };
                match self.history_action(action) {
                    Ok(true) => info!("Q&A history {:?}: {:?}", action, self.history.state()),
                    Ok(false) => debug!("Q&A history {:?}: unavailable or redundant", action),
                    Err(error) => log::warn!("Q&A history stopped: {error}"),
                }
            }
        }
        Ok(false)
    }

    /// Take a screenshot and return the base64-encoded image
    pub fn capture_screenshot(&mut self) -> Result<String> {
        info!("Capturing screenshot...");
        self.capture_clean()?;
        Ok(self.frame.base64())
    }

    /// Take a screenshot and return both base64 and raw PNG data
    pub fn capture_screenshot_with_data(&mut self) -> Result<(String, Vec<u8>)> {
        info!("Capturing screenshot...");
        self.capture_clean()?;
        let base64 = self.frame.base64();
        let png_data = self.frame.png.clone();

        // Debug dump if enabled
        if self.debug_dump {
            self.iteration_count += 1;
            let filename = format!(
                "/tmp/reader-buddy-screenshot-{:03}.png",
                self.iteration_count
            );
            if let Err(e) = std::fs::write(&filename, &self.frame.png) {
                log::warn!("Failed to save debug screenshot: {}", e);
            } else {
                log::debug!("Saved debug screenshot to {}", filename);
            }
        }

        Ok((base64, png_data))
    }

    /// Show progress indicator to user
    pub fn show_progress(&mut self, message: &str) -> Result<()> {
        self.invalidate_history();
        self.device.progress(Some(message))?;
        Ok(())
    }

    /// Clear progress indicator
    pub fn clear_progress(&mut self) -> Result<()> {
        self.invalidate_history();
        self.device.progress(None)?;
        Ok(())
    }

    /// Erase a region on the screen using the eraser tool
    pub fn erase_region(&mut self, region: &crate::analysis::BoundingBox) -> Result<()> {
        self.invalidate_history();
        info!(
            "Erasing region at ({}, {}) size {}x{}",
            region.x, region.y, region.width, region.height
        );

        let top_left = (region.x, region.y);
        let bottom_right = (region.x + region.width, region.y + region.height);

        // Use the eraser tool to erase the rectangle
        self.device.erase(top_left, bottom_right)?;

        Ok(())
    }

    /// Smart erase that only erases detected ink pixels within the region
    pub fn erase_region_smart(
        &mut self,
        region: &crate::analysis::BoundingBox,
        screenshot_data: &[u8],
    ) -> Result<()> {
        self.invalidate_history();
        use image::Rgba;

        info!(
            "Smart erasing region at ({}, {}) size {}x{}",
            region.x, region.y, region.width, region.height
        );

        // Load the screenshot
        let img = image::load_from_memory(screenshot_data)?;
        let gray_img = img.to_luma8();

        let plan = erase_plan::smart_erase_plan(region, &gray_img);
        let rows_with_ink = &plan.ink_rows;

        debug!(
            "Found {} rows with ink out of {} total rows",
            rows_with_ink.len(),
            region.height
        );

        // Debug dump if enabled - show erase mask overlay
        if self.debug_dump {
            let mut debug_img = img.to_rgba8();
            // Draw red box around the region
            for x in region.x.max(0)..((region.x + region.width).min(768)) {
                if x >= 0 && x < debug_img.width() as i32 {
                    if region.y >= 0 && region.y < debug_img.height() as i32 {
                        debug_img.put_pixel(x as u32, region.y as u32, Rgba([255, 0, 0, 255]));
                    }
                    let bottom_y =
                        (region.y + region.height - 1).min(debug_img.height() as i32 - 1);
                    if bottom_y >= 0 && bottom_y < debug_img.height() as i32 {
                        debug_img.put_pixel(x as u32, bottom_y as u32, Rgba([255, 0, 0, 255]));
                    }
                }
            }
            // Highlight rows to be erased in yellow
            for &y in rows_with_ink {
                for x in region.x.max(0)..((region.x + region.width).min(768)) {
                    if x >= 0
                        && x < debug_img.width() as i32
                        && y >= 0
                        && y < debug_img.height() as i32
                    {
                        debug_img.put_pixel(x as u32, y as u32, Rgba([255, 255, 0, 128]));
                    }
                }
            }
            let filename = format!(
                "/tmp/reader-buddy-erase-mask-{:03}.png",
                self.iteration_count
            );
            if let Err(e) = debug_img.save(&filename) {
                log::warn!("Failed to save debug erase mask: {}", e);
            } else {
                log::debug!("Saved debug erase mask to {}", filename);
            }
        }

        // Keep repeated overlapping rectangles as distinct ordered calls.
        for (from, to) in plan.rectangles {
            self.device.erase(from, to)?;
        }

        Ok(())
    }

    /// Draw a reference symbol at a location using bitmap rendering
    pub fn draw_symbol(&mut self, x: i32, y: i32, symbol: &str) -> Result<()> {
        self.invalidate_history();
        info!("Drawing reference symbol '{}' at ({}, {})", symbol, x, y);

        let positioned_bitmap = selected_backend::positioned_symbol(x, y, symbol);

        self.device.bitmap(&positioned_bitmap)?;

        Ok(())
    }

    pub fn invalidate_history(&mut self) {
        self.history.discard();
        self.device.history_discard();
    }

    pub fn history_state(&self) -> history::State {
        self.history.state()
    }

    /// Registers only a completely persisted Q&A after all header/body
    /// operations. Observation failure does not retroactively fail rendered text.
    pub fn render_qa(&mut self, text: &str) -> Result<()> {
        self.invalidate_history();
        let before = self.device.history_snapshot(None).unwrap_or_else(|error| {
            log::warn!("Q&A history preparation unavailable: {error}");
            None
        });
        if let Err(error) = self.device.render_text(text) {
            self.invalidate_history();
            return Err(error);
        }
        if let Some(before) = before {
            let expected = format!("{}{text}", before.content.text());
            match self.device.history_snapshot(Some(&expected)) {
                Ok(Some(applied)) => {
                    if !self.history.arm(before, applied, text) {
                        self.invalidate_history();
                    }
                }
                result => {
                    if let Err(error) = result {
                        log::warn!("Q&A history persistence unavailable: {error}");
                    }
                    self.invalidate_history();
                }
            }
        } else {
            self.device.history_discard();
        }
        Ok(())
    }

    /// History failures never type error text, draw an X or retry a native edit.
    pub fn history_action(&mut self, action: history::Action) -> Result<bool> {
        anyhow::ensure!(!self.is_selected(), "Selected native history unsupported");
        if self.history.state() == history::State::Empty {
            return Ok(false);
        }
        let current = match self.device.history_snapshot(None) {
            Ok(Some(state)) => state,
            Ok(None) => {
                self.invalidate_history();
                return Ok(false);
            }
            Err(error) => {
                self.invalidate_history();
                return Err(error);
            }
        };
        let Some(command) = self.history.begin(action, &current) else {
            if self.history.state() == history::State::Empty {
                self.device.history_discard();
            }
            return Ok(false);
        };
        let expected = self
            .history
            .pending_text()
            .expect("begin returned a pending command");
        let result = self.device.history_mutate(command, &expected);
        if let Err(error) = self.history.finish(result) {
            self.invalidate_history();
            return Err(error);
        }
        Ok(true)
    }

    /// Render text on the screen using the keyboard
    /// Note: The caller is responsible for including any desired newlines in the text
    pub fn render_text(&mut self, text: &str) -> Result<()> {
        self.invalidate_history();
        // Typing may partially change the page before a backend failure.
        info!("Rendering text ({} bytes)", text.len());
        self.device.render_text(text)?;
        Ok(())
    }

    /// Switch keyboard to body text mode (should be called once before rendering)
    pub fn set_body_text_mode(&mut self) -> Result<()> {
        self.invalidate_history();
        // Even a partial mode change can alter the viewport.
        self.device.body_mode()?;
        Ok(())
    }

    /// Navigate to the next page (swipe left)
    pub fn navigate_to_next_page(
        &mut self,
    ) -> Result<crate::device::backend::NavigationCompletion> {
        self.invalidate_history();
        self.device
            .navigate(xochitl_integration::NavigationDirection::Next)
    }

    /// Navigate back to the previous page (swipe right)
    pub fn navigate_to_previous_page(
        &mut self,
    ) -> Result<crate::device::backend::NavigationCompletion> {
        self.invalidate_history();
        self.device
            .navigate(xochitl_integration::NavigationDirection::Previous)
    }

    /// Diagnostic classification only. REM40 owns future Buddy-page feedback.
    pub fn report_failure(&mut self, failure: indicator::Failure) -> Result<()> {
        if self.failure_attempted {
            return Ok(());
        }
        self.failure_attempted = true;
        self.invalidate_history();
        info!("Reader outcome: {failure:?}");
        self.device.record_failure(failure);
        Ok(())
    }

    /// Decide whether the standalone workflow can start on this prepared blank page.
    pub fn is_valid_answer_page(&mut self) -> Result<AnswerPageType> {
        self.capture_clean()?;
        let img = match image::load_from_memory(&self.frame.png) {
            Ok(img) => img,
            Err(error) => {
                log::warn!("Failed to load screenshot for page check: {}", error);
                return Ok(AnswerPageType::Invalid);
            }
        };
        let page_type = if Self::classify_answer_page(&img) == AnswerPageType::Blank
            && self.device.prepared_scene_is_empty()?
        {
            AnswerPageType::Blank
        } else {
            AnswerPageType::Invalid
        };
        info!("Answer page classification: {:?}", page_type);
        Ok(page_type)
    }

    pub(super) fn prepared_scene_is_empty(&mut self) -> Result<bool> {
        self.device.prepared_scene_is_empty()
    }

    pub fn capture_page(&mut self) -> Result<image::DynamicImage> {
        Ok(image::load_from_memory(&self.capture_page_data()?)?)
    }

    pub fn capture_page_data(&mut self) -> Result<Vec<u8>> {
        self.capture_clean()?;
        Ok(self.frame.png.clone())
    }

    pub fn verify_navigation_to(&mut self, original: &image::DynamicImage) -> Result<bool> {
        let current = self.capture_page()?;
        Ok(Self::is_same_page(original, &current))
    }

    /// Check the source before moving, then attempt at most one verified return.
    pub fn return_to_original_page(
        &mut self,
        original: &image::DynamicImage,
    ) -> Result<ReturnOutcome> {
        navigation::return_to_original_page(self, original)
    }

    pub fn is_same_page(original: &image::DynamicImage, current: &image::DynamicImage) -> bool {
        Self::compute_image_similarity_masked(
            original,
            current,
            MASK_LEFT_OFFSET,
            MASK_RIGHT_OFFSET,
            MASK_TOP_OFFSET,
            MASK_BOTTOM_OFFSET,
            DEFAULT_SAMPLE_RATE,
        ) >= 0.999
    }

    /// Screen evidence for a prepared blank successor. Page ownership comes from the ledger.
    pub fn classify_answer_page(img: &image::DynamicImage) -> AnswerPageType {
        let page = img.to_luma8();
        let page_mask = [
            MASK_LEFT_OFFSET,
            MASK_RIGHT_OFFSET,
            MASK_TOP_OFFSET,
            MASK_BOTTOM_OFFSET,
        ];
        if page.dimensions() == (SCREENSHOT_VIRTUAL_WIDTH, SCREENSHOT_VIRTUAL_HEIGHT)
            && Self::sampled_similarity(&page, page_mask, BLANK_PAGE_SAMPLE_RATE, |_, _| 255)
                >= 0.998
        {
            return AnswerPageType::Blank;
        }
        AnswerPageType::Invalid
    }

    pub fn compose_qa(
        question: &str,
        answer: &str,
        center: crate::analysis::SelectionCenter,
    ) -> String {
        format!("<Start of Q-A block for Q @ {center}>\nQ: {question}\n\nA: {answer}\n<End of Q-A block for Q @ {center}>\n")
    }

    fn with_source_description(body: String, about: Option<&str>) -> String {
        match about {
            Some(description) => format!("{description}\n{body}"),
            None => body,
        }
    }

    /// Compute similarity between two images with masking (returns 0.0-1.0, where 1.0 is identical)
    /// Skips left/right toolbar areas, top area (for docked toolbar), and bottom HUD area
    /// Note: For full-page comparisons, images are always 768x1024 (virtual coordinates)
    ///
    /// # Arguments
    /// * `sample_rate` - Sample every Nth pixel (lower = more accurate but slower)
    pub fn compute_image_similarity_masked(
        img1: &image::DynamicImage,
        img2: &image::DynamicImage,
        left_offset: u32,
        right_offset: u32,
        top_offset: u32,
        bottom_offset: u32,
        sample_rate: u32,
    ) -> f32 {
        if img1.width() != img2.width() || img1.height() != img2.height() {
            return 0.0;
        }
        let reference = img2.to_luma8();
        Self::sampled_similarity(
            &img1.to_luma8(),
            [left_offset, right_offset, top_offset, bottom_offset],
            sample_rate,
            |x, y| reference.get_pixel(x, y)[0],
        )
    }

    fn sampled_similarity(
        image: &image::GrayImage,
        [left, right, top, bottom]: [u32; 4],
        sample_rate: u32,
        reference: impl Fn(u32, u32) -> u8,
    ) -> f32 {
        let (width, height) = image.dimensions();
        if sample_rate == 0
            || left.saturating_add(right) >= width
            || top.saturating_add(bottom) >= height
        {
            return 0.0;
        }
        let mut total_diff: u64 = 0;
        let mut pixel_count: u64 = 0;
        // Both comparisons sample the same grid, aligned to the image origin.
        let samples = |start, end| {
            (0..end)
                .step_by(sample_rate as usize)
                .skip_while(move |&n| n < start)
        };
        for y in samples(top, height - bottom) {
            for x in samples(left, width - right) {
                let diff = u64::from(image.get_pixel(x, y)[0].abs_diff(reference(x, y)));
                total_diff += diff * diff;
                pixel_count += 1;
            }
        }

        if pixel_count == 0 {
            return 0.0;
        }

        let mse = total_diff as f32 / pixel_count as f32;
        let max_mse = 255.0 * 255.0;
        1.0 - (mse / max_mse).min(1.0)
    }

    #[cfg(test)]
    fn create_blank_image() -> image::DynamicImage {
        let white_img = image::GrayImage::from_pixel(
            SCREENSHOT_VIRTUAL_WIDTH,
            SCREENSHOT_VIRTUAL_HEIGHT,
            image::Luma([255u8]),
        );
        image::DynamicImage::ImageLuma8(white_img)
    }
}

#[cfg(test)]
mod page_tests {
    use super::*;
    use image::{DynamicImage, GenericImage, Rgba};

    fn ink(mut page: DynamicImage, left: u32, top: u32, width: u32, height: u32) -> DynamicImage {
        for y in top..top + height {
            for x in left..left + width {
                page.put_pixel(x, y, Rgba([0, 0, 0, 255]));
            }
        }
        page
    }

    #[test]
    fn page_identity_ignores_toolbar_but_detects_changed_content() {
        let blank = Workflow::create_blank_image();
        let toolbar = ink(blank.clone(), 0, 100, 100, 500);
        assert!(Workflow::is_same_page(&blank, &toolbar));
        let content = ink(blank.clone(), 320, 200, 200, 300);
        assert!(!Workflow::is_same_page(&blank, &content));
        assert!(!Workflow::is_same_page(
            &blank,
            &DynamicImage::new_luma8(10, 10)
        ));
    }

    #[test]
    fn a_heading_does_not_make_an_occupied_page_eligible() {
        let blank = Workflow::create_blank_image();
        assert_eq!(
            Workflow::classify_answer_page(&blank),
            AnswerPageType::Blank
        );
        let heading = ink(blank, 320, 90, 200, 30);
        assert_eq!(
            Workflow::classify_answer_page(&heading),
            AnswerPageType::Invalid
        );
        let answered = ink(heading, 320, 200, 200, 300);
        assert_eq!(
            Workflow::classify_answer_page(&answered),
            AnswerPageType::Invalid
        );
    }

    #[test]
    fn invalid_comparison_regions_never_panic_or_match() {
        let tiny = DynamicImage::new_luma8(10, 10);
        assert_eq!(
            Workflow::compute_image_similarity_masked(&tiny, &tiny, 298, 125, 70, 70, 5),
            0.0
        );
        assert_eq!(
            Workflow::compute_image_similarity_masked(&tiny, &tiny, 0, 0, 0, 0, 0),
            0.0
        );
    }

    #[test]
    fn qa_format_preserves_values_lines_and_matching_delimiters() {
        assert_eq!(
            Workflow::compose_qa(
                "G unc.?",
                "G = (6.674215 +/- 0.000092) * 10^-11\nunits",
                crate::analysis::SelectionCenter::from_pixels(384.0, 512.0, 768, 1024).unwrap()
            ),
            "<Start of Q-A block for Q @ (0.5, 0.5)>\nQ: G unc.?\n\nA: G = (6.674215 +/- 0.000092) * 10^-11\nunits\n<End of Q-A block for Q @ (0.5, 0.5)>\n"
        );
    }

    #[test]
    fn qa_delimiters_share_normalized_endpoint_coordinates() {
        for (x, y, expected) in [(0.0, 1024.0, "(0, 1)"), (768.0, 0.0, "(1, 0)")] {
            let block = Workflow::compose_qa(
                "Why?",
                "Because.",
                crate::analysis::SelectionCenter::from_pixels(x, y, 768, 1024).unwrap(),
            );
            assert_eq!(block, format!("<Start of Q-A block for Q @ {expected}>\nQ: Why?\n\nA: Because.\n<End of Q-A block for Q @ {expected}>\n"));
            assert_eq!(block.bytes().filter(|b| *b == b'\n').count(), 5);
        }
    }
}
