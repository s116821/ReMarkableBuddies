//! Resident target acquisition, distinct from historical source pixels.
//! Only an explicitly qualified backend can assess page bindings and a
//! live output lease. Ordinary DeviceBackend implementations expose no backend.
pub use super::resident_source::DevelopmentTargetLease;
use crate::{
    conversation::{HistoricalPageAssociation, Ledger},
    device::request_input::RequestInput,
    storage::Uuid,
};
use anyhow::{ensure, Result};
use remarkable_open_sdk::{
    native_adapter::{HistoricalCapture, ReaderFacts, RuntimeIdentity},
    navigation::LogicalDirection,
};
use std::{sync::Arc, time::Instant};
#[cfg(all(
    feature = "development-resident-bootstrap",
    feature = "development-input-diagnostics"
))]
pub mod development;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PageUse {
    /// Qualified current-device association, reconciled through existing Ledger.
    RelevantBuddy,
    /// Recognition and existing association inspection positively exclude Buddy.
    ConfirmedNonBuddy,
    /// Includes unknown content, stale or conflicting bindings, and failed checks.
    Unresolved,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ResidentOutputOutcome {
    Unavailable,
    Unresolved,
    /// The SDK explicitly rejected this insertion without applying it.
    InsertionRefused,
    ReusedWithoutWrite,
    /// Rendering was submitted under the backend lease; persistence not implied.
    SubmittedUnverified,
}

#[cfg(all(
    feature = "development-resident-bootstrap",
    feature = "development-input-diagnostics"
))]
pub(super) fn runtime_session(runtime: &RuntimeIdentity) -> String {
    format!("{}:{}:{}", runtime.boot, runtime.pid, runtime.start_ticks)
}

/// The file revision witnesses the whole save. The optional baseline excludes
/// any new draft the editor saved together with the submitted reply.
#[cfg(feature = "installed-resident-output")]
pub struct ReaderReplySave {
    pub observation: crate::conversation::SourceObservation,
    pub baseline: Option<crate::device::native_text::NativeText>,
}

#[cfg(feature = "installed-resident-output")]
impl ReaderReplySave {
    pub(in crate::workflow) fn on_reused_page(
        mut self,
        opened: &crate::device::stock_reader::Selection,
    ) -> Result<Self> {
        let saved = &mut self.observation;
        ensure!(
            saved.document == opened.document()
                && saved.page == opened.page()
                && saved.visit == opened.visit
                && saved
                    .session
                    .split_once(':')
                    .is_some_and(|(_, editor)| editor == opened.session),
            "Shared Reader save no longer matches the open page"
        );
        saved.order_revision = Some(crate::storage::digest(&serde_json::to_vec(
            &opened.order(),
        )?));
        saved.evidence_procedure = crate::conversation::INSTALLED_REUSED_READBACK.into();
        Ok(self)
    }
}

/// A nonblocking saved-scene observation armed before typing.
#[cfg(feature = "installed-resident-output")]
pub trait ReaderSaveObservation {
    /// The reused page before this exchange. Only used to start listening
    /// for a draft. Saved readback still has to confirm the entire page.
    fn prior_transcript(&self) -> Option<String> {
        None
    }

    fn verify_prewrite(&mut self) -> Result<()> {
        anyhow::bail!("Reader scene baseline unavailable")
    }

    fn observe(&mut self, expected: &str)
        -> Result<Option<crate::conversation::SourceObservation>>;

    /// Keep the parsed text when the displayed question can accept a new draft.
    fn observe_current_prefix(&mut self, expected: &str) -> Result<Option<ReaderReplySave>> {
        Ok(self.observe(expected)?.map(|observation| ReaderReplySave {
            observation,
            baseline: None,
        }))
    }

    /// Recover the composer boundary on the current visit without waiting.
    /// The saved question may already have an unsent draft above it.
    fn question_input(&mut self, _expected: &str) -> Result<Option<ReaderReplySave>> {
        Ok(None)
    }

    /// Witness an acknowledged prefix on its original page for later recovery.
    /// This is never permission to type on the current page.
    fn observe_original_prefix(&mut self, expected: &str) -> Result<Option<ReaderReplySave>> {
        self.observe_current_prefix(expected)
    }

    /// The last foreground read may have consumed a save as the visit ended.
    /// Check once on handoff, then rely on original-page events as usual.
    fn recheck_on_handoff(&mut self) {}

    /// After the final key, verify the original file even if the user left.
    /// The boolean is true only while the original visit can still take input.
    /// A shared answer requires its own first-write or reused-page evidence.
    fn observe_released(
        &mut self,
        expected: &str,
        shared_answer: bool,
    ) -> Result<Option<(ReaderReplySave, bool)>>;

    /// Check the exact already-submitted prefix without waiting for a save.
    fn check_prefix(&mut self, expected: &str) -> Result<bool> {
        Ok(self.observe(expected)?.is_some())
    }

    /// Confirm the exact prefix on this visit before appending to it.
    fn confirm_question(
        &mut self,
        expected: &str,
        deadline: Instant,
        progress: &mut dyn FnMut() -> Result<()>,
    ) -> Result<()>;

    /// A finished note may share its first save with the next unsent edit.
    fn confirm_writer_draft(
        &mut self,
        expected: &str,
        deadline: Instant,
        progress: &mut dyn FnMut() -> Result<()>,
    ) -> Result<Option<ReaderReplySave>> {
        self.confirm_saved_prefix(expected, deadline, progress)
    }

    /// Confirm a staged Reader question before appending its answer.
    fn confirm_saved_prefix(
        &mut self,
        expected: &str,
        deadline: Instant,
        progress: &mut dyn FnMut() -> Result<()>,
    ) -> Result<Option<ReaderReplySave>> {
        self.confirm_question(expected, deadline, progress)?;
        Ok(None)
    }
}

pub enum SelectedConversationRequest {
    BlankStart(Option<Uuid>),
    /// Ordinary installed receivers cannot consume fresh regional generation.
    UnsupportedRegionalWriter,
    WriterCurrentTarget(crate::writer::target::CurrentRequest),
    WriterRefinement {
        request: crate::writer::Request,
        require_current_draft: bool,
    },
}

impl SelectedConversationRequest {
    pub(crate) fn installed_writer_memory(
        &self,
        store: &crate::storage::Store,
        configured: Option<&Arc<dyn crate::memory::Provider>>,
    ) -> Result<Option<Arc<dyn crate::memory::Provider>>> {
        // Only the installed queue selects the current draft. Development plans
        // keep their declared inputs, including when local memory is enabled.
        let (
            Self::WriterRefinement {
                require_current_draft: true,
                ..
            },
            Some(provider),
        ) = (self, configured)
        else {
            return Ok(None);
        };
        provider.admit_ordinary_writer(store)?;
        Ok(Some(Arc::clone(provider)))
    }
}

#[derive(Clone, Copy)]
pub enum ReaderAbout<'a> {
    /// The Markdown-escaped About line from the validated source-target record.
    PreparedLine(&'a str),
    Subject(&'a crate::analysis::ReaderSubject),
}

#[derive(Clone, Copy)]
pub enum ResidentOutputText<'a> {
    Plain(&'a str),
    WriterSourceDraft(&'a str),
    ReaderQuestion {
        question: &'a str,
        about: Option<ReaderAbout<'a>>,
    },
    Reader {
        question: &'a str,
        answer: &'a str,
        center: crate::analysis::SelectionCenter,
        about: Option<ReaderAbout<'a>>,
    },
}

pub(super) fn format_question(question: &str) -> String {
    format!("Q: {question}\n")
}

pub(super) fn format_answer_after_question(answer: &str) -> String {
    let answer = crate::conversation_layout::normalize_line_endings(answer);
    format!("\nA: {answer}\n")
}

pub(super) fn format_exchange(request: &str, response: impl std::fmt::Display) -> String {
    format!("Q: {request}\n\nA: {response}\n")
}

/// The open conversation's writer refused the completed answer before any input.
#[derive(Debug)]
pub(super) struct ReaderTextUnavailable;

impl std::fmt::Display for ReaderTextUnavailable {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Reader answer cannot be displayed in full")
    }
}

impl std::error::Error for ReaderTextUnavailable {}

impl ResidentOutputText<'_> {
    pub(super) fn is_empty(&self) -> bool {
        matches!(self, Self::Plain(text) if text.is_empty())
    }
}

/// Read-only service checks during guarded stock navigation.
#[cfg(feature = "installed-resident-output")]
pub trait StockNotebookObservation {
    fn progress(&mut self) -> Result<()>;
    fn observe(&mut self, input: &mut RequestInput, end: Instant) -> Result<ReaderFacts>;
}

/// The captured source, any deleted predecessor, and an already reserved operation.
#[cfg(feature = "installed-resident-output")]
pub struct StockAppendSource<'a> {
    pub facts: &'a ReaderFacts,
    pub after_deleted: Option<Uuid>,
    pub operation: Option<Uuid>,
}

#[cfg(feature = "installed-resident-output")]
pub struct SelectedFirstRenderer {
    pub renderer: Box<dyn ResidentRenderer>,
    pub watch: Box<dyn ReaderSaveObservation>,
}

#[cfg(feature = "installed-resident-output")]
pub struct SelectedReusedRenderer {
    pub(super) output: SelectedFirstRenderer,
    pub(super) admission: super::resident_source::SelectedFirstOutputTarget,
}

#[cfg(feature = "installed-resident-output")]
pub type ReplyKeyboard = std::rc::Rc<std::cell::RefCell<crate::device::keyboard::Keyboard>>;

/// Trusted native adapter seam, analogous to DeviceBackend, not an authority
/// minted by ReaderFacts. No production implementation is supplied here.
/// Implementations must resolve page ownership through existing Ledger bindings.
pub trait ResidentOutputBackend {
    /// Inspect the previous delivered exchange before publishing the new question.
    #[cfg(feature = "installed-resident-output")]
    fn prepare_selected_reused_question(
        &mut self,
        _runtime: &RuntimeIdentity,
        _target: &ReaderFacts,
        _binding: &crate::conversation::SelectedBindingCandidate,
        _reader: &crate::conversation::SelectedAdmission,
    ) -> Result<Option<SelectedReusedRenderer>> {
        Ok(None)
    }

    /// A native reply runs under the observer that was opened with this
    /// keyboard present. Creating another input device invalidates that guard.
    #[cfg(feature = "installed-resident-output")]
    fn typed_reply_keyboard(&self, _runtime: &RuntimeIdentity) -> Result<ReplyKeyboard> {
        anyhow::bail!("No installed reply keyboard")
    }

    #[cfg(feature = "installed-resident-output")]
    fn prepare_selected_first_answer(
        &mut self,
        _runtime: &RuntimeIdentity,
        _target: &ReaderFacts,
        _binding: &crate::conversation::BindingReceipt,
        _text: ResidentOutputText<'_>,
    ) -> Result<Option<SelectedFirstRenderer>> {
        Ok(None)
    }

    #[cfg(feature = "installed-resident-output")]
    fn watch_reader_save(
        &self,
        _runtime: &RuntimeIdentity,
        _facts: &ReaderFacts,
        _binding: &HistoricalPageAssociation,
    ) -> Result<Option<Box<dyn ReaderSaveObservation>>> {
        Ok(None)
    }

    /// This request has a verified newly created Blank notebook target.
    #[cfg(feature = "installed-resident-output")]
    fn can_stage_title(&self, _target: &ReaderFacts) -> bool {
        false
    }

    /// A reused page also needs a baseline for the text and ink already on it.
    #[cfg(feature = "installed-resident-output")]
    fn watch_reused_reader_save(
        &self,
        _runtime: &RuntimeIdentity,
        _facts: &ReaderFacts,
        _binding: &HistoricalPageAssociation,
    ) -> Result<Option<Box<dyn ReaderSaveObservation>>> {
        Ok(None)
    }

    #[cfg(feature = "installed-resident-output")]
    fn opens_submission_page(&self) -> bool {
        false
    }

    #[cfg(feature = "installed-resident-output")]
    fn bind_opened_page(
        &mut self,
        _ledger: &Ledger,
        _conversation: Uuid,
        _target: &ReaderFacts,
        _stock_capture: Option<(&[u8], Uuid)>,
    ) -> Result<()> {
        anyhow::bail!("early Buddy page binding unavailable")
    }

    #[cfg(feature = "installed-resident-output")]
    fn admit_selected_first_source(
        &mut self,
        _source: &ReaderFacts,
        _capture: &HistoricalCapture,
    ) -> Result<()> {
        anyhow::bail!("selected first-page source unavailable")
    }

    #[cfg(feature = "installed-resident-output")]
    fn admit_selected_blank_source(
        &mut self,
        source: &ReaderFacts,
        capture: &HistoricalCapture,
    ) -> Result<()> {
        self.admit_selected_first_source(source, capture)
    }

    #[cfg(feature = "installed-resident-output")]
    /// The neighbor comes from the live ordered inventory, not a page turn.
    /// This can only authorize leaving it untouched during insertion.
    fn saved_neighbor_is_ordinary(&self, _neighbor: &ReaderFacts) -> Result<bool> {
        Ok(false)
    }

    #[cfg(feature = "installed-resident-output")]
    fn selected_neighbor_is_ordinary(
        &self,
        _facts: &ReaderFacts,
        _capture: &HistoricalCapture,
    ) -> Result<bool> {
        Ok(false)
    }

    #[cfg(feature = "installed-resident-output")]
    fn selected_first_page_receipt(
        &self,
        _attempt: &super::resident_client::HistoricalAttempt,
        _target: &ReaderFacts,
        _recovered_png: Option<&[u8]>,
    ) -> Result<crate::conversation::BindingReceipt> {
        anyhow::bail!("selected first-page receipt unavailable")
    }

    #[cfg(feature = "installed-resident-output")]
    fn selected_stock_first_page_receipt(
        &self,
        _conversation: Uuid,
        _target: &ReaderFacts,
        _png: &[u8],
        _operation: Uuid,
    ) -> Result<crate::conversation::BindingReceipt> {
        anyhow::bail!("selected stock first-page receipt unavailable")
    }

    #[cfg(feature = "installed-resident-output")]
    fn bind_recovered_opened_page(
        &mut self,
        _ledger: &Ledger,
        _attempt: &super::resident_client::HistoricalAttempt,
        _target: &ReaderFacts,
        _pixels: &[u8],
        _progress: &mut dyn FnMut() -> Result<()>,
    ) -> Result<()> {
        anyhow::bail!("confirmed insertion recovery unavailable")
    }

    #[cfg(feature = "installed-resident-output")]
    fn require_recovered_opened_revision(
        &self,
        _target: &ReaderFacts,
        _revision: &str,
    ) -> Result<()> {
        anyhow::bail!("confirmed insertion recovery unavailable")
    }

    #[cfg(feature = "installed-resident-output")]
    fn observes_unwritten_scene(&self, _facts: &ReaderFacts) -> Result<bool> {
        Ok(false)
    }

    #[cfg(feature = "installed-resident-output")]
    fn resume_blank_notebook(&mut self, _facts: &ReaderFacts, _bound: &str) -> Result<bool> {
        Ok(false)
    }

    fn selected_conversation_request(&self) -> Result<Option<SelectedConversationRequest>> {
        Ok(None)
    }

    fn validate_new_page_text(&self, _text: &str) -> Result<()> {
        Ok(())
    }

    /// Existing adapters retain their preliminary Writer check. The installed
    /// backend also checks the fully formatted text before creating a page.
    fn supports_page_text(&self, text: ResidentOutputText<'_>, new_page: bool) -> Result<bool> {
        if let (false, ResidentOutputText::Plain(body)) = (new_page, text) {
            self.validate_new_page_text(body)?;
        }
        Ok(true)
    }

    fn supports_bound_reader_text(
        &self,
        _binding: &crate::conversation::BindingReceipt,
        text: ResidentOutputText<'_>,
        new_page: bool,
    ) -> Result<bool> {
        self.supports_page_text(text, new_page)
    }

    #[cfg(feature = "installed-resident-output")]
    fn supports_reader_insertion(&self, _runtime: &RuntimeIdentity) -> bool {
        false
    }

    /// Backends that discard post-render diagnostics can skip the native capture.
    /// Keep existing recorders enabled unless they explicitly opt out.
    fn needs_rendered_capture(&self) -> bool {
        true
    }

    /// Optional diagnostics from fresh native pixels after rendering. This is
    /// neither a target permission nor a persistence receipt.
    fn record_rendered(
        &mut self,
        _runtime: &RuntimeIdentity,
        _facts: &ReaderFacts,
        _pixels: &HistoricalCapture,
    ) -> Result<()> {
        Ok(())
    }
    /// Pin exact runtime/profile/backend qualification BEFORE any navigation or
    /// insertion. Reader-source approval and historical captures are insufficient.
    fn admit(
        &mut self,
        runtime: &RuntimeIdentity,
        association: Option<&HistoricalPageAssociation>,
        deadline: Instant,
    ) -> Result<()>;
    fn owned_keyboard(&mut self) -> Result<Option<std::path::PathBuf>> {
        Ok(None)
    }
    /// Use the fully validated SDK capture, omitted only for a bound neighbor. Recheck its
    /// binding against live facts. Never identify an ordinary page by absence.
    #[allow(clippy::too_many_arguments)]
    fn classify(
        &mut self,
        ledger: &Ledger,
        conversation: Uuid,
        runtime: &RuntimeIdentity,
        facts: &ReaderFacts,
        pixels: Option<&HistoricalCapture>,
        blank_start_source: bool,
        deadline: Instant,
        progress: &mut dyn FnMut() -> Result<()>,
    ) -> Result<PageUse>;
    /// Only a bound neighbor omits pixels. Backends that already inspect its
    /// binding during classification can return that same snapshot directly.
    #[allow(clippy::too_many_arguments)]
    fn classify_with_binding(
        &mut self,
        ledger: &Ledger,
        conversation: Uuid,
        runtime: &RuntimeIdentity,
        facts: &ReaderFacts,
        pixels: Option<&HistoricalCapture>,
        blank_start_source: bool,
        deadline: Instant,
        progress: &mut dyn FnMut() -> Result<()>,
    ) -> Result<(PageUse, Option<Box<HistoricalPageAssociation>>)> {
        let role = self.classify(
            ledger,
            conversation,
            runtime,
            facts,
            pixels,
            blank_start_source,
            deadline,
            progress,
        )?;
        if pixels.is_none() && role == PageUse::RelevantBuddy {
            // Preserve the separate ledger check for role-only backends.
            let crate::conversation::HistoricalPageAssociationInspection::HistoricalCandidate(
                binding,
            ) = ledger.inspect_page_association(
                conversation,
                Uuid::from_bytes(*facts.page().document.as_bytes()),
                Uuid::from_bytes(*facts.page().page.as_bytes()),
            )?
            else {
                anyhow::bail!("opened Buddy page binding unavailable");
            };
            return Ok((role, Some(binding)));
        }
        Ok((role, None))
    }
    #[cfg(feature = "installed-resident-output")]
    fn uses_stock_notebook_navigation(&self) -> Result<bool> {
        Ok(false)
    }

    /// A backend can swipe between pages and still insert through the native adapter.
    #[cfg(feature = "installed-resident-output")]
    fn requires_stock_append(&self) -> Result<bool>;

    #[cfg(feature = "installed-resident-output")]
    fn confirms_notebook_page_deleted(&self, _source: &ReaderFacts, _target: Uuid) -> Result<bool> {
        Ok(false)
    }

    #[cfg(feature = "installed-resident-output")]
    fn append_stock_notebook(
        &mut self,
        _input: RequestInput,
        _source: StockAppendSource<'_>,
        _data: &std::path::Path,
        _runtime: &RuntimeIdentity,
        _deadline: Instant,
        _observation: &mut dyn StockNotebookObservation,
    ) -> Result<(RequestInput, remarkable_open_sdk::Uuid, Uuid)> {
        anyhow::bail!("stock notebook append unavailable")
    }

    /// Move once to a known adjacent stock notebook page, retaining the
    /// accepted input observer. The caller verifies the exact live selections.
    #[cfg(feature = "installed-resident-output")]
    fn navigate_stock_adjacent(
        &mut self,
        _input: RequestInput,
        _source: &ReaderFacts,
        _direction: LogicalDirection,
        _runtime: &RuntimeIdentity,
        _deadline: Instant,
        _observation: &mut dyn StockNotebookObservation,
    ) -> Result<RequestInput> {
        anyhow::bail!("stock adjacent navigation unavailable")
    }

    /// Exactly one supported relative gesture. Consume the old input guard and
    /// return a fresh guard only after release; pulse checks remain active during
    /// the explicitly owned physical window. No direct page-open/Select fallback.
    fn navigate(
        &mut self,
        input: RequestInput,
        direction: LogicalDirection,
        runtime: &RuntimeIdentity,
        deadline: Instant,
        pulse: &mut dyn FnMut() -> Result<()>,
    ) -> Result<RequestInput>;
    /// A page already verified by the opening workflow. The binding can
    /// determine formatting, but the owner must recheck it before input.
    #[allow(clippy::too_many_arguments)]
    fn opened_renderer(
        &mut self,
        ledger: &Ledger,
        binding: &HistoricalPageAssociation,
        runtime: &RuntimeIdentity,
        target: &ReaderFacts,
        first_write: bool,
        deadline: Instant,
        progress: &mut dyn FnMut() -> Result<()>,
    ) -> Result<Box<dyn ResidentRenderer + '_>> {
        self.renderer(
            ledger,
            binding.receipt().conversation,
            runtime,
            target,
            first_write,
            deadline,
            progress,
        )
    }

    /// For a new target, perform existing Ledger association publication/CAS
    /// here and qualify that claim; never create a parallel target registry.
    /// Returns a non-cloneable live renderer lease after fresh current target /
    /// ownership/input/content qualification. Facts alone cannot satisfy this.
    #[allow(clippy::too_many_arguments)]
    fn renderer(
        &mut self,
        ledger: &Ledger,
        conversation: Uuid,
        runtime: &RuntimeIdentity,
        target: &ReaderFacts,
        newly_created: bool,
        deadline: Instant,
        progress: &mut dyn FnMut() -> Result<()>,
    ) -> Result<Box<dyn ResidentRenderer + '_>>;
}
/// Adapter owns guard enforcement at each lower-level effect. It must route the
/// supplied text through the existing output renderer, not add a new layout or
/// history system. No native lease constructor is exposed by this coordinator.
pub trait ResidentRenderer {
    fn render(&mut self, text: &str, lease: &mut DevelopmentTargetLease<'_>) -> Result<()>;

    #[cfg(feature = "installed-resident-output")]
    fn insert_local_text(
        &mut self,
        _conversation: Uuid,
        _edit: remarkable_open_sdk::native_adapter::TextInsertion,
        _lease: &mut DevelopmentTargetLease<'_>,
    ) -> Result<()> {
        anyhow::bail!("Reader editor insertion unavailable")
    }

    #[cfg(feature = "installed-resident-output")]
    fn render_after_heading(
        &mut self,
        _text: ResidentOutputText<'_>,
        _lease: &mut DevelopmentTargetLease<'_>,
    ) -> Result<Option<String>> {
        anyhow::bail!("first heading continuation unavailable")
    }

    #[cfg(feature = "installed-resident-output")]
    /// None keeps keyboard preflight. An editor insertion has no known caret
    /// for a second output method, even when its remaining space is too small.
    fn editor_tail_fits(&self, _text: &str) -> Option<bool> {
        None
    }

    #[cfg(feature = "installed-resident-output")]
    fn render_reader_tail(
        &mut self,
        _text: &str,
        _lease: &mut DevelopmentTargetLease<'_>,
    ) -> Result<Option<String>> {
        anyhow::bail!("staged Reader continuation unavailable")
    }

    fn render_output(
        &mut self,
        text: ResidentOutputText<'_>,
        lease: &mut DevelopmentTargetLease<'_>,
    ) -> Result<Option<String>> {
        match text {
            ResidentOutputText::Plain(text) | ResidentOutputText::WriterSourceDraft(text) => {
                self.render(text, lease)
            }
            ResidentOutputText::ReaderQuestion { question, .. } => {
                self.render(&format_question(question), lease)
            }
            ResidentOutputText::Reader {
                question,
                answer,
                center,
                about,
            } => {
                let about = match about {
                    Some(ReaderAbout::PreparedLine(line)) => {
                        Some(crate::conversation::target::about_display_text(line))
                    }
                    _ => None,
                };
                let body = super::Workflow::compose_qa(question, answer, center);
                self.render(
                    &super::Workflow::with_source_description(body, about.as_deref()),
                    lease,
                )
            }
        }?;
        Ok(None)
    }
}
pub(super) fn exact(actual: &ReaderFacts, expected: &ReaderFacts) -> Result<()> {
    ensure!(actual == expected, "resident output source/order changed");
    Ok(())
}
