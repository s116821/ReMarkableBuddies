//! Real selected Workflow source route. Historical pixels confer no output lease.
// The researched route is deliberately disabled pending intent admission.
#[cfg(feature = "installed-resident-output")]
pub(in crate::workflow) mod editor;

#[cfg(feature = "installed-resident-output")]
pub(crate) fn editor_shortcut_configured() -> bool {
    std::env::var("REMARKABLE_BUDDIES_PREVIEW_SUBMIT").as_deref() == Ok("return")
}

#[allow(dead_code)]
pub(super) mod original_pdf;
#[cfg(feature = "installed-resident-output")]
mod selected_first_page;
#[cfg(feature = "installed-resident-output")]
mod selected_typed;

#[cfg(feature = "installed-resident-output")]
use super::orchestrator::stock_reader::StockCursor;
#[cfg(feature = "installed-resident-output")]
use super::resident_output::{runtime_session, StockAppendSource};
#[cfg(test)]
use super::resident_runtime::ReadOnlyAdmission;
#[cfg(all(
    feature = "development-resident-bootstrap",
    feature = "development-input-diagnostics"
))]
use super::resident_supervisor::writer_request::{
    GenerationPin, SelectedRefinement, SlotAction, WriterAtRelease,
};
use super::{
    resident_request::{FailureKind, RequestFailure},
    resident_runtime::{ReadOnlyRequest as Request, ResidentRuntime, SelectionAfterInsert},
    resident_supervisor::{
        health::ServiceHealth,
        recovery::activation::{InstalledReaderSelection, Session},
    },
};
#[cfg(feature = "installed-resident-output")]
use crate::device::stock_notebook::StockSwipeBeforeDispatch;
use crate::{
    conversation::ResidentSourceCapture,
    device::request_input::{InputProgress, ReleasedReaderInput, RequestInput, ResidentGesture},
    storage::Store,
};
use anyhow::{ensure, Context, Result};
use remarkable_open_sdk::{
    native_adapter::{HistoricalCapture, ReaderFacts, Reply, RuntimeIdentity},
    OperationId, Uuid,
};
use std::{
    sync::Arc,
    time::{Duration, Instant},
};

pub(super) const ACQUISITION: Duration = Duration::from_secs(90);
pub(super) const ORDINARY_RESEARCH_AFTER_ACQUISITION: Duration = Duration::from_secs(270);
#[cfg(feature = "installed-resident-output")]
const LEGACY_INSTALLED_CAPTURE_PAGES: usize = 17;
const LEGACY_INSERTION_PAGES: usize = 16;

fn native_insertion_page_limit(installed_editor: bool) -> usize {
    if installed_editor {
        remarkable_open_sdk::native_adapter::MAX_EDITOR_ORIGINAL_PAGES
    } else {
        LEGACY_INSERTION_PAGES
    }
}
#[cfg(feature = "installed-resident-output")]
type OrdinaryBookCapture = (
    ResidentSourceCapture,
    Result<Option<original_pdf::OrdinaryBookSource>>,
);

#[derive(Debug)]
pub(super) struct FinalizedCancellation;

impl std::fmt::Display for FinalizedCancellation {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("Resident source request canceled")
    }
}

impl std::error::Error for FinalizedCancellation {}

#[derive(Debug)]
struct ForegroundInterrupted;

impl std::fmt::Display for ForegroundInterrupted {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("Resident source request canceled")
    }
}

impl std::error::Error for ForegroundInterrupted {}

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
    fn check_selection(
        &self,
        selection: &InstalledReaderSelection,
        deadline: Instant,
    ) -> Result<()>;
    fn pulse(&mut self, health: &mut ServiceHealth) -> Result<()>;
    fn delivery(
        &mut self,
        health: &mut ServiceHealth,
        input: &mut RequestInput,
        deadline: Instant,
    ) -> std::result::Result<(), RequestFailure>;
    fn runtime(&self) -> &ResidentRuntime;
    #[cfg(feature = "installed-resident-output")]
    fn editor(&mut self) -> Option<&mut Session> {
        None
    }
    #[cfg(feature = "installed-resident-output")]
    fn show_pending(
        &mut self,
        health: &mut ServiceHealth,
        page: remarkable_open_sdk::PageKey,
        input: &mut RequestInput,
        request_deadline: Instant,
    ) -> Option<Result<()>> {
        if !editor::matches_preview(&self.identity()) {
            return None;
        }
        Some(self.editor()?.offer_reader_progress(
            health,
            input,
            operation(),
            page,
            request_deadline,
        ))
    }
    fn identity(&self) -> RuntimeIdentity {
        self.runtime().identity().clone()
    }
    #[cfg(feature = "installed-resident-output")]
    fn supports_editor_order(&self) -> bool {
        editor::matches_preview(&self.identity())
    }
    #[cfg(feature = "installed-resident-output")]
    fn supports_question_ink(&self) -> bool {
        editor::matches_preview(self.runtime().identity())
    }
    #[cfg(all(
        feature = "development-resident-bootstrap",
        feature = "development-input-diagnostics"
    ))]
    fn writer_at_release(&self, _released_boot_second: u64) -> Result<WriterAtRelease> {
        Ok(WriterAtRelease::Empty)
    }
    #[cfg(all(
        feature = "development-resident-bootstrap",
        feature = "development-input-diagnostics"
    ))]
    fn writer_request_for_page(
        &self,
        _document: crate::storage::Uuid,
        _page: crate::storage::Uuid,
        _selected: SelectedRefinement,
        _action: SlotAction,
    ) -> Result<Option<crate::writer::Request>> {
        Ok(None)
    }
    #[cfg(all(
        feature = "development-resident-bootstrap",
        feature = "development-input-diagnostics"
    ))]
    fn take_writer_request(
        &self,
        _document: crate::storage::Uuid,
        _page: crate::storage::Uuid,
        _selected: Option<&GenerationPin>,
    ) -> Result<Option<super::resident_supervisor::writer_request::InstalledRequest>> {
        Ok(None)
    }
    #[cfg(all(
        feature = "development-resident-bootstrap",
        feature = "development-input-diagnostics"
    ))]
    fn peek_regional_writer(
        &self,
    ) -> Result<Option<super::resident_supervisor::writer_request::RegionalPin>> {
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
        _operations: (OperationId, Option<OperationId>),
        _insertion: remarkable_open_sdk::native_adapter::InsertAfter,
        _deadline: Instant,
    ) -> std::result::Result<(Reply, Option<Reply>), RequestFailure> {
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
    fn check_selection(
        &self,
        selection: &InstalledReaderSelection,
        deadline: Instant,
    ) -> Result<()> {
        self.check_output_selection(selection, deadline)
    }
    #[cfg(all(
        feature = "development-resident-bootstrap",
        feature = "development-input-diagnostics"
    ))]
    fn writer_at_release(&self, released_boot_second: u64) -> Result<WriterAtRelease> {
        Session::writer_at_release(self, released_boot_second)
    }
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
    #[cfg(feature = "installed-resident-output")]
    fn editor(&mut self) -> Option<&mut Session> {
        Some(self)
    }
    #[cfg(all(
        feature = "development-resident-bootstrap",
        feature = "development-input-diagnostics"
    ))]
    fn writer_request_for_page(
        &self,
        document: crate::storage::Uuid,
        page: crate::storage::Uuid,
        selected: SelectedRefinement,
        action: SlotAction,
    ) -> Result<Option<crate::writer::Request>> {
        Session::writer_request_for_page(self, document, page, selected, action)
    }
    #[cfg(all(
        feature = "development-resident-bootstrap",
        feature = "development-input-diagnostics"
    ))]
    fn take_writer_request(
        &self,
        document: crate::storage::Uuid,
        page: crate::storage::Uuid,
        selected: Option<&GenerationPin>,
    ) -> Result<Option<super::resident_supervisor::writer_request::InstalledRequest>> {
        Session::take_writer_request(self, document, page, selected)
    }
    #[cfg(all(
        feature = "development-resident-bootstrap",
        feature = "development-input-diagnostics"
    ))]
    fn peek_regional_writer(
        &self,
    ) -> Result<Option<super::resident_supervisor::writer_request::RegionalPin>> {
        Session::peek_regional_writer(self)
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
        operations: (OperationId, Option<OperationId>),
        insertion: remarkable_open_sdk::native_adapter::InsertAfter,
        deadline: Instant,
    ) -> std::result::Result<(Reply, Option<Reply>), RequestFailure> {
        self.source_insert(health, input, conversation, operations, insertion, deadline)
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

/// A retained notice or Writer result can start the next draft after an exact save.
/// Keep the conversation revision out of the keyboard renderer.
pub(crate) enum ResidentReply<'a> {
    Text(super::resident_output::ResidentOutputText<'a>),
    #[cfg(feature = "installed-resident-output")]
    FreshHeading(&'a dyn Fn() -> Result<bool>),
    #[cfg(feature = "installed-resident-output")]
    Retained {
        text: super::resident_output::ResidentOutputText<'a>,
        draft: Option<&'a str>,
        root: crate::storage::Uuid,
    },
    #[cfg(feature = "installed-resident-output")]
    FailureNotice {
        body: &'a str,
        root: crate::storage::Uuid,
    },
}

impl<'a> From<super::resident_output::ResidentOutputText<'a>> for ResidentReply<'a> {
    fn from(text: super::resident_output::ResidentOutputText<'a>) -> Self {
        Self::Text(text)
    }
}

#[derive(Clone, Copy)]
enum OutputPurpose<'a> {
    #[cfg(feature = "installed-resident-output")]
    Open {
        retained: &'a HistoricalCapture,
        recover_confirmed: bool,
        index_unchanged: &'a dyn Fn() -> Result<bool>,
    },
    Render(super::resident_output::ResidentOutputText<'a>),
}

/// Use the observation itself only when the caller has just checked the
/// selected page and full order, with no intervening classification or effect.
#[derive(Clone, Copy)]
enum PageTurn<'a> {
    Next(&'a ReaderFacts),
    NextFromObservation(&'a ReaderFacts),
    Previous(&'a ReaderFacts),
}

#[derive(Clone)]
struct PlacedOutput {
    target: ReaderFacts,
    runtime: RuntimeIdentity,
    newly_created: bool,
    #[cfg(feature = "installed-resident-output")]
    conversation: crate::storage::Uuid,
    #[cfg(feature = "installed-resident-output")]
    recovered: bool,
    #[cfg(feature = "installed-resident-output")]
    stock_append: Option<crate::storage::Uuid>,
    #[cfg(feature = "installed-resident-output")]
    selected_neighbor: Option<Box<crate::conversation::HistoricalPageAssociation>>,
}

// A request-local binding to the page already opened, never a live write lease.
#[cfg(feature = "installed-resident-output")]
struct OpenedOutput {
    placement: PlacedOutput,
    association: crate::conversation::HistoricalPageAssociation,
    initial_display: bool,
    reuse_progress: bool,
    request_deadline: Instant,
    render_started: bool,
    answer_retained: bool,
    prefix: Option<DisplayedReaderPrefix>,
    reopened_watch: Option<Box<dyn super::resident_output::ReaderSaveObservation>>,
}

#[cfg(feature = "installed-resident-output")]
fn portrait_question(bounds: [i32; 4]) -> Option<remarkable_open_sdk::native_adapter::InkRect> {
    use remarkable_open_sdk::native_adapter::InkRect;

    // Scale edges, not widths. Both axes use 1404/768 = 1872/1024 = 117/64.
    let area = crate::conversation::reader_plan::checked_region(bounds).ok()?;
    if bounds == [0, 0, 768, 1024] {
        return None;
    }
    let edges = |start: i32, length: i32| {
        let first = start as u32 * 117 / 64;
        let end = ((start + length) as u32 * 117).div_ceil(64);
        (first as u16, (end - first) as u16)
    };
    let (x, width) = edges(area.x, area.width);
    let (y, height) = edges(area.y, area.height);
    Some(InkRect {
        x,
        y,
        width,
        height,
    })
}

#[cfg(feature = "installed-resident-output")]
fn runtime_fingerprint(bytes: &[u8; 32]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

#[cfg(feature = "installed-resident-output")]
fn matches_runtime(
    binding: &crate::conversation::HistoricalPageAssociation,
    runtime: &RuntimeIdentity,
) -> bool {
    binding.receipt().matches_resident_producer(
        &runtime_fingerprint(&runtime.adapter_sha256),
        &runtime_fingerprint(&runtime.profile_sha256),
    )
}

#[cfg(feature = "installed-resident-output")]
fn tracks_first_notebook_output(binding: &crate::conversation::HistoricalPageAssociation) -> bool {
    use super::resident_output::development::{UNIFIED_BINDING_PROCEDURE, UNWRITTEN_SCENE};

    let receipt = binding.receipt();
    binding.locally_installed()
        && receipt.acquisition.is_inserted()
        && receipt.source.evidence_procedure == UNIFIED_BINDING_PROCEDURE
        && (receipt.persisted_revision == UNWRITTEN_SCENE
            || crate::storage::valid_digest(&receipt.persisted_revision))
}

#[cfg(feature = "installed-resident-output")]
struct DisplayedReaderPrefix {
    question: Option<String>,
    // A direct insertion does not position the keyboard for a later notice.
    editor_question: bool,
    typed: String,
    // Confirm all staged text and the final answer against the original scene.
    watch: Box<dyn super::resident_output::ReaderSaveObservation>,
    // A missing save event can be retried. A lost or conflicting witness is final.
    prewrite: Result<Option<super::resident_output::ReaderReplySave>, ()>,
}

#[cfg(feature = "installed-resident-output")]
struct LateQuestionSave {
    pending: crate::conversation::PendingReaderQuestion,
    watch: Box<dyn super::resident_output::ReaderSaveObservation>,
    expected: String,
    document: crate::storage::Uuid,
    page: crate::storage::Uuid,
    session: String,
    profile: String,
}

#[cfg(feature = "installed-resident-output")]
impl LateQuestionSave {
    fn observe(&mut self) -> Result<Option<String>> {
        let Some(saved) = self.watch.observe_original_prefix(&self.expected)? else {
            return Ok(None);
        };
        let scene = saved.observation;
        ensure!(
            scene.document == self.document
                && scene.page == self.page
                && scene.session == self.session
                && scene.capability_revision == self.profile
                && !scene.visit.is_empty(),
            "Late question save differs from its original page"
        );
        Ok(Some(
            scene
                .content_revision
                .context("Missing question revision")?,
        ))
    }
}

#[cfg(feature = "installed-resident-output")]
pub(in crate::workflow) const EDIT_BYTES: usize = 60_000;

/// Reader prepends at the empty input boundary. Count the whole exchange
/// (including any staged About line and question) so Undo can remove it in
/// one SDK edit. Only keyboard output is limited by the number of key events.
#[cfg(feature = "installed-resident-output")]
pub(in crate::workflow) fn reader_edit_fits(before: &str, text: &str, after: &str) -> bool {
    let Some((_, staged)) = before.split_once("\n\n") else {
        return false;
    };
    !text.contains('\0')
        && staged.len() + text.len() <= 16_384
        && before.len() + text.len() + after.len() <= EDIT_BYTES
}

#[cfg(feature = "installed-resident-output")]
impl DisplayedReaderPrefix {
    fn heading_only(&self) -> bool {
        self.question.is_none()
            && self.typed == format!("{}\n\n", crate::conversation_layout::CONVERSATION_TITLE)
    }

    fn question_edit(
        page: remarkable_open_sdk::PageKey,
        heading: &str,
        history: &str,
        question: super::resident_output::ResidentOutputText<'_>,
    ) -> Option<remarkable_open_sdk::native_adapter::TextInsertion> {
        use super::resident_output::development::unified_stock_reader_text;
        // Leave space above older exchanges for a short answer. Check the
        // actual answer when it arrives, including any references.
        const REPLY_RESERVE_BYTES: usize = 2_048;
        let fits = |s: &str| {
            reader_edit_fits(heading, s, history)
                && heading.len() + s.len() + history.len() <= EDIT_BYTES - REPLY_RESERVE_BYTES
        };
        let text = unified_stock_reader_text(false, question, fits);
        if !fits(&text) {
            return None;
        }
        Some(remarkable_open_sdk::native_adapter::TextInsertion {
            page,
            before: heading.to_owned(),
            after: history.to_owned(),
            text,
        })
    }

    /// The save watch verified exactly this addition to its original scene.
    /// The editor must still match both sides, including any older exchanges.
    fn answer_edit(
        &self,
        page: remarkable_open_sdk::PageKey,
        text: &str,
    ) -> Result<Option<remarkable_open_sdk::native_adapter::TextInsertion>> {
        let previous = self.watch.prior_transcript();
        let heading = format!("{}\n\n", crate::conversation_layout::CONVERSATION_TITLE);
        let (before, after) = match previous {
            Some(previous) => {
                let history = previous
                    .strip_prefix(&heading)
                    .context("Reader heading changed")?;
                (heading + &self.typed, history.to_owned())
            }
            None => {
                ensure!(self.typed.starts_with(&heading), "Reader heading absent");
                (self.typed.clone(), String::new())
            }
        };
        if !reader_edit_fits(&before, text, &after) {
            // A directly inserted question leaves no known keyboard caret.
            // Report a definite pre-write refusal so the saved-answer notice
            // can use the same verified editor boundary.
            ensure!(
                !self.editor_question,
                super::resident_output::ReaderTextUnavailable
            );
            return Ok(None);
        }
        Ok(Some(remarkable_open_sdk::native_adapter::TextInsertion {
            page,
            before,
            after,
            text: text.to_owned(),
        }))
    }

    fn saved_revision(&self) -> Option<&str> {
        let saved = self.prewrite.as_ref().ok()?.as_ref()?;
        saved.observation.content_revision.as_deref()
    }
}

#[cfg(feature = "installed-resident-output")]
pub(in crate::workflow) struct SelectedReaderPrefix {
    reused: Option<SelectedFirstOutputTarget>,
    first_editor: Option<Box<dyn super::resident_output::ResidentRenderer>>,
    // A heading is not a question or a baseline for an early typed Submit.
    pub(in crate::workflow) question: Option<String>,
    typed: String,
    output: super::resident_output::SelectedFirstRenderer,
    prewrite: Result<Option<super::resident_output::ReaderReplySave>, ()>,
}

#[cfg(feature = "installed-resident-output")]
impl SelectedReaderPrefix {
    pub(in crate::workflow) fn editor_tail_fits(&self, tail: &str, answer: bool) -> Option<bool> {
        if answer && self.use_first_editor(tail) {
            return Some(true);
        }
        self.output.renderer.editor_tail_fits(tail)
    }

    fn use_first_editor(&self, tail: &str) -> bool {
        self.first_editor
            .as_ref()
            .is_some_and(|e| e.editor_tail_fits(tail) == Some(true))
    }

    pub(in crate::workflow) fn heading_edit<'a>(
        &self,
        text: super::resident_output::ResidentOutputText<'a>,
    ) -> Option<std::borrow::Cow<'a, str>> {
        if self.question.is_some() {
            return None;
        }
        let editor = self
            .first_editor
            .as_deref()
            .unwrap_or(self.output.renderer.as_ref());
        super::resident_output::development::shared_heading_text(editor, text)
    }

    pub(in crate::workflow) fn saved_question(
        &self,
    ) -> Option<&crate::conversation::SourceObservation> {
        Some(&self.prewrite.as_ref().ok()?.as_ref()?.observation)
    }
}

#[cfg(feature = "installed-resident-output")]
struct ReaderSave {
    watch: Box<dyn super::resident_output::ReaderSaveObservation>,
    // An early listener is possible only after the final key release.
    released_page: Option<remarkable_open_sdk::PageKey>,
    expected: String,
    binding_revision: crate::storage::Uuid,
    render_session: String,
    render_profile: String,
    pending: Option<ReaderSavePending>,
    input: Option<RequestInput>,
}

#[cfg(feature = "installed-resident-output")]
enum ReaderSavePending {
    // Titles, notices and Writer results already have a root. None settles a Reader answer.
    DraftBoundary(crate::storage::Uuid),
    Ordinary(Box<(crate::conversation::PendingResidentReaderOutput, String)>),
    Selected(SelectedSave),
}

#[cfg(feature = "installed-resident-output")]
pub(super) enum SelectedSave {
    Answer(Box<crate::conversation::selected_reader_output::Pending>),
    Blank {
        reader: Arc<crate::conversation::SelectedAdmission>,
        binding: Box<crate::conversation::SelectedBindingCandidate>,
    },
    Notice {
        reader: crate::conversation::SelectedAdmission,
        conversation: crate::storage::Uuid,
        document: crate::storage::Uuid,
        page: crate::storage::Uuid,
        root: crate::storage::Uuid,
        revision: crate::storage::Uuid,
    },
}

#[cfg(feature = "installed-resident-output")]
pub(crate) struct SelectedFirstOutputTarget {
    conversation: crate::storage::Uuid,
    source: crate::conversation::SourceObservation,
}

#[cfg(feature = "installed-resident-output")]
impl SelectedFirstOutputTarget {
    fn after_saved_question(&self, saved: crate::conversation::SourceObservation) -> Result<Self> {
        ensure!(
            saved.document == self.source.document
                && saved.page == self.source.page
                && saved.session == self.source.session
                && saved.capability_revision == self.source.capability_revision
                && saved.visit == self.source.visit
                && saved
                    .content_revision
                    .as_deref()
                    .is_some_and(crate::storage::valid_digest)
                && saved.content_revision != self.source.content_revision,
            "Shared Reader question was not saved on the original visit"
        );
        let mut source = self.source.clone();
        source.content_revision = saved.content_revision;
        Ok(Self {
            conversation: self.conversation,
            source,
        })
    }

    pub(in crate::workflow) fn for_reused_stock(
        binding: &crate::conversation::SelectedBindingCandidate,
        opened: &crate::device::stock_reader::Selection,
        revision: &str,
    ) -> Result<Self> {
        let receipt = binding.receipt();
        let order = opened.order();
        anyhow::ensure!(
            receipt.evidence_origin == crate::device::stock_reader::PROCEDURE
                && receipt.observed_document == opened.document()
                && receipt.observed_page == opened.page()
                && order
                    .windows(2)
                    .any(|pair| pair == [receipt.source.page, opened.page()])
                && crate::storage::valid_digest(revision),
            "selected stock output differs from the verified reused page"
        );
        Ok(Self {
            conversation: receipt.conversation,
            source: crate::conversation::SourceObservation {
                document: opened.document(),
                page: opened.page(),
                session: opened.session.clone(),
                visit: opened.visit.clone(),
                content_revision: Some(revision.into()),
                order_revision: Some(crate::storage::digest(&serde_json::to_vec(&order)?)),
                capability_revision: crate::device::stock_reader::PROCEDURE.into(),
                evidence_procedure: crate::conversation::STOCK_REUSED_PREWRITE.into(),
            },
        })
    }

    pub(in crate::workflow) fn for_stock(
        binding: &crate::conversation::SelectedBindingCandidate,
        opened: &crate::device::stock_reader::Selection,
    ) -> Result<Self> {
        let receipt = binding.receipt();
        anyhow::ensure!(
            receipt.evidence_origin == crate::device::stock_reader::PROCEDURE
                && receipt.observed_document == opened.document()
                && receipt.observed_page == opened.page()
                && receipt.observed_order == opened.order()
                && receipt.source.session == opened.session,
            "selected stock output differs from its first opening"
        );
        Ok(Self {
            conversation: receipt.conversation,
            source: receipt.source.clone(),
        })
    }

    pub(crate) fn conversation(&self) -> crate::storage::Uuid {
        self.conversation
    }

    pub(crate) fn source(&self) -> &crate::conversation::SourceObservation {
        &self.source
    }
}

pub(super) struct ResidentSourceOwner {
    selection: InstalledReaderSelection,
    store: Arc<Store>,
    factory: Box<dyn Factory>,
    session: Option<Box<dyn SourceSession>>,
    input: Option<RequestInput>,
    gesture: Option<ResidentGesture>,
    #[cfg(all(
        feature = "development-resident-bootstrap",
        feature = "development-input-diagnostics"
    ))]
    writer_at_release: WriterAtRelease,
    deadline: Option<Instant>,
    reconnect: bool,
    canceled: bool,
    foreground_interrupted: bool,
    fatal: bool,
    captured_source: Option<ReaderFacts>,
    #[cfg(feature = "installed-resident-output")]
    opened_output: Option<OpenedOutput>,
    // Only this owner can know that its latest Shared opening never reached
    // keyboard input. An empty file alone cannot establish that after a restart.
    #[cfg(feature = "installed-resident-output")]
    pub(super) unstarted_shared_heading: Option<crate::storage::Uuid>,
    #[cfg(feature = "installed-resident-output")]
    pending_label: bool,
    #[cfg(feature = "installed-resident-output")]
    reader_save: Option<ReaderSave>,
    #[cfg(feature = "installed-resident-output")]
    late_question: Option<Box<LateQuestionSave>>,
    #[cfg(feature = "installed-resident-output")]
    editor: editor::DraftInput,
    #[cfg(all(test, feature = "installed-resident-output"))]
    ordinary_pdf_fixture: Option<(std::path::PathBuf, std::path::PathBuf)>,
    #[cfg(all(feature = "installed-resident-output", test))]
    original_book_fixture_selected: bool,
    #[cfg(all(
        feature = "development-resident-bootstrap",
        feature = "development-input-diagnostics"
    ))]
    development_diagnostics: Option<std::path::PathBuf>,
}

#[cfg(feature = "installed-resident-output")]
impl super::Workflow {
    // The first gesture's guard ends with that request. Carry the guard from
    // this Submit through the clear and reply, then retire it with this turn.
    pub(super) fn with_native_reply_input<T>(
        &mut self,
        expected: &crate::conversation::SourceObservation,
        mut input: RequestInput,
        write: impl FnOnce(
            &mut Self,
            &mut RequestInput,
            &RuntimeIdentity,
            super::resident_output::ReplyKeyboard,
        ) -> Result<T>,
    ) -> Result<T> {
        self.check_request_progress()?;
        let identity = self
            .resident_source
            .as_ref()
            .and_then(ResidentSourceOwner::native_reply_identity)
            .context("Native editor unavailable for Submit")?;
        ensure!(
            runtime_session(&identity) == expected.session,
            "Native editor changed"
        );
        let keyboard = match self
            .resident_source
            .as_ref()
            .and_then(|owner| owner.editor.shared_keyboard.clone())
        {
            Some(keyboard) => {
                let pin = self
                    .resident_source
                    .as_ref()
                    .context("Missing selected Reader")?
                    .installed_output()?
                    .context("Selected editor profile absent")?;
                pin.current()?;
                ensure!(pin.admits(&identity), "Selected editor changed");
                keyboard
            }
            None => self
                .device
                .resident_output_backend()
                .context("Native output backend absent")?
                .typed_reply_keyboard(&identity)?,
        };
        let path = keyboard
            .try_borrow_mut()?
            .owned_sysfs()?
            .context("Native keyboard absent")?;
        let result = input
            .bind_owned_keyboard(&path)
            .and_then(|()| write(self, &mut input, &identity, keyboard));
        if input.integrity_lost() {
            self.resident_source
                .as_mut()
                .context("Native editor ended")?
                .fail_idle(
                    self.service_health
                        .as_ref()
                        .context("Service health absent")?,
                );
            anyhow::bail!("Native Submit input lost");
        }
        result
    }
}

#[cfg(feature = "installed-resident-output")]
struct StockNotebookRequest<'a> {
    owner: &'a mut ResidentSourceOwner,
    health: &'a mut ServiceHealth,
    end: Instant,
}

#[cfg(feature = "installed-resident-output")]
impl super::resident_output::StockNotebookObservation for StockNotebookRequest<'_> {
    fn progress(&mut self) -> Result<()> {
        admitted_progress(self.end, || self.owner.progress(self.health))
    }

    fn observe(&mut self, input: &mut RequestInput, end: Instant) -> Result<ReaderFacts> {
        self.owner
            .output_observe_with(self.health, self.end.min(end), Some(input))
    }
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
            #[cfg(all(
                feature = "development-resident-bootstrap",
                feature = "development-input-diagnostics"
            ))]
            writer_at_release: WriterAtRelease::Unobserved,
            deadline: None,
            reconnect: false,
            canceled: false,
            foreground_interrupted: false,
            fatal: false,
            captured_source: None,
            #[cfg(feature = "installed-resident-output")]
            opened_output: None,
            #[cfg(feature = "installed-resident-output")]
            unstarted_shared_heading: None,
            #[cfg(feature = "installed-resident-output")]
            pending_label: false,
            #[cfg(feature = "installed-resident-output")]
            reader_save: None,
            #[cfg(feature = "installed-resident-output")]
            late_question: None,
            #[cfg(feature = "installed-resident-output")]
            editor: editor::DraftInput::default(),
            #[cfg(all(test, feature = "installed-resident-output"))]
            ordinary_pdf_fixture: None,
            #[cfg(all(feature = "installed-resident-output", test))]
            original_book_fixture_selected: false,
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
        #[cfg(feature = "installed-resident-output")]
        self.editor
            .configure(corner, session.source_runtime().identity());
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
        deadline: Option<Instant>,
        check: impl FnOnce() -> Result<()>,
    ) -> Result<()> {
        self.activate_at_startup_with_input(
            health,
            deadline,
            || RequestInput::new(corner.clone(), None),
            check,
        )?;
        #[cfg(feature = "installed-resident-output")]
        if let Some(session) = self.session.as_ref() {
            if self.installed_output_selected() {
                self.editor.configure_shared(corner, &session.identity())?;
            } else {
                self.editor.configure_shortcut(corner, &session.identity());
            }
        }
        Ok(())
    }

    #[cfg(all(
        feature = "development-resident-bootstrap",
        feature = "development-input-diagnostics"
    ))]
    fn activate_at_startup_with_input(
        &mut self,
        health: &mut ServiceHealth,
        deadline: Option<Instant>,
        input: impl FnOnce() -> Result<RequestInput>,
        check: impl FnOnce() -> Result<()>,
    ) -> Result<()> {
        ensure!(
            !self.fatal && self.session.is_none() && self.input.is_none(),
            "resident startup activation requires an unused owner"
        );
        if let Some(deadline) = deadline {
            before(deadline)?;
        }
        // Startup observes quiet input without creating a released Reader request.
        let mut input = input()?;
        input.require_quiet()?;
        check()?;
        let mut session = self.factory.activate(
            &self.selection,
            self.store.clone(),
            health,
            &mut input,
            deadline.unwrap_or_else(|| Instant::now() + ACQUISITION),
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
        self.canceled || self.foreground_interrupted
    }
    pub(super) fn blank_start_requested(&self) -> bool {
        self.gesture == Some(ResidentGesture::BlankStart)
    }

    #[cfg(feature = "installed-resident-output")]
    pub(super) fn shared_heading_pending(&self) -> bool {
        matches!(
            self.reader_save
                .as_ref()
                .and_then(|save| save.pending.as_ref()),
            Some(ReaderSavePending::Selected(SelectedSave::Blank { .. }))
        )
    }

    pub(super) fn admits_release(
        &mut self,
        released: &ReleasedReaderInput,
        config: Option<&crate::config::Config>,
    ) -> Result<bool> {
        let reader = config.is_none_or(|settings| settings.reader_enabled());
        let writer = config.is_none_or(|settings| settings.admits_writer(false));
        if released.gesture == ResidentGesture::BlankStart {
            return Ok(reader || writer);
        }
        #[cfg(all(
            feature = "development-resident-bootstrap",
            feature = "development-input-diagnostics"
        ))]
        if writer && self.selection.has_installed_output() {
            // A failed read cannot carry over a previously observed request.
            self.writer_at_release = WriterAtRelease::Unavailable;
            self.writer_at_release = match (&self.session, released.released_boot_second) {
                (Some(session), Some(second)) => session.writer_at_release(second)?,
                _ => WriterAtRelease::Unobserved,
            };
            return Ok(reader
                || (cfg!(feature = "installed-resident-output")
                    && config.is_some_and(|settings| {
                        super::conversation_dispatch::RuntimeRoute::for_config(settings)
                            == super::conversation_dispatch::RuntimeRoute::OrdinaryLocal
                    }))
                || matches!(
                    self.writer_at_release,
                    WriterAtRelease::Refinement(_) | WriterAtRelease::Generation(_)
                ));
        }
        Ok(reader)
    }

    #[cfg(feature = "installed-resident-output")]
    pub(super) fn installed_output_selected(&self) -> bool {
        self.selection.has_installed_output()
    }

    #[cfg(feature = "installed-resident-output")]
    pub(super) fn native_reply_identity(&self) -> Option<RuntimeIdentity> {
        // After finish(), the captured page and touch observer are gone. The
        // retained session lets the editor report a fresh conversation visit.
        if !self.installed_output_selected()
            || self.input.is_some()
            || self.captured_source.is_some()
            || self.opened_output.is_some()
            || self.deadline.is_some()
            || self.fatal
            || self.canceled()
        {
            return None;
        }
        Some(self.session.as_ref()?.identity())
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
    pub(super) fn installed_writer_for_page(
        &self,
        capture: &ResidentSourceCapture,
        action: SlotAction,
    ) -> Result<Option<crate::writer::Request>> {
        let WriterAtRelease::Refinement(selected) = self.writer_at_release else {
            return Ok(None);
        };
        if self.gesture != Some(ResidentGesture::Reader) || !self.selection.has_installed_output() {
            return Ok(None);
        }
        let session = self
            .session
            .as_ref()
            .context("resident Writer session absent")?;
        session.writer_request_for_page(capture.document(), capture.page(), selected, action)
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
        let selected = match &self.writer_at_release {
            WriterAtRelease::Generation(pin) => Some(pin),
            // A first Reader gesture can start the session that owns the slot.
            WriterAtRelease::Unobserved => None,
            _ => return Ok(None),
        };
        use super::{
            resident_output::SelectedConversationRequest,
            resident_supervisor::writer_request::InstalledRequest,
        };

        let session = self
            .session
            .as_ref()
            .context("resident Writer session absent")?;
        Ok(session
            .take_writer_request(capture.document(), capture.page(), selected)?
            .map(|request| match request {
                InstalledRequest::GenerateRegion(_) => {
                    SelectedConversationRequest::UnsupportedRegionalWriter
                }
                InstalledRequest::GenerateCurrentTarget(request) => {
                    SelectedConversationRequest::WriterCurrentTarget(
                        crate::writer::target::CurrentRequest {
                            operation: request.operation,
                            request: request.request,
                            guidance: request.guidance,
                        },
                    )
                }
            }))
    }
    #[cfg(all(
        feature = "development-resident-bootstrap",
        feature = "development-input-diagnostics"
    ))]
    pub(super) fn regional_writer_for_release(
        &self,
        gesture: ResidentGesture,
    ) -> Result<Option<super::resident_supervisor::writer_request::RegionalPin>> {
        if gesture != ResidentGesture::Reader || !self.selection.has_installed_output() {
            return Ok(None);
        }
        self.session
            .as_ref()
            .map(|session| session.peek_regional_writer())
            .transpose()
            .map(Option::flatten)
    }
    pub(super) fn begin(
        &mut self,
        released: ReleasedReaderInput,
        health: &mut ServiceHealth,
    ) -> Result<()> {
        self.begin_with_check(released, health, || Ok(()))
    }

    pub(super) fn begin_with_check(
        &mut self,
        released: ReleasedReaderInput,
        health: &mut ServiceHealth,
        check: impl FnOnce() -> Result<()>,
    ) -> Result<()> {
        self.begin_until(released, health, ACQUISITION, check)
    }

    pub(super) fn begin_until(
        &mut self,
        released: ReleasedReaderInput,
        health: &mut ServiceHealth,
        acquisition: Duration,
        check: impl FnOnce() -> Result<()>,
    ) -> Result<()> {
        ensure!(
            acquisition <= ACQUISITION,
            "resident acquisition may only be clamped"
        );
        ensure!(
            !self.fatal && self.input.is_none(),
            "Resident source request cannot restart"
        );
        #[cfg(feature = "installed-resident-output")]
        {
            // The next release can arrive before the idle loop sees the save.
            // Drain a ready reply once, without waiting or writing more keys.
            self.check_reader_save();
            self.reader_save = None;
            self.late_question = None;
            self.cancel_editor();
        }
        self.deadline = Some(released.released_at + acquisition);
        self.input = Some(released.input);
        self.gesture = Some(released.gesture);
        self.canceled = false;
        self.foreground_interrupted = false;
        self.captured_source = None;
        self.progress(health)?;
        check()?;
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
            let _timing = crate::measurement::Span::new("resident.source_reconnect");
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
    fn read_failure<T>(&mut self, health: &ServiceHealth, error: RequestFailure) -> Result<T> {
        if error.kind == FailureKind::Canceled {
            if let Some(input) = self.input.as_mut() {
                match input.poll() {
                    Ok(InputProgress::Canceled) => {
                        self.foreground_interrupted = true;
                        self.reconnect = true;
                        return Err(error.into());
                    }
                    Err(lost) => {
                        self.fatal = true;
                        health.poison();
                        return Err(lost);
                    }
                    Ok(InputProgress::Quiet) => {}
                }
            }
        }
        self.failure(health, error)
    }
    pub(super) fn progress(&mut self, health: &mut ServiceHealth) -> Result<()> {
        self.captured_progress(health)?;
        ensure!(!self.foreground_interrupted, ForegroundInterrupted);
        Ok(())
    }

    pub(super) fn captured_progress(&mut self, health: &mut ServiceHealth) -> Result<()> {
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
                Ok(InputProgress::Canceled) => {
                    self.foreground_interrupted = true;
                    #[cfg(feature = "installed-resident-output")]
                    self.clear_reader_progress();
                }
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

    pub(super) fn progress_idle(&mut self, health: &mut ServiceHealth) -> Result<()> {
        self.progress(health)?;
        #[cfg(feature = "installed-resident-output")]
        self.check_reader_save();
        Ok(())
    }

    #[cfg(feature = "installed-resident-output")]
    fn check_reader_save(&mut self) {
        if let Some(mut save) = self.reader_save.take() {
            match self.observe_reader_save(&mut save) {
                Ok(false) => self.reader_save = Some(save),
                Ok(true) => self.confirm_saved_composer(),
                Err(_) => {
                    self.cancel_editor();
                    log::debug!("Resident Reader save could not be verified");
                }
            }
        }
    }

    #[cfg(feature = "installed-resident-output")]
    pub(super) fn defer_reader_save(
        &mut self,
        pending: &crate::conversation::PendingResidentReaderOutput,
        stored_answer: &str,
    ) -> bool {
        let Some(save) = self.reader_save.as_mut() else {
            return false;
        };
        if !pending.has_readback_pins() {
            return false;
        }
        // The page witness verifies the typed text. Settlement verifies the
        // pinned draft body, which can also include the prepared About line.
        save.pending = Some(ReaderSavePending::Ordinary(Box::new((
            pending.clone(),
            stored_answer.to_owned(),
        ))));
        true
    }

    #[cfg(feature = "installed-resident-output")]
    fn observe_reader_save(&mut self, save: &mut ReaderSave) -> Result<bool> {
        let input = save
            .input
            .as_mut()
            .context("Reader save input witness absent")?;
        let pending = save
            .pending
            .as_ref()
            .context("Reader save pending acknowledgment absent")?;
        // A draft or navigation can flush a reply after the final key.
        // Keep input loss fatal even when the original page verifies exactly.
        input.poll()?;
        let shared_answer = matches!(
            pending,
            ReaderSavePending::Selected(SelectedSave::Answer(_))
        );
        let observed = save.watch.observe_released(&save.expected, shared_answer)?;
        let Some((reply, listen_here)) = observed else {
            return Ok(false);
        };
        if reply.baseline.is_some() {
            input.poll()?;
        } else {
            input.require_quiet()?;
        }
        let (observation, baseline) = (reply.observation, reply.baseline);
        ensure!(
            observation.session == save.render_session
                && observation.capability_revision == save.render_profile,
            "Reader save differs from its render session"
        );
        if !listen_here {
            // The saved text can settle the original operation, but its early
            // listener belongs to the departed visit.
            self.cancel_editor();
            self.editor.recheck_visit();
        }
        let ledger = crate::conversation::Ledger::new(self.store.clone());
        let root = match pending {
            ReaderSavePending::DraftBoundary(root) => *root,
            ReaderSavePending::Ordinary(ordinary) => {
                let (pending, stored_answer) = ordinary.as_ref();
                ledger.complete_saved_reader_output(
                    pending,
                    save.binding_revision,
                    &save.render_session,
                    &save.render_profile,
                    observation.clone(),
                    stored_answer,
                )?
            }
            ReaderSavePending::Selected(SelectedSave::Notice {
                reader,
                conversation,
                document,
                page,
                root,
                revision,
            }) => {
                ensure!(
                    observation.evidence_procedure
                        == crate::conversation::INSTALLED_SUBMITTED_READBACK
                        && observation.document == *document
                        && observation.page == *page
                        && !observation.visit.is_empty()
                        && observation
                            .content_revision
                            .as_deref()
                            .is_some_and(crate::storage::valid_digest),
                    "Reader notice save differs from its render visit"
                );
                if let Some(scene) = baseline {
                    // The watcher verified the notice and preserved the input
                    // line. Arm the same draft boundary as a later visit.
                    let mut observation = observation;
                    observation.evidence_procedure =
                        crate::conversation::selected_reviewed_save::INSTALLED_SAVED_DRAFT.into();
                    observation.order_revision = None;
                    reader.remember_shared_input(
                        &observation,
                        save.binding_revision,
                        *root,
                        &scene,
                        Some(
                            crate::conversation::selected_reviewed_save::WriterDisplay::Notice(
                                *revision,
                            ),
                        ),
                    );
                    if !listen_here {
                        return Ok(true);
                    }
                    let armed = super::orchestrator::stock_reader::StockTypedBaseline::saved_selected_notice(
                        observation, save.binding_revision, *root, scene, *revision,
                    )?;
                    self.editor.arm_selected(*conversation, Some(armed));
                }
                return Ok(true);
            }
            ReaderSavePending::Selected(SelectedSave::Blank { reader, binding }) => {
                if let Some(page) = baseline {
                    let armed = super::orchestrator::stock_reader::StockTypedBaseline::remember_shared_blank(
                        reader, binding, observation, page,
                    )?;
                    if listen_here {
                        self.editor
                            .arm_selected(binding.receipt().conversation, Some(armed));
                    }
                }
                return Ok(true);
            }
            ReaderSavePending::Selected(SelectedSave::Answer(selected)) => {
                use super::orchestrator::stock_reader::StockTypedBaseline;
                let (root, token) =
                    selected.complete_editor_answer(&observation, baseline.as_ref())?;
                if let Some(page) = baseline.filter(|_| listen_here) {
                    let mut armed = StockTypedBaseline::saved_selected_reply(
                        observation,
                        selected.binding_revision(),
                        root,
                        page,
                    )
                    .ok();
                    if let Some(armed) = &mut armed {
                        armed.shared_history = token;
                    }
                    self.editor.arm_selected(selected.conversation(), armed);
                }
                return Ok(true);
            }
        };
        if let Some(page) = baseline {
            use super::orchestrator::stock_reader::StockTypedBaseline;
            if listen_here && self.editor.supports_history() {
                let armed = StockTypedBaseline::native_arm(
                    &ledger,
                    observation.clone(),
                    save.binding_revision,
                    root,
                    page.clone(),
                )
                .ok();
                if matches!(pending, ReaderSavePending::DraftBoundary(_)) {
                    // A verified composer boundary alone does not grant Undo.
                    if self.editor.enabled() {
                        self.editor.stage(armed);
                    }
                } else {
                    self.editor.delivered(armed);
                }
            }
            if !StockTypedBaseline::remember_native_reply(
                &ledger,
                observation,
                save.binding_revision,
                root,
                page,
            ) {
                log::warn!("Could not cache the conversation for draft recovery");
            }
        }
        Ok(true)
    }
    pub(super) fn acquisition_current(&mut self, health: &mut ServiceHealth) -> Result<Instant> {
        let deadline = self
            .deadline
            .context("Resident source requires a released gesture")?;
        admitted_progress(deadline, || self.progress(health))?;
        Ok(deadline)
    }
    pub(super) fn acquire(&mut self, health: &mut ServiceHealth) -> Result<ResidentSourceCapture> {
        self.acquire_with_check(health, |_| Ok(()))
    }

    pub(super) fn acquire_with_check(
        &mut self,
        health: &mut ServiceHealth,
        check: impl FnMut(Option<&ReaderFacts>) -> Result<()>,
    ) -> Result<ResidentSourceCapture> {
        self.acquire_with_source(health, None, false, check, |_, _, _| Ok(()))
            .map(|(capture, ())| capture)
    }

    #[cfg(feature = "installed-resident-output")]
    pub(super) fn acquire_for_opening(
        &mut self,
        health: &mut ServiceHealth,
    ) -> Result<ResidentSourceCapture> {
        let retain_peer = self.gesture == Some(ResidentGesture::Reader)
            && self.installed_output_selected()
            && self
                .session
                .as_ref()
                .is_some_and(|session| session.supports_editor_order());
        let result =
            self.acquire_with_source(health, None, retain_peer, |_| Ok(()), |_, _, _| Ok(()));
        if retain_peer && result.is_err() {
            self.retire_capture_peer();
        }
        result.map(|(capture, ())| capture)
    }

    #[cfg(feature = "installed-resident-output")]
    pub(super) fn retire_capture_peer(&mut self) {
        if self.reconnect {
            return;
        }
        if let Some(session) = &mut self.session {
            session.finish();
            self.reconnect = true;
        }
    }

    /// Acquire the original PDF under the existing released-input owner. The
    /// caller supplies short selected boundaries and a separate progress check.
    /// Neither callback may retain a gate across source I/O or worker waits.
    #[allow(dead_code, clippy::too_many_arguments)]
    pub(super) fn acquire_original_pdf_with_check(
        &mut self,
        health: &mut ServiceHealth,
        admitted_document: crate::storage::Uuid,
        acquisition_deadline: Instant,
        request_deadline: Instant,
        check: impl FnMut(Option<&ReaderFacts>) -> Result<()>,
        mut progress: impl FnMut() -> Result<()>,
    ) -> Result<(ResidentSourceCapture, original_pdf::CapturedOriginalPdf)> {
        let deadline = self.original_pdf_deadline(acquisition_deadline, request_deadline)?;
        self.acquire_original_pdf_using(
            health,
            deadline,
            request_deadline,
            check,
            |facts, pulse| {
                original_pdf::ObservedOriginalPdf::observe(
                    facts,
                    admitted_document,
                    deadline,
                    pulse,
                )
            },
            &mut progress,
            original_pdf::ObservedOriginalPdf::captured_by_owner,
        )
    }

    #[cfg(all(feature = "installed-resident-output", test))]
    pub(super) fn original_book_fixture_selected(&self) -> bool {
        self.original_book_fixture_selected
    }

    #[cfg(feature = "installed-resident-output")]
    pub(super) fn acquire_ordinary_book(
        &mut self,
        health: &mut ServiceHealth,
        pdf: bool,
        epub: bool,
    ) -> Result<OrdinaryBookCapture> {
        if self.gesture != Some(ResidentGesture::Reader) {
            return Ok((self.acquire(health)?, Ok(None)));
        }
        let deadline = self.deadline.context("Resident source deadline absent")?;
        self.acquire_with_source(
            health,
            Some(deadline),
            false,
            |_| Ok(()),
            |_owner, _, facts| {
                // Only metadata is sampled here. Writer arbitration precedes
                // every byte read from either asset.
                #[cfg(test)]
                if let Some((root, _)) = &_owner.ordinary_pdf_fixture {
                    return Ok(original_pdf::OrdinaryBookSource::pin_fixture(
                        root, facts, pdf, epub,
                    )
                    .map(Some));
                }
                Ok(original_pdf::OrdinaryBookSource::pin(facts, pdf, epub).map(Some))
            },
        )
    }

    #[cfg(feature = "installed-resident-output")]
    pub(super) fn read_ordinary_book(
        &mut self,
        health: &mut ServiceHealth,
        mut source: original_pdf::OrdinaryBookSource,
    ) -> Result<Option<original_pdf::ObservedOriginalBook>> {
        let facts = self.current_source_order()?;
        let deadline = self.deadline.context("Resident source deadline absent")?;
        self.acquisition_current(health)?;
        if self.opened_output.is_some() {
            source.after_opening(&facts)?;
        }
        source.read(&facts, deadline, &mut || {
            self.original_pdf_progress(health, deadline, &mut || Ok(()))
        })
    }

    #[cfg(feature = "installed-resident-output")]
    pub(super) fn complete_ordinary_book(
        &mut self,
        health: &mut ServiceHealth,
        observed: original_pdf::ObservedOriginalBook,
        deadline: Instant,
        retained: Option<original_pdf::OrdinaryBookCache>,
    ) -> Result<(
        original_pdf::CapturedOriginalBook,
        Option<original_pdf::OrdinaryBookCache>,
    )> {
        let facts = self.current_source_order()?;
        let acquired = self.deadline.context("Resident source deadline absent")?;
        let executable = std::path::Path::new(original_pdf::INSTALLED_EXECUTABLE);
        #[cfg(test)]
        let fixture = self.ordinary_pdf_fixture.clone();
        #[cfg(test)]
        let executable = fixture
            .as_ref()
            .map_or(executable, |(_, path)| path.as_path());
        observed.complete_ordinary(&facts, executable, deadline, retained, &mut || {
            self.original_pdf_progress(health, acquired, &mut || Ok(()))
        })
    }

    #[cfg(feature = "installed-resident-output")]
    pub(super) fn ordinary_book_deadline(&self) -> Result<Instant> {
        let acquired = self.deadline.context("Resident source deadline absent")?;
        // Bound both readings, optional research and the final answer using
        // the original release's acquisition deadline.
        Ok(acquired + ORDINARY_RESEARCH_AFTER_ACQUISITION)
    }

    fn original_pdf_deadline(
        &self,
        acquisition_deadline: Instant,
        request_deadline: Instant,
    ) -> Result<Instant> {
        ensure!(
            !self.reconnect
                && self.captured_source.is_none()
                && self.gesture == Some(ResidentGesture::Reader)
                && acquisition_deadline <= request_deadline,
            "Original PDF capture is unavailable for this release"
        );
        let owner_deadline = self
            .deadline
            .context("Resident source requires a released gesture")?;
        Ok(owner_deadline.min(acquisition_deadline))
    }

    fn original_pdf_progress(
        &mut self,
        health: &mut ServiceHealth,
        deadline: Instant,
        progress: &mut dyn FnMut() -> Result<()>,
    ) -> Result<()> {
        admitted_progress(deadline, || {
            self.progress(health)?;
            progress()
        })
    }

    #[allow(clippy::too_many_arguments)]
    fn acquire_original_pdf_using<T>(
        &mut self,
        health: &mut ServiceHealth,
        deadline: Instant,
        request_deadline: Instant,
        check: impl FnMut(Option<&ReaderFacts>) -> Result<()>,
        observe: impl FnOnce(
            &ReaderFacts,
            &mut dyn FnMut() -> Result<()>,
        ) -> Result<original_pdf::ObservedOriginalPdf>,
        progress: &mut dyn FnMut() -> Result<()>,
        complete: impl FnOnce(
            original_pdf::ObservedOriginalPdf,
            &ReaderFacts,
            Instant,
            &mut dyn FnMut() -> Result<()>,
        ) -> Result<T>,
    ) -> Result<(ResidentSourceCapture, T)> {
        let result = self.acquire_with_source(
            health,
            Some(deadline),
            false,
            check,
            |owner, health, facts| {
                let mut pulse = || owner.original_pdf_progress(health, deadline, progress);
                observe(facts, &mut pulse)
            },
        );
        if result.is_err() && !self.reconnect {
            // Refuse any retry against this release, even if local PDF
            // admission failed before the capture request reached the SDK.
            if let Some(session) = self.session.as_mut() {
                session.finish();
            }
            self.reconnect = true;
        }
        let (capture, pdf) = result?;
        let verified = self
            .captured_source
            .clone()
            .context("Resident PDF capture facts absent")?;
        let mut pulse = || self.original_pdf_progress(health, deadline, progress);
        Ok((
            capture,
            complete(pdf, &verified, request_deadline, &mut pulse)?,
        ))
    }

    fn acquire_with_source<T>(
        &mut self,
        health: &mut ServiceHealth,
        deadline: Option<Instant>,
        retain_peer: bool,
        mut check: impl FnMut(Option<&ReaderFacts>) -> Result<()>,
        observed_source: impl FnOnce(&mut Self, &mut ServiceHealth, &ReaderFacts) -> Result<T>,
    ) -> Result<(ResidentSourceCapture, T)> {
        self.acquisition_current(health)?;
        let prepare_source = deadline.is_some();
        if let Some(deadline) = deadline {
            before(deadline)?;
        }
        check(None)?;
        let deadline = deadline.unwrap_or_else(|| self.deadline.unwrap());
        let observation = operation();
        let capture = operation();
        let session = self.session.as_mut().context("Resident Session absent")?;
        let runtime = session.identity();
        #[cfg(feature = "installed-resident-output")]
        let editor_order = session.supports_editor_order();
        let input = self.input.as_mut().unwrap();
        // Only acquire_for_opening retains the peer. It has no work between
        // observation and capture. Book preparation and checked reads must
        // instead admit the second request after their callbacks.
        #[cfg(feature = "installed-resident-output")]
        let paired = if retain_peer && !prepare_source {
            session.editor().map(|editor| {
                editor.read_opening_source(health, input, observation, capture, deadline)
            })
        } else {
            None
        };
        #[cfg(not(feature = "installed-resident-output"))]
        let paired: Option<std::result::Result<(Reply, Option<Reply>), RequestFailure>> = None;
        let observed = paired.unwrap_or_else(|| {
            let _timing = crate::measurement::Span::new("resident.source_observe");
            session
                .request(
                    health,
                    input,
                    observation,
                    Request::Observe,
                    deadline.min(Instant::now() + Duration::from_secs(10)),
                )
                .map(|reply| (reply, None))
        });
        let (facts, pixels) = match observed {
            Ok((Reply::Observed(facts), pixels)) => (facts, pixels),
            Ok((other, _)) => {
                #[cfg(all(
                    feature = "development-resident-bootstrap",
                    feature = "development-input-diagnostics"
                ))]
                if let Some(directory) = self
                    .development_diagnostics
                    .as_ref()
                    .filter(|_| !prepare_source)
                {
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
        check(Some(&facts))?;
        #[cfg(feature = "installed-resident-output")]
        if self.installed_output_selected() {
            let limit = if editor_order {
                remarkable_open_sdk::native_adapter::MAX_EDITOR_CAPTURE_PAGES
            } else {
                LEGACY_INSTALLED_CAPTURE_PAGES
            };
            ensure!(
                facts.order().len() <= limit,
                "Resident source capture supports at most {limit} pages (observed {})",
                facts.order().len()
            );
        }
        let source = observed_source(self, health, &facts)?;
        if prepare_source {
            check(Some(&facts))?;
        }
        before(deadline)?;
        let session = self.session.as_mut().context("Resident Session absent")?;
        let input = self.input.as_mut().unwrap();
        let reply = if let Some(pixels) = pixels {
            Ok(pixels)
        } else {
            let _timing = crate::measurement::Span::new("resident.source_pixels");
            session.request(
                health,
                input,
                capture,
                Request::CaptureSource(facts.clone()),
                deadline.min(Instant::now() + Duration::from_secs(10)),
            )
        };
        // An immediate native opening can use the same authenticated peer.
        // Navigation and insertion still require fresh admission.
        if !retain_peer || !matches!(&reply, Ok(Reply::Captured(_))) {
            session.finish();
            self.reconnect = true;
        }
        let historical = match reply {
            Ok(Reply::Captured(value)) => value,
            Ok(other) => anyhow::bail!("Resident source capture refused: {other:?}"),
            Err(error) => return self.failure(health, error),
        };
        self.acquisition_current(health)?;
        self.captured_source = Some(facts.clone());
        // Retain only information actually supplied/validated by this route.
        #[cfg(feature = "installed-resident-output")]
        let installed_output = self.installed_output_selected();
        #[cfg(not(feature = "installed-resident-output"))]
        let installed_output = false;
        match ResidentSourceCapture::from_session(
            &runtime,
            observation,
            capture,
            facts,
            historical,
            installed_output,
        ) {
            Ok(value) => Ok((value, source)),
            Err(error) => {
                self.fatal = true;
                Err(error)
            }
        }
    }
    pub(super) fn deliver(&mut self, health: &mut ServiceHealth) -> Result<()> {
        self.check_source_delivery(health)?;
        self.deadline = None;
        Ok(())
    }

    #[cfg(feature = "installed-resident-output")]
    pub(super) fn opened_request_deadline(&self) -> Result<Instant> {
        let opened = self
            .opened_output
            .as_ref()
            .context("Reader destination is not bound")?;
        ensure!(self.deadline.is_some(), "Reader capture already consumed");
        let deadline = opened.request_deadline;
        super::resident_request::before(deadline, "Reader request expired")?;
        Ok(deadline)
    }

    #[cfg(feature = "installed-resident-output")]
    pub(super) fn consume_opened_capture(&mut self) -> Result<()> {
        // Capture delivery was checked before opening the destination.
        ensure!(
            self.opened_output.is_some() && self.deadline.take().is_some(),
            "shared Reader capture was not active"
        );
        Ok(())
    }

    pub(super) fn check_source_delivery(&mut self, health: &mut ServiceHealth) -> Result<Instant> {
        let deadline = self.acquisition_current(health)?;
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
        self.acquisition_current(health)?;
        Ok(deadline)
    }
    pub(super) fn finish(&mut self, health: &mut ServiceHealth) -> Result<()> {
        let result = self.progress(health);
        let canceled = result.is_err() && self.canceled() && !self.fatal && !health.failed();
        #[cfg(feature = "installed-resident-output")]
        let retained = !self.canceled
            && self
                .opened_output
                .as_ref()
                .is_some_and(|output| output.answer_retained);
        #[cfg(feature = "installed-resident-output")]
        let edited_after_reply = !self.canceled
            && result
                .as_ref()
                .is_err_and(|e| e.is::<ForegroundInterrupted>());
        #[cfg(feature = "installed-resident-output")]
        if let Some(save) = &mut self.reader_save {
            if (result.is_ok() || edited_after_reply) && save.pending.is_some() {
                // A save may already be ready. Verify it while the request still
                // owns the input witness. Later saves are checked at idle.
                save.input = self.input.take();
                self.check_reader_save();
            } else {
                self.reader_save = None;
            }
        }
        // The accepted draft must be cleared on the connection that offered it.
        #[cfg(feature = "installed-resident-output")]
        let keep_editor = self.editor.has_successor() && (result.is_ok() || edited_after_reply);
        #[cfg(not(feature = "installed-resident-output"))]
        let keep_editor = false;
        if let Some(session) = self.session.as_mut().filter(|_| !keep_editor) {
            session.finish();
            self.reconnect = true;
        }
        self.input = None;
        self.gesture = None;
        #[cfg(all(
            feature = "development-resident-bootstrap",
            feature = "development-input-diagnostics"
        ))]
        {
            self.writer_at_release = WriterAtRelease::Unobserved;
        }
        self.deadline = None;
        self.captured_source = None;
        #[cfg(feature = "installed-resident-output")]
        {
            self.opened_output = None;
            self.pending_label = false;
        }
        self.canceled = false;
        self.foreground_interrupted = false;
        // Input that submitted the successor ended the previous foreground
        // write. It is not an error for the newly accepted request.
        if keep_editor {
            return Ok(());
        }
        // Only a distinct release can begin another request.
        if canceled {
            #[cfg(feature = "installed-resident-output")]
            if retained || edited_after_reply {
                return Ok(());
            }
            Err(FinalizedCancellation.into())
        } else {
            result
        }
    }
}

#[cfg(all(test, feature = "installed-resident-output"))]
thread_local! {
    static REUSED_OPENING_LOOKUPS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    static FULL_RENDER_INSPECTIONS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

enum InsertionFence {
    Blocked(Uuid),
    #[cfg(feature = "installed-resident-output")]
    ConfirmedNeighbor(Uuid),
    #[cfg(feature = "installed-resident-output")]
    Recover(Box<super::resident_client::HistoricalAttempt>),
}

#[cfg(feature = "installed-resident-output")]
fn replacement_conversation_id(
    conversation: crate::storage::Uuid,
    page: crate::storage::Uuid,
) -> crate::storage::Uuid {
    crate::writer::stage(
        conversation,
        &format!("deleted-buddy-page-conversation:{page}"),
    )
}

#[cfg(feature = "installed-resident-output")]
fn matches_native_binding(
    receipt: &crate::conversation::BindingReceipt,
    attempt: &super::resident_client::HistoricalAttempt,
) -> bool {
    let Some(insertion) = attempt.possible_insertion() else {
        return false;
    };
    let source = insertion.source.page();
    let stored = |id: Uuid| crate::storage::Uuid::from_bytes(*id.as_bytes());
    matches!(&attempt.reply, Some(Reply::InsertionObserved { target, after_order })
        if attempt.conversation == receipt.conversation
            && stored(source.document) == receipt.source.document
            && stored(source.page) == receipt.source.page
            && stored(target.document) == receipt.observed_document
            && stored(target.page) == receipt.observed_page
            && insertion.target == target.page
            && insertion.source.order().iter().copied().map(stored)
                .eq(receipt.expected_order.iter().copied())
            && after_order.iter().copied().map(stored)
                .eq(receipt.observed_order.iter().copied()))
}

#[cfg(feature = "installed-resident-output")]
fn fresh_opening_conversation(
    ledger: &crate::conversation::Ledger,
    backend: &dyn super::resident_output::ResidentOutputBackend,
    attempts: &[super::resident_client::HistoricalAttempt],
    source: &ReaderFacts,
    mut conversation: crate::storage::Uuid,
    progress: &mut dyn FnMut() -> Result<()>,
) -> Result<(crate::storage::Uuid, Option<crate::storage::Uuid>)> {
    use crate::{
        device::stock_notebook::retained_operation,
        storage::{Namespace, Uuid as StoredUuid},
    };

    let document = StoredUuid::from_bytes(*source.page().document.as_bytes());
    let source_page = StoredUuid::from_bytes(*source.page().page.as_bytes());
    let mut previous = None;
    let mut seen = std::collections::BTreeSet::new();
    loop {
        progress()?;
        let marker = retained_operation(&ledger.store().paths.data, source, previous)?;
        if ledger
            .expected(Namespace::Conversation, conversation)?
            .0
            .is_empty()
        {
            ensure!(marker.is_none(), "stock append was already attempted");
            return Ok((conversation, previous));
        }
        let Some(binding) = ledger.retained_installed_binding(conversation)? else {
            ensure!(marker.is_none(), "stock append was already attempted");
            return Ok((conversation, previous));
        };
        let receipt = binding.receipt;
        let target = receipt.observed_page;
        ensure!(
            receipt.acquisition.is_inserted()
                && receipt.source.document == document
                && receipt.observed_document == document
                && receipt.source.page == source_page
                && !source
                    .order()
                    .iter()
                    .any(|page| page.as_bytes() == target.as_bytes())
                && seen.insert(target),
            "prior Buddy page may still exist or its binding does not match"
        );
        // Legacy claims and generic insertion receipts cannot be joined by source
        // identity alone. A separate SDK journal may no longer be available.
        if binding.replacement_restored {
            // The archive identifies an occupied conversation ID and the old page.
            // It cannot settle any possible effect issued on this device.
            ensure!(
                marker.is_none(),
                "local stock append remains unresolved after restore"
            );
            ensure!(
                !super::resident_client::attempts(ledger.store())?
                    .iter()
                    .any(|attempt| {
                        attempt.possible_insertion().is_some_and(|insertion| {
                            insertion.source.page() == source.page()
                                && !matches!(attempt.reply, Some(Reply::InsertionObserved { .. }))
                        })
                    }),
                "local native insertion remains unresolved after restore"
            );
        } else if let Some(marker) = marker {
            ensure!(
                marker == Some(receipt.operation)
                    && receipt.expected_order.last() == Some(&source_page)
                    && receipt
                        .observed_order
                        .strip_prefix(receipt.expected_order.as_slice())
                        == Some(&[target]),
                "historical stock append claim has no matching binding"
            );
        } else {
            ensure!(
                attempts
                    .iter()
                    .any(|attempt| matches_native_binding(&receipt, attempt)),
                "historical native insertion has no matching acknowledgment"
            );
        }
        ensure!(
            backend.confirms_notebook_page_deleted(source, target)?,
            "deletion of the prior Buddy page could not be verified"
        );
        previous = Some(target);
        conversation = replacement_conversation_id(conversation, target);
    }
}

#[cfg(feature = "installed-resident-output")]
#[derive(Clone, Copy)]
struct ReaderOpening<'a> {
    runtime: &'a RuntimeIdentity,
    backend: &'a dyn super::resident_output::ResidentOutputBackend,
    binding: Option<&'a crate::conversation::HistoricalPageAssociation>,
}

fn inspect_output_insertion(
    ledger: &crate::conversation::Ledger,
    attempts: &[super::resident_client::HistoricalAttempt],
    facts: &remarkable_open_sdk::native_adapter::ReaderFacts,
    conversation: crate::storage::Uuid,
    reader_boot: Option<Uuid>,
    #[cfg(feature = "installed-resident-output")] opening: Option<ReaderOpening<'_>>,
) -> Result<Option<InsertionFence>> {
    use crate::conversation::HistoricalPageAssociationInspection::HistoricalCandidate;
    use crate::storage::Uuid as StoredUuid;

    let page = facts.page();
    let document = StoredUuid::from_bytes(*page.document.as_bytes());
    #[cfg(feature = "installed-resident-output")]
    let mut fence = None;
    for attempt in attempts {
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
        // An acknowledged operation still owns this adjacency. An unbound
        // target requires a fresh ordinary opening and separate blank-page proof.
        let adjacent = facts
            .order()
            .windows(2)
            .any(|pair| pair == [source.page, insertion.target]);
        let Some(Reply::InsertionObserved { after_order, .. }) = &attempt.reply else {
            return Ok(Some(InsertionFence::Blocked(insertion.target)));
        };
        if !adjacent {
            #[cfg(feature = "installed-resident-output")]
            if let Some(ReaderOpening { backend, .. }) = opening {
                if source == page
                    && !facts.order().contains(&insertion.target)
                    && ledger
                        .retained_installed_binding(attempt.conversation)?
                        .is_some_and(|binding| {
                            !binding.replacement_restored
                                && binding.receipt.acquisition.is_inserted()
                                && matches_native_binding(&binding.receipt, attempt)
                        })
                    && backend.confirms_notebook_page_deleted(
                        facts,
                        StoredUuid::from_bytes(*insertion.target.as_bytes()),
                    )?
                {
                    continue;
                }
            }
            return Ok(Some(InsertionFence::Blocked(insertion.target)));
        }
        // Insertion and binding can have different operation IDs. Match the
        // original pages and orders here. Keep checking every other attempt.
        #[cfg(feature = "installed-resident-output")]
        if source == page
            && attempt.conversation == conversation
            && opening
                .and_then(|open| open.binding)
                .is_some_and(|binding| {
                    binding.locally_installed()
                        && binding.receipt().acquisition.is_inserted()
                        && matches_native_binding(binding.receipt(), attempt)
                })
        {
            fence = Some(InsertionFence::ConfirmedNeighbor(insertion.target));
            continue;
        }
        let target = StoredUuid::from_bytes(*insertion.target.as_bytes());
        let binding = ledger.inspect_page_association(attempt.conversation, document, target)?;
        if matches!(&binding, HistoricalCandidate(association)
            if association.receipt().source.document == document
                && association.receipt().source.page.as_bytes() == source.page.as_bytes())
        {
            continue;
        }
        #[cfg(feature = "installed-resident-output")]
        if let Some(ReaderOpening {
            runtime,
            binding: None,
            ..
        }) = opening
        {
            let previous = &attempt.request.frame().scope.runtime;
            if fence.is_none()
                && source == page
                && after_order == facts.order()
                && runtime.profile_sha256 == previous.profile_sha256
                && runtime.adapter_sha256 == previous.adapter_sha256
                && matches!(
                    binding,
                    crate::conversation::HistoricalPageAssociationInspection::Unresolved(
                        crate::conversation::HistoricalPageAssociationUnresolved::BindingMissing
                    )
                )
            {
                fence = Some(InsertionFence::Recover(Box::new(attempt.clone())));
                continue;
            }
        }
        #[cfg(not(feature = "installed-resident-output"))]
        let _ = after_order;
        return Ok(Some(InsertionFence::Blocked(insertion.target)));
    }
    #[cfg(not(feature = "installed-resident-output"))]
    let fence = None;
    Ok(fence)
}

impl ResidentSourceOwner {
    #[cfg(feature = "installed-resident-output")]
    pub(super) fn require_ordinary_book_current(
        &mut self,
        health: &mut ServiceHealth,
        deadline: Instant,
    ) -> Result<()> {
        ensure!(
            self.captured_page_matches(health, deadline)?,
            "Reader source or page order changed"
        );
        Ok(())
    }

    #[cfg(all(
        feature = "development-resident-bootstrap",
        feature = "development-input-diagnostics"
    ))]
    pub(super) fn require_writer_page_current(&mut self, health: &mut ServiceHealth) -> Result<()> {
        let deadline = self.deadline.context("Writer source deadline absent")?;
        ensure!(
            self.captured_page_matches(health, deadline)?,
            "Writer source page or page order changed before claiming the draft"
        );
        Ok(())
    }

    #[cfg(all(
        feature = "development-resident-bootstrap",
        feature = "development-input-diagnostics"
    ))]
    pub(super) fn captured_page_matches(
        &mut self,
        health: &mut ServiceHealth,
        deadline: Instant,
    ) -> Result<bool> {
        let original = self
            .captured_source
            .as_ref()
            .context("Resident capture facts absent")?;
        #[cfg(feature = "installed-resident-output")]
        let opened = self
            .opened_output
            .as_ref()
            .map(|opened| &opened.placement.target);
        #[cfg(not(feature = "installed-resident-output"))]
        let opened: Option<&ReaderFacts> = None;
        let expected = opened.unwrap_or(original).clone();
        let already_open = opened.is_some();
        self.reconnect_for_observation(health, deadline)?;
        let current = self.output_observe(health, deadline)?;
        if current != expected && already_open {
            self.foreground_interrupted = true;
        }
        // Provider and indexing work can outlast an idle client connection.
        // Retain the same owner and open a fresh read-only connection when needed.
        self.session
            .as_mut()
            .context("resident Session absent")?
            .finish();
        self.reconnect = true;
        Ok(current == expected)
    }

    fn reconnect_for_observation(
        &mut self,
        health: &mut ServiceHealth,
        end: Instant,
    ) -> Result<()> {
        admitted_progress(end, || self.progress(health))?;
        if self.reconnect {
            let reconnect_end = end.min(Instant::now() + Duration::from_secs(30));
            let result = self
                .session
                .as_mut()
                .context("resident Session absent")?
                .reconnect(
                    health,
                    self.input.as_mut().context("resident input guard absent")?,
                    reconnect_end,
                );
            if let Err(error) = result {
                return self.read_failure(health, error);
            }
            self.reconnect = false;
        }
        Ok(())
    }

    #[cfg(feature = "installed-resident-output")]
    fn append_stock_page(
        &mut self,
        health: &mut ServiceHealth,
        backend: &mut dyn super::resident_output::ResidentOutputBackend,
        source: StockAppendSource<'_>,
        data: &std::path::Path,
        runtime: &RuntimeIdentity,
        end: Instant,
    ) -> Result<(ReaderFacts, crate::storage::Uuid)> {
        use super::resident_output::exact;
        use remarkable_open_sdk::{native_adapter::InsertAfter, PageKey};

        admitted_progress(end, || self.progress(health))?;
        let original = source.facts;
        let input = self.input.take().context("stock navigation guard absent")?;
        let (input, target, operation) = match backend.append_stock_notebook(
            input,
            source,
            data,
            runtime,
            end,
            &mut StockNotebookRequest {
                owner: self,
                health,
                end,
            },
        ) {
            Ok(completion) => completion,
            // The normal iteration teardown releases this request.
            Err(error) if error.is::<StockSwipeBeforeDispatch>() => return Err(error),
            Err(error) => {
                self.fatal = true;
                health.poison();
                return Err(error);
            }
        };
        self.input = Some(input);
        let expected = ReaderFacts::new(
            PageKey {
                document: original.page().document,
                page: target,
            },
            InsertAfter {
                source: original.clone(),
                target,
            }
            .expected_after_order(),
        )
        .map_err(|error| anyhow::anyhow!("stock target facts: {error:?}"))?;
        exact(&self.output_observe(health, end)?, &expected)?;
        Ok((expected, operation))
    }

    fn check_output_selection(&self, end: Instant) -> Result<()> {
        self.session
            .as_ref()
            .context("resident output session absent")?
            .check_selection(&self.selection, end)
    }

    // Observe runs the full service and broker boundary before dispatch and
    // checks ownership again on reply. A standalone delivery check immediately
    // before it would repeat the same work without observing the page.
    fn output_observe(&mut self, health: &mut ServiceHealth, end: Instant) -> Result<ReaderFacts> {
        self.output_observe_with(health, end, None)
    }

    fn output_observe_with(
        &mut self,
        health: &mut ServiceHealth,
        end: Instant,
        mut external_input: Option<&mut RequestInput>,
    ) -> Result<ReaderFacts> {
        match self.output_observation(health, end, external_input.as_deref_mut())? {
            Reply::Observed(facts) => {
                admitted_progress(end, || self.progress(health))?;
                if let Some(input) = external_input {
                    input.require_quiet()?;
                }
                Ok(facts)
            }
            reply => anyhow::bail!("resident output observation refused: {reply:?}"),
        }
    }

    #[cfg(feature = "installed-resident-output")]
    fn inspect_question_ink(
        &mut self,
        health: &mut ServiceHealth,
        selected: remarkable_open_sdk::PageKey,
        bounds: [i32; 4],
        end: Instant,
    ) {
        let (Some(source), Some(region)) =
            (self.captured_source.as_ref(), portrait_question(bounds))
        else {
            return;
        };
        let previous = source.page();
        if selected.document != previous.document || selected == previous {
            return;
        }
        let (Some(session), Some(input)) = (&mut self.session, &mut self.input) else {
            return;
        };
        if Instant::now() >= end || !session.supports_question_ink() {
            return;
        }
        let request = Request::InspectPreviousInk {
            selected,
            previous: previous.page,
            region,
        };
        match input.poll() {
            Ok(InputProgress::Quiet) => {}
            Ok(InputProgress::Canceled) => {
                self.foreground_interrupted = true;
                return;
            }
            Err(_) => {
                self.fatal = true;
                health.poison();
                return;
            }
        }
        match session.request(health, input, operation(), request, end) {
            Ok(Reply::PreviousInk(lines)) => {
                let crossing = lines
                    .iter()
                    .filter(|line| {
                        line.x < region.x
                            || line.y < region.y
                            || line.x + line.width > region.x + region.width
                            || line.y + line.height > region.y + region.height
                    })
                    .count();
                log::info!(
                    "Reader question ink: intersecting={} crossing={crossing}",
                    lines.len()
                );
            }
            Err(error) => {
                // The transport retired its peer. Never reconnect for this read.
                log::debug!("Reader question ink unavailable: {:?}", error.kind);
                let _ = self.read_failure::<()>(health, error);
            }
            _ => log::info!("Reader question ink unavailable"),
        }
    }

    fn output_observation(
        &mut self,
        health: &mut ServiceHealth,
        end: Instant,
        external_input: Option<&mut RequestInput>,
    ) -> Result<Reply> {
        admitted_progress(end, || self.progress(health))?;
        let input = match external_input {
            Some(input) => {
                input.require_quiet()?;
                input
            }
            None => self
                .input
                .as_mut()
                .context("resident output guard absent")?,
        };
        let result = self
            .session
            .as_mut()
            .context("resident output Session absent")?
            .request(
                health,
                input,
                operation(),
                Request::Observe,
                end.min(Instant::now() + Duration::from_secs(10)),
            );
        result.or_else(|error| self.read_failure(health, error))
    }
    fn output_capture(
        &mut self,
        health: &mut ServiceHealth,
        expected: &remarkable_open_sdk::native_adapter::ReaderFacts,
        end: Instant,
    ) -> Result<HistoricalCapture> {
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
        protect_source: bool,
        pixels: Option<&HistoricalCapture>,
        end: Instant,
    ) -> Result<(
        super::resident_output::PageUse,
        Option<Box<crate::conversation::HistoricalPageAssociation>>,
    )> {
        let runtime = self.session.as_ref().unwrap().identity();
        let (role, binding) = backend.classify_with_binding(
            ledger,
            conversation,
            &runtime,
            expected,
            pixels,
            blank_start_source,
            end,
            &mut || admitted_progress(end, || self.progress(health)),
        )?;
        if protect_source {
            ensure!(
                role == super::resident_output::PageUse::ConfirmedNonBuddy,
                "Writer source page cannot be used for draft placement"
            );
        }
        Ok((role, binding))
    }
    fn output_navigate<DispatchGuard>(
        &mut self,
        health: &mut ServiceHealth,
        backend: &mut dyn super::resident_output::ResidentOutputBackend,
        turn: PageTurn<'_>,
        end: Instant,
        before_effect: &mut dyn FnMut() -> Result<DispatchGuard>,
    ) -> Result<ReaderFacts> {
        use super::resident_output::exact;
        use remarkable_open_sdk::navigation::LogicalDirection;

        let (source, direction) = match turn {
            PageTurn::Next(source) | PageTurn::NextFromObservation(source) => {
                (source, LogicalDirection::Next)
            }
            PageTurn::Previous(source) => (source, LogicalDirection::Previous),
        };
        // Never navigate backward from a page the user reached independently.
        if direction == LogicalDirection::Previous {
            exact(&self.output_observe(health, end)?, source)?;
        }
        admitted_progress(end, || self.progress(health))?;
        #[cfg(feature = "installed-resident-output")]
        let stock_target = if backend.uses_stock_notebook_navigation()? {
            let index = source
                .order()
                .iter()
                .position(|page| *page == source.page().page)
                .context("stock navigation source missing from order")?;
            let page = match direction {
                LogicalDirection::Next => source.order().get(index + 1),
                LogicalDirection::Previous => {
                    index.checked_sub(1).and_then(|i| source.order().get(i))
                }
            }
            .copied()
            .context("stock navigation requires an existing adjacent page")?;
            if matches!(turn, PageTurn::Next(_)) {
                // Classification may have taken time since the original Observe.
                exact(&self.output_observe(health, end)?, source)?;
            }
            Some(
                ReaderFacts::new(
                    remarkable_open_sdk::PageKey {
                        document: source.page().document,
                        page,
                    },
                    source.order().to_vec(),
                )
                .map_err(|error| anyhow::anyhow!("adjacent stock target facts: {error:?}"))?,
            )
        } else {
            None
        };
        let dispatch_guard = before_effect()?;
        admitted_progress(end, || self.progress(health))?;
        let runtime = self.session.as_ref().unwrap().identity();
        let old = self
            .input
            .take()
            .context("resident navigation guard absent")?;
        let mut pulse = || admitted_progress(end, || self.progress(health));
        #[cfg(feature = "installed-resident-output")]
        let result = if stock_target.is_some() {
            backend.navigate_stock_adjacent(
                old,
                source,
                direction,
                &runtime,
                end,
                &mut StockNotebookRequest {
                    owner: self,
                    health,
                    end,
                },
            )
        } else {
            backend.navigate(old, direction, &runtime, end, &mut pulse)
        };
        #[cfg(not(feature = "installed-resident-output"))]
        let result = backend.navigate(old, direction, &runtime, end, &mut pulse);
        drop(dispatch_guard);
        match result {
            Ok(input) => self.input = Some(input),
            #[cfg(feature = "installed-resident-output")]
            Err(error) if stock_target.is_some() && error.is::<StockSwipeBeforeDispatch>() => {
                return Err(error)
            }
            Err(error) => {
                self.fatal = true;
                health.poison();
                return Err(error);
            }
        }
        admitted_progress(end, || self.progress(health))?;
        #[cfg(feature = "installed-resident-output")]
        if let Some(target) = stock_target {
            return crate::device::stock_notebook::wait_for_adjacent_selection(
                source,
                &target,
                end,
                |deadline| self.output_observe(health, deadline),
            );
        }
        self.output_observe(health, end)
    }
    #[allow(clippy::too_many_arguments)]
    fn insert_and_open(
        &mut self,
        health: &mut ServiceHealth,
        backend: &mut dyn super::resident_output::ResidentOutputBackend,
        conversation: crate::storage::Uuid,
        effect: OperationId,
        insertion: remarkable_open_sdk::native_adapter::InsertAfter,
        end: Instant,
        before_effect: &mut dyn FnMut() -> Result<()>,
    ) -> Result<Option<ReaderFacts>> {
        use super::resident_output::exact;
        use remarkable_open_sdk::PageKey;

        let source = insertion.source.page();
        let target = PageKey {
            document: source.document,
            page: insertion.target,
        };
        let after_order = insertion.expected_after_order();
        #[cfg(feature = "installed-resident-output")]
        let observe = (self.installed_output_selected()
            && self
                .session
                .as_ref()
                .is_some_and(|s| s.supports_editor_order()))
        .then(operation);
        #[cfg(not(feature = "installed-resident-output"))]
        let observe = None;
        // The client reserves the exact request before dispatch. An unknown
        // reply never permits another insertion from this release.
        before_effect()?;
        let result = self
            .session
            .as_mut()
            .context("resident output Session absent")?
            .insert(
                health,
                self.input
                    .as_mut()
                    .context("resident output guard absent")?,
                conversation,
                (effect, observe),
                insertion,
                end,
            );
        let (receipt, selected) = match result {
            Ok(pair) => pair,
            Err(error) if error.error.is::<SelectionAfterInsert>() => {
                return self.read_failure(health, error)
            }
            Err(error) => return self.failure(health, error),
        };
        match receipt {
            Reply::InsertionObserved {
                target: observed,
                after_order: order,
            } => {
                ensure!(
                    observed == target && order == after_order,
                    "insertion result does not match original source/allocated target/order"
                );
                log::info!("Resident insertion observed on {}", target.page);
            }
            Reply::Rejected(reason) => {
                log::info!("Resident page insertion refused: {reason:?}");
                return Ok(None);
            }
            other => anyhow::bail!("resident insertion unresolved; no retry: {other:?}"),
        }
        let expected = ReaderFacts::new(target, after_order.clone())
            .map_err(|error| anyhow::anyhow!("inserted target facts: {error:?}"))?;
        let observed = match selected {
            Some(Reply::Observed(facts)) => {
                admitted_progress(end, || self.progress(health))?;
                facts
            }
            Some(other) => anyhow::bail!("resident output observation refused: {other:?}"),
            None => {
                let _timing = crate::measurement::Span::new("resident.selection_after_insert");
                self.output_observe(health, end)?
            }
        };
        if observed != expected {
            let source_after = ReaderFacts::new(source, after_order)
                .map_err(|error| anyhow::anyhow!("source facts after insertion: {error:?}"))?;
            exact(&observed, &source_after)?;
            let observed = self.output_navigate(
                health,
                backend,
                PageTurn::NextFromObservation(&observed),
                end,
                before_effect,
            )?;
            exact(&observed, &expected)?;
        }
        Ok(Some(expected))
    }

    /// The caller owns the original release. The returned dispatch guard
    /// covers the single input handoff and drops before target observation.
    #[cfg(feature = "installed-resident-output")]
    pub(super) fn open_selected_neighbor<DispatchGuard>(
        &mut self,
        health: &mut ServiceHealth,
        backend: &mut dyn super::resident_output::ResidentOutputBackend,
        source: &ReaderFacts,
        target: remarkable_open_sdk::PageKey,
        end: Instant,
        before_dispatch: &mut dyn FnMut() -> Result<DispatchGuard>,
    ) -> Result<ReaderFacts> {
        use super::resident_output::exact;

        ensure!(
            self.captured_source.as_ref() == Some(source) && self.installed_output_selected(),
            "selected navigation requires its current installed source"
        );
        self.check_output_selection(end)?;
        let end = end.min(self.check_source_delivery(health)?);
        self.reconnect_for_observation(health, end)?;
        let session = self
            .session
            .as_ref()
            .context("selected navigation session absent")?;
        ensure!(
            session.runtime().unresolved_operation().is_none(),
            "selected navigation has unresolved native work"
        );
        backend.admit(&session.identity(), None, end)?;
        let expected = ReaderFacts::new(target, source.order().to_vec())
            .map_err(|error| anyhow::anyhow!("selected neighbor identity: {error:?}"))?;
        let current = self.output_observe(health, end)?;
        exact(&current, source)?;
        let observed = self.output_navigate(
            health,
            backend,
            PageTurn::NextFromObservation(&current),
            end,
            before_dispatch,
        )?;
        exact(&observed, &expected)?;
        Ok(observed)
    }

    #[cfg(feature = "installed-resident-output")]
    pub(super) fn prepare_selected_reuse(
        &self,
        backend: &mut dyn super::resident_output::ResidentOutputBackend,
        target: &ReaderFacts,
        binding: &crate::conversation::SelectedBindingCandidate,
        reader: &crate::conversation::SelectedAdmission,
    ) -> Result<Option<super::resident_output::SelectedReusedRenderer>> {
        if self.selected_foreground_interrupted() {
            return Ok(None);
        }
        let runtime = self
            .session
            .as_ref()
            .context("shared editor session absent")?
            .identity();
        backend.prepare_selected_reused_question(&runtime, target, binding, reader)
    }

    #[cfg(feature = "installed-resident-output")]
    pub(super) fn confirm_selected_neighbor(
        &mut self,
        health: &mut ServiceHealth,
        expected: &ReaderFacts,
        end: Instant,
    ) -> Result<()> {
        super::resident_output::exact(&self.output_observe(health, end)?, expected)
    }

    #[cfg(feature = "installed-resident-output")]
    fn selected_departure(&self, error: &anyhow::Error) -> bool {
        self.selected_foreground_interrupted()
            && (error.is::<ForegroundInterrupted>()
                || error
                    .downcast_ref::<RequestFailure>()
                    .is_some_and(|failure| failure.kind == FailureKind::Canceled))
    }

    #[cfg(feature = "installed-resident-output")]
    pub(super) fn resume_after_recognition(
        &mut self,
        health: &mut ServiceHealth,
        end: Instant,
    ) -> Result<()> {
        // A progress label retires its peer. Reconnect outside the store locks.
        // A departure still lets Reader keep the question without foreground output.
        if !self.reconnect || self.selected_foreground_interrupted() {
            return Ok(());
        }
        match self.reconnect_for_observation(health, end) {
            Err(error) if self.selected_departure(&error) => Ok(()),
            result => result,
        }
    }

    #[cfg(feature = "installed-resident-output")]
    pub(super) fn continue_selected_reader_capture(
        &mut self,
        health: &mut ServiceHealth,
        expected: &ReaderFacts,
        end: Instant,
    ) -> Result<()> {
        admitted_progress(end, || self.captured_progress(health))?;
        if self.selected_foreground_interrupted() {
            return Ok(());
        }
        let observation = self.output_observation(health, end, None);
        admitted_progress(end, || self.captured_progress(health))?;
        match observation {
            Ok(Reply::Observed(observed))
                if observed.page().document == expected.page().document =>
            {
                let only_destination_absent = self.captured_source.as_ref().is_some_and(|source| {
                    source == &observed
                        && expected.order().len() == source.order().len() + 1
                        && expected
                            .order()
                            .iter()
                            .filter(|page| **page != expected.page().page)
                            .eq(source.order())
                });
                if observed.page() != expected.page()
                    && (observed.order() == expected.order() || only_destination_absent)
                {
                    // Keep the captured request and binding. The observation grants no output.
                    self.foreground_interrupted = true;
                    return Ok(());
                }
                super::resident_output::exact(&observed, expected)
            }
            // A different document, or an editor without an identifiable page,
            // cannot grant any native output for the original request.
            Ok(
                Reply::Observed(_)
                | Reply::Rejected(remarkable_open_sdk::native_adapter::Rejection::UnknownIdentity),
            ) => {
                self.foreground_interrupted = true;
                Ok(())
            }
            Err(error) if self.selected_departure(&error) => Ok(()),
            Ok(reply) => anyhow::bail!("resident output observation refused: {reply:?}"),
            Err(error) => Err(error),
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn return_from_neighbor(
        &mut self,
        health: &mut ServiceHealth,
        backend: &mut dyn super::resident_output::ResidentOutputBackend,
        neighbor: &ReaderFacts,
        source: &ReaderFacts,
        end: Instant,
        before_effect: &mut dyn FnMut() -> Result<()>,
    ) -> Result<()> {
        use super::resident_output::exact;

        let observed = self.output_navigate(
            health,
            backend,
            PageTurn::Previous(neighbor),
            end,
            before_effect,
        )?;
        exact(&observed, source)
    }

    #[cfg(feature = "installed-resident-output")]
    pub(super) fn open_submission_page(
        &mut self,
        health: &mut ServiceHealth,
        backend: &mut dyn super::resident_output::ResidentOutputBackend,
        ledger: &crate::conversation::Ledger,
        fresh_conversation: crate::storage::Uuid,
        capture: &crate::conversation::ResidentSourceCapture,
        heading_mode: Option<crate::conversation::Mode>,
    ) -> Result<()> {
        use crate::conversation::HistoricalPageAssociationInspection::HistoricalCandidate;

        ensure!(
            self.opened_output.is_none(),
            "Buddy page already opened for this request"
        );
        // Writer alone needs the same opening heading, but must stop on departure.
        let continue_captured_reader = heading_mode == Some(crate::conversation::Mode::Reader);
        let index_unchanged = ledger.store().watch_index()?;
        let association = ledger.resident_answer_association(capture)?;
        let association = association.as_ref();
        let conversation =
            association.map_or(fresh_conversation, |binding| binding.receipt().conversation);
        // Only an immediate Reader opening keeps the capture peer. Its next
        // Observe or InsertAfter runs full admission under this same deadline.
        let end = if self.reconnect {
            self.check_source_delivery(health)?
        } else {
            self.acquisition_current(health)?
        };
        let mut placement = self
            .place_output(
                health,
                backend,
                ledger,
                conversation,
                OutputPurpose::Open {
                    retained: capture.original_capture(),
                    recover_confirmed: continue_captured_reader,
                    index_unchanged: &index_unchanged,
                },
                association,
                &mut || Ok(()),
                end,
            )?
            .map_err(|outcome| anyhow::anyhow!("Buddy page opening: {outcome:?}"))?;
        if placement.newly_created {
            let stock_capture = if let Some(operation) = placement.stock_append {
                Some((
                    self.output_capture(health, &placement.target, end)?,
                    operation,
                ))
            } else {
                None
            };
            // Insertion and selection are already verified. Leaving the page
            // revokes foreground output, but the confirmed binding must survive.
            admitted_progress(end, || self.captured_progress(health))?;
            let _timing = crate::measurement::Span::new("resident.bind_opened_page");
            backend.bind_opened_page(
                ledger,
                placement.conversation,
                &placement.target,
                stock_capture
                    .as_ref()
                    .map(|(capture, operation)| (capture.png(), *operation)),
            )?;
        }
        // Only the retained handwritten source can continue without the foreground.
        let from_distinct_source = self
            .captured_source
            .as_ref()
            .is_some_and(|source| source.page() != placement.target.page());
        if continue_captured_reader && from_distinct_source {
            admitted_progress(end, || self.captured_progress(health))?;
        } else {
            admitted_progress(end, || self.progress(health))?;
        }
        // Binding changes the index. Watch from before the full post-bind
        // inspection through setup of this heading only.
        let heading_index = (placement.newly_created
            && !placement.recovered
            && placement.selected_neighbor.is_none()
            && heading_mode.is_some())
        .then(|| ledger.store().watch_index())
        .transpose()?;
        // A reused neighbor was just classified after verifying the live page and
        // order. Take that snapshot once, never the one from before the swipe.
        let target = placement.target.page();
        let binding = if let Some(selected) = placement.selected_neighbor.take() {
            let receipt = selected.receipt();
            ensure!(
                receipt.conversation == placement.conversation
                    && receipt.observed_document.as_bytes() == target.document.as_bytes()
                    && receipt.observed_page.as_bytes() == target.page.as_bytes(),
                "selected Buddy binding does not match its destination"
            );
            selected
        } else {
            let HistoricalCandidate(binding) = ledger.inspect_page_association(
                placement.conversation,
                crate::storage::Uuid::from_bytes(*target.document.as_bytes()),
                crate::storage::Uuid::from_bytes(*target.page.as_bytes()),
            )?
            else {
                anyhow::bail!("opened Buddy page binding unavailable");
            };
            binding
        };
        // This post-selection snapshot also supplies the root for the new turn.
        ensure!(
            association
                .is_none_or(|expected| expected.binding_revision() == binding.binding_revision()),
            "Buddy page opening: Unresolved"
        );
        let receipt = binding.receipt();
        let unwritten =
            receipt.persisted_revision == super::resident_output::development::UNWRITTEN_SCENE;
        let initial_display = if placement.newly_created || placement.recovered {
            true
        } else if tracks_first_notebook_output(&binding) {
            if ledger.first_scene_output_available(&binding)? {
                let blank = backend
                    .resume_blank_notebook(&placement.target, &receipt.persisted_revision)?;
                if !blank {
                    ledger.close_unwritten_scene(&binding)?;
                }
                blank
            } else {
                ensure!(
                    !unwritten || !backend.observes_unwritten_scene(&placement.target)?,
                    "unwritten Reader scene baseline has already closed"
                );
                false
            }
        } else {
            false
        };
        let reopened_watch = if !matches_runtime(&binding, &placement.runtime) {
            ensure!(
                binding.locally_installed() && binding.receipt().acquisition.is_inserted(),
                "upgraded Reader page lacks a local installed binding"
            );
            // Preserve the current scene, including any edits saved after the last answer.
            let watch = if initial_display {
                backend.watch_reader_save(&placement.runtime, &placement.target, &binding)?
            } else {
                backend.watch_reused_reader_save(&placement.runtime, &placement.target, &binding)?
            }
            .context("upgraded Reader page has no current scene watch")?;
            super::resident_output::exact(&self.output_observe(health, end)?, &placement.target)?;
            Some(watch)
        } else {
            None
        };
        let feedback = heading_mode.is_some() && !self.foreground_interrupted;
        // A previously opened page can still be awaiting its first text.
        let title = (feedback && initial_display && backend.can_stage_title(&placement.target))
            .then(|| (*binding).clone());
        let reuse_progress = continue_captured_reader
            && !self.foreground_interrupted
            && from_distinct_source
            && !initial_display
            && self
                .session
                .as_ref()
                .is_some_and(|s| s.supports_editor_order());
        if title.is_none() && !reuse_progress {
            self.retire_capture_peer();
        }
        self.opened_output = Some(OpenedOutput {
            placement,
            association: *binding,
            initial_display,
            reuse_progress,
            // Source delivery consumes the acquisition deadline before the model runs.
            request_deadline: self.ordinary_book_deadline()?,
            render_started: false,
            answer_retained: false,
            prefix: None,
            reopened_watch,
        });
        log::info!("Buddy conversation page observed before model submission");
        let Some(binding) = title else {
            return Ok(());
        };
        // Use the opening connection now, before preparing the recognition
        // request. The first append checks the save, so dispatch needn't wait.
        let _timing = crate::measurement::Span::new("resident.opening_heading");
        let heading = match heading_index.as_ref() {
            Some(current) if binding.opening_only() => ResidentReply::FreshHeading(current),
            _ => ResidentReply::Text(super::resident_output::ResidentOutputText::Plain("")),
        };
        let submitted = self.render_answer(
            health,
            backend,
            ledger,
            binding.receipt().conversation,
            heading,
            Some(&binding),
            &mut || Ok(()),
        );
        // Recognition can outlast the editor's idle connection. Reconnect
        // for the next write, never replay the heading or the page insertion.
        self.retire_capture_peer();
        if let Err(error) = submitted {
            if self.fatal || health.failed() || self.canceled {
                return Err(error);
            }
            // Before the first typing boundary the title is optional. Once we
            // could have typed, stop subsequent writes for this request.
            self.foreground_interrupted |= self.opened_render_started();
            log::debug!("Opening Buddy heading was not confirmed: {error:#}");
        }
        Ok(())
    }

    #[cfg(feature = "installed-resident-output")]
    pub(super) fn show_reused_progress(&mut self, health: &mut ServiceHealth) {
        if let Some(opened) = &self.opened_output {
            if opened.reuse_progress && !self.foreground_interrupted {
                self.offer_reader_progress(
                    health,
                    opened.placement.target.page(),
                    opened.request_deadline,
                    None,
                );
            }
        }
    }

    #[cfg(feature = "installed-resident-output")]
    pub(super) fn finish_recognition_feedback(&mut self) {
        let Some(opened) = &mut self.opened_output else {
            return;
        };
        if std::mem::take(&mut opened.reuse_progress) {
            // Even a skipped display must leave the next write on a fresh peer.
            self.pending_label = false;
            self.retire_capture_peer();
        }
    }

    fn check_opened_binding(
        &mut self,
        ledger: &crate::conversation::Ledger,
        binding: &crate::conversation::HistoricalPageAssociation,
        retained_root: Option<crate::storage::Uuid>,
    ) -> Result<Box<crate::conversation::HistoricalPageAssociation>> {
        use crate::conversation::HistoricalPageAssociationInspection::HistoricalCandidate;
        #[cfg(all(test, feature = "installed-resident-output"))]
        FULL_RENDER_INSPECTIONS.with(|count| count.set(count.get() + 1));
        let receipt = binding.receipt();
        match ledger.inspect_page_association(
            receipt.conversation,
            receipt.observed_document,
            receipt.observed_page,
        )? {
            HistoricalCandidate(current)
                if current.binding_revision() == binding.binding_revision()
                    && retained_root.is_none_or(|root| current.root_revision() == root) =>
            {
                Ok(current)
            }
            _ => {
                self.foreground_interrupted = true;
                anyhow::bail!("opened Buddy page binding changed")
            }
        }
    }

    #[cfg(feature = "installed-resident-output")]
    pub(super) fn opened_foreground_interrupted(&self) -> bool {
        self.opened_output.is_some() && self.foreground_interrupted && !self.canceled && !self.fatal
    }

    #[cfg(feature = "installed-resident-output")]
    pub(super) fn selected_foreground_interrupted(&self) -> bool {
        self.foreground_interrupted && !self.canceled && !self.fatal
    }

    #[cfg(feature = "installed-resident-output")]
    pub(super) fn show_reader_progress(
        &mut self,
        health: &mut ServiceHealth,
        marked_region: Option<[i32; 4]>,
    ) {
        if self.displayed_reader_question().is_none() {
            return;
        }
        if let Some(opened) = &self.opened_output {
            self.offer_reader_progress(
                health,
                opened.placement.target.page(),
                opened.request_deadline,
                marked_region,
            );
        }
    }

    #[cfg(feature = "installed-resident-output")]
    pub(super) fn offer_reader_progress(
        &mut self,
        health: &mut ServiceHealth,
        page: remarkable_open_sdk::PageKey,
        deadline: Instant,
        marked_region: Option<[i32; 4]>,
    ) {
        if self.canceled() || self.fatal || self.reconnect || self.pending_label {
            return;
        }
        // A region arrives only after answer dispatch. Share one progress
        // interval with the label before it or a Return listener owns the peer.
        let deadline = deadline.min(Instant::now() + super::indicator::CADENCE);
        if let Some(bounds) = marked_region {
            if self.editor.composer_busy() {
                return;
            }
            self.inspect_question_ink(health, page, bounds, deadline);
            if self.canceled() || self.fatal || self.reconnect || Instant::now() >= deadline {
                return;
            }
        }
        let (Some(session), Some(input)) = (&mut self.session, &mut self.input) else {
            return;
        };
        let Some(result) = session.show_pending(health, page, input, deadline) else {
            return;
        };
        match result {
            Ok(()) => {
                self.pending_label = true;
                log::debug!("Reader progress offered to the conversation editor");
            }
            Err(_) => {
                // A lost label has no document effect to reconcile.
                // Never use that peer for the actual answer.
                session.finish();
                self.reconnect = true;
                log::debug!("Reader progress unavailable");
            }
        }
    }

    #[cfg(feature = "installed-resident-output")]
    pub(super) fn clear_reader_progress(&mut self) {
        if std::mem::take(&mut self.pending_label) {
            // Disconnect also removes the visual. A slow response can outlive
            // the editor's idle socket, so re-admit the answer on a fresh peer.
            if let Some(session) = &mut self.session {
                session.finish();
            }
            self.reconnect = true;
        }
    }

    #[cfg(feature = "installed-resident-output")]
    pub(super) fn observe_saved_reader_prefix(&mut self) {
        // Movement ends foreground input, not read-only observation of a save
        // on the original page. Actual cancellation still ends the request.
        if self.canceled || self.fatal || self.input.is_none() {
            return;
        }
        let Some(opened) = &mut self.opened_output else {
            return;
        };
        let Some(prefix) = &mut opened.prefix else {
            return;
        };
        if !matches!(prefix.prewrite, Ok(None)) || opened.render_started {
            return;
        }
        let receipt = opened.association.receipt();
        prefix.prewrite = match prefix.watch.observe_original_prefix(&prefix.typed) {
            Ok(None) => Ok(None),
            Ok(Some(mut save))
                if save.observation.document == receipt.observed_document
                    && save.observation.page == receipt.observed_page
                    && save.observation.session == runtime_session(&opened.placement.runtime)
                    && !save.observation.visit.is_empty()
                    && save
                        .observation
                        .content_revision
                        .as_deref()
                        .is_some_and(crate::storage::valid_digest) =>
            {
                if !self.editor.enabled() || prefix.question.is_none() {
                    save.baseline = None;
                }
                Ok(Some(save))
            }
            _ => Err(()),
        };
    }

    #[cfg(feature = "installed-resident-output")]
    pub(in crate::workflow) fn observe_selected_prefix(
        &mut self,
        page: &mut super::selected_resident_reader::bound::FirstAnswerPage,
    ) {
        let Some(prefix) = &mut page.prefix else {
            return;
        };
        if prefix.question.is_none() || !matches!(prefix.prewrite, Ok(None)) {
            return;
        }
        if self.fatal || self.canceled {
            prefix.prewrite = Err(());
            return;
        }
        let Some(input) = &mut self.input else {
            prefix.prewrite = Err(());
            return;
        };
        let receipt = page.binding.receipt();
        // The final foreground read can consume the question's save event.
        // At handoff read its bound file once, without typing or waiting.
        let observed = if self.foreground_interrupted {
            prefix.output.watch.recheck_on_handoff();
            prefix.output.watch.observe_original_prefix(&prefix.typed)
        } else {
            prefix.output.watch.observe_current_prefix(&prefix.typed)
        };
        prefix.prewrite = match observed {
            Ok(None) => Ok(None),
            Ok(Some(mut save))
                if save.observation.document == receipt.observed_document
                    && save.observation.page == receipt.observed_page
                    && save.observation.session == receipt.source.session
                    && save.observation.capability_revision
                        == receipt.source.capability_revision
                    && !save.observation.visit.is_empty()
                    && save
                        .observation
                        .content_revision
                        .as_deref()
                        .is_some_and(crate::storage::valid_digest) =>
            {
                // A touch can retire the live listener without invalidating
                // the exact saved question. Losing the input device cannot.
                match input.poll() {
                    Ok(InputProgress::Quiet)
                        if !self.foreground_interrupted && self.editor.enabled() => {}
                    Ok(_) => save.baseline = None,
                    Err(_) => {
                        prefix.prewrite = Err(());
                        return;
                    }
                }
                Ok(Some(save))
            }
            _ => Err(()),
        };
    }

    #[cfg(feature = "installed-resident-output")]
    pub(super) fn retain_opened_answer(
        &mut self,
        attempt: &mut super::reader_attempt::Attempt,
        ledger: &crate::conversation::Ledger,
    ) -> Result<()> {
        // Read the draft before the final exact check. Otherwise a question
        // saved while retaining the answer could be mistaken for an empty draft.
        let mut input = None;
        if let Some(prefix) = self
            .opened_output
            .as_mut()
            .filter(|opened| !opened.render_started)
            .and_then(|opened| opened.prefix.as_mut())
            .filter(|prefix| prefix.question.is_some() && prefix.question == attempt.user.text)
        {
            if self.editor.enabled() {
                input = prefix.watch.question_input(&prefix.typed).ok().flatten();
            }
            // Confirmation or the draft read may have drained the save event.
            if matches!(prefix.prewrite, Ok(None)) {
                prefix.watch.recheck_on_handoff();
            }
        }
        self.observe_saved_reader_prefix();
        let opened = self
            .opened_output
            .as_mut()
            .context("opened conversation absent")?;
        let scene_sha256 = opened
            .prefix
            .as_ref()
            .filter(|shown| {
                match shown.question.as_deref() {
                    Some(text) => attempt.user.text.as_deref() == Some(text),
                    // Only an acknowledged first heading can stand in for a
                    // question we never started typing. An uncertain edit cannot.
                    None => !opened.render_started && shown.heading_only(),
                }
            })
            .and_then(DisplayedReaderPrefix::saved_revision);
        let root = attempt.retain_answer_for_page(ledger, &opened.association, scene_sha256)?;
        opened.answer_retained = true;

        // A draft can be saved with the question, or be live in the editor
        // before a save. Neither is evidence that the answer was displayed.
        let Some(prefix) = opened.prefix.as_mut().filter(|prefix| {
            !opened.render_started
                && prefix.question.is_some()
                && prefix.question == attempt.user.text
        }) else {
            return Ok(());
        };
        if let Some(input) = input {
            self.editor
                .resume_local_question(ledger, opened, root, input);
            return Ok(());
        }
        if prefix.saved_revision().is_some() {
            self.editor.check_retained_answer();
            return Ok(());
        }

        // Only an acknowledged question with no attempted answer can still
        // gain a save witness. A rejected readback stays rejected.
        if self.foreground_interrupted
            && !self.canceled
            && !self.fatal
            && matches!(prefix.prewrite, Ok(None))
        {
            let answer = attempt
                .assistant
                .as_ref()
                .context("Missing retained answer")?;
            let Ok(pending) =
                ledger.pending_reader_question(answer, &attempt.user, &opened.association, root)
            else {
                log::warn!("Could not verify the retained answer for a late question save");
                return Ok(());
            };
            let receipt = opened.association.receipt();
            let mut prefix = opened.prefix.take().context("Question watch missing")?;
            prefix.watch.recheck_on_handoff();
            self.late_question = Some(Box::new(LateQuestionSave {
                pending,
                watch: prefix.watch,
                expected: prefix.typed,
                document: receipt.observed_document,
                page: receipt.observed_page,
                session: runtime_session(&opened.placement.runtime),
                profile: runtime_fingerprint(&opened.placement.runtime.profile_sha256),
            }));
            log::info!("Watching for the original question save after leaving");
        }
        Ok(())
    }

    #[cfg(feature = "installed-resident-output")]
    pub(super) fn opened_render_started(&self) -> bool {
        self.opened_output
            .as_ref()
            .is_some_and(|output| output.render_started)
    }

    #[cfg(feature = "installed-resident-output")]
    pub(super) fn displayed_reader_question(&self) -> Option<&str> {
        self.opened_output
            .as_ref()?
            .prefix
            .as_ref()?
            .question
            .as_deref()
    }

    #[cfg(feature = "installed-resident-output")]
    fn confirm_displayed_prefix(
        &mut self,
        health: &mut ServiceHealth,
        end: Instant,
        wait: bool,
    ) -> Result<bool> {
        let opened = self
            .opened_output
            .as_mut()
            .context("Reader page is no longer open")?;
        let mut shown = opened
            .prefix
            .take()
            .context("Reader prefix was not submitted")?;
        // render_answer already caps normal writes at the request deadline.
        // A final notice can confirm a pending save within its own write window.
        let confirmed = if wait {
            shown
                .watch
                .confirm_question(&shown.typed, end, &mut || {
                    admitted_progress(end, || self.progress(health))
                })
                .map(|()| true)
        } else {
            admitted_progress(end, || self.progress(health))
                .and_then(|()| shown.watch.check_prefix(&shown.typed))
        };
        if let Err(error) = &confirmed {
            use super::resident_output::development::saved_reader::InexactSave;
            // The write guard also closes on readback failures. Do not infer
            // a page turn from it or include document text in the journal.
            let reason = if error.is::<InexactSave>() {
                "saved content differs"
            } else if error.is::<super::resident_request::DeadlineExpired>() {
                "deadline expired"
            } else if error.is::<ForegroundInterrupted>() {
                "foreground interrupted"
            } else {
                "readback or progress check failed"
            };
            let stage = if shown.question.is_some() {
                "question"
            } else {
                "heading"
            };
            log::warn!("Reader {stage} save unconfirmed: {reason}");
            self.foreground_interrupted = true;
        }
        self.opened_output.as_mut().unwrap().prefix = Some(shown);
        confirmed.context("Buddy could not confirm the submitted text on the open page")
    }

    #[cfg(feature = "installed-resident-output")]
    pub(super) fn opened_page_is_new(&self) -> bool {
        self.opened_output
            .as_ref()
            .is_some_and(|output| output.initial_display)
    }

    #[cfg(feature = "installed-resident-output")]
    pub(super) fn output_editor_available(
        &self,
        backend: &dyn super::resident_output::ResidentOutputBackend,
    ) -> bool {
        self.opened_output.as_ref().is_some_and(|page| {
            self.installed_output_selected()
                && page.association.receipt().source.evidence_procedure
                    == super::resident_output::development::UNIFIED_BINDING_PROCEDURE
                && backend.supports_reader_insertion(&page.placement.runtime)
        })
    }

    #[cfg(feature = "installed-resident-output")]
    pub(super) fn opened_association(
        &self,
    ) -> Option<&crate::conversation::HistoricalPageAssociation> {
        self.opened_output
            .as_ref()
            .map(|output| &output.association)
    }

    #[cfg(feature = "installed-resident-output")]
    fn current_source_order(&self) -> Result<ReaderFacts> {
        let source = self
            .captured_source
            .as_ref()
            .context("Resident source absent")?;
        if let Some(opened) = &self.opened_output {
            return ReaderFacts::new(source.page(), opened.placement.target.order().to_vec())
                .map_err(|error| anyhow::anyhow!("opened document order: {error:?}"));
        }
        Ok(source.clone())
    }

    #[cfg(feature = "installed-resident-output")]
    pub(super) fn opened_source_order(&self) -> Result<Option<ReaderFacts>> {
        self.opened_output
            .as_ref()
            .map(|_| self.current_source_order())
            .transpose()
    }

    #[allow(clippy::too_many_arguments)]
    fn place_output(
        &mut self,
        health: &mut ServiceHealth,
        backend: &mut dyn super::resident_output::ResidentOutputBackend,
        ledger: &crate::conversation::Ledger,
        conversation: crate::storage::Uuid,
        purpose: OutputPurpose<'_>,
        association: Option<&crate::conversation::HistoricalPageAssociation>,
        before_effect: &mut dyn FnMut() -> Result<()>,
        end: Instant,
    ) -> Result<std::result::Result<PlacedOutput, super::resident_output::ResidentOutputOutcome>>
    {
        use super::resident_output::{
            exact, PageUse, ResidentOutputOutcome as Outcome, ResidentOutputText,
        };
        use remarkable_open_sdk::{native_adapter::InsertAfter, PageKey};
        self.check_output_selection(end)?;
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
        #[cfg(feature = "installed-resident-output")]
        if association.is_some_and(|binding| !matches_runtime(binding, &runtime)) {
            ensure!(
                self.installed_output_selected()
                    && matches!(
                        purpose,
                        OutputPurpose::Open {
                            recover_confirmed: true,
                            ..
                        }
                    ),
                "upgraded binding requires the installed Reader opening"
            );
        }
        backend.admit(&runtime, association, end)?;
        #[cfg(feature = "development-resident-bootstrap")]
        if let Some(keyboard) = backend.owned_keyboard()? {
            self.input
                .as_mut()
                .context("resident output guard absent")?
                .bind_owned_keyboard(&keyboard)?;
        }

        #[cfg(feature = "installed-resident-output")]
        let opening = matches!(purpose, OutputPurpose::Open { .. });
        #[cfg(not(feature = "installed-resident-output"))]
        let opening = false;
        #[cfg(feature = "installed-resident-output")]
        let recover_confirmed = matches!(
            purpose,
            OutputPurpose::Open {
                recover_confirmed: true,
                ..
            }
        );
        #[cfg(not(feature = "installed-resident-output"))]
        let recover_confirmed = false;
        // The profile's append capability is fixed for this placement. Check
        // the profile again just before committing to an insertion below.
        #[cfg(feature = "installed-resident-output")]
        let stock_append_only =
            (recover_confirmed || association.is_none()) && backend.requires_stock_append()?;
        // CaptureSource already bracketed the pixels with the exact source and
        // order. Plan on that same connection. The ledger only returns a
        // binding for this page or its immediate successor. Keep the current
        // page check, but let output_navigate check the source just before a
        // stock swipe to the successor. InsertAfter checks it inside Qt.
        #[cfg(feature = "installed-resident-output")]
        let plan_from_capture = recover_confirmed
            && !self.reconnect
            && association.is_none_or(|binding| {
                binding.receipt().observed_page.as_bytes() != original.page().page.as_bytes()
            })
            && self.installed_output_selected()
            && self
                .session
                .as_ref()
                .is_some_and(|s| s.supports_editor_order())
            && !stock_append_only
            && (original.order().last() == Some(&original.page().page)
                || backend.uses_stock_notebook_navigation()?);
        #[cfg(not(feature = "installed-resident-output"))]
        let plan_from_capture = false;
        if self.reconnect {
            self.reconnect_for_observation(health, end)?;
        }
        if plan_from_capture {
            admitted_progress(end, || self.progress(health))?;
        } else {
            exact(&self.output_observe(health, end)?, &original)?;
        }
        let reader_boot = (opening
            || matches!(
                purpose,
                OutputPurpose::Render(
                    ResidentOutputText::Reader { .. } | ResidentOutputText::ReaderQuestion { .. }
                )
            ))
        .then_some(runtime.boot);
        // Use one validated journal for the placement decision and any earlier
        // acknowledged insertions. A new reservation still reads under lock.
        let attempts = super::resident_client::attempts(ledger.store())?;
        let fence = inspect_output_insertion(
            ledger,
            &attempts,
            &original,
            conversation,
            reader_boot,
            #[cfg(feature = "installed-resident-output")]
            recover_confirmed.then_some(ReaderOpening {
                runtime: &runtime,
                backend: &*backend,
                binding: association,
            }),
        )?;
        #[cfg(feature = "installed-resident-output")]
        let mut confirmed_neighbor = None;
        let recovering = match fence {
            Some(InsertionFence::Blocked(target)) => {
                log::info!(
                    "Resident output requires reconciliation for historical insertion {target}"
                );
                return Ok(Err(Outcome::Unresolved));
            }
            #[cfg(feature = "installed-resident-output")]
            Some(InsertionFence::Recover(attempt)) => Some(attempt),
            #[cfg(feature = "installed-resident-output")]
            Some(InsertionFence::ConfirmedNeighbor(target)) => {
                confirmed_neighbor = Some(target);
                None
            }
            None => None,
        };
        #[cfg(not(feature = "installed-resident-output"))]
        let _: Option<()> = recovering;
        #[cfg(feature = "installed-resident-output")]
        let (conversation, after_deleted) = if recovering.is_none()
            && recover_confirmed
            && association.is_none()
            && (!stock_append_only || original.order().last() == Some(&original.page().page))
        {
            fresh_opening_conversation(
                ledger,
                backend,
                &attempts,
                &original,
                conversation,
                &mut || admitted_progress(end, || self.progress(health)),
            )?
        } else {
            (conversation, None)
        };
        drop(attempts);
        #[cfg(feature = "installed-resident-output")]
        let conversation = if let Some(attempt) = &recovering {
            attempt.conversation
        } else {
            use crate::storage::Namespace;
            if opening
                && association.is_none()
                && ledger
                    .expected(Namespace::Conversation, conversation)?
                    .0
                    .is_empty()
            {
                let created_ms = std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)?
                    .as_millis()
                    .try_into()?;
                ledger.create(conversation, crate::storage::Uuid::new_v4(), created_ms)?;
            }
            conversation
        };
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
        // A captured Reader checks the exact binding in the neighbor lookup
        // immediately before navigating. Current-page reuse needs no page turn.
        if !recover_confirmed && !association_current()? {
            return Ok(Err(Outcome::Unresolved));
        }
        let blank_start_source = self.blank_start_requested();
        let (current, _) = {
            let captured;
            let source_capture = match purpose {
                #[cfg(feature = "installed-resident-output")]
                OutputPurpose::Open { retained, .. } => retained,
                OutputPurpose::Render(_) => {
                    captured = self.output_capture(health, &original, end)?;
                    &captured
                }
            };
            self.output_role(
                health,
                backend,
                ledger,
                conversation,
                &original,
                blank_start_source,
                matches!(
                    purpose,
                    OutputPurpose::Render(ResidentOutputText::WriterSourceDraft(_))
                ),
                Some(source_capture),
                end,
            )?
        };
        #[cfg(feature = "installed-resident-output")]
        if let Some(attempt) = recovering {
            if current != PageUse::ConfirmedNonBuddy {
                return Ok(Err(Outcome::Unresolved));
            }
            let insertion = attempt
                .possible_insertion()
                .context("missing acknowledged insertion")?;
            let expected = ReaderFacts::new(
                PageKey {
                    document: original.page().document,
                    page: insertion.target,
                },
                original.order().to_vec(),
            )
            .map_err(|error| anyhow::anyhow!("recovered target facts: {error:?}"))?;
            let observed = self.output_navigate(
                health,
                backend,
                PageTurn::Next(&original),
                end,
                before_effect,
            )?;
            exact(&observed, &expected)?;
            let capture = self.output_capture(health, &expected, end)?;
            let binding = backend.bind_recovered_opened_page(
                ledger,
                &attempt,
                &expected,
                capture.png(),
                &mut || exact(&self.output_observe(health, end)?, &expected),
            );
            if let Err(error) = binding {
                if error.is::<crate::device::native_text::PageContainsContent>() {
                    self.return_from_neighbor(
                        health,
                        backend,
                        &expected,
                        &original,
                        end,
                        before_effect,
                    )?;
                }
                return Err(error);
            }
            return Ok(Ok(PlacedOutput {
                target: expected,
                runtime,
                newly_created: false,
                conversation,
                recovered: true,
                stock_append: None,
                selected_neighbor: None,
            }));
        }
        let mut newly_created = false;
        #[cfg(feature = "installed-resident-output")]
        let mut selected_neighbor = None;
        let target = if current == PageUse::RelevantBuddy {
            if plan_from_capture {
                // Current-page reuse involves neither an insertion nor a swipe.
                exact(&self.output_observe(health, end)?, &original)?;
            }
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
            let neighbor = original
                .order()
                .get(source_index + 1)
                .map(|&page| {
                    ReaderFacts::new(
                        PageKey {
                            document: original.page().document,
                            page,
                        },
                        original.order().to_vec(),
                    )
                })
                .transpose()
                .map_err(|error| anyhow::anyhow!("target facts: {error:?}"))?;
            #[cfg(feature = "installed-resident-output")]
            let neighbor = match neighbor {
                // Only the exact, fully inspected insertion can skip a second
                // history read. Selection still requires a fresh inspection.
                Some(next)
                    if confirmed_neighbor == Some(next.page().page)
                        && matches!(purpose, OutputPurpose::Open { index_unchanged, .. }
                        if index_unchanged()?) =>
                {
                    #[cfg(test)]
                    REUSED_OPENING_LOOKUPS.with(|count| count.set(count.get() + 1));
                    Some(next)
                }
                // Fresh placement can identify an ordinary neighbor even when
                // this request cannot recover a prior Reader insertion.
                Some(next) if recover_confirmed || association.is_none() => {
                    use crate::conversation::{
                        HistoricalPageAssociationInspection::{HistoricalCandidate, Unresolved},
                        HistoricalPageAssociationUnresolved::BindingMissing,
                    };
                    use crate::storage::Uuid as StoredUuid;

                    // Only a native insertion can preserve a page between two
                    // originals. A known ordinary neighbor need never be displayed.
                    match ledger.inspect_page_association(
                        conversation,
                        StoredUuid::from_bytes(*original.page().document.as_bytes()),
                        StoredUuid::from_bytes(*next.page().page.as_bytes()),
                    )? {
                        HistoricalCandidate(current)
                            if association.is_none_or(|expected| {
                                expected.binding_revision() == current.binding_revision()
                            }) =>
                        {
                            Some(next)
                        }
                        Unresolved(BindingMissing) if association.is_none() => {
                            if stock_append_only {
                                return Ok(Err(Outcome::Unavailable));
                            }
                            if backend.saved_neighbor_is_ordinary(&next)? {
                                None
                            } else {
                                Some(next)
                            }
                        }
                        _ => return Ok(Err(Outcome::Unresolved)),
                    }
                }
                other => other,
            };
            let mut reuse = None;
            if let Some(expected) = neighbor {
                let observed = self.output_navigate(
                    health,
                    backend,
                    PageTurn::Next(&original),
                    end,
                    before_effect,
                )?;
                exact(&observed, &expected)?;
                // The installed opening already checked this binding revision.
                // Classify it again against the live selection after navigation.
                let bound = opening
                    && association.is_some_and(|binding| {
                        binding.receipt().observed_page.as_bytes()
                            == expected.page().page.as_bytes()
                    });
                let (role, _binding) = {
                    let capture = if bound {
                        None
                    } else {
                        Some(self.output_capture(health, &expected, end)?)
                    };
                    self.output_role(
                        health,
                        backend,
                        ledger,
                        conversation,
                        &expected,
                        false,
                        false,
                        capture.as_ref(),
                        end,
                    )?
                };
                if role == PageUse::RelevantBuddy {
                    #[cfg(feature = "installed-resident-output")]
                    if bound {
                        selected_neighbor = _binding;
                    }
                    reuse = Some(expected);
                } else {
                    self.return_from_neighbor(
                        health,
                        backend,
                        &expected,
                        &original,
                        end,
                        before_effect,
                    )?;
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
                if match purpose {
                    #[cfg(feature = "installed-resident-output")]
                    OutputPurpose::Open { .. } => false,
                    OutputPurpose::Render(text) => !backend.supports_page_text(text, true)?,
                } {
                    return Ok(Err(Outcome::Unavailable));
                }
                #[cfg(feature = "installed-resident-output")]
                let stock = backend.requires_stock_append()?;
                #[cfg(feature = "installed-resident-output")]
                let installed_editor = !stock
                    && self.installed_output_selected()
                    && self
                        .session
                        .as_ref()
                        .is_some_and(|session| session.supports_editor_order());
                #[cfg(not(feature = "installed-resident-output"))]
                let installed_editor = false;
                ensure!(
                    original.order().len() <= native_insertion_page_limit(installed_editor),
                    "native insertion order bound"
                );
                // The installed editor checks the current document, source and
                // full order inside InsertAfter, before invoking Qt. Keep the
                // post-insert Observe because creation does not prove selection.
                if !installed_editor || !opening {
                    let observed = self.output_observe(health, end)?;
                    exact(&observed, &original)?;
                }
                #[cfg(feature = "installed-resident-output")]
                if stock {
                    // Stock append is only for a captured Reader question on the final
                    // page. An uncertain result never falls back to resident insertion.
                    if !recover_confirmed || original.order().last() != Some(&original.page().page)
                    {
                        return Ok(Err(Outcome::Unavailable));
                    }
                    before_effect()?;
                    let (expected, operation) = self.append_stock_page(
                        health,
                        backend,
                        StockAppendSource {
                            facts: &original,
                            after_deleted,
                            operation: None,
                        },
                        &ledger.store().paths.data,
                        &runtime,
                        end,
                    )?;
                    return Ok(Ok(PlacedOutput {
                        target: expected,
                        runtime,
                        newly_created: true,
                        conversation,
                        recovered: false,
                        stock_append: Some(operation),
                        selected_neighbor: None,
                    }));
                }
                let target = Uuid::parse(&uuid::Uuid::new_v4().to_string()).expect("OS UUID");
                let insertion = InsertAfter {
                    source: original.clone(),
                    target,
                };
                #[cfg(feature = "installed-resident-output")]
                if let Some(prior) = after_deleted {
                    ensure!(
                        backend.confirms_notebook_page_deleted(&original, prior)?,
                        "prior Buddy page deletion changed"
                    );
                }
                let Some(expected) = self.insert_and_open(
                    health,
                    backend,
                    conversation,
                    operation(),
                    insertion,
                    end,
                    before_effect,
                )?
                else {
                    return Ok(Err(Outcome::InsertionRefused));
                };
                newly_created = true;
                expected
            }
        };
        if let Some(expected) = association {
            // Open checks the revision in the post-selection snapshot.
            // Direct rendering still has to check it here before writing.
            if expected.receipt().observed_page.as_bytes() != target.page().page.as_bytes()
                || (!opening && !association_current()?)
            {
                return Ok(Err(Outcome::Unresolved));
            }
        }
        Ok(Ok(PlacedOutput {
            target,
            runtime,
            newly_created,
            #[cfg(feature = "installed-resident-output")]
            conversation,
            #[cfg(feature = "installed-resident-output")]
            recovered: false,
            #[cfg(feature = "installed-resident-output")]
            stock_append: None,
            #[cfg(feature = "installed-resident-output")]
            selected_neighbor,
        }))
    }

    #[cfg(feature = "installed-resident-output")]
    pub(super) fn render_selected_first_answer(
        &mut self,
        health: &mut ServiceHealth,
        mut page: super::selected_resident_reader::bound::FirstAnswerPage,
        text: super::resident_output::ResidentOutputText<'_>,
        end: Instant,
        start: &mut dyn FnMut(&SelectedFirstOutputTarget) -> Result<Option<SelectedSave>>,
    ) -> Result<()> {
        self.render_selected_first_output(health, &mut page, text, end, start)
    }

    #[cfg(feature = "installed-resident-output")]
    pub(super) fn render_selected_first_writer(
        &mut self,
        health: &mut ServiceHealth,
        mut page: super::selected_resident_reader::bound::FirstAnswerPage,
        text: &str,
        writer: Option<(
            &crate::conversation::SelectedAdmission,
            super::selected_resident_reader::bound::WriterBoundary,
        )>,
        end: Instant,
        start: &mut dyn FnMut(&SelectedFirstOutputTarget) -> Result<()>,
    ) -> Result<()> {
        self.render_selected_first_output_with_writer(
            health,
            &mut page,
            super::resident_output::ResidentOutputText::WriterSourceDraft(text),
            end,
            &mut |target| start(target).map(|()| None),
            writer,
        )
    }

    #[cfg(feature = "installed-resident-output")]
    pub(super) fn render_selected_first_output(
        &mut self,
        health: &mut ServiceHealth,
        page: &mut super::selected_resident_reader::bound::FirstAnswerPage,
        text: super::resident_output::ResidentOutputText<'_>,
        end: Instant,
        start: &mut dyn FnMut(&SelectedFirstOutputTarget) -> Result<Option<SelectedSave>>,
    ) -> Result<()> {
        self.render_selected_first_output_with_writer(health, page, text, end, start, None)
    }

    #[cfg(feature = "installed-resident-output")]
    fn render_selected_first_output_with_writer(
        &mut self,
        health: &mut ServiceHealth,
        page: &mut super::selected_resident_reader::bound::FirstAnswerPage,
        text: super::resident_output::ResidentOutputText<'_>,
        end: Instant,
        start: &mut dyn FnMut(&SelectedFirstOutputTarget) -> Result<Option<SelectedSave>>,
        writer: Option<(
            &crate::conversation::SelectedAdmission,
            super::selected_resident_reader::bound::WriterBoundary,
        )>,
    ) -> Result<()> {
        use super::resident_output::{exact, format_answer_after_question, ResidentOutputText};

        let super::selected_resident_reader::bound::FirstAnswerPage {
            target,
            binding,
            backend,
            reused,
            prefix,
        } = page;
        let target = target.clone();
        let receipt = binding.receipt();
        let captured = self
            .captured_source
            .as_ref()
            .context("selected source no longer captured")?;
        ensure!(
            self.installed_output_selected()
                && captured.page().document == target.page().document
                && receipt.source.page.as_bytes() == captured.page().page.as_bytes()
                && receipt.observed_page.as_bytes() == target.page().page.as_bytes()
                && receipt.matches_resident_placement(
                    receipt.source.page,
                    target
                        .order()
                        .iter()
                        .map(|id| crate::storage::Uuid::from_bytes(*id.as_bytes()))
                ),
            "selected output differs from its captured opening"
        );
        self.check_output_selection(end)?;
        self.reconnect_for_observation(health, end)?;
        let runtime = self
            .session
            .as_ref()
            .context("selected output session absent")?
            .identity();
        ensure!(
            runtime_session(&runtime) == receipt.source.session
                && runtime_fingerprint(&runtime.profile_sha256)
                    == receipt.source.capability_revision,
            "selected output runtime changed"
        );
        let observed = self.output_observe(health, end)?;
        self.foreground_interrupted |= observed != target;
        exact(&observed, &target)?;
        let heading =
            prefix.is_none() && reused.is_none() && matches!(text, ResidentOutputText::Plain(""));
        let blank_heading = self.blank_start_requested() && heading;
        let opening_heading = heading && !blank_heading;
        let first_answer = matches!(text, ResidentOutputText::Reader { .. });
        let staged_question = match text {
            ResidentOutputText::ReaderQuestion { question, .. } => Some(question),
            _ => None,
        };
        let after_heading = prefix
            .as_ref()
            .is_some_and(|shown| shown.question.is_none());
        ensure!(
            staged_question.is_none() || prefix.is_none() || after_heading,
            "selected Reader already showed its question"
        );
        let answer_tail;
        let mut reuse_claim = None;
        // Keep the question watcher available until the first write is claimed.
        // A draft can reach the page during the last readback or focus check.
        let mut unprefixed = None;
        let heading_edit;
        let (output, previous, tail) = if after_heading {
            let staged = prefix.as_mut().unwrap();
            // A slow first save must never hold up the answer request. The
            // final render can still append the entire exchange to the title.
            if staged_question.is_some() {
                match staged.output.watch.check_prefix(&staged.typed) {
                    Ok(true) => {}
                    Ok(false) => return Ok(()),
                    Err(error) => {
                        self.foreground_interrupted = true;
                        return Err(error);
                    }
                }
            } else {
                staged
                    .output
                    .watch
                    .confirm_question(&staged.typed, end, &mut || {
                        admitted_progress(end, || self.progress(health))
                    })?;
            }
            // Keep the heading's watch and claim. The editor advances its
            // exact prefix after a question, so notices also use that boundary.
            heading_edit = staged.heading_edit(text);
            if heading_edit.is_some() {
                if let Some(editor) = staged.first_editor.take() {
                    staged.output.renderer = editor;
                }
            }
            (
                &mut staged.output,
                Some(staged.typed.as_str()),
                heading_edit.as_deref(),
            )
        } else if let Some(staged) = prefix.as_mut() {
            let tail = match text {
                ResidentOutputText::Reader {
                    question, answer, ..
                } => {
                    ensure!(
                        Some(question) == staged.question.as_deref(),
                        "selected Reader question changed"
                    );
                    answer_tail = format_answer_after_question(answer);
                    answer_tail.as_str()
                }
                ResidentOutputText::Plain(tail) => tail,
                _ => anyhow::bail!("selected Reader tail changed"),
            };
            // Only switch a fresh page to editor output for a fitting reply.
            // A provider failure or saved-answer notice keeps its original writer.
            let use_editor = first_answer && staged.use_first_editor(tail);
            let output = &mut staged.output;
            if use_editor {
                output.renderer = staged.first_editor.take().context("Reader editor absent")?;
            }
            let mut progress = || admitted_progress(end, || self.progress(health));
            if let Some(claim) = &staged.reused {
                let saved =
                    match output
                        .watch
                        .confirm_saved_prefix(&staged.typed, end, &mut progress)?
                    {
                        Some(saved) => saved.observation,
                        None => output
                            .watch
                            .observe(&staged.typed)?
                            .context("Missing shared question save")?,
                    };
                reuse_claim = Some(claim.after_saved_question(saved)?);
            } else {
                output
                    .watch
                    .confirm_question(&staged.typed, end, &mut progress)?;
            }
            let observed = self.output_observe(health, end)?;
            self.foreground_interrupted |= observed != target;
            exact(&observed, &target)?;
            (output, Some(staged.typed.as_str()), Some(tail))
        } else if let Some(prepared) = reused.take() {
            let insertion = match text {
                ResidentOutputText::ReaderQuestion { .. }
                | ResidentOutputText::WriterSourceDraft(_) => None,
                ResidentOutputText::Plain(notice) if !notice.is_empty() => Some(notice),
                _ => anyhow::bail!("Expected a handwritten question, draft or clarification"),
            };
            reuse_claim = Some(prepared.admission);
            (unprefixed.insert(prepared.output), None, insertion)
        } else {
            let Some(output) =
                backend.prepare_selected_first_answer(&runtime, &target, receipt, text)?
            else {
                return Ok(());
            };
            (unprefixed.insert(output), None, None)
        };
        if heading {
            // Consume before any key can land, even if its acknowledgment is lost.
            self.unstarted_shared_heading = None;
        }
        let fresh = SelectedFirstOutputTarget {
            conversation: receipt.conversation,
            source: receipt.source.clone(),
        };
        let admission = reuse_claim.as_ref().unwrap_or(&fresh);
        let mut pending = None;
        let mut before_input = || {
            if pending.is_none() {
                if let Some(previous) = previous {
                    ensure!(
                        output.watch.check_prefix(previous)?,
                        "selected Reader prefix changed"
                    );
                }
                if reuse_claim.is_some() && previous.is_none() {
                    output
                        .watch
                        .verify_prewrite()
                        .map_err(|_| super::resident_output::ReaderTextUnavailable)?;
                }
                let save = start(admission)?;
                if reuse_claim.is_some() && previous.is_none() && tail.is_some() {
                    ensure!(
                        matches!(save, Some(SelectedSave::Notice { .. })),
                        "Unstaged shared text requires a saved Reader notice"
                    );
                }
                pending = Some(save);
            }
            Ok(())
        };
        let mut lease = DevelopmentTargetLease {
            owner: self,
            health,
            target: target.clone(),
            runtime,
            end,
            steps: 0,
            before_input: Some(&mut before_input),
            observe_after_first_claim: true,
            selected_target: true,
            opening_heading,
            cursor: StockCursor::Body,
            reply_save: if blank_heading || first_answer {
                ReplySavePhase::Typing
            } else {
                ReplySavePhase::Inactive
            },
        };
        let expected = if let Some(tail) = tail {
            match output.renderer.render_reader_tail(tail, &mut lease) {
                Err(error)
                    if staged_question.is_some()
                        && error.is::<super::resident_output::ReaderTextUnavailable>() =>
                {
                    // The editor refused the question. Keep the binding for
                    // history, but never try an answer-only edit or retype.
                    lease.owner.foreground_interrupted = true;
                    return Err(error);
                }
                result => result?,
            }
        } else if after_heading {
            output.renderer.render_after_heading(text, &mut lease)?
        } else {
            output.renderer.render_output(text, &mut lease)?
        }
        .context("selected Reader output had no exact text")?;
        let released = matches!(lease.reply_save, ReplySavePhase::Released);
        if !released {
            lease.current()?;
        }
        let render_session = runtime_session(&lease.runtime);
        let render_profile = runtime_fingerprint(&lease.runtime.profile_sha256);
        let new_prefix = (opening_heading || staged_question.is_some())
            && reuse_claim.is_none()
            && backend.supports_reader_insertion(&lease.runtime);
        drop(lease);
        let pending = pending.context("selected Reader output lacked admission")?;
        let (mut output, expected) = match prefix.take() {
            Some(staged) => (staged.output, staged.typed + &expected),
            None => (
                unprefixed.context("selected Reader renderer absent")?,
                expected,
            ),
        };
        // A reused page already has its two-sided editor boundary. For a
        // first heading or question keep its watch and require an empty suffix.
        let first_editor = if new_prefix && output.renderer.editor_tail_fits("").is_none() {
            super::resident_output::development::first_page_editor(
                receipt,
                target.page(),
                &expected,
            )
        } else {
            None
        };
        if opening_heading || staged_question.is_some() {
            ensure!(
                pending.is_none(),
                "prefix acquired answer delivery authority"
            );
            *prefix = Some(SelectedReaderPrefix {
                reused: reuse_claim,
                first_editor,
                question: staged_question.map(str::to_owned),
                typed: expected,
                output,
                prewrite: Ok(None),
            });
            return Ok(());
        }
        if matches!(text, ResidentOutputText::WriterSourceDraft(_)) {
            use super::orchestrator::stock_reader::StockTypedBaseline;

            ensure!(
                pending.is_none(),
                "Writer draft acquired Reader delivery authority"
            );
            let mut progress = || admitted_progress(end, || self.progress(health));
            // A later handwritten request needs the verified input boundary
            // even without a typing shortcut. arm_selected checks it separately.
            let saved = if writer.is_some() {
                output
                    .watch
                    .confirm_writer_draft(&expected, end, &mut progress)?
            } else {
                output
                    .watch
                    .confirm_question(&expected, end, &mut progress)?;
                None
            };
            let observed = self.output_observe(health, end)?;
            self.foreground_interrupted |= observed != target;
            exact(&observed, &target)?;
            if let (Some((reader, result)), Some(save)) = (writer, saved) {
                let observation = save.observation;
                ensure!(
                    observation.document == receipt.observed_document
                        && observation.page == receipt.observed_page
                        && observation.session == render_session
                        && observation.capability_revision == render_profile
                        && !observation.visit.is_empty()
                        && observation
                            .content_revision
                            .as_deref()
                            .is_some_and(crate::storage::valid_digest),
                    "Writer save differs from its render visit"
                );
                if let Some(page) = save.baseline {
                    let armed = StockTypedBaseline::remember_shared_writer_result(
                        reader,
                        observation,
                        binding,
                        result.root,
                        page,
                        result.display,
                    )?;
                    self.editor.arm_selected(receipt.conversation, Some(armed));
                }
            }
            return Ok(());
        }
        // A saved heading or notice can arm Submit without completing an answer.
        if let Some(pending) = pending {
            ensure!(
                !matches!(pending, SelectedSave::Answer(_)) || (first_answer && released),
                "Shared answer did not finish releasing its keys"
            );
            self.reader_save = Some(ReaderSave {
                watch: output.watch,
                released_page: released.then_some(target.page()),
                expected,
                binding_revision: binding.binding_revision(),
                render_session,
                render_profile,
                pending: Some(ReaderSavePending::Selected(pending)),
                input: None,
            });
        }
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn render_answer<'a>(
        &mut self,
        health: &mut ServiceHealth,
        backend: &mut dyn super::resident_output::ResidentOutputBackend,
        ledger: &crate::conversation::Ledger,
        conversation: crate::storage::Uuid,
        reply: impl Into<ResidentReply<'a>>,
        association: Option<&crate::conversation::HistoricalPageAssociation>,
        before_effect: &mut dyn FnMut() -> Result<()>,
    ) -> Result<super::resident_output::ResidentOutputOutcome> {
        use super::resident_output::{exact, ResidentOutputOutcome as Outcome, ResidentOutputText};
        let placement_started = Instant::now();
        let end = placement_started + Duration::from_secs(90);
        #[cfg(feature = "installed-resident-output")]
        let opened = self
            .opened_output
            .as_ref()
            .map(|opened| (opened.placement.clone(), opened.association.clone()));
        #[cfg(not(feature = "installed-resident-output"))]
        let opened: Option<(PlacedOutput, crate::conversation::HistoricalPageAssociation)> = None;
        let already_open = opened.is_some();
        let reply = reply.into();
        #[cfg(feature = "installed-resident-output")]
        let failure_notice = matches!(&reply, ResidentReply::FailureNotice { .. });
        #[cfg(feature = "installed-resident-output")]
        let heading_index = match &reply {
            ResidentReply::FreshHeading(current) => Some(*current),
            _ => None,
        };
        #[cfg(feature = "installed-resident-output")]
        let writer_draft = match &reply {
            ResidentReply::Retained { draft, .. } => *draft,
            _ => None,
        };
        let (text, retained_root): (_, Option<crate::storage::Uuid>) = match reply {
            ResidentReply::Text(text) => (text, None),
            #[cfg(feature = "installed-resident-output")]
            ResidentReply::FreshHeading(_) => (ResidentOutputText::Plain(""), None),
            #[cfg(feature = "installed-resident-output")]
            ResidentReply::FailureNotice { body, root } => {
                ensure!(
                    already_open && !body.is_empty(),
                    "Missing failure notice or page"
                );
                (ResidentOutputText::Plain(body), Some(root))
            }
            #[cfg(feature = "installed-resident-output")]
            ResidentReply::Retained { text, root, .. } => {
                ensure!(
                    already_open && !text.is_empty(),
                    "A retained result needs an open page"
                );
                (text, Some(root))
            }
        };
        let bound_answer = already_open && matches!(text, ResidentOutputText::Reader { .. });
        let bound_reply = bound_answer || retained_root.is_some();
        let showing_question =
            already_open && matches!(text, ResidentOutputText::ReaderQuestion { .. });
        let bound_input = showing_question || bound_reply;
        #[cfg(feature = "installed-resident-output")]
        let question_on_page = self.displayed_reader_question();
        #[cfg(not(feature = "installed-resident-output"))]
        let question_on_page: Option<&str> = None;
        #[cfg(feature = "installed-resident-output")]
        let append = self
            .opened_output
            .as_ref()
            .is_some_and(|opened| opened.prefix.is_some());
        #[cfg(not(feature = "installed-resident-output"))]
        let append = false;
        let showing_title = already_open && !append && text.is_empty();
        #[cfg(feature = "installed-resident-output")]
        let reopened = opened
            .as_ref()
            .is_some_and(|(placement, binding)| !matches_runtime(binding, &placement.runtime));
        #[cfg(feature = "installed-resident-output")]
        ensure!(
            !reopened || bound_input || (showing_title && self.opened_page_is_new()),
            "upgraded page requires a Reader exchange"
        );
        // A stored failure is final. Give it the same bounded page write as
        // a notice with no prefix, even if the model used its whole budget.
        // Do not renew the request or allow a late answer through.
        #[cfg(feature = "installed-resident-output")]
        let end = if showing_title || showing_question || (append && !failure_notice) {
            end.min(
                self.opened_output
                    .as_ref()
                    .context("Reader page is no longer open")?
                    .request_deadline,
            )
        } else {
            end
        };
        before(end)?;
        let reply;
        let output = match (question_on_page, text) {
            (
                Some(shown),
                ResidentOutputText::Reader {
                    question, answer, ..
                },
            ) => {
                ensure!(
                    question == shown,
                    "Reader reply belongs to another question"
                );
                reply = super::resident_output::format_answer_after_question(answer);
                ResidentOutputText::Plain(&reply)
            }
            (Some(_), ResidentOutputText::Plain(_)) | (None, _) => text,
            (Some(_), _) => anyhow::bail!("Buddy already displayed a question for this request"),
        };
        let mut verified_binding = None;
        #[cfg(feature = "installed-resident-output")]
        let editor_available = self.output_editor_available(backend);
        #[cfg(feature = "installed-resident-output")]
        let editor_question = self
            .opened_output
            .as_ref()
            .and_then(|page| page.prefix.as_ref())
            .is_some_and(|shown| shown.editor_question);
        #[cfg(feature = "installed-resident-output")]
        let mut edit = match (&self.opened_output, output) {
            (Some(page), ResidentOutputText::WriterSourceDraft(_))
                if editor_available && append =>
            {
                let prefix = page
                    .prefix
                    .as_ref()
                    .filter(|p| p.heading_only())
                    .context("Writer needs the original heading")?;
                writer_draft
                    .map(|full| prefix.answer_edit(page.placement.target.page(), full))
                    .transpose()?
                    .flatten()
            }
            (Some(page), ResidentOutputText::ReaderQuestion { .. })
                if editor_available && append =>
            {
                // Prepare without waiting. The append check below must still
                // witness this exact heading before the editor can insert.
                let heading = page
                    .prefix
                    .as_ref()
                    .filter(|shown| shown.heading_only())
                    .context("Expected only the first Reader heading")?;
                DisplayedReaderPrefix::question_edit(
                    page.placement.target.page(),
                    &heading.typed,
                    "",
                    output,
                )
            }
            // When the heading saved late, a failure notice carries the
            // question too. Insert both without relying on keyboard mappings.
            (Some(page), ResidentOutputText::Plain(tail))
                if editor_available
                    && append
                    && (bound_answer
                        || (failure_notice && (editor_question || question_on_page.is_none()))) =>
            {
                page.prefix
                    .as_ref()
                    .context("Reader question prefix absent")?
                    .answer_edit(page.placement.target.page(), tail)?
            }
            (Some(page), ResidentOutputText::Reader { .. }) if editor_available && append => {
                // The title saved while the model was answering. Insert the
                // whole exchange below it without requiring keyboard mappings.
                let prefix = page.prefix.as_ref().context("Reader title prefix absent")?;
                let combined = super::resident_output::development::unified_stock_reader_text(
                    false,
                    output,
                    |s| reader_edit_fits(&prefix.typed, s, ""),
                );
                prefix.answer_edit(page.placement.target.page(), &combined)?
            }
            _ => None,
        };
        #[cfg(feature = "installed-resident-output")]
        let using_editor = edit.is_some();
        #[cfg(feature = "installed-resident-output")]
        ensure!(
            !editor_question || using_editor,
            "Reader question has no keyboard continuation"
        );
        #[cfg(not(feature = "installed-resident-output"))]
        let using_editor = false;
        #[cfg(feature = "installed-resident-output")]
        let mut needs_editor = false;
        let PlacedOutput {
            target,
            runtime,
            newly_created,
            #[cfg(feature = "installed-resident-output")]
            recovered,
            ..
        } = if let Some((placement, binding)) = opened {
            ensure!(
                binding.receipt().conversation == conversation
                    && association.is_some_and(|association| {
                        association.binding_revision() == binding.binding_revision()
                    }),
                "opened Buddy page belongs to another request"
            );
            // Setup uses only the opened receipt for formatting. Confirm the
            // full inspection after prefix readback and before input.
            let binding = verified_binding.insert(if showing_title || showing_question || append {
                #[cfg(feature = "installed-resident-output")]
                ledger
                    .check_render_setup(&binding, retained_root)
                    .inspect_err(|_| {
                        self.foreground_interrupted = true;
                    })?;
                Box::new(binding)
            } else {
                self.check_opened_binding(ledger, &binding, retained_root)?
            });
            #[cfg(feature = "installed-resident-output")]
            if matches!(text, ResidentOutputText::ReaderQuestion { .. })
                && binding.receipt().source.evidence_procedure
                    != super::resident_output::development::UNIFIED_BINDING_PROCEDURE
            {
                return Ok(Outcome::Unavailable);
            }
            self.check_output_selection(end)?;
            self.reconnect_for_observation(health, end)?;
            ensure!(
                self.session.as_ref().unwrap().identity() == placement.runtime,
                "opened Buddy runtime changed"
            );
            #[cfg(feature = "installed-resident-output")]
            let new_page = self.opened_page_is_new() && !append;
            #[cfg(not(feature = "installed-resident-output"))]
            let new_page = placement.newly_created && !append;
            if bound_reply {
                if !using_editor
                    && !backend.supports_bound_reader_text(binding.receipt(), output, new_page)?
                {
                    if retained_root.is_none() {
                        return Err(super::resident_output::ReaderTextUnavailable.into());
                    }
                    #[cfg(not(feature = "installed-resident-output"))]
                    return Ok(Outcome::Unavailable);
                    #[cfg(feature = "installed-resident-output")]
                    {
                        // A reopened note must fit beside the actual saved history.
                        if writer_draft.is_none() || !editor_available || append || new_page {
                            return Ok(Outcome::Unavailable);
                        }
                        needs_editor = true;
                    }
                }
            } else if !using_editor && !backend.supports_page_text(output, new_page)? {
                #[cfg(not(feature = "installed-resident-output"))]
                return Ok(Outcome::Unavailable);
                #[cfg(feature = "installed-resident-output")]
                {
                    if !showing_question || !editor_available || append || new_page {
                        return Ok(Outcome::Unavailable);
                    }
                    // The reused scene below decides whether direct input fits.
                    needs_editor = true;
                }
            }
            placement
        } else {
            match self.place_output(
                health,
                backend,
                ledger,
                conversation,
                OutputPurpose::Render(text),
                association,
                before_effect,
                end,
            )? {
                Ok(placed) => placed,
                Err(outcome) => return Ok(outcome),
            }
        };
        #[cfg(feature = "installed-resident-output")]
        let initial_display = if already_open {
            self.opened_page_is_new()
        } else {
            newly_created
        };
        #[cfg(not(feature = "installed-resident-output"))]
        let initial_display = newly_created;
        if text.is_empty() && !initial_display {
            // Blank Start retired the prior input listener. Reusing the same
            // page produces no navigation event to validate the draft again.
            #[cfg(feature = "installed-resident-output")]
            if self.blank_start_requested() {
                self.editor.recheck_visit();
            }
            return Ok(Outcome::ReusedWithoutWrite);
        }
        let target_ready = Instant::now();
        let reused_question = showing_question && !initial_display;
        let check_setup_target = |owner: &mut Self, health: &mut ServiceHealth| {
            // The opening already bound this page. Heading setup and appending
            // to an acknowledged prefix only look up that binding. The lease
            // observes the live page before any claim or keyboard action.
            if showing_title || append {
                return Ok(());
            }
            // A page reopened across an editor update already has its save watch.
            // Otherwise observe before arming it so a departure keeps the answer
            // with the original conversation.
            #[cfg(feature = "installed-resident-output")]
            if reused_question && reopened {
                return Ok(());
            }
            let observed = owner.output_observe(health, end)?;
            if already_open && observed != target {
                owner.foreground_interrupted = true;
            }
            exact(&observed, &target)
        };
        check_setup_target(self, health)?;
        if !append && !bound_reply {
            before_effect()?;
        }
        admitted_progress(end, || self.progress(health))?;
        #[cfg(feature = "installed-resident-output")]
        if recovered && !append {
            let binding = association.context("recovered output binding absent")?;
            backend.require_recovered_opened_revision(
                &target,
                &binding.receipt().persisted_revision,
            )?;
        }
        #[cfg(feature = "installed-resident-output")]
        let blank = if !already_open
            && newly_created
            && self.blank_start_requested()
            && text.is_empty()
            && self.installed_output_selected()
            && backend.opens_submission_page()
        {
            // Blank Start renders directly, without Reader's earlier model-dispatch
            // step. Bind the inserted page now so its save watch precedes typing.
            use crate::conversation::HistoricalPageAssociationInspection::HistoricalCandidate;
            backend.bind_opened_page(ledger, conversation, &target, None)?;
            let HistoricalCandidate(binding) = ledger.inspect_page_association(
                conversation,
                crate::storage::Uuid::from_bytes(*target.page().document.as_bytes()),
                crate::storage::Uuid::from_bytes(*target.page().page.as_bytes()),
            )?
            else {
                anyhow::bail!("Blank conversation binding unavailable");
            };
            Some(binding)
        } else {
            None
        };
        #[cfg(feature = "installed-resident-output")]
        let association = blank.as_deref().or(association);
        #[cfg(feature = "installed-resident-output")]
        let reopened_watch = if reopened && !append {
            Some(
                self.opened_output
                    .as_mut()
                    .and_then(|opened| opened.reopened_watch.take())
                    .context("upgraded Reader scene watch already used")?,
            )
        } else {
            None
        };
        #[cfg(feature = "installed-resident-output")]
        let mut watch = match (reopened_watch, text, association) {
            (Some(watch), _, _) => Some(watch),
            (None, ResidentOutputText::Plain(""), Some(binding))
                if showing_title || blank.is_some() =>
            {
                use super::resident_output::development::saved_reader::WatchSetupUnavailable;
                match backend.watch_reader_save(&runtime, &target, binding) {
                    Ok(Some(watch)) => Some(watch),
                    // The renderer independently verifies a new blank page.
                    // Only a missing watcher can fall back to a title without
                    // Submit. A changed page or visit must still stop input.
                    Ok(None) if blank.is_some() => None,
                    Err(error) if blank.is_some() && error.is::<WatchSetupUnavailable>() => None,
                    _ => return Ok(Outcome::Unavailable),
                }
            }
            (None, _, Some(binding))
                if bound_input
                    && !append
                    && self.installed_output_selected()
                    && binding.receipt().acquisition.is_inserted() =>
            {
                use super::resident_output::development::saved_reader::WatchSetupUnavailable;
                let watch = if initial_display {
                    backend.watch_reader_save(&runtime, &target, binding)
                } else {
                    backend.watch_reused_reader_save(&runtime, &target, binding)
                };
                match watch {
                    Ok(watch) => watch,
                    // A missing event watch must not hide a retained result on a new page.
                    // The renderer still verifies the page, but typing stays disarmed.
                    Err(error)
                        if initial_display
                            && retained_root.is_some()
                            && error.is::<WatchSetupUnavailable>() =>
                    {
                        None
                    }
                    Err(error)
                        if retained_root.is_some()
                            || (!initial_display && tracks_first_notebook_output(binding))
                            || binding.receipt().persisted_revision
                                == super::resident_output::development::UNWRITTEN_SCENE
                            || error.downcast_ref::<std::io::Error>().is_some_and(|error| {
                                error.kind() == std::io::ErrorKind::NotFound
                            }) =>
                    {
                        return Err(error);
                    }
                    Err(_) => {
                        log::debug!("Resident Reader save witness could not be armed");
                        None
                    }
                }
            }
            _ => None,
        };
        #[cfg(feature = "installed-resident-output")]
        if showing_question && watch.is_none() && !append {
            // Without an original baseline, keep the existing single-write exchange.
            return Ok(Outcome::Unavailable);
        }
        let first_write = initial_display && !append;
        let mut progress = || admitted_progress(end, || self.progress(health));
        let mut renderer = match verified_binding.as_deref() {
            Some(binding) => backend.opened_renderer(
                ledger,
                binding,
                &runtime,
                &target,
                first_write,
                end,
                &mut progress,
            )?,
            None => backend.renderer(
                ledger,
                conversation,
                &runtime,
                &target,
                first_write,
                end,
                &mut progress,
            )?,
        };
        admitted_progress(end, || self.progress(health))?;
        // Preparing a reused question has no page effect. Both editor insertion
        // and keyboard input check the live page and order at the first step.
        if !reused_question {
            check_setup_target(self, health)?;
        }
        // Check the binding once after reading back the heading or question.
        // Even a pending save must not hide a changed conversation.
        #[cfg(feature = "installed-resident-output")]
        let prefix_ready =
            !append || self.confirm_displayed_prefix(health, end, !showing_question)?;
        if let Some(binding) = verified_binding.as_deref() {
            #[cfg(feature = "installed-resident-output")]
            let still_current =
                showing_title && heading_index.map_or(Ok(false), |current| current())?;
            #[cfg(not(feature = "installed-resident-output"))]
            let still_current = false;
            if !still_current {
                self.check_opened_binding(ledger, binding, retained_root)?;
            }
        }
        #[cfg(feature = "installed-resident-output")]
        if append {
            // A slower title save must not delay dispatch of the answer request.
            if !prefix_ready {
                return Ok(Outcome::Unavailable);
            }
            if !bound_reply {
                before_effect()?;
            }
        }
        admitted_progress(end, || self.progress(health))?;
        #[cfg(feature = "installed-resident-output")]
        let mut scene_claim = if let Some(binding) = association.filter(|binding| {
            !append
                && (binding.receipt().persisted_revision
                    == super::resident_output::development::UNWRITTEN_SCENE
                    || (initial_display && tracks_first_notebook_output(binding)))
        }) {
            if ledger.first_scene_output_available(binding)? {
                Some(binding)
            } else {
                ensure!(
                    !initial_display,
                    "first scene output has already been attempted"
                );
                None
            }
        } else {
            None
        };
        #[cfg(feature = "installed-resident-output")]
        // Keep the same save watch and prewrite check for both input methods.
        let cursor = if append {
            StockCursor::AfterOwnedPrefix
        } else if let Some(previous) = watch
            .as_ref()
            .filter(|_| bound_input && !initial_display)
            .and_then(|watch| watch.prior_transcript())
        {
            let heading = format!("{}\n\n", crate::conversation_layout::CONVERSATION_TITLE);
            let history = previous
                .strip_prefix(&heading)
                .context("Reader heading changed")?;
            if showing_question && editor_available {
                edit =
                    DisplayedReaderPrefix::question_edit(target.page(), &heading, history, output);
            } else if let Some(full) =
                writer_draft.filter(|s| editor_available && reader_edit_fits(&heading, s, history))
            {
                edit = Some(remarkable_open_sdk::native_adapter::TextInsertion {
                    page: target.page(),
                    before: heading.clone(),
                    text: full.to_owned(),
                    after: history.to_owned(),
                });
            }
            StockCursor::AfterHeading(heading.chars().count())
        } else {
            StockCursor::Body
        };
        #[cfg(feature = "installed-resident-output")]
        if needs_editor && edit.is_none() {
            return Ok(Outcome::Unavailable);
        }
        #[cfg(feature = "installed-resident-output")]
        let verify_scene = (reopened && !append && !initial_display)
            || matches!(cursor, StockCursor::AfterHeading(_));
        #[cfg(feature = "installed-resident-output")]
        let check_before_input = bound_input || scene_claim.is_some();
        #[cfg(feature = "installed-resident-output")]
        let watched_reply =
            (blank.is_some() && watch.is_some()) || (bound_reply && (append || watch.is_some()));
        #[cfg(not(feature = "installed-resident-output"))]
        let watched_reply = false;
        #[cfg(not(feature = "installed-resident-output"))]
        let check_before_input = bound_input;
        let mut check_input = || {
            if bound_input {
                admitted_progress(end, &mut *before_effect)?;
            }
            #[cfg(feature = "installed-resident-output")]
            if verify_scene {
                watch
                    .as_mut()
                    .context("Reader scene watch unavailable")?
                    .verify_prewrite()?;
            }
            #[cfg(feature = "installed-resident-output")]
            if let Some(binding) = scene_claim.take() {
                admitted_progress(end, || ledger.close_unwritten_scene(binding))?;
            }
            Ok(())
        };
        let mut lease = DevelopmentTargetLease {
            #[cfg(feature = "installed-resident-output")]
            opening_heading: showing_title && initial_display && self.installed_output_selected(),
            owner: self,
            health,
            target,
            runtime,
            end,
            steps: 0,
            before_input: check_before_input.then_some(&mut check_input),
            observe_after_first_claim: false,
            selected_target: false,
            #[cfg(feature = "installed-resident-output")]
            cursor,
            reply_save: if watched_reply {
                ReplySavePhase::Typing
            } else {
                ReplySavePhase::Inactive
            },
        };
        let render_started = Instant::now();
        #[cfg(feature = "installed-resident-output")]
        let inserted_question = showing_question && edit.is_some();
        #[cfg(feature = "installed-resident-output")]
        let _typed = if let Some(edit) = edit {
            let inserted = edit.text.clone();
            renderer.insert_local_text(conversation, edit, &mut lease)?;
            Some(inserted)
        } else {
            renderer.render_output(output, &mut lease)?
        };
        #[cfg(not(feature = "installed-resident-output"))]
        let _typed = renderer.render_output(output, &mut lease)?;
        let render_finished = Instant::now();
        log::info!(
            "Resident page text input finished: placement_ms={} render_setup_ms={} text_input_ms={}",
            target_ready.duration_since(placement_started).as_millis(),
            render_started.duration_since(target_ready).as_millis(),
            render_finished.duration_since(render_started).as_millis(),
        );
        let released = matches!(lease.reply_save, ReplySavePhase::Released);
        if !released {
            lease.current()?;
        }
        let rendered_target = lease.target.clone();
        let rendered_runtime = lease.runtime.clone();
        drop(lease);
        drop(renderer);
        #[cfg(feature = "installed-resident-output")]
        if showing_title || showing_question {
            let opened = self
                .opened_output
                .as_mut()
                .context("opened Reader page absent")?;
            let question = match text {
                ResidentOutputText::ReaderQuestion { question, .. } => Some(question.to_owned()),
                _ => None,
            };
            let typed = _typed.context("Reader prefix write was not acknowledged")?;
            let (typed, watch) = match opened.prefix.take() {
                Some(prefix) => (prefix.typed + &typed, prefix.watch),
                None => (
                    typed,
                    watch.take().context("Reader prefix save baseline absent")?,
                ),
            };
            opened.prefix = Some(DisplayedReaderPrefix {
                question,
                editor_question: inserted_question,
                typed,
                watch,
                prewrite: Ok(None),
            });
            if showing_title {
                opened.initial_display = false;
            }
            opened.render_started = false;
            return Ok(Outcome::SubmittedUnverified);
        }
        if !released && backend.needs_rendered_capture() {
            let rendered = self.output_capture(health, &rendered_target, end)?;
            backend.record_rendered(&rendered_runtime, &rendered_target, &rendered)?;
        }
        #[cfg(feature = "installed-resident-output")]
        if let (true, Some(binding), Some(mut expected)) = (
            blank.is_some()
                || retained_root.is_some()
                || matches!(text, ResidentOutputText::Reader { .. }),
            association,
            _typed,
        ) {
            if let Some(shown) = self
                .opened_output
                .as_mut()
                .and_then(|opened| opened.prefix.take())
            {
                expected.insert_str(0, &shown.typed);
                watch = Some(shown.watch);
            }
            self.reader_save = watch.map(|watch| ReaderSave {
                watch,
                released_page: (released && bound_answer).then_some(rendered_target.page()),
                expected,
                binding_revision: binding.binding_revision(),
                render_session: runtime_session(&rendered_runtime),
                render_profile: runtime_fingerprint(&rendered_runtime.profile_sha256),
                pending: retained_root
                    .or_else(|| blank.as_ref().map(|binding| binding.root_revision()))
                    .map(ReaderSavePending::DraftBoundary),
                input: None,
            });
        }
        log::info!(
            "Resident answer submitted; persistence remains unverified; post_render_ms={}",
            render_finished.elapsed().as_millis(),
        );
        Ok(Outcome::SubmittedUnverified)
    }
}

enum ReplySavePhase {
    Inactive,
    Typing,
    #[cfg_attr(
        not(all(
            feature = "development-resident-bootstrap",
            feature = "development-input-diagnostics"
        )),
        allow(dead_code)
    )]
    Released,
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
    before_input: Option<&'a mut dyn FnMut() -> Result<()>>,
    observe_after_first_claim: bool,
    selected_target: bool,
    #[cfg(feature = "installed-resident-output")]
    opening_heading: bool,
    #[cfg(feature = "installed-resident-output")]
    pub(in crate::workflow) cursor: StockCursor,
    reply_save: ReplySavePhase,
}
impl DevelopmentTargetLease<'_> {
    #[cfg(feature = "installed-resident-output")]
    fn check_local_insertion(
        &self,
        insertion: &remarkable_open_sdk::native_adapter::TextInsertion,
    ) -> Result<()> {
        let question = matches!(self.reply_save, ReplySavePhase::Inactive)
            && self.owner.opened_output.as_ref().is_some_and(|page| {
                !page.initial_display
                    && match (self.cursor, &page.prefix) {
                        (StockCursor::AfterHeading(_), None) => true,
                        (StockCursor::AfterOwnedPrefix, Some(shown)) => {
                            shown.heading_only()
                                && insertion.before == shown.typed
                                && insertion.after.is_empty()
                        }
                        _ => false,
                    }
            });
        let reply = matches!(self.reply_save, ReplySavePhase::Typing)
            && self.owner.opened_output.as_ref().is_some_and(|page| {
                match (self.cursor, &page.prefix) {
                    (StockCursor::AfterOwnedPrefix, Some(shown)) => {
                        shown.question.is_some()
                            || (insertion.before == shown.typed && insertion.after.is_empty())
                    }
                    (StockCursor::AfterHeading(_), None) => {
                        !page.initial_display
                            && insertion.before
                                == format!("{}\n\n", crate::conversation_layout::CONVERSATION_TITLE)
                    }
                    _ => false,
                }
            });
        ensure!(
            !self.selected_target && (question || reply),
            "Local Reader insertion needs a bound question or reply"
        );
        Ok(())
    }

    #[cfg(feature = "installed-resident-output")]
    pub(in crate::workflow) fn insert_local_text(
        &mut self,
        conversation: crate::storage::Uuid,
        insertion: remarkable_open_sdk::native_adapter::TextInsertion,
    ) -> Result<()> {
        self.check_local_insertion(&insertion)?;
        self.observe_render_target()?;
        self.insert_editor_text(conversation, insertion)
    }

    /// Reuse the editor connection from target observation. Claim the effect
    /// after journaling, just before the guarded Qt edit.
    #[cfg(feature = "installed-resident-output")]
    pub(in crate::workflow) fn insert_shared(
        &mut self,
        conversation: crate::storage::Uuid,
        insertion: remarkable_open_sdk::native_adapter::TextInsertion,
    ) -> Result<()> {
        ensure!(self.selected_target, "Shared Reader target absent");
        self.insert_editor_text(conversation, insertion)
    }

    #[cfg(feature = "installed-resident-output")]
    fn insert_editor_text(
        &mut self,
        conversation: crate::storage::Uuid,
        insertion: remarkable_open_sdk::native_adapter::TextInsertion,
    ) -> Result<()> {
        ensure!(
            self.steps == 0
                && insertion.page == self.target.page()
                && editor::matches_preview(&self.runtime),
            "Reader insertion requires the selected editor"
        );
        self.current()?;
        let before = self.before_input.take().context("Reader claim absent")?;
        let end = self.end;
        let input = self.owner.input.as_mut().context("Reader input absent")?;
        let session = self
            .owner
            .session
            .as_mut()
            .and_then(|s| s.editor())
            .context("Reader editor absent")?;
        self.steps += 1;
        let result = session.with_editor(self.health, false, |client, deadline, progress| {
            client.insert_text_with_progress(
                conversation,
                operation(),
                insertion,
                end.min(deadline),
                &mut || {
                    input.require_quiet()?;
                    before()
                },
                progress,
            )
        })?;
        match result {
            Reply::TextInserted => {}
            Reply::Rejected(_) if !self.selected_target => {
                anyhow::bail!("Local Reader edit refused")
            }
            Reply::Rejected(_) => return Err(super::resident_output::ReaderTextUnavailable.into()),
            _ => anyhow::bail!("Reader insertion unconfirmed"),
        }
        let closing = self.current();
        self.after_text_release(closing)
    }

    // A confirmed editor insertion or final keyboard release ends write
    // access. A later edit can still share the save.
    #[cfg(all(
        feature = "development-resident-bootstrap",
        feature = "development-input-diagnostics"
    ))]
    pub(in crate::workflow) fn after_text_release(&mut self, closing: Result<()>) -> Result<()> {
        if !matches!(self.reply_save, ReplySavePhase::Typing) {
            return closing;
        }
        self.reply_save = ReplySavePhase::Released;
        match closing {
            Err(error) if error.is::<ForegroundInterrupted>() && !self.owner.fatal => Ok(()),
            result => result,
        }
    }

    pub fn current(&mut self) -> Result<()> {
        ensure!(
            !matches!(self.reply_save, ReplySavePhase::Released),
            "Reader reply already submitted"
        );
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
    fn observe_render_target(&mut self) -> Result<()> {
        self.current()?;
        let observed = self.owner.output_observe(self.health, self.end)?;
        #[cfg(feature = "installed-resident-output")]
        if (self.owner.opened_output.is_some() || self.selected_target) && observed != self.target {
            self.owner.foreground_interrupted = true;
        }
        super::resident_output::exact(&observed, &self.target)?;
        self.current()?;
        #[cfg(feature = "installed-resident-output")]
        if !self.selected_target && self.steps == 0 {
            // Leaving before this first observation is still a clean departure.
            // Once we can claim input, an interrupted edit may have taken effect.
            if let Some(opened) = &mut self.owner.opened_output {
                opened.render_started = true;
            }
        }
        Ok(())
    }

    #[cfg(all(
        feature = "development-resident-bootstrap",
        feature = "development-input-diagnostics"
    ))]
    pub(in crate::workflow) fn keyboard_input(
        &mut self,
        prepare: Option<impl FnOnce(&mut dyn FnMut() -> Result<()>) -> Result<()>>,
        enter: impl FnOnce(&mut dyn FnMut() -> Result<()>) -> Result<()>,
    ) -> Result<()> {
        if let Some(prepare) = prepare {
            // On a verified blank page the body shortcut and fixed title are
            // one input sequence. Shared keeps its selection pinned across both.
            #[cfg(feature = "installed-resident-output")]
            if self.opening_heading {
                return self.step(|pulse| {
                    prepare(pulse)?;
                    enter(pulse)
                });
            }
            self.step(prepare)?;
        }
        self.step(enter)
    }

    /// At most512 semantic lower effects in ONE original90s operation; a failed
    /// step remains consumed and no replacement/retry token can be issued.
    pub fn step(
        &mut self,
        action: impl FnOnce(&mut dyn FnMut() -> Result<()>) -> Result<()>,
    ) -> Result<()> {
        ensure!(self.steps < 512, "development render step bound");
        self.observe_render_target()?;
        if let Some(check) = self.before_input.as_mut() {
            check()?;
            self.current()?;
            if std::mem::take(&mut self.observe_after_first_claim) {
                let observed = self.owner.output_observe(self.health, self.end)?;
                if self.selected_target && observed != self.target {
                    self.owner.foreground_interrupted = true;
                }
                super::resident_output::exact(&observed, &self.target)?;
            }
        }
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
pub(crate) mod tests {
    use super::*;
    use crate::workflow::resident_runtime::tests::Fixture;
    #[cfg(feature = "installed-resident-output")]
    use crate::workflow::resident_supervisor::writer_request::{
        FixtureSlot, RefinementFixtureSlot, RegionalPin,
    };
    use crate::workflow::{
        resident_client,
        resident_output::{
            PageUse, ResidentOutputBackend, ResidentOutputOutcome, ResidentOutputText,
            ResidentRenderer,
        },
    };
    use crate::{
        conversation::{HistoricalPageAssociation, Ledger, Outcome, Record},
        storage::{Namespace, StorePaths, Uuid as ConversationId},
        workflow::{orchestrator::Orchestrator, Workflow},
    };
    use nix::libc;
    use remarkable_open_sdk::{
        native_adapter::{Command, ConnectionIdentity, Frame, InsertAfter, Message, ReaderFacts},
        navigation::LogicalDirection,
    };
    use std::{
        cell::{Cell, RefCell},
        os::unix::net::UnixDatagram,
        path::PathBuf,
        rc::Rc,
    };
    type Events = Rc<RefCell<Vec<&'static str>>>;

    #[cfg(feature = "installed-resident-output")]
    pub(super) struct Followup {
        pub unsupported: Option<&'static str>,
        pub text: &'static str,
        pub after_commit: bool,
        pub queued: Option<remarkable_open_sdk::native_adapter::Reply>,
        pub document: ConversationId,
        pub observed_page: PathBuf,
        pub events: Events,
    }

    #[cfg(feature = "installed-resident-output")]
    type AfterNavigation = Box<dyn FnOnce() -> Result<()>>;

    enum ObserveFileChange {
        Pdf {
            pdf: PathBuf,
            armed: Rc<Cell<bool>>,
        },
        #[cfg(feature = "installed-resident-output")]
        AfterNavigation {
            position: PathBuf,
            callback: RefCell<Option<AfterNavigation>>,
        },
    }

    struct OwnedSession {
        runtime: ResidentRuntime,
        _fixture: Fixture,
        events: Events,
        delivery_fault: bool,
        observe_file_change: Option<ObserveFileChange>,
        #[cfg(feature = "installed-resident-output")]
        writer_slot: Option<Rc<FixtureSlot>>,
        #[cfg(feature = "installed-resident-output")]
        writer_slot_fault: bool,
        #[cfg(feature = "installed-resident-output")]
        refinement_slot: Option<Rc<RefinementFixtureSlot>>,
    }
    struct OwnedAdmission<'a> {
        health: &'a mut ServiceHealth,
        input: &'a mut RequestInput,
        policy_fault: bool,
        observe_file_change: Option<&'a ObserveFileChange>,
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
        fn reply_observed(&mut self) {
            match self.observe_file_change {
                Some(ObserveFileChange::Pdf { pdf, armed }) if armed.replace(false) => {
                    std::fs::write(pdf, b"changed during native Observe").unwrap();
                }
                #[cfg(feature = "installed-resident-output")]
                Some(ObserveFileChange::AfterNavigation { position, callback })
                    if position.is_file() =>
                {
                    if let Some(advance_selection) = callback.borrow_mut().take() {
                        advance_selection().unwrap();
                    }
                }
                _ => {}
            }
        }
    }
    impl SourceSession for OwnedSession {
        fn check_selection(
            &self,
            selection: &InstalledReaderSelection,
            deadline: Instant,
        ) -> Result<()> {
            selection.current(deadline)
        }
        #[cfg(feature = "installed-resident-output")]
        fn supports_editor_order(&self) -> bool {
            self.events.borrow().contains(&"long Reader editor")
        }

        #[cfg(feature = "installed-resident-output")]
        fn supports_question_ink(&self) -> bool {
            self.events.borrow().contains(&"ink available")
        }

        #[cfg(feature = "installed-resident-output")]
        fn show_pending(
            &mut self,
            _health: &mut ServiceHealth,
            page: remarkable_open_sdk::PageKey,
            _input: &mut RequestInput,
            deadline: Instant,
        ) -> Option<Result<()>> {
            assert!(
                deadline.saturating_duration_since(Instant::now())
                    <= crate::workflow::indicator::CADENCE
            );
            let mut events = self.events.borrow_mut();
            if !events.contains(&"progress available") {
                return None;
            }
            let (selected, _) = self._fixture.opened_page_probe();
            let selected = std::fs::read_to_string(selected).unwrap();
            assert_eq!(page.page, Uuid::parse(&selected).unwrap());
            events.push("progress requested");
            if !events.contains(&"keep progress attached") {
                // A display peer can close during a long answer.
                self.runtime.retire_connection();
            }
            Some(if events.contains(&"progress refused") {
                Err(anyhow::anyhow!("progress unavailable"))
            } else {
                Ok(())
            })
        }

        #[cfg(feature = "installed-resident-output")]
        fn peek_regional_writer(&self) -> Result<Option<RegionalPin>> {
            match &self.writer_slot {
                Some(slot) => slot.peek_region(),
                None => Ok(None),
            }
        }

        #[cfg(feature = "installed-resident-output")]
        fn writer_at_release(&self, released: u64) -> Result<WriterAtRelease> {
            if self.writer_slot_fault {
                self.events.borrow_mut().push("writer slot unavailable");
                anyhow::bail!("Writer slot replaced while reading");
            }
            if let Some(slot) = &self.writer_slot {
                return slot.at_release(released);
            }
            let selected = self
                .refinement_slot
                .as_ref()
                .map(|slot| slot.at_release(released))
                .transpose()?
                .flatten();
            Ok(selected.map_or(WriterAtRelease::Empty, WriterAtRelease::Refinement))
        }
        #[cfg(feature = "installed-resident-output")]
        fn writer_request_for_page(
            &self,
            document: ConversationId,
            page: ConversationId,
            selected: SelectedRefinement,
            action: SlotAction,
        ) -> Result<Option<crate::writer::Request>> {
            let Some(slot) = &self.refinement_slot else {
                return Ok(None);
            };
            if action == SlotAction::Inspect
                && self
                    .events
                    .borrow()
                    .contains(&"change order on Writer inspect")
            {
                std::fs::write(
                    self._fixture.ordinary_pdf_order_change(),
                    ConversationId::new_v4().to_string(),
                )?;
            }
            self.events.borrow_mut().push(match action {
                SlotAction::Inspect => "writer inspect",
                SlotAction::Claim => "writer claim",
            });
            slot.for_page(document, page, selected, action, 121)
        }
        #[cfg(feature = "installed-resident-output")]
        fn take_writer_request(
            &self,
            document: ConversationId,
            page: ConversationId,
            selected: Option<&GenerationPin>,
        ) -> Result<Option<super::super::resident_supervisor::writer_request::InstalledRequest>>
        {
            use super::super::resident_supervisor::writer_request::{
                InstalledRequest, RegionalRequest,
            };
            if let Some(slot) = &self.writer_slot {
                return slot.take_on_page(document, page, selected);
            }
            let mut events = self.events.borrow_mut();
            let Some(index) = events
                .iter()
                .position(|event| *event == "current-target-writer-queued")
            else {
                return Ok(None);
            };
            events.remove(index);
            events.push("current-target-writer-received");
            Ok(Some(InstalledRequest::GenerateCurrentTarget(
                RegionalRequest {
                    document,
                    page,
                    operation: ConversationId::new_v4(),
                    request: "Make a note about the current selected source".into(),
                    guidance: None,
                },
            )))
        }

        fn companion_pid(&self) -> Option<u32> {
            self.runtime.fixture_companion_pid()
        }
        fn pulse(&mut self, health: &mut ServiceHealth) -> Result<()> {
            health.progress()?;
            anyhow::ensure!(
                !self.events.borrow().contains(&"session lost"),
                "fixture session lost"
            );
            self.runtime.pulse()
        }
        fn delivery(
            &mut self,
            health: &mut ServiceHealth,
            input: &mut RequestInput,
            deadline: Instant,
        ) -> std::result::Result<(), RequestFailure> {
            #[cfg(feature = "installed-resident-output")]
            if self.supports_editor_order() {
                self.events.borrow_mut().push("editor delivery");
            }
            let result = self.runtime.read_only_boundary(
                deadline,
                &mut OwnedAdmission {
                    health,
                    input,
                    policy_fault: self.delivery_fault,
                    observe_file_change: None,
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
                    observe_file_change: None,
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
            let (event, observe_file_change) = match &request {
                Request::Observe => ("observe", self.observe_file_change.as_ref()),
                Request::CaptureSource(_) => ("capture", None),
                #[cfg(feature = "installed-resident-output")]
                Request::InspectPreviousInk { region, .. } => {
                    let events = self.events.borrow();
                    let expected = if events.contains(&"local question") {
                        (237, 63, 367, 93)
                    } else {
                        (18, 18, 110, 56)
                    };
                    assert_eq!((region.x, region.y, region.width, region.height), expected);
                    assert!(
                        deadline.saturating_duration_since(Instant::now())
                            <= super::super::indicator::CADENCE
                    );
                    assert!(!events.contains(&"ink inspected"));
                    ("ink inspected", None)
                }
                _ => panic!("effect request"),
            };
            self.events.borrow_mut().push(event);
            let result = self.runtime.request_read_only(
                operation,
                request,
                deadline,
                &mut OwnedAdmission {
                    health,
                    input,
                    policy_fault: false,
                    observe_file_change,
                },
            );
            #[cfg(feature = "installed-resident-output")]
            {
                if event == "ink inspected" {
                    assert!(
                        matches!(&result, Ok(Reply::PreviousInk(lines)) if lines.len() == 2),
                        "{result:?}"
                    );
                }
                let mut events = self.events.borrow_mut();
                if let Some(index) = events
                    .iter()
                    .position(|event| *event == "depart after observing target")
                    .filter(|_| {
                        // The peer records the first selected non-source page before
                        // replying to Observe, for both insertion and bound reuse.
                        let Ok(Reply::Observed(facts)) = &result else {
                            return false;
                        };
                        let (selected, _) = self._fixture.opened_page_probe();
                        std::fs::read_to_string(selected)
                            .is_ok_and(|page| page == facts.page().page.to_string())
                    })
                {
                    events.remove(index);
                    let (_, switch) = self._fixture.opened_page_probe();
                    std::fs::rename(
                        switch.with_file_name("switch-after-observed-target"),
                        switch,
                    )
                    .expect("fixture notebook switch");
                    // Let the observation finish, then leave the page.
                    use crate::device::interaction::Interaction;
                    *input = RequestInput::scripted(
                        [Ok(vec![]), Ok(vec![Interaction::Invalidated])]
                            .into_iter()
                            .chain((0..32).map(|_| Ok(vec![])))
                            .collect(),
                    );
                }
            }
            super::super::resident_request::finish(&mut self.runtime, result)
        }
        fn insert(
            &mut self,
            health: &mut ServiceHealth,
            input: &mut RequestInput,
            conversation: ConversationId,
            (operation, _): (OperationId, Option<OperationId>),
            insertion: InsertAfter,
            deadline: Instant,
        ) -> std::result::Result<(Reply, Option<Reply>), RequestFailure> {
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
                    observe_file_change: None,
                },
            );
            #[cfg(feature = "installed-resident-output")]
            if matches!(result, Ok(Reply::InsertionObserved { .. })) {
                let mut events = self.events.borrow_mut();
                if let Some(index) = events
                    .iter()
                    .position(|event| *event == "interrupt before observing insertion")
                {
                    events.remove(index);
                    *input = RequestInput::scripted(
                        [Ok(vec![
                            crate::device::interaction::Interaction::Invalidated,
                        ])]
                        .into_iter()
                        .chain((0..32).map(|_| Ok(vec![])))
                        .collect(),
                    );
                }
            }
            super::super::resident_request::finish(&mut self.runtime, result)
                .map(|reply| (reply, None))
        }
        fn finish(&mut self) {
            self.runtime.retire_connection();
            let mut events = self.events.borrow_mut();
            if events.contains(&"draft offered") {
                events.push("session closed after offer");
            }
            if events.last() == Some(&"progress requested")
                && events.contains(&"keep progress attached")
            {
                events.push("progress detached");
            }
        }
    }
    struct OwnedFactory {
        source: Option<(ConversationId, ConversationId)>,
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
            if let Some((document, page)) = self.source {
                fixture.declare_source(document, page);
            }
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
                observe_file_change: None,
                #[cfg(feature = "installed-resident-output")]
                writer_slot_fault: false,
                #[cfg(feature = "installed-resident-output")]
                refinement_slot: None,
                #[cfg(feature = "installed-resident-output")]
                writer_slot: None,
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
            released_boot_second: Some(120),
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
        let (workflow, events, receiver) = workflow_with_store(mode, releases, delay, &store);
        (workflow, store, base, events, receiver)
    }

    fn workflow_with_store(
        mode: &'static str,
        releases: Vec<ReleasedReaderInput>,
        delay: Duration,
        store: &Arc<Store>,
    ) -> (Workflow, Events, UnixDatagram) {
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
            source: None,
            events: events.clone(),
            mode,
            delay,
        });
        (workflow, events, receiver)
    }

    #[cfg(feature = "installed-resident-output")]
    #[test]
    fn ordinary_installed_current_target_reaches_writer_without_reading_the_pdf() {
        use std::{
            ffi::CString,
            fs::{self, File},
            io::Read,
            os::{
                fd::{AsRawFd, FromRawFd},
                unix::{ffi::OsStrExt, fs::DirBuilderExt},
            },
        };

        let mode = "reconnect-source-handoff";
        let (mut workflow, store, base, events, _notify) =
            workflow(mode, vec![released(Instant::now())], Duration::ZERO);
        let document = ConversationId::new_v4();
        let page = ConversationId::new_v4();
        let root = base.join("writer-pdf");
        fs::DirBuilder::new().mode(0o700).create(&root).unwrap();
        let table = root.join(format!("{document}.content"));
        let pdf = root.join(format!("{document}.pdf"));
        crate::storage::files::atomic_json(
            &table,
            &serde_json::json!({
                "fileType": "pdf",
                "cPages": {"original": {"value": 1}, "pages": [
                    {"id": page, "idx": {"value": "a"}, "redir": {"value": 0}}
                ]}
            }),
        )
        .unwrap();
        fs::write(&pdf, vec![0; 256 * 1024]).unwrap();

        // Observe content access at the filesystem boundary. The Writer must
        // reach dispatch even when either read would outlast its budget.
        let fd = unsafe { libc::inotify_init1(libc::IN_CLOEXEC | libc::IN_NONBLOCK) };
        assert!(fd >= 0);
        let mut watch = unsafe { File::from_raw_fd(fd) };
        for path in [&table, &pdf] {
            let path = CString::new(path.as_os_str().as_bytes()).unwrap();
            assert!(
                unsafe {
                    libc::inotify_add_watch(watch.as_raw_fd(), path.as_ptr(), libc::IN_ACCESS)
                } >= 0
            );
        }

        let owner = workflow.resident_source.as_mut().unwrap();
        owner.selection = InstalledReaderSelection::fixture_with_installed_output();
        owner.ordinary_pdf_fixture = Some((root, PathBuf::new()));
        owner.original_book_fixture_selected = true;
        owner.factory = Box::new(OwnedFactory {
            source: Some((document, page)),
            events: events.clone(),
            mode,
            delay: Duration::ZERO,
        });
        events.borrow_mut().push("current-target-writer-queued");
        let config: crate::config::Config = serde_json::from_value(serde_json::json!({
            "paths": store.paths,
            "reader": { "researched_pdf": {} }
        }))
        .unwrap();
        let ledger = Ledger::new(store.clone());
        let dispatch = super::super::conversation_dispatch::Dispatch::local(&config, &ledger)
            .unwrap()
            .with_regional_writer_model("fixture".into());
        let calls = Rc::new(Cell::new(0));
        let provider = Provider {
            calls: calls.clone(),
            batches: Rc::new(RefCell::new(vec![])),
            images: vec![],
            payload_delay: Duration::ZERO,
            kill_pid: None,
            selection_subject: Some("24 / 6"),
        };
        let mut reader = Orchestrator::new(workflow, provider, ledger);
        let error = reader
            .run_iteration_with_trigger(true, Some(&dispatch), Some(dispatch.config))
            .unwrap_err();
        assert!(
            error.to_string().contains("requires a bound conversation"),
            "{error:#}"
        );
        assert!(events.borrow().contains(&"current-target-writer-received"));
        assert_eq!(calls.get(), 0);
        assert_eq!(
            watch.read(&mut [0; 4096]).unwrap_err().kind(),
            std::io::ErrorKind::WouldBlock
        );
        drop(reader);
        drop(dispatch);
        drop(store);
        std::fs::remove_dir_all(base).unwrap();
    }

    #[cfg(feature = "installed-resident-output")]
    #[test]
    fn writer_only_installed_current_target_places_the_masked_regional_draft() {
        use super::super::resident_supervisor::writer_request::{FixtureSlot, RegionalRequest};
        use crate::conversation::{
            resident_capture::tests::capture_for,
            target::{geometry::Geometry, Candidate, Understanding},
            target_source::tests::Fixture as StoreFixture,
            BindingAcquisition, BindingReceipt, ExpectedHeads, Mode, Role, SourceObservation, Turn,
        };
        use base64::{engine::general_purpose::STANDARD, Engine};

        #[derive(Default)]
        struct RegionalModel {
            calls: Rc<Cell<usize>>,
            images: Vec<String>,
            text: Vec<String>,
        }

        impl crate::LLMEngine for RegionalModel {
            fn guarded_timeout(&self) -> Option<Duration> {
                Some(Duration::from_secs(1))
            }
            fn execute_with_handoff(
                &mut self,
                progress: &mut dyn FnMut() -> Result<()>,
                handoff: &mut crate::llm::ModelHandoff<'_>,
            ) -> Result<String> {
                progress()?;
                let mut result = None;
                handoff(&mut || {
                    result = Some(self.execute());
                    Ok(())
                })?;
                result.context("regional fixture provider was not dispatched")?
            }
            fn add_text_content(&mut self, text: &str) {
                self.text.push(text.into());
            }
            fn add_image_content(&mut self, image: &str) {
                self.images.push(image.into());
            }
            fn clear_content(&mut self) {
                self.images.clear();
                self.text.clear();
            }
            fn execute(&mut self) -> Result<String> {
                let call = self.calls.get();
                self.calls.set(call + 1);
                match call {
                    0 => {
                        let [image] = self.images.as_slice() else {
                            panic!("normalization must receive one masked original");
                        };
                        let png = STANDARD.decode(image).unwrap();
                        let pixels =
                            image::load_from_memory_with_format(&png, image::ImageFormat::Png)
                                .unwrap()
                                .to_rgba8();
                        assert_eq!(pixels.dimensions(), (12, 20));
                        assert_eq!(pixels.get_pixel(1, 1).0, [17, 29, 41, 255]);
                        assert_eq!(pixels.get_pixel(10, 1).0, [255, 255, 255, 255]);
                        Ok(
                            r#"{"pages":[{"page":1,"status":"transcribed","text":"24 / 6 = 4"}]}"#
                                .into(),
                        )
                    }
                    1 => {
                        assert!(self.images.is_empty());
                        assert!(self.text.iter().any(|part| part.contains("24 / 6 = 4")));
                        Ok("# Regional note\n\nSelected equation equals four.".into())
                    }
                    _ => panic!("unexpected extra model request"),
                }
            }
        }

        let base = StoreFixture(std::env::temp_dir().join(format!(
            "resident-current-target-{}",
            ConversationId::new_v4(),
        )));
        let config: crate::config::Config = serde_json::from_value(serde_json::json!({
            "paths": StorePaths {
                data: base.0.join("data"),
                cache: base.0.join("cache"),
                credentials: base.0.join("credentials"),
            },
            "product_settings": {"reader_enabled": false, "writer_enabled": true}
        }))
        .unwrap();
        let store = Arc::new(Store::open_source_target_startup(&config).unwrap());
        let ledger = Ledger::new(store.clone());
        let document = ConversationId::new_v4();
        let original = capture_for(document);
        let page = original.page();
        let conversation = ConversationId::new_v4();
        ledger
            .create(conversation, ConversationId::new_v4(), 1)
            .unwrap();
        let image_id = ConversationId::new_v4();
        let mut user = Turn {
            id: ConversationId::new_v4(),
            conversation,
            exchange: ConversationId::new_v4(),
            sequence: 0,
            role: Role::User,
            mode: Mode::Reader,
            outcome: Outcome::Prepared,
            text: None,
            sources: vec![],
            correction_of: None,
            created_ms: 1,
            updated_ms: 1,
            completion: None,
        };
        ledger
            .prepare_resident_historical(
                ConversationId::new_v4(),
                ledger
                    .expected(Namespace::Conversation, conversation)
                    .unwrap(),
                user.clone(),
                image_id,
                &original,
            )
            .unwrap();
        let mut frame = ledger.target_source_frame(conversation, image_id).unwrap();
        let user_heads = ledger.expected(Namespace::Conversation, user.id).unwrap();
        user.outcome = Outcome::Interpreted;
        user.updated_ms = 2;
        user.text = Some("What is this?".into());
        user.sources = vec![image_id];
        ledger
            .advance_with_source_target(
                ConversationId::new_v4(),
                user_heads,
                user,
                &mut frame,
                &Candidate {
                    subject: "24 / 6".into(),
                    geometry: Some(Geometry {
                        components: vec![vec![
                            [0, 0],
                            [500_000, 0],
                            [500_000, 1_000_000],
                            [0, 1_000_000],
                        ]],
                    }),
                    understanding: Understanding::Interpreted,
                },
                Some(
                    crate::analysis::SelectionCenter::from_pixels(192.0, 512.0, 768, 1024).unwrap(),
                ),
            )
            .unwrap();
        let target = ledger
            .current_resident_writer_target(conversation, document, page)
            .unwrap()
            .unwrap();

        let native = Fixture::new();
        native.declare_source(document, page);
        let runtime = native
            .start_with_store(
                store.clone(),
                "reconnect-source-handoff",
                Duration::from_secs(5),
            )
            .unwrap();
        let profile = InstalledReaderSelection::fixture_for_installed_output(
            &base.0.join("output-profile"),
            runtime.identity(),
        )
        .unwrap();
        let hex = |bytes: [u8; 32]| {
            bytes
                .into_iter()
                .map(|byte| format!("{byte:02x}"))
                .collect::<String>()
        };
        let bind = ConversationId::new_v4();
        ledger
            .bind(
                bind,
                ledger
                    .expected(Namespace::Conversation, conversation)
                    .unwrap(),
                ExpectedHeads::default(),
                BindingReceipt {
                    operation: bind,
                    conversation,
                    request_fingerprint: "fixture-request".into(),
                    adapter_fingerprint: hex(runtime.identity().adapter_sha256),
                    source: SourceObservation {
                        document,
                        page,
                        session: "fixture-session".into(),
                        visit: "fixture-visit".into(),
                        content_revision: None,
                        order_revision: None,
                        capability_revision: hex(runtime.identity().profile_sha256),
                        evidence_procedure: "fixture-source".into(),
                    },
                    intended_target: Some(page),
                    observed_document: document,
                    observed_page: page,
                    expected_order: vec![page],
                    observed_order: vec![page],
                    persisted_revision: "fixture-binding".into(),
                    observed_ms: 3,
                    evidence_origin: "installed-native-guarded-v1".into(),
                    acquisition: BindingAcquisition::ExistingCurrent,
                },
            )
            .unwrap();

        let operation = ConversationId::new_v4();
        let slot = Rc::new(FixtureSlot::current_target(RegionalRequest {
            document,
            page,
            operation,
            request: "Make a note about this marked source".into(),
            guidance: None,
        }));
        let preview = Rc::new(RefCell::new(vec![]));
        let backend =
            super::super::selected_backend::RefusingBackend::with_resident_releases(vec![
                released(Instant::now()),
            ])
            .with_test_output(Box::new(RecognitionProbe {
                rendered_text: Some(preview.clone()),
                ..RecognitionProbe::default()
            }));
        let mut workflow = Workflow::with_device(Box::new(backend), false);
        let (socket, _notify) = UnixDatagram::pair().unwrap();
        workflow
            .enable_service_health(ServiceHealth::fixture(socket))
            .unwrap();
        workflow
            .configure_resident_source(profile, store.clone())
            .unwrap();
        let events = Rc::new(RefCell::new(vec![]));
        workflow.resident_source.as_mut().unwrap().session = Some(Box::new(OwnedSession {
            runtime,
            _fixture: native,
            events: events.clone(),
            delivery_fault: false,
            observe_file_change: None,
            refinement_slot: None,
            writer_slot_fault: false,
            writer_slot: Some(slot.clone()),
        }));
        let dispatch = super::super::conversation_dispatch::Dispatch::local(&config, &ledger)
            .unwrap()
            .with_regional_writer_model("fixture".into());
        let provider = RegionalModel::default();
        let calls = provider.calls.clone();
        assert!(workflow.wait_for_idle_batch(None, Some(&config)).unwrap());
        let mut reader = Orchestrator::new(workflow, provider, Ledger::new(store.clone()));
        reader
            .run_iteration_with_trigger(false, Some(&dispatch), Some(dispatch.config))
            .unwrap();

        assert_eq!(calls.get(), 2);
        assert!(!slot.pending());
        assert!(!events.borrow().contains(&"insert"));
        assert_eq!(
            preview.borrow().as_slice(),
            &["Q: Make a note about this marked source\n\nA: Regional note\n\nAbout: 24 / 6\n\nSelected equation equals four.\n"],
        );
        let records = ledger.inspect(conversation, false).unwrap();
        assert!(records.iter().any(|record| matches!(record,
            Record::RegionSource(region) if region.target == target
                && region.normalized.document.document == document)));
        assert!(records.iter().any(|record| matches!(record,
            Record::Turn(turn) if turn.exchange == operation
                && turn.role == Role::Assistant
                && turn.mode == Mode::Writer
                && turn.outcome == Outcome::Generated)));
    }

    #[cfg(feature = "installed-resident-output")]
    pub(crate) struct OrdinaryPdfFixtureRounds<'a> {
        pub epub: bool,
        pub rendered: Option<Rc<RefCell<Vec<String>>>>,
        pub source_targets: bool,
        pub bound_successor_for_book_edit: Option<ConversationId>,
        pub count: usize,
        pub before_round: Option<&'a mut OrdinaryPdfRoundHook<'a>>,
    }

    #[cfg(feature = "installed-resident-output")]
    pub(crate) type OrdinaryPdfRoundHook<'a> =
        dyn FnMut(usize, &std::path::Path) -> Result<()> + 'a;

    #[cfg(feature = "installed-resident-output")]
    pub(crate) fn ordinary_pdf_receiver_fixture<M: crate::LLMEngine>(
        document: ConversationId,
        page: ConversationId,
        root: PathBuf,
        original_file_executable: Option<PathBuf>,
        mut rounds: OrdinaryPdfFixtureRounds<'_>,
        model: impl FnOnce(&Ledger, PathBuf, Rc<Cell<bool>>) -> M,
        inspect: impl FnOnce(&Ledger, &[Record]) -> Result<()>,
    ) -> Result<(Vec<Result<()>>, Vec<Record>)> {
        let mode = if rounds.rendered.is_some() {
            anyhow::ensure!(
                rounds.count == 1,
                "The placement fixture starts from one original page"
            );
            if rounds.bound_successor_for_book_edit.is_some() {
                "reconnect-source-handoff-research-pages"
            } else {
                "reconnect-source-handoff-writer-insert"
            }
        } else {
            "reconnect-source-handoff-ordinary-pdf"
        };
        let base = std::env::temp_dir().join(format!("resident-workflow-{}", uuid::Uuid::new_v4()));
        let setting = if rounds.epub {
            "researched_epub"
        } else {
            "researched_pdf"
        };
        let config: crate::config::Config = serde_json::from_value(serde_json::json!({
            "paths": StorePaths {
                data: base.join("data"),
                cache: base.join("cache"),
                credentials: base.join("credentials"),
            },
            "model": "gpt-6.1-terra",
            "model_credential": "fixture_model_key",
            "reader": { (setting): { "research_model": "gpt-5.6-terra" } },
            "research_policy": "required"
        }))?;
        config
            .validate_values()
            .context("Validate ordinary PDF fixture configuration")?;
        let store = if rounds.source_targets {
            Store::open_source_target_startup(&config)
        } else {
            Store::open(config.paths.clone())
        }
        .context("Open ordinary PDF fixture Store")?;
        let store = Arc::new(store);
        let releases = (0..rounds.count)
            .map(|_| released(Instant::now()))
            .collect();
        let (mut workflow, events, _notify) =
            workflow_with_store(mode, releases, Duration::ZERO, &store);
        let native = Fixture::new();
        native.declare_source(document, page);
        let successor = rounds.bound_successor_for_book_edit;
        if let Some(successor) = successor {
            native.declare_research_successor(successor);
        }
        let position = native.successor_position();
        let runtime = native
            .start_with_store(store.clone(), mode, Duration::from_secs(5))
            .context("Start ordinary PDF fixture resident session")?;
        let ledger = Ledger::new(store.clone());
        if let Some(successor) = successor {
            installed_reader_memory::bind_existing_reader_page(
                &ledger,
                runtime.identity(),
                ConversationId::new_v4(),
                document,
                page,
                successor,
            )?;
        }
        let order_change = native.ordinary_pdf_order_change();
        let change_file_on_observe = Rc::new(Cell::new(false));
        let extension = if rounds.epub { "epub" } else { "pdf" };
        let pdf = root.join(format!("{document}.{extension}"));
        let owner = workflow.resident_source.as_mut().unwrap();
        owner.selection = if let Some(rendered) = &rounds.rendered {
            let output = RecognitionProbe {
                confirmed_source: true,
                insertion_source: successor.is_none().then_some(page),
                successor: successor.map(|_| SuccessorProbe {
                    position: position.clone(),
                    interrupt_restore: false,
                }),
                book_edit_on_navigation: successor.map(|_| pdf.clone()),
                rendered_text: Some(rendered.clone()),
                ..RecognitionProbe::default()
            };
            workflow.device = Box::new(
                super::super::selected_backend::RefusingBackend::with_resident_releases(vec![
                    released(Instant::now()),
                ])
                .with_test_output(Box::new(output)),
            );
            InstalledReaderSelection::fixture_for_installed_output(
                &base.join("output-profile"),
                runtime.identity(),
            )?
        } else {
            InstalledReaderSelection::fixture_with_installed_output()
        };
        owner.original_book_fixture_selected = original_file_executable.is_some();
        owner.ordinary_pdf_fixture = Some((root, original_file_executable.unwrap_or_default()));
        owner.session = Some(Box::new(OwnedSession {
            runtime,
            _fixture: native,
            events: events.clone(),
            delivery_fault: false,
            observe_file_change: Some(ObserveFileChange::Pdf {
                pdf,
                armed: change_file_on_observe.clone(),
            }),
            refinement_slot: None,
            writer_slot_fault: false,
            writer_slot: None,
        }));
        crate::storage::files::atomic(
            &store.paths.credentials.join("fixture_model_key"),
            b"PRIVATE_RESEARCH_FIXTURE",
        )
        .context("Write ordinary PDF fixture model credential")?;
        let dispatch = crate::workflow::conversation_dispatch::Dispatch::local(&config, &ledger)
            .context("Admit ordinary PDF fixture local dispatch")?;
        let mut reader = Orchestrator::new(
            workflow,
            model(&ledger, order_change.clone(), change_file_on_observe),
            Ledger::new(store.clone()),
        );
        reader
            .set_local_handwriting(&dispatch)
            .context("Configure ordinary PDF fixture handwriting")?;
        let mut results = Vec::with_capacity(rounds.count);
        for ordinal in 0..rounds.count {
            if let Some(before_round) = &mut rounds.before_round {
                before_round(ordinal, &order_change)?;
            }
            results.push(reader.run_iteration_with_trigger(
                true,
                Some(&dispatch),
                Some(dispatch.config),
            ));
            let mut events = events.borrow_mut();
            let acquisition: &[&str] = if ordinal == 0 {
                &["observe", "capture"]
            } else {
                &["reconnect", "observe", "capture"]
            };
            assert!(
                events.starts_with(acquisition),
                "unexpected fixture acquisition: {events:?}"
            );
            if rounds.rendered.is_some() {
                assert_eq!(
                    events.iter().filter(|&&event| event == "insert").count(),
                    usize::from(successor.is_none()),
                    "Expected placement to use its assigned page"
                );
                if successor.is_some() {
                    assert!(
                        position.exists(),
                        "Expected navigation to the bound Buddy page. Request outcome: {:?}",
                        results.last()
                    );
                }
            } else {
                let (observations, remainder) = events[acquisition.len()..].as_chunks::<2>();
                assert!(remainder.is_empty());
                assert!(observations
                    .iter()
                    .all(|pair| *pair == ["reconnect", "observe"]));
            }
            events.clear();
        }
        let records = store
            .snapshot_heads_matching(
                &[Namespace::Conversation],
                crate::storage::MAX_ITEMS,
                |_| true,
            )
            .context("Read ordinary PDF fixture conversation heads")?
            .iter()
            .map(Ledger::decode)
            .collect::<Result<Vec<_>>>()
            .context("Decode ordinary PDF fixture conversation records")?;
        inspect(&ledger, &records).context("Inspect ordinary PDF fixture conversation")?;
        drop((reader, dispatch, ledger, store));
        std::fs::remove_dir_all(base).context("Remove ordinary PDF fixture Store")?;
        Ok((results, records))
    }

    #[test]
    fn resident_owner_brackets_original_pdf_source_and_refuses_same_release_retry() {
        use std::{fs, os::unix::fs::DirBuilderExt};

        for refusal in [None, Some("before"), Some("after")] {
            let (mut workflow, store, base, events, _notify) =
                workflow("reconnect-source-handoff", vec![], Duration::ZERO);
            let document = ConversationId::from_u128(81);
            let page = ConversationId::from_u128(82);
            let root = base.join("original-pdf");
            fs::DirBuilder::new().mode(0o700).create(&root).unwrap();
            let pdf_path = root.join(format!("{document}.pdf"));
            if refusal != Some("before") {
                fs::write(&pdf_path, b"synthetic original source").unwrap();
            }
            fs::write(
                root.join(format!("{document}.content")),
                serde_json::to_vec(&serde_json::json!({
                    "fileType": "pdf",
                    "cPages": {"original": {"value": 2}, "pages": [
                        {"id": page, "idx": {"value": "a"}, "redir": {"value": 1}}
                    ]}
                }))
                .unwrap(),
            )
            .unwrap();
            let owner = workflow.resident_source.as_mut().unwrap();
            let health = workflow.service_health.as_mut().unwrap();
            owner.factory = Box::new(OwnedFactory {
                source: Some((document, page)),
                events: events.clone(),
                mode: "reconnect-source-handoff",
                delay: Duration::ZERO,
            });
            let started = Instant::now();
            owner.begin(released(started), health).unwrap();
            let requested = started + Duration::from_secs(20);
            let deadline = owner.original_pdf_deadline(requested, requested).unwrap();
            assert_eq!(deadline, requested);
            let checks = RefCell::new(Vec::new());
            let result = owner.acquire_original_pdf_using(
                health,
                deadline,
                requested,
                |facts| {
                    checks.borrow_mut().push(facts.is_some());
                    Ok(())
                },
                |facts, pulse| {
                    assert_eq!(&*events.borrow(), &["activate", "spawn", "observe"]);
                    original_pdf::ObservedOriginalPdf::observe_at(
                        &root,
                        (unsafe { libc::geteuid() }, None),
                        true,
                        facts,
                        document,
                        deadline,
                        pulse,
                    )
                },
                &mut || Ok(()),
                |pdf, verified, _, pulse| {
                    assert_eq!(
                        &*events.borrow(),
                        &["activate", "spawn", "observe", "capture"]
                    );
                    if refusal == Some("after") {
                        fs::write(&pdf_path, b"changed after capture")?;
                    }
                    pdf.verify_fixture_capture(verified, pulse)
                },
            );
            let expected_checks: &[bool] = if refusal == Some("before") {
                &[false, true]
            } else {
                &[false, true, true]
            };
            assert_eq!(checks.borrow().as_slice(), expected_checks);
            if refusal.is_some() {
                assert!(result.is_err());
            } else {
                let (capture, original_page) = result.unwrap();
                assert_eq!(capture.document(), document);
                assert_eq!(capture.page(), page);
                assert_eq!(original_page, 2);
            }
            assert!(owner.original_pdf_deadline(requested, requested).is_err());
            owner.finish(health).unwrap();
            let expected_events: &[&str] = if refusal == Some("before") {
                &["activate", "spawn", "observe"]
            } else {
                &["activate", "spawn", "observe", "capture"]
            };
            assert_eq!(events.borrow().as_slice(), expected_events);
            drop((workflow, store));
            fs::remove_dir_all(base).unwrap();
        }
    }

    #[cfg(feature = "installed-resident-output")]
    type SavedNotice =
        Rc<RefCell<Option<(crate::conversation::SourceObservation, ConversationId)>>>;

    #[cfg(feature = "installed-resident-output")]
    #[derive(Clone)]
    pub(crate) struct FirstAnswerFixture {
        pub writes: Rc<RefCell<Vec<String>>>,
        pub saved: Option<Rc<RefCell<Vec<String>>>>,
        pub notice: Option<SavedNotice>,
        pub early_draft: Option<&'static str>,
        pub depart_during_question: bool,
        pub save_question_on_departure: bool,
        pub progress_events: Option<Rc<RefCell<Vec<&'static str>>>>,
    }

    #[cfg(feature = "installed-resident-output")]
    #[derive(Default)]
    pub(crate) struct BoundFixtureSession {
        pub(crate) interrupt_before_receive: bool,
        unstarted_shared_heading: Option<crate::storage::Uuid>,
        retained: Option<(
            Box<dyn SourceSession>,
            std::path::PathBuf,
            std::path::PathBuf,
        )>,
    }

    #[cfg(feature = "installed-resident-output")]
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn bound_writer_fixture_in_session<E: crate::LLMEngine>(
        reader: Arc<crate::conversation::SelectedAdmission>,
        policy: crate::storage::sync::selected::ReaderPreferences,
        token: crate::storage::selection::SelectionToken,
        document: ConversationId,
        pages: &[ConversationId],
        answer: FirstAnswerFixture,
        session: &mut BoundFixtureSession,
        model: impl FnOnce(PathBuf) -> E,
    ) -> Result<()> {
        bound_writer_fixture_inner(
            reader,
            policy,
            token,
            document,
            pages,
            (true, None),
            Some(answer),
            None,
            Some(session),
            model,
        )
    }

    #[cfg(feature = "installed-resident-output")]
    pub(crate) fn bound_writer_fixture<E: crate::LLMEngine>(
        reader: Arc<crate::conversation::SelectedAdmission>,
        policy: crate::storage::sync::selected::ReaderPreferences,
        token: crate::storage::selection::SelectionToken,
        document: ConversationId,
        pages: &[ConversationId],
        navigation: (bool, Option<AfterNavigation>),
        model: impl FnOnce(PathBuf) -> E,
    ) -> Result<()> {
        bound_writer_fixture_using(
            reader, policy, token, document, pages, navigation, None, model,
        )
    }

    #[cfg(feature = "installed-resident-output")]
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn bound_writer_fixture_using<E: crate::LLMEngine>(
        reader: Arc<crate::conversation::SelectedAdmission>,
        policy: crate::storage::sync::selected::ReaderPreferences,
        token: crate::storage::selection::SelectionToken,
        document: ConversationId,
        pages: &[ConversationId],
        navigation: (bool, Option<AfterNavigation>),
        first_answer: Option<FirstAnswerFixture>,
        model: impl FnOnce(PathBuf) -> E,
    ) -> Result<()> {
        bound_writer_fixture_inner(
            reader,
            policy,
            token,
            document,
            pages,
            navigation,
            first_answer,
            None,
            None,
            model,
        )
    }

    #[cfg(feature = "installed-resident-output")]
    pub(crate) enum StockFirstFixture {
        Blank {
            observed: Rc<RefCell<Option<crate::conversation::SourceObservation>>>,
            queued: Rc<FixtureSlot>,
        },
        Append {
            target: ConversationId,
            confirms_append: bool,
            deleted_page: Option<ConversationId>,
        },
        Native {
            deleted_page: Option<ConversationId>,
        },
    }

    #[cfg(feature = "installed-resident-output")]
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn stock_first_fixture<E: crate::LLMEngine>(
        reader: Arc<crate::conversation::SelectedAdmission>,
        policy: crate::storage::sync::selected::ReaderPreferences,
        token: crate::storage::selection::SelectionToken,
        document: ConversationId,
        pages: &[ConversationId],
        stock: StockFirstFixture,
        first_answer: Option<FirstAnswerFixture>,
        model: impl FnOnce(PathBuf) -> E,
    ) -> Result<()> {
        bound_writer_fixture_inner(
            reader,
            policy,
            token,
            document,
            pages,
            (true, None),
            first_answer,
            Some(stock),
            None,
            model,
        )
    }

    #[cfg(feature = "installed-resident-output")]
    #[allow(clippy::too_many_arguments)]
    fn bound_writer_fixture_inner<E: crate::LLMEngine>(
        reader: Arc<crate::conversation::SelectedAdmission>,
        policy: crate::storage::sync::selected::ReaderPreferences,
        token: crate::storage::selection::SelectionToken,
        document: ConversationId,
        pages: &[ConversationId],
        navigation: (bool, Option<AfterNavigation>),
        first_answer: Option<FirstAnswerFixture>,
        stock: Option<StockFirstFixture>,
        mut retained_session: Option<&mut BoundFixtureSession>,
        model: impl FnOnce(PathBuf) -> E,
    ) -> Result<()> {
        use super::super::selected_resident_reader::{
            bound, finish_selected_request, first, verify_acquisition, verify_prepared_handoff,
            wait_for_release_using,
        };

        let (confirm_target, after_navigation) = navigation;
        let observe_after_navigation = after_navigation.is_some();
        let store = reader.writer_store().clone();
        let prior_attempts = super::super::resident_client::attempts(&store)?;
        let has_prior = prior_attempts.iter().any(|attempt| {
            attempt
                .possible_insertion()
                .is_some_and(|insert| insert.source.page().page.as_bytes() == pages[0].as_bytes())
        });
        let retained = retained_session
            .as_mut()
            .and_then(|slot| slot.retained.take());
        let interrupted = retained_session
            .as_mut()
            .is_some_and(|slot| std::mem::take(&mut slot.interrupt_before_receive));
        let unstarted = retained_session
            .as_mut()
            .and_then(|slot| slot.unstarted_shared_heading.take());
        let reused = retained.is_some();
        let previous = if reused && unstarted.is_none() {
            let fixture = first_answer
                .as_ref()
                .context("missing reused answer fixture")?;
            let saved = fixture
                .saved
                .as_ref()
                .context("missing original saved scene")?;
            Some(saved.borrow().concat())
        } else {
            None
        };
        let (append, deleted_page) = match &stock {
            Some(StockFirstFixture::Append {
                target,
                confirms_append,
                deleted_page,
            }) => (Some((*target, *confirms_append)), *deleted_page),
            Some(StockFirstFixture::Native { deleted_page }) => (None, *deleted_page),
            Some(StockFirstFixture::Blank { .. }) | None => (None, None),
        };
        let (blank, queued) = match &stock {
            Some(StockFirstFixture::Blank { observed, queued }) => (Some(observed), Some(queued)),
            _ => (None, None),
        };
        let mode = if append.is_some() {
            "reconnect-source-handoff-open-first-stock-notebook"
        } else {
            match (pages.len(), confirm_target, has_prior) {
                (1, false, false) => "reconnect-source-handoff-current-applied-indeterminate",
                (_, true, _) | (_, _, true) => "reconnect-source-handoff-open-first-bound-notebook",
                (_, false, false) => "reconnect-source-handoff",
            }
        };
        let reopen_policy = policy.fixture_reopener();
        let notice = first_answer
            .as_ref()
            .and_then(|fixture| fixture.notice.as_ref());
        let early_draft = first_answer
            .as_ref()
            .and_then(|fixture| fixture.early_draft);
        let events = first_answer
            .as_ref()
            .and_then(|fixture| fixture.progress_events.clone())
            .unwrap_or_default();
        let submit_after_save = events.borrow().contains(&"submit available");
        let (session, position, observation) = if let Some(retained) = retained {
            let (_, position, observation) = &retained;
            std::fs::write(position.with_file_name("returned-to-insertion-source"), [])?;
            if position.is_file() {
                std::fs::remove_file(position)?;
            }
            std::fs::remove_file(observation)?;
            retained
        } else {
            let native = Fixture::new();
            native.declare_source(document, pages[0]);
            native.declare_source_order(pages);
            let position = native.successor_position();
            let (observation, _) = native.opened_page_probe();
            let runtime = native.start_with_store(store.clone(), mode, Duration::from_secs(10))?;
            let session: Box<dyn SourceSession> = Box::new(OwnedSession {
                runtime,
                _fixture: native,
                events,
                delivery_fault: false,
                observe_file_change: after_navigation.map(|callback| {
                    ObserveFileChange::AfterNavigation {
                        position: if pages.len() == 1 {
                            observation.clone()
                        } else {
                            position.clone()
                        },
                        callback: RefCell::new(Some(callback)),
                    }
                }),
                writer_slot: queued.cloned(),
                writer_slot_fault: false,
                refinement_slot: None,
            });
            (session, position, observation)
        };
        let profile = InstalledReaderSelection::fixture_for_installed_output(
            &position.with_file_name(if interrupted {
                "selected-interrupted-output-profile"
            } else if reused && unstarted.is_none() {
                "selected-reused-output-profile"
            } else {
                "selected-output-profile"
            }),
            &session.identity(),
        )?;
        let mut workflow = Workflow::selected_runtime(reader.clone(), false);
        let (notify, _receiver) = UnixDatagram::pair()?;
        workflow.enable_service_health(ServiceHealth::fixture(notify))?;
        workflow.configure_resident_source(profile, store.clone())?;
        let owner = workflow.resident_source.as_mut().unwrap();
        if notice.is_some() || blank.is_some() || early_draft.is_some() || submit_after_save {
            owner.editor.enable_shortcut_fixture();
        }
        owner.session = Some(session);
        owner.unstarted_shared_heading = unstarted;
        owner.reconnect = reused;
        let mut release = released(Instant::now());
        if blank.is_some() {
            release.gesture = ResidentGesture::BlankStart;
            assert!(owner
                .regional_writer_for_release(release.gesture)?
                .is_none());
        }
        owner.begin_with_check(release, workflow.service_health.as_mut().unwrap(), || {
            verify_acquisition(&policy, &reader, &token)
        })?;
        workflow.begin_iteration()?;
        let mut engine = model(observation.clone());
        let result = (|| {
            let capture = workflow
                .resident_source
                .as_mut()
                .unwrap()
                .acquire_with_check(workflow.service_health.as_mut().unwrap(), |_| {
                    verify_acquisition(&policy, &reader, &token)
                })
                .context("acquire the bound sender source")?;
            if blank.is_some()
                && super::super::selected_resident_reader::blank_on_current(
                    &mut workflow,
                    &policy,
                    &reader,
                    &token,
                    &capture,
                )?
            {
                return Ok(None);
            }
            let stock_root = position.with_file_name("shared-stock-scenes");
            let source = capture.notebook_source().0;
            let ink = include_bytes!("../../tests/fixtures/notebook-ink/pens-small.rm");
            let scene = stock_root
                .join(source.page().document.to_string())
                .join(format!("{}.rm", source.page().page));
            if stock.is_some() {
                super::super::resident_output::development::test_unwritten_notebook_revision(
                    &stock_root,
                    source,
                )?;
                if let Some(deleted_page) = deleted_page {
                    let table = stock_root.join(format!("{}.content", source.page().document));
                    let mut saved: serde_json::Value =
                        serde_json::from_slice(&std::fs::read(&table)?)?;
                    let pages = saved["cPages"]["pages"].as_array_mut().unwrap();
                    for (index, page) in pages.iter_mut().enumerate() {
                        page["idx"] = serde_json::json!({"value": format!("{index:02}")});
                    }
                    pages.push(serde_json::json!({
                        "id": deleted_page,
                        "deleted": { "value": true },
                        "template": { "value": "Blank" }
                    }));
                    std::fs::write(table, serde_json::to_vec(&saved)?)?;
                }
                std::fs::write(&scene, ink)?;
            }
            let probe = || RecognitionProbe {
                unwritten_scene_root: (interrupted || unstarted.is_some())
                    .then(|| position.with_file_name("shared-unwritten-scenes")),
                stock_notebook_page: append.map(|(target, confirmed)| {
                    let target = Uuid::parse(&target.to_string()).unwrap();
                    let observed_order = confirmed.then(|| {
                        let mut order = source.order().to_vec();
                        order.push(target);
                        order
                    });
                    StockNotebookProbe {
                        selection: observation.with_file_name("stock-assigned-page"),
                        target,
                        observed_order,
                    }
                }),
                ordinary_source_fixture: stock.as_ref().map(|_| stock_root.clone()),
                successor: Some(SuccessorProbe {
                    position: position.clone(),
                    interrupt_restore: false,
                }),
                selected_first_answer: first_answer.clone(),
                selected_blank_start: blank.is_some(),
                selected_previous: previous.clone(),
                selected_native_fixture: retained_session.is_some() || submit_after_save,
                ..RecognitionProbe::default()
            };
            let opened =
                match bound::open_using(&mut workflow, &policy, &reader, &token, &capture, |_| {
                    Ok(Some(Box::new(probe())))
                })
                .context("open the selected adjacent conversation")?
                {
                    Some(bound) => bound,
                    None => first::open_using(
                        &mut workflow,
                        &policy,
                        &reader,
                        &token,
                        &capture,
                        Box::new(probe()),
                    )
                    .context("open the selected first conversation")?,
                };
            if stock.is_some() {
                assert_eq!(std::fs::read(&scene)?.as_slice(), ink);
            }
            if let Some((target, _)) = append {
                let projection = crate::conversation::SelectedDomainProjection::from_snapshot(
                    &store
                        .selected_snapshot(reader.scope(), crate::storage::MAX_ITEMS)?
                        .context("shared first-page snapshot absent")?,
                )?;
                let Some((_, Some(crate::conversation::Record::Binding(binding)))) = projection
                    .head(
                        Namespace::Conversation,
                        Ledger::binding_id(document, target),
                    )
                else {
                    anyhow::bail!("stock binding must commit before model work");
                };
                assert!(store
                    .selected_receipt(reader.scope(), binding.receipt.operation)?
                    .is_some());
            }
            if blank.is_some() {
                opened.start_blank(&mut workflow, &policy, &reader)?;
                return Ok(None);
            }
            if interrupted {
                return Ok(None);
            }
            let received = opened
                .receive(
                    &mut workflow,
                    policy,
                    &reader,
                    &capture,
                    std::time::SystemTime::now()
                        .duration_since(std::time::UNIX_EPOCH)?
                        .as_millis()
                        .try_into()?,
                    "installed-fixture".into(),
                    &mut engine,
                )
                .context("receive the selected bound submission")?;
            if let Some((policy, token, _, reading)) = &received {
                verify_prepared_handoff(&mut workflow, policy, &reader, token, reading.is_some())?;
            }
            Ok(received)
        })();
        let writer_draft_only = blank.is_none() && matches!(&result, Ok(None));
        let result = match result {
            Ok(Some((policy, token, prepared, reading))) => {
                let mut receiver = Orchestrator::new(workflow, engine, Ledger::new(store.clone()));
                let result = if let Some(reading) = reading {
                    receiver.receive_bound_prepared(token, prepared, policy, reading)
                } else {
                    receiver.receive_resident_prepared(token, prepared, policy)
                };
                workflow = receiver.into_workflow();
                result.context("complete the selected Reader turn")
            }
            Ok(None) => Ok(()),
            Err(error) => Err(error),
        };
        let finish = finish_selected_request(&mut workflow);
        if writer_draft_only && result.is_ok() && finish.is_ok() {
            if let Some(out) = notice {
                out.replace(
                    workflow
                        .resident_source
                        .as_ref()
                        .unwrap()
                        .editor
                        .notice_fixture(),
                );
            }
        }
        if (result.is_ok() || notice.is_some()) && finish.is_ok() && !writer_draft_only {
            if let Some(fixture) = first_answer.as_ref().filter(|fixture| {
                let writes = fixture.writes.borrow();
                !writes.is_empty()
                    && (blank.is_some()
                        || !matches!(writes.as_slice(), [title]
                                if title == "ReMarkableBuddies\n\n"))
            }) {
                if let Some(saved) = &fixture.saved {
                    let question_only = {
                        let writes = fixture.writes.borrow();
                        let text = writes.concat();
                        text.lines().any(|line| line.starts_with("Q: "))
                            && !text.lines().any(|line| line.starts_with("A: "))
                            && saved.borrow().concat() == text
                    };
                    let owner = workflow.resident_source.as_ref().unwrap();
                    if question_only {
                        assert!(
                            owner.reader_save.is_none(),
                            "question claimed an answer save"
                        );
                        if let Some(out) = &notice {
                            let owner = workflow.resident_source.as_mut().unwrap();
                            let deferred = owner.check_deferred_handwritten_notice(
                                reader.as_ref(),
                                &saved.borrow().concat(),
                                reopen_policy(reader.as_ref())?,
                            );
                            // A failed foreground turn can also leave just the question.
                            // Keep its cause when the deferred-notice probe fails.
                            out.replace(deferred.with_context(|| match &result {
                                Err(error) => format!("Reader turn failed: {error:#}"),
                                Ok(()) => "check notice after leaving the question".to_owned(),
                            })?);
                        } else {
                            owner.check_deferred_handwritten_answer(&saved.borrow().concat())?;
                        }
                    } else {
                        assert!(
                            owner.reader_save.is_some(),
                            "finalization claimed an unsaved reply"
                        );
                        if let Some(draft) = early_draft {
                            let owner = workflow.resident_source.as_mut().unwrap();
                            owner.check_shared_first_draft(
                                workflow.service_health.as_mut().unwrap(),
                                draft,
                                |text| {
                                    saved.replace(vec![text]);
                                },
                            )?;
                        } else if submit_after_save {
                            // Save before the first idle poll can open an early listener.
                            let save = owner.reader_save.as_ref().unwrap();
                            assert!(save.released_page.is_some());
                            saved.replace(vec![fixture.writes.borrow().concat()]);
                            let owner = workflow.resident_source.as_mut().unwrap();
                            owner.progress_idle(workflow.service_health.as_mut().unwrap())?;
                            assert!(owner.editor.selected_input_fixture().is_some());
                        } else if notice.is_some() || blank.is_some() {
                            if let Some(previous) = previous.as_deref() {
                                saved.replace(vec![shared_source_submission::scene_with_exchange(
                                    previous,
                                    &fixture.writes.borrow().concat(),
                                )]);
                            } else {
                                saved.replace(fixture.writes.borrow().clone());
                            }
                            assert_eq!(owner.shared_heading_pending(), blank.is_some());
                            assert!(owner.editor.notice_fixture().is_none());
                            // OwnedSession models the save, but has no live editor.
                            // Inspect the verified boundary before a subscription
                            // attempt would retire it for lack of a connection.
                            let owner = workflow.resident_source.as_mut().unwrap();
                            if blank.is_some() {
                                let save = owner.reader_save.as_mut().unwrap();
                                let offered = save
                                    .early_subscription()
                                    .context("heading input not offered")?;
                                assert!(save.early_subscription().is_none());
                                assert_eq!(
                                    offered.before,
                                    format!("{}\n", crate::conversation_layout::CONVERSATION_TITLE)
                                );
                                assert_eq!(offered.after, "\n");
                            }
                            owner.progress_idle(workflow.service_health.as_mut().unwrap())?;
                            if let Some(out) = notice {
                                out.replace(owner.editor.notice_fixture());
                            }
                            if let Some(out) = blank {
                                out.replace(owner.editor.selected_input_fixture());
                            }
                        } else {
                            if let Some(previous) = previous.as_deref() {
                                workflow
                                    .resident_source
                                    .as_mut()
                                    .unwrap()
                                    .progress_idle(workflow.service_health.as_mut().unwrap())?;
                                assert!(
                                    workflow
                                        .resident_source
                                        .as_ref()
                                        .unwrap()
                                        .reader_save
                                        .is_some(),
                                    "question-only save settled the reused answer"
                                );
                                saved.replace(vec![shared_source_submission::scene_with_exchange(
                                    previous,
                                    &fixture.writes.borrow().concat(),
                                )]);
                            } else if retained_session.is_some() {
                                saved.replace(vec![fixture.writes.borrow().concat()]);
                            } else {
                                saved.replace(fixture.writes.borrow().clone());
                            }
                            wait_for_release_using(&mut workflow, |progress| progress(None))?;
                        }
                        assert!(
                            workflow
                                .resident_source
                                .as_ref()
                                .unwrap()
                                .reader_save
                                .is_none(),
                            "idle save was not consumed"
                        );
                    }
                } else {
                    assert!(workflow
                        .resident_source
                        .as_ref()
                        .unwrap()
                        .reader_save
                        .is_none());
                }
            }
        }
        if observe_after_navigation {
            if position.is_file() && !has_prior {
                assert_eq!(
                    super::super::resident_client::attempts(&store)?.len(),
                    prior_attempts.len()
                );
            }
            finish?;
            return result;
        }
        if confirm_target {
            result.with_context(|| {
                let stderr = position.with_file_name("run").join("stderr.log");
                format!(
                    "bound notebook fixture stderr: {}",
                    std::fs::read_to_string(stderr).unwrap_or_default()
                )
            })?;
        } else {
            let error = result.expect_err("unconfirmed selection was accepted");
            if pages.len() > 1 && !has_prior {
                ensure!(
                    format!("{error:#}").contains("resident output source/order changed"),
                    "{error:#}"
                );
            } else {
                ensure!(format!("{error:#}").contains("insertion"), "{error:#}");
            }
        }
        if pages.len() > 1 && !confirm_target && !has_prior {
            assert!(position.is_file(), "one swipe should have been dispatched");
        }
        if let Some(slot) = queued {
            finish?;
            assert!(slot.pending(), "Blank Start consumed the Writer request");
            if has_prior {
                // Return from the blank page to its source, now in a two-page notebook.
                std::fs::remove_file(&position)?;
                let release = released(Instant::now());
                let owner = workflow.resident_source.as_mut().unwrap();
                let pin = owner
                    .regional_writer_for_release(release.gesture)?
                    .context("missing queued Writer request after Blank Start")?;
                let health = workflow.service_health.as_mut().unwrap();
                owner.begin(release, health)?;
                let capture = owner.acquire(health)?;
                assert_eq!(capture.notebook_source().0.order().len(), pages.len());
                let claim = pin.claim(capture.document(), capture.page())?;
                assert_eq!(&claim.request, slot.pin.request());
                claim.consume()?;
                assert!(owner
                    .regional_writer_for_release(ResidentGesture::Reader)?
                    .is_none());
                finish_selected_request(&mut workflow)?;
            }
            return Ok(());
        }
        if let Some(slot) = retained_session {
            let owner = workflow.resident_source.as_mut().unwrap();
            slot.unstarted_shared_heading = owner.unstarted_shared_heading.take();
            assert_eq!(slot.unstarted_shared_heading.is_some(), interrupted);
            let session = owner
                .session
                .take()
                .context("fixture lost its native editor session")?;
            slot.retained = Some((session, position, observation));
        }
        finish
    }

    /// Actual installed receiver body with a declared protocol peer, live input
    /// guard/health owner and normal finalization. This is not native authority.
    #[cfg(all(
        feature = "development-resident-bootstrap",
        feature = "development-input-diagnostics"
    ))]
    pub(crate) fn fresh_receiver_fixture<E: crate::LLMEngine>(
        store: Arc<Store>,
        writer: &crate::conversation::SelectedAdmission,
        pin: &crate::workflow::resident_supervisor::writer_request::RegionalPin,
        preferences: crate::storage::sync::selected::RequestPreferences,
        engine: &mut E,
    ) -> Result<()> {
        let events = Rc::new(RefCell::new(vec![]));
        let backend =
            super::super::selected_backend::RefusingBackend::with_resident_releases(vec![]);
        let mut workflow = Workflow::with_device(Box::new(backend), false);
        let (socket, _receiver) = UnixDatagram::pair()?;
        workflow.enable_service_health(ServiceHealth::fixture(socket))?;
        workflow.configure_resident_source(InstalledReaderSelection::fixture(), store)?;
        workflow.resident_source.as_mut().unwrap().factory = Box::new(OwnedFactory {
            source: Some((pin.request().document, pin.request().page)),
            events: events.clone(),
            mode: "reconnect-source-handoff",
            delay: Duration::ZERO,
        });
        let started = preferences.regional_cutoff(60)? - Duration::from_secs(60);
        let result = super::super::selected_resident_reader::receive_fresh_request(
            &mut workflow,
            writer,
            released(started),
            pin,
            preferences,
            engine,
            None,
            "fixture-model",
        );
        assert!(!workflow.runtime_failed());
        let owner = workflow.resident_source.as_ref().unwrap();
        assert!(
            owner.input.is_none() && owner.deadline.is_none(),
            "normal Workflow finalization retired source/input guard"
        );
        assert_eq!(
            &*events.borrow(),
            &["activate", "spawn", "observe", "capture"]
        );
        assert!(
            !writer
                .writer_store()
                .writer_active
                .load(std::sync::atomic::Ordering::Acquire),
            "original Writer owner released only after finalization"
        );
        result
    }

    #[cfg(all(
        feature = "development-resident-bootstrap",
        feature = "development-input-diagnostics"
    ))]
    pub(crate) fn assert_selected_policy_boundaries(mut verify: impl FnMut(bool) -> Result<()>) {
        let expected: [&[&str]; 4] = [
            &[],
            &[],
            &["activate", "spawn"],
            &["activate", "spawn", "observe"],
        ];
        for (boundary, events_expected) in expected.into_iter().enumerate() {
            verify(false).unwrap();
            let (mut workflow, store, base, events, _notify) =
                workflow("reconnect-source-handoff", vec![], Duration::ZERO);
            let owner = workflow.resident_source.as_mut().unwrap();
            let health = workflow.service_health.as_mut().unwrap();
            let result = match boundary {
                0 => owner.activate_at_startup_with_input(
                    health,
                    Some(Instant::now() + Duration::from_secs(10)),
                    || Ok(quiet_guard()),
                    || verify(true),
                ),
                1 => owner.begin_with_check(released(Instant::now()), health, || verify(true)),
                _ => {
                    owner
                        .begin_with_check(released(Instant::now()), health, || verify(false))
                        .unwrap();
                    owner
                        .acquire_with_check(health, |observed| {
                            verify((boundary == 3) == observed.is_some())
                        })
                        .map(|_| ())
                }
            };
            assert!(result.is_err(), "policy boundary {boundary} accepted");
            assert_eq!(
                &*events.borrow(),
                events_expected,
                "policy boundary {boundary}"
            );
            if boundary > 0 {
                crate::workflow::selected_resident_reader::finish_selected_request(&mut workflow)
                    .unwrap();
            }
            drop((workflow, store));
            std::fs::remove_dir_all(base).unwrap();
        }
        verify(false).unwrap();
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
    #[cfg(feature = "installed-resident-output")]
    mod installed_reader_memory;
    #[cfg(feature = "installed-resident-output")]
    mod installed_writer_memory;
    #[cfg(feature = "installed-resident-output")]
    mod shared_source_submission;
    #[cfg(feature = "installed-resident-output")]
    pub(in crate::workflow) use shared_source_submission::{
        circled_draft_model, current_page_save_model, diagram_draft_model,
        reviewed_circled_draft_model, RegionShape,
    };

    #[cfg(feature = "installed-resident-output")]
    #[test]
    fn writer_slot_read_failure_preserves_each_enabled_corner_action() {
        let releases = vec![released(Instant::now()), released(Instant::now())];
        let mode = "reconnect-source-handoff";
        let (mut workflow, store, base, events, _notify) = workflow(mode, releases, Duration::ZERO);
        let fixture = Fixture::new();
        let runtime = fixture
            .start_with_store(store.clone(), mode, Duration::from_secs(5))
            .unwrap();
        let owner = workflow.resident_source.as_mut().unwrap();
        owner.selection = InstalledReaderSelection::fixture_with_installed_output();
        owner.session = Some(Box::new(OwnedSession {
            runtime,
            _fixture: fixture,
            events: events.clone(),
            delivery_fault: false,
            observe_file_change: None,
            refinement_slot: None,
            writer_slot_fault: true,
            writer_slot: None,
        }));
        for reader_enabled in [false, true] {
            let config = serde_json::from_value(serde_json::json!({
                "product_settings": {"reader_enabled": reader_enabled, "writer_enabled": true}
            }))
            .unwrap();
            assert_eq!(
                workflow.wait_for_idle_batch(None, Some(&config)).unwrap(),
                reader_enabled
            );
        }
        assert_eq!(
            &*events.borrow(),
            &["writer slot unavailable", "writer slot unavailable"]
        );
        events.borrow_mut().push("current-target-writer-queued");
        let source = workflow.acquire_reader_evidence().unwrap();
        assert!(workflow
            .selected_resident_conversation(&source, true)
            .unwrap()
            .is_none());
        assert!(events.borrow().contains(&"current-target-writer-queued"));
        workflow.finish_request().unwrap();
        drop((source, workflow, store));
        std::fs::remove_dir_all(base).unwrap();
    }

    #[cfg(feature = "installed-resident-output")]
    #[test]
    fn writer_only_can_capture_an_unqueued_corner_then_accepts_blank_start() {
        let releases = vec![
            released(Instant::now()),
            ReleasedReaderInput {
                gesture: ResidentGesture::BlankStart,
                ..released(Instant::now())
            },
        ];
        let (mut workflow, store, base, _events, _notify) =
            workflow("reconnect-source-handoff", releases, Duration::ZERO);
        workflow.resident_source.as_mut().unwrap().selection =
            InstalledReaderSelection::fixture_with_installed_output();
        let config = serde_json::from_value(serde_json::json!({
            "product_settings": { "reader_enabled": false, "writer_enabled": true }
        }))
        .unwrap();
        assert!(workflow.wait_for_idle_batch(None, Some(&config)).unwrap());
        let source = workflow.acquire_reader_evidence().unwrap();
        assert!(workflow
            .selected_resident_conversation(&source, true)
            .unwrap()
            .is_none());
        workflow.finish_request().unwrap();

        assert!(workflow.wait_for_idle_batch(None, Some(&config)).unwrap());
        let source = workflow.acquire_reader_evidence().unwrap();
        assert!(matches!(
            workflow
                .selected_resident_conversation(&source, true)
                .unwrap(),
            Some(super::super::resident_output::SelectedConversationRequest::BlankStart(None))
        ));
        workflow.finish_request().unwrap();
        drop((source, workflow, store));
        std::fs::remove_dir_all(base).unwrap();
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
        #[cfg(feature = "installed-resident-output")]
        selected_first_answer: Option<FirstAnswerFixture>,
        #[cfg(feature = "installed-resident-output")]
        selected_blank_start: bool,
        #[cfg(feature = "installed-resident-output")]
        selected_previous: Option<String>,
        #[cfg(feature = "installed-resident-output")]
        selected_native_fixture: bool,
        conversation: Rc<Cell<Option<ConversationId>>>,
        confirmed_source: bool,
        refuse_new_reader_text: bool,
        #[cfg(feature = "installed-resident-output")]
        refuse_writer_text: bool,
        successor: Option<SuccessorProbe>,
        #[cfg(feature = "installed-resident-output")]
        insertion_source: Option<ConversationId>,
        #[cfg(feature = "installed-resident-output")]
        rendered_text: Option<Rc<RefCell<Vec<String>>>>,
        #[cfg(feature = "installed-resident-output")]
        rendered_pages: Option<Rc<RefCell<Vec<remarkable_open_sdk::PageKey>>>>,
        #[cfg(feature = "installed-resident-output")]
        saved_reader_scene: Option<Rc<RefCell<Vec<String>>>>,
        #[cfg(feature = "installed-resident-output")]
        editor_answer: bool,
        #[cfg(feature = "installed-resident-output")]
        reader_switch: Option<PathBuf>,
        #[cfg(feature = "installed-resident-output")]
        saved_reader_procedure: Option<&'static str>,
        #[cfg(feature = "installed-resident-output")]
        native_question_scene: bool,
        #[cfg(feature = "installed-resident-output")]
        fail_after_answer_input: bool,
        #[cfg(feature = "installed-resident-output")]
        expire_after_question: bool,
        #[cfg(feature = "installed-resident-output")]
        save_question_on_input: bool,
        #[cfg(feature = "installed-resident-output")]
        legacy_answer_binding: bool,
        #[cfg(feature = "installed-resident-output")]
        title_events: Option<Events>,
        #[cfg(feature = "installed-resident-output")]
        unavailable_title_watch: Cell<bool>,
        #[cfg(feature = "installed-resident-output")]
        fail_title_input: bool,
        #[cfg(feature = "installed-resident-output")]
        old_binding_producer: bool,
        #[cfg(feature = "installed-resident-output")]
        edit_before_reader_input: bool,
        #[cfg(feature = "installed-resident-output")]
        admitted_session: Option<String>,
        #[cfg(feature = "installed-resident-output")]
        admitted_profile: Option<String>,
        #[cfg(feature = "installed-resident-output")]
        report_binding_session: bool,
        #[cfg(feature = "installed-resident-output")]
        book_edit_on_navigation: Option<PathBuf>,
        #[cfg(feature = "installed-resident-output")]
        early_source: Option<(ReaderFacts, Rc<RefCell<Option<String>>>)>,
        #[cfg(feature = "installed-resident-output")]
        ordinary_source_fixture: Option<PathBuf>,
        #[cfg(feature = "installed-resident-output")]
        stock_notebook_page: Option<StockNotebookProbe>,
        #[cfg(feature = "installed-resident-output")]
        stock_navigation: Option<Rc<RefCell<Vec<LogicalDirection>>>>,
        #[cfg(feature = "installed-resident-output")]
        stock_swipe_events: Option<Events>,
        #[cfg(feature = "installed-resident-output")]
        native_insert_with_swipes: bool,
        #[cfg(feature = "installed-resident-output")]
        reject_stock_neighbor: bool,
        #[cfg(feature = "installed-resident-output")]
        ordinary_neighbor: bool,
        #[cfg(feature = "installed-resident-output")]
        stock_content_after_append: Option<(PathBuf, Vec<u8>)>,
        #[cfg(feature = "installed-resident-output")]
        unwritten_scene_root: Option<PathBuf>,
        #[cfg(feature = "installed-resident-output")]
        first_scene_save: Option<shared_source_submission::FirstSceneSave>,
        #[cfg(feature = "installed-resident-output")]
        leave_on_recovery_rejection: Option<(PathBuf, [ConversationId; 2])>,
    }

    #[cfg(feature = "installed-resident-output")]
    struct StockNotebookProbe {
        selection: PathBuf,
        target: Uuid,
        observed_order: Option<Vec<Uuid>>,
    }

    struct SuccessorProbe {
        position: PathBuf,
        interrupt_restore: bool,
    }

    #[cfg(feature = "installed-resident-output")]
    struct RecordedOutput {
        text: Rc<RefCell<Vec<String>>>,
        pages: Option<Rc<RefCell<Vec<remarkable_open_sdk::PageKey>>>>,
        target: remarkable_open_sdk::PageKey,
    }

    #[cfg(feature = "installed-resident-output")]
    impl ResidentRenderer for RecordedOutput {
        fn render(&mut self, text: &str, lease: &mut DevelopmentTargetLease<'_>) -> Result<()> {
            // Model the shortcut independently of how the lease groups the keys.
            let prepare = ((lease.selected_target || lease.owner.opened_page_is_new())
                && matches!(text, "ReMarkableBuddies\n\n" | "ReMarkable"))
            .then_some(|pulse: &mut dyn FnMut() -> Result<()>| pulse());
            lease.keyboard_input(prepare, |pulse| {
                pulse()?;
                self.text.borrow_mut().push(text.to_owned());
                if let Some(pages) = &self.pages {
                    pages.borrow_mut().push(self.target);
                }
                pulse()
            })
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

        let (mut workflow, store, base, _events, _notify) = workflow(
            "reconnect-source-handoff",
            vec![released(Instant::now())],
            Duration::ZERO,
        );
        workflow.resident_source.as_mut().unwrap().selection =
            InstalledReaderSelection::fixture_with_installed_output();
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
        assert_eq!(answer.outcome, Outcome::Failed);
        let context = ledger
            .reader_prior_context(
                records.clone(),
                None,
                None,
                None,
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
            None,
            &crate::config::Personalization::default()
                .snapshot()
                .unwrap(),
            crate::conversation::receiving::answer::FollowupPolicy::for_request(
                false,
                true,
                Default::default(),
                "Why again?",
            ),
            None,
            &mut || Ok(()),
        )
        .unwrap();
        let (payload, images) = continuation.observed.unwrap();
        let mut expected_history = serde_json::json!([question]);
        expected_history[0]["input"] = serde_json::json!("handwriting");
        assert_eq!(payload["history"], expected_history);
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
        // A new conversation note can use the same inferred subject without
        // sending Writer any of the four images or rewriting the question.
        let mut note = serde_json::json!({});
        crate::writer::add_conversation_subject(&mut note, &context);
        let expected = retained_subject.map(|subject| {
            serde_json::json!({
                "source": capture.id, "turn": question.id, "subject": subject
            })
        });
        assert_eq!(note.get("inferred_overview"), expected.as_ref());
        let mut excluded = context;
        excluded.turns.clear();
        let mut note = serde_json::json!({});
        crate::writer::add_conversation_subject(&mut note, &excluded);
        assert!(note.get("inferred_overview").is_none());
        drop(ledger);
        std::fs::remove_dir_all(base).unwrap();
    }

    #[cfg(feature = "installed-resident-output")]
    impl RecognitionProbe {
        fn selected_fixture_receipt(
            &self,
            conversation: ConversationId,
            operation: ConversationId,
            source: &ReaderFacts,
            target: &ReaderFacts,
            request_fingerprint: String,
            persisted_revision: String,
        ) -> Result<crate::conversation::BindingReceipt> {
            use crate::conversation::{BindingAcquisition, BindingReceipt, SourceObservation};
            let stored = |uuid: Uuid| ConversationId::from_bytes(*uuid.as_bytes());
            let document = stored(target.page().document);
            let page = stored(target.page().page);
            Ok(BindingReceipt {
                operation,
                conversation,
                request_fingerprint,
                adapter_fingerprint: "installed output fixture".into(),
                source: SourceObservation {
                    document,
                    page: stored(source.page().page),
                    session: self
                        .admitted_session
                        .clone()
                        .context("fixture runtime absent")?,
                    visit: operation.to_string(),
                    content_revision: None,
                    order_revision: None,
                    capability_revision: self
                        .admitted_profile
                        .clone()
                        .context("fixture profile absent")?,
                    evidence_procedure: "installed output fixture".into(),
                },
                intended_target: Some(page),
                observed_document: document,
                observed_page: page,
                expected_order: source.order().iter().copied().map(stored).collect(),
                observed_order: target.order().iter().copied().map(stored).collect(),
                persisted_revision,
                observed_ms: 1,
                evidence_origin: "installed-native-guarded-v1".into(),
                acquisition: BindingAcquisition::Inserted,
            })
        }

        fn bind_fixture_page(
            &self,
            ledger: &Ledger,
            conversation: ConversationId,
            target: &ReaderFacts,
            attempt: Option<&super::super::resident_client::HistoricalAttempt>,
            stock_capture: Option<(&[u8], ConversationId)>,
        ) -> Result<()> {
            use crate::conversation::{
                BindingAcquisition, BindingReceipt, ExpectedHeads, SourceObservation,
            };
            let (source, _) = self
                .early_source
                .as_ref()
                .context("fixture source absent")?;
            let stored = |uuid: Uuid| ConversationId::from_bytes(*uuid.as_bytes());
            let operation = if let Some((_, operation)) = stock_capture {
                operation
            } else {
                attempt.map_or_else(ConversationId::new_v4, |attempt| {
                    stored(attempt.request.frame().operation.0)
                })
            };
            let fingerprint = attempt.map_or_else(
                || "open-before-model-fixture".into(),
                |attempt| crate::storage::digest(attempt.request.encoded()),
            );
            let persisted_revision = if let Some((capture, _)) = stock_capture {
                let root = self
                    .ordinary_source_fixture
                    .as_ref()
                    .context("fixture notebook absent")?;
                super::super::resident_output::development::test_live_stock_revision(
                    root, source, target, capture,
                )?
            } else {
                match &self.unwritten_scene_root {
                Some(root) if attempt.is_some() => {
                    super::super::resident_output::development::test_recovered_notebook_revision(
                        root, target,
                    )?
                }
                Some(root) => {
                    use super::super::resident_output::development::{
                        test_observe_notebook_revision, test_unwritten_notebook_revision,
                    };
                    let revision = test_unwritten_notebook_revision(root, target)?;
                    if self.first_scene_save
                        == Some(shared_source_submission::FirstSceneSave::BeforeBinding)
                    {
                        std::fs::write(
                            root.join(target.page().document.to_string())
                                .join(format!("{}.rm", target.page().page)),
                            shared_source_submission::EMPTY_FIRST_SCENE,
                        )?;
                        test_observe_notebook_revision(root, target)?
                    } else {
                        revision
                    }
                }
                None => "fixture-scene".into(),
            }
            };
            ledger.bind(
                operation,
                ledger.expected(Namespace::Conversation, conversation)?,
                ExpectedHeads::default(),
                BindingReceipt {
                    operation,
                    conversation,
                    request_fingerprint: fingerprint,
                    adapter_fingerprint: crate::storage::digest(if self.old_binding_producer {
                        b"old adapter"
                    } else {
                        b"adapter"
                    }),
                    source: SourceObservation {
                        document: stored(source.page().document),
                        page: stored(source.page().page),
                        session: self
                            .admitted_session
                            .as_deref()
                            .unwrap_or("prior-tablet-session")
                            .into(),
                        visit: operation.to_string(),
                        content_revision: None,
                        order_revision: None,
                        capability_revision: crate::storage::digest(if self.old_binding_producer {
                            b"old profile"
                        } else {
                            b"profile"
                        }),
                        evidence_procedure: if self.legacy_answer_binding {
                            "installed-full-admission-fresh-observe-guarded-v1"
                        } else {
                            crate::workflow::resident_output::development::UNIFIED_BINDING_PROCEDURE
                        }
                        .into(),
                    },
                    intended_target: Some(stored(target.page().page)),
                    observed_document: stored(target.page().document),
                    observed_page: stored(target.page().page),
                    expected_order: source.order().iter().copied().map(stored).collect(),
                    observed_order: target.order().iter().copied().map(stored).collect(),
                    persisted_revision,
                    observed_ms: 3,
                    evidence_origin: "installed-native-guarded-v1".into(),
                    acquisition: if self.legacy_answer_binding {
                        BindingAcquisition::ExistingAdjacent
                    } else {
                        BindingAcquisition::Inserted
                    },
                },
            )?;
            Ok(())
        }
    }

    #[cfg(feature = "installed-resident-output")]
    struct RecordedFirstAnswer {
        output: RecordedOutput,
        lose_ack: bool,
        scene: Rc<RefCell<Vec<String>>>,
        depart: Option<std::path::PathBuf>,
        previous: Option<String>,
        writer_edit: Option<&'static str>,
    }

    #[cfg(feature = "installed-resident-output")]
    use crate::workflow::resident_output::ReaderSaveObservation;

    #[cfg(feature = "installed-resident-output")]
    struct ReusedQuestionSave(
        shared_source_submission::SavedScene,
        crate::device::stock_reader::Selection,
    );

    #[cfg(feature = "installed-resident-output")]
    impl ReaderSaveObservation for ReusedQuestionSave {
        fn prior_transcript(&self) -> Option<String> {
            self.0.prior_transcript()
        }

        fn verify_prewrite(&mut self) -> Result<()> {
            self.0.verify_prewrite()
        }

        fn confirm_writer_draft(
            &mut self,
            expected: &str,
            deadline: Instant,
            progress: &mut dyn FnMut() -> Result<()>,
        ) -> Result<Option<crate::workflow::resident_output::ReaderReplySave>> {
            self.0
                .confirm_writer_draft(expected, deadline, progress)?
                .map(|reply| reply.on_reused_page(&self.1))
                .transpose()
        }

        fn confirm_question(
            &mut self,
            expected: &str,
            deadline: Instant,
            progress: &mut dyn FnMut() -> Result<()>,
        ) -> Result<()> {
            self.0.confirm_question(expected, deadline, progress)
        }

        fn observe(
            &mut self,
            expected: &str,
        ) -> Result<Option<crate::conversation::SourceObservation>> {
            let Some(mut observation) = self.0.observe(expected)? else {
                return Ok(None);
            };
            let saved = self.0.scene.borrow();
            let text = saved
                .last()
                .context("fixture reused question scene absent")?;
            let bytes = crate::workflow::orchestrator::stock_reader::staged_question_scene(text);
            observation.content_revision = Some(crate::storage::digest(&bytes));
            Ok(Some(observation))
        }

        fn observe_released(
            &mut self,
            expected: &str,
            shared_answer: bool,
        ) -> Result<Option<(crate::workflow::resident_output::ReaderReplySave, bool)>> {
            if !shared_answer {
                return self.0.observe_released(expected, false);
            }
            self.0
                .observe_released(expected, true)?
                .map(|(reply, here)| reply.on_reused_page(&self.1).map(|saved| (saved, here)))
                .transpose()
        }
    }

    #[cfg(feature = "installed-resident-output")]
    impl RecordedFirstAnswer {
        fn render_recorded(
            &mut self,
            text: ResidentOutputText<'_>,
            lease: &mut DevelopmentTargetLease<'_>,
            after_heading: bool,
        ) -> Result<Option<String>> {
            use super::super::resident_output::development::{
                test_keyboard_text, unified_stock_reader_text,
            };
            let typed = if self.previous.is_some()
                && matches!(text, ResidentOutputText::WriterSourceDraft(_))
            {
                unified_stock_reader_text(false, text, |_| true)
            } else {
                test_keyboard_text(text, !after_heading && self.previous.is_none())
                    .context("selected fixture text does not fit")?
            };
            if matches!(text, ResidentOutputText::Plain(""))
                && matches!(lease.reply_save, ReplySavePhase::Inactive)
            {
                // Model the saved recognition heading independently of the reply.
                self.output.render(&typed, lease)?;
                assert_eq!(
                    lease.steps, 1,
                    "Shared shortcut and title must stay together"
                );
                self.scene.borrow_mut().push(typed.clone());
            } else if matches!(text, ResidentOutputText::ReaderQuestion { .. }) {
                if let Some(switch) = self.depart.take() {
                    lease.step(|_| {
                        std::fs::write(
                            switch,
                            serde_json::to_vec(&[
                                ConversationId::new_v4(),
                                ConversationId::new_v4(),
                            ])?,
                        )?;
                        Ok(())
                    })?;
                }
                self.output.render(&typed, lease)?;
                if let Some(previous) = &self.previous {
                    self.scene
                        .replace(vec![shared_source_submission::scene_with_exchange(
                            previous, &typed,
                        )]);
                } else {
                    self.scene.borrow_mut().push(typed.clone());
                }
            } else {
                self.render(&typed, lease)?;
                if matches!(text, ResidentOutputText::Plain("")) {
                    assert_eq!(lease.steps, 2, "Blank Start checks each input separately");
                }
                lease.after_text_release(Ok(()))?;
                if matches!(text, ResidentOutputText::WriterSourceDraft(_)) {
                    let saved = if after_heading {
                        self.scene.borrow().concat() + &typed
                    } else if let Some(previous) = &self.previous {
                        shared_source_submission::scene_with_exchange(previous, &typed)
                    } else {
                        typed.clone()
                    };
                    let saved = match self.writer_edit {
                        Some(edit) => saved.replacen("\n\n", &format!("\n{edit}\n"), 1),
                        None => saved,
                    };
                    if after_heading || self.previous.is_some() {
                        self.scene.replace(vec![saved]);
                    } else {
                        self.scene.borrow_mut().push(saved);
                    }
                }
            }
            Ok(Some(typed))
        }
    }

    #[cfg(feature = "installed-resident-output")]
    impl ResidentRenderer for RecordedFirstAnswer {
        fn editor_tail_fits(&self, text: &str) -> Option<bool> {
            // Model the insertion point after the first saved heading. The
            // unsent edit is saved together with the complete Writer note.
            let heading = "ReMarkableBuddies\n\n";
            (self.writer_edit.is_some() && self.scene.borrow().concat() == heading)
                .then(|| super::reader_edit_fits(heading, text, ""))
        }

        fn render(&mut self, text: &str, lease: &mut DevelopmentTargetLease<'_>) -> Result<()> {
            self.output.render(text, lease)?;
            ensure!(!self.lose_ack, "fixture lost first output acknowledgment");
            Ok(())
        }

        fn render_output(
            &mut self,
            text: ResidentOutputText<'_>,
            lease: &mut DevelopmentTargetLease<'_>,
        ) -> Result<Option<String>> {
            self.render_recorded(text, lease, false)
        }

        fn render_after_heading(
            &mut self,
            text: ResidentOutputText<'_>,
            lease: &mut DevelopmentTargetLease<'_>,
        ) -> Result<Option<String>> {
            if matches!(text, ResidentOutputText::ReaderQuestion { .. }) {
                assert_eq!(
                    self.editor_tail_fits(""),
                    None,
                    "question fell back to typing"
                );
            }
            self.render_recorded(text, lease, true)
        }

        fn render_reader_tail(
            &mut self,
            text: &str,
            lease: &mut DevelopmentTargetLease<'_>,
        ) -> Result<Option<String>> {
            self.render(text, lease)?;
            lease.after_text_release(Ok(()))?;
            if text.starts_with("About: ") && text.contains("\nQ: ") && !text.contains("\nA: ") {
                assert_eq!(self.editor_tail_fits(text), Some(true));
                self.scene.borrow_mut().push(text.to_owned());
            } else if let Some(edit) = self.writer_edit.filter(|_| text.starts_with("Q: ")) {
                assert_eq!(self.editor_tail_fits(text), Some(true));
                assert!(text.chars().count() > 512 && !text.is_ascii());
                self.scene
                    .replace(vec![format!("ReMarkableBuddies\n{edit}\n{text}")]);
            }
            Ok(Some(text.to_owned()))
        }
    }

    impl ResidentOutputBackend for RecognitionProbe {
        fn needs_rendered_capture(&self) -> bool {
            false
        }

        #[cfg(feature = "installed-resident-output")]
        fn prepare_selected_first_answer(
            &mut self,
            runtime: &RuntimeIdentity,
            target: &ReaderFacts,
            binding: &crate::conversation::BindingReceipt,
            text: ResidentOutputText<'_>,
        ) -> Result<Option<crate::workflow::resident_output::SelectedFirstRenderer>> {
            let Some(fixture) = &self.selected_first_answer else {
                return Ok(None);
            };
            assert!(
                fixture.writes.borrow().is_empty(),
                "first selected answer already dispatched"
            );
            assert_eq!(
                binding.observed_page.as_bytes(),
                target.page().page.as_bytes()
            );
            let scene = fixture.saved.clone().unwrap_or_default();
            Ok(Some(
                crate::workflow::resident_output::SelectedFirstRenderer {
                    renderer: Box::new(RecordedFirstAnswer {
                        output: RecordedOutput {
                            text: fixture.writes.clone(),
                            pages: None,
                            target: target.page(),
                        },
                        // A clarification can have a notice watcher without an answer.
                        lose_ack: fixture.saved.is_none()
                            && (!matches!(text, ResidentOutputText::Plain(_))
                                || (matches!(text, ResidentOutputText::Plain(""))
                                    && !self.selected_blank_start)),
                        scene: scene.clone(),
                        previous: None,
                        writer_edit: fixture.early_draft,
                        depart: fixture.depart_during_question.then(|| {
                            self.successor
                                .as_ref()
                                .unwrap()
                                .position
                                .with_file_name("source-switch")
                        }),
                    }),
                    watch: Box::new(shared_source_submission::SavedScene {
                        switch: None,
                        hold_for_handoff: fixture.save_question_on_departure,
                        question_save_pending: false,
                        scene,
                        native_scene: fixture.notice.is_some(),
                        immediate_writes: true,
                        previous: String::new(),
                        session: runtime_session(runtime),
                        document: binding.observed_document,
                        page: binding.observed_page,
                        evidence_procedure: if fixture.notice.is_some() || self.selected_blank_start
                        {
                            crate::conversation::INSTALLED_SUBMITTED_READBACK
                        } else if fixture.early_draft.is_some() || self.selected_native_fixture {
                            crate::conversation::INSTALLED_FIRST_COMPOSER_READBACK
                        } else {
                            "installed-quiet-fresh-scene-exact-readback-v1"
                        },
                    }),
                },
            ))
        }

        #[cfg(feature = "installed-resident-output")]
        fn prepare_selected_reused_question(
            &mut self,
            runtime: &RuntimeIdentity,
            target: &ReaderFacts,
            binding: &crate::conversation::SelectedBindingCandidate,
            reader: &crate::conversation::SelectedAdmission,
        ) -> Result<Option<crate::workflow::resident_output::SelectedReusedRenderer>> {
            use crate::workflow::{
                orchestrator::stock_reader::staged_question_scene,
                resident_output::{SelectedFirstRenderer, SelectedReusedRenderer},
            };

            let (Some(fixture), Some(previous)) =
                (&self.selected_first_answer, &self.selected_previous)
            else {
                return Ok(None);
            };
            let scene = fixture
                .saved
                .clone()
                .context("missing reused save fixture")?;
            let receipt = binding.receipt();
            let opened = crate::device::stock_reader::Selection {
                facts: target.clone(),
                session: format!("{}:{}", runtime.pid, runtime.start_ticks),
                visit: "fixture-open-page-visit".into(),
                template: "Blank".into(),
                pdf: None,
            };
            let bytes = staged_question_scene(previous);
            let revision = crate::storage::digest(&bytes);
            let native = crate::conversation::SourceObservation {
                document: receipt.observed_document,
                page: receipt.observed_page,
                session: runtime_session(runtime),
                visit: opened.visit.clone(),
                content_revision: Some(revision.clone()),
                order_revision: None,
                capability_revision: runtime_fingerprint(&runtime.profile_sha256),
                evidence_procedure: "installed-saved-draft-v1".into(),
            };
            let (before, after) = crate::workflow::orchestrator::stock_reader::StockTypedBaseline::shared_handwritten_boundary(
                reader, binding, &native, &opened.order(), &bytes,
            )?.context("Fixture previous reply is no longer current")?;
            assert_eq!(before + &after, *previous);
            let admission = SelectedFirstOutputTarget::for_reused_native_fixture(
                binding, &opened, &revision, &native,
            )?;
            Ok(Some(SelectedReusedRenderer {
                output: SelectedFirstRenderer {
                    renderer: Box::new(RecordedFirstAnswer {
                        output: RecordedOutput {
                            text: fixture.writes.clone(),
                            pages: None,
                            target: target.page(),
                        },
                        lose_ack: false,
                        scene: scene.clone(),
                        depart: None,
                        previous: Some(previous.clone()),
                        writer_edit: None,
                    }),
                    watch: Box::new(ReusedQuestionSave(
                        shared_source_submission::SavedScene {
                            switch: None,
                            hold_for_handoff: false,
                            question_save_pending: false,
                            scene,
                            native_scene: false,
                            immediate_writes: false,
                            previous: previous.clone(),
                            session: runtime_session(runtime),
                            document: receipt.observed_document,
                            page: receipt.observed_page,
                            evidence_procedure: crate::conversation::INSTALLED_SUBMITTED_READBACK,
                        },
                        opened,
                    )),
                },
                admission,
            }))
        }

        #[cfg(feature = "installed-resident-output")]
        fn admit_selected_first_source(
            &mut self,
            source: &ReaderFacts,
            capture: &HistoricalCapture,
        ) -> Result<()> {
            assert_eq!(source, capture.before());
            if self.stock_notebook_page.is_some() {
                self.early_source = Some((source.clone(), Rc::new(RefCell::new(None))));
            }
            Ok(())
        }

        #[cfg(feature = "installed-resident-output")]
        fn selected_first_page_receipt(
            &self,
            attempt: &super::super::resident_client::HistoricalAttempt,
            target: &ReaderFacts,
            _recovered_png: Option<&[u8]>,
        ) -> Result<crate::conversation::BindingReceipt> {
            let frame = attempt.request.frame();
            let insertion = attempt
                .possible_insertion()
                .context("fixture insertion absent")?;
            assert!(
                matches!(&attempt.reply, Some(Reply::InsertionObserved { target: observed, after_order })
                if *observed == target.page() && after_order == target.order())
            );
            let revision = match &self.unwritten_scene_root {
                Some(root) => {
                    super::super::resident_output::development::test_unwritten_notebook_revision(
                        root, target,
                    )?
                }
                None => "fixture blank scene".into(),
            };
            self.selected_fixture_receipt(
                attempt.conversation,
                ConversationId::from_bytes(*frame.operation.0.as_bytes()),
                &insertion.source,
                target,
                crate::storage::digest(attempt.request.encoded()),
                revision,
            )
        }

        #[cfg(feature = "installed-resident-output")]
        fn selected_stock_first_page_receipt(
            &self,
            conversation: ConversationId,
            target: &ReaderFacts,
            png: &[u8],
            operation: ConversationId,
        ) -> Result<crate::conversation::BindingReceipt> {
            let (source, _) = self
                .early_source
                .as_ref()
                .context("fixture source absent")?;
            let revision = super::super::resident_output::development::test_live_stock_revision(
                self.ordinary_source_fixture
                    .as_deref()
                    .context("stock scenes absent")?,
                source,
                target,
                png,
            )?;
            self.selected_fixture_receipt(
                conversation,
                operation,
                source,
                target,
                crate::storage::digest(png),
                revision,
            )
        }

        #[cfg(feature = "installed-resident-output")]
        fn saved_neighbor_is_ordinary(&self, facts: &ReaderFacts) -> Result<bool> {
            use super::super::resident_output::development::NativeOutputBackend;
            use std::os::unix::fs::MetadataExt;
            let Some(root) = self.ordinary_source_fixture.as_ref() else {
                return Ok(false);
            };
            let owner = std::fs::metadata(root)?;
            NativeOutputBackend::saved_notebook_neighbor(root, (owner.uid(), owner.gid()), facts)
        }

        #[cfg(feature = "installed-resident-output")]
        fn selected_neighbor_is_ordinary(
            &self,
            facts: &ReaderFacts,
            capture: &HistoricalCapture,
        ) -> Result<bool> {
            assert_eq!(facts, capture.before());
            Ok(true)
        }
        #[cfg(feature = "installed-resident-output")]
        fn can_stage_title(&self, _: &ReaderFacts) -> bool {
            if let Some(events) = &self.title_events {
                events.borrow_mut().push("title admitted");
                return true;
            }
            false
        }

        #[cfg(feature = "installed-resident-output")]
        fn watch_reader_save(
            &self,
            runtime: &RuntimeIdentity,
            facts: &ReaderFacts,
            binding: &HistoricalPageAssociation,
        ) -> Result<Option<Box<dyn crate::workflow::resident_output::ReaderSaveObservation>>>
        {
            if self.unavailable_title_watch.replace(false) {
                return Ok(None);
            }
            let Some(scene) = &self.saved_reader_scene else {
                return Ok(None);
            };
            use shared_source_submission::{FirstSceneSave, EMPTY_FIRST_SCENE};
            if let (
                Some(root),
                Some(save @ (FirstSceneSave::BeforeBinding | FirstSceneSave::BeforeInput)),
            ) = (&self.unwritten_scene_root, self.first_scene_save)
            {
                if save == FirstSceneSave::BeforeInput {
                    std::fs::write(
                        root.join(facts.page().document.to_string())
                            .join(format!("{}.rm", facts.page().page)),
                        EMPTY_FIRST_SCENE,
                    )?;
                }
                super::super::resident_output::development::test_first_notebook_save_baseline(
                    root,
                    facts,
                    &binding.receipt().persisted_revision,
                )?;
            }
            let previous = scene.borrow().last().cloned().unwrap_or_default();
            let target = facts.page();
            let session = runtime_session(runtime);
            let session = if self.report_binding_session {
                let earlier = &binding.receipt().source.session;
                assert_ne!(&session, earlier);
                earlier.clone()
            } else {
                session
            };
            Ok(Some(Box::new(shared_source_submission::SavedScene {
                switch: self.reader_switch.clone(),
                hold_for_handoff: false,
                question_save_pending: self.expire_after_question,
                native_scene: self.native_question_scene,
                scene: scene.clone(),
                immediate_writes: self
                    .rendered_text
                    .as_ref()
                    .is_some_and(|writes| Rc::ptr_eq(writes, scene)),
                previous,
                session,
                document: ConversationId::from_bytes(*target.document.as_bytes()),
                page: ConversationId::from_bytes(*target.page.as_bytes()),
                evidence_procedure: self
                    .saved_reader_procedure
                    .unwrap_or("fixture-quiet-fresh-scene"),
            })))
        }

        #[cfg(feature = "installed-resident-output")]
        fn watch_reused_reader_save(
            &self,
            runtime: &RuntimeIdentity,
            facts: &ReaderFacts,
            binding: &HistoricalPageAssociation,
        ) -> Result<Option<Box<dyn crate::workflow::resident_output::ReaderSaveObservation>>>
        {
            self.watch_reader_save(runtime, facts, binding)
        }

        #[cfg(feature = "installed-resident-output")]
        fn opens_submission_page(&self) -> bool {
            self.early_source.is_some()
        }

        #[cfg(feature = "installed-resident-output")]
        fn bind_opened_page(
            &mut self,
            ledger: &Ledger,
            conversation: ConversationId,
            target: &ReaderFacts,
            stock_capture: Option<(&[u8], ConversationId)>,
        ) -> Result<()> {
            self.bind_fixture_page(ledger, conversation, target, None, stock_capture)
        }

        #[cfg(feature = "installed-resident-output")]
        fn bind_recovered_opened_page(
            &mut self,
            ledger: &Ledger,
            attempt: &super::super::resident_client::HistoricalAttempt,
            target: &ReaderFacts,
            _: &[u8],
            progress: &mut dyn FnMut() -> Result<()>,
        ) -> Result<()> {
            progress()?;
            let result =
                self.bind_fixture_page(ledger, attempt.conversation, target, Some(attempt), None);
            if let Some((signal, destination)) =
                self.leave_on_recovery_rejection.as_ref().filter(|_| {
                    result.as_ref().is_err_and(|error| {
                        error.is::<crate::device::native_text::PageContainsContent>()
                    })
                })
            {
                std::fs::write(signal, serde_json::to_vec(destination)?)?;
            }
            result
        }

        #[cfg(feature = "installed-resident-output")]
        fn require_recovered_opened_revision(
            &self,
            facts: &ReaderFacts,
            revision: &str,
        ) -> Result<()> {
            use super::super::resident_output::development::test_recovered_notebook_revision;
            let root = self
                .unwritten_scene_root
                .as_ref()
                .context("fixture notebook absent")?;
            ensure!(
                test_recovered_notebook_revision(root, facts)? == revision,
                "fixture scene changed"
            );
            Ok(())
        }

        #[cfg(feature = "installed-resident-output")]
        fn observes_unwritten_scene(&self, facts: &ReaderFacts) -> Result<bool> {
            let Some(root) = &self.unwritten_scene_root else {
                return Ok(false);
            };
            use super::super::resident_output::development::{
                test_observe_notebook_revision, UNWRITTEN_SCENE,
            };
            Ok(test_observe_notebook_revision(root, facts)? == UNWRITTEN_SCENE)
        }

        #[cfg(feature = "installed-resident-output")]
        fn resume_blank_notebook(&mut self, facts: &ReaderFacts, bound: &str) -> Result<bool> {
            use std::os::unix::fs::MetadataExt;

            let Some(root) = &self.unwritten_scene_root else {
                return Ok(false);
            };
            let meta = std::fs::metadata(root)?;
            let revision = super::super::resident_output::development::NativeOutputBackend::resumable_blank_revision(
                root, facts, (meta.uid(), meta.gid()), bound,
            )?;
            Ok(revision.is_some())
        }

        fn supports_page_text(&self, text: ResidentOutputText<'_>, new_page: bool) -> Result<bool> {
            #[cfg(feature = "installed-resident-output")]
            if !new_page && matches!(text, ResidentOutputText::ReaderQuestion { .. }) {
                if let Some(events) = &self.title_events {
                    events.borrow_mut().push("question setup");
                }
            }
            #[cfg(feature = "installed-resident-output")]
            if matches!(
                text,
                ResidentOutputText::Plain(_) | ResidentOutputText::WriterSourceDraft(_)
            ) {
                return Ok(!self.refuse_writer_text
                    && crate::workflow::resident_output::development::fits_test_keyboard(
                        text, new_page,
                    ));
            }
            #[cfg(feature = "installed-resident-output")]
            if self.early_source.is_some() {
                return Ok(!self.refuse_new_reader_text);
            }
            assert!(
                new_page
                    && matches!(
                        text,
                        ResidentOutputText::Reader { .. }
                            | ResidentOutputText::ReaderQuestion { .. }
                    )
            );
            Ok(!self.refuse_new_reader_text)
        }
        #[cfg(feature = "installed-resident-output")]
        fn supports_reader_insertion(&self, _runtime: &RuntimeIdentity) -> bool {
            self.editor_answer
        }
        #[cfg(feature = "installed-resident-output")]
        fn supports_bound_reader_text(
            &self,
            binding: &crate::conversation::BindingReceipt,
            text: ResidentOutputText<'_>,
            new_page: bool,
        ) -> Result<bool> {
            use crate::workflow::resident_output::development::{
                fits_test_bound_keyboard, fits_test_keyboard,
            };
            let fits = fits_test_bound_keyboard(binding, text, new_page);
            if self.legacy_answer_binding {
                assert!(fits_test_keyboard(text, new_page));
                if matches!(text, ResidentOutputText::Plain(_)) {
                    assert!(fits, "the short notice must fit the original binding");
                } else {
                    assert!(!fits, "the legacy markers must exceed the writer limit");
                }
            }
            Ok(fits)
        }

        fn admit(
            &mut self,
            _runtime: &RuntimeIdentity,
            _: Option<&HistoricalPageAssociation>,
            _: Instant,
        ) -> Result<()> {
            #[cfg(feature = "installed-resident-output")]
            {
                self.admitted_session = Some(runtime_session(_runtime));
                self.admitted_profile = Some(runtime_fingerprint(&_runtime.profile_sha256));
            }
            Ok(())
        }

        fn classify(
            &mut self,
            _ledger: &Ledger,
            conversation: ConversationId,
            _: &RuntimeIdentity,
            _facts: &ReaderFacts,
            _pixels: Option<&HistoricalCapture>,
            _blank_start_source: bool,
            _: Instant,
            _: &mut dyn FnMut() -> Result<()>,
        ) -> Result<PageUse> {
            #[cfg(feature = "installed-resident-output")]
            if let Some((source, captured)) = &self.early_source {
                self.conversation.set(Some(conversation));
                let ordinary = || {
                    use super::super::resident_output::development::test_recognizes_ordinary_page;
                    if let Some(root) = &self.ordinary_source_fixture {
                        if !test_recognizes_ordinary_page(
                            root,
                            _facts,
                            _pixels.expect("ordinary recognition needs the page image"),
                            _blank_start_source,
                        )
                        .unwrap_or(false)
                        {
                            return PageUse::Unresolved;
                        }
                    }
                    PageUse::ConfirmedNonBuddy
                };
                if source == _facts
                    || (self.unwritten_scene_root.is_some() && source.page() == _facts.page())
                {
                    *captured.borrow_mut() = Some(crate::storage::digest(
                        _pixels.context("source image missing")?.png(),
                    ));
                    return Ok(ordinary());
                }
                if self.reject_stock_neighbor {
                    return Ok(PageUse::Unresolved);
                }
                if (_pixels.is_none() || self.stock_navigation.is_some() || self.ordinary_neighbor)
                    && !matches!(
                        _ledger.inspect_page_association(
                            conversation,
                            ConversationId::from_bytes(*_facts.page().document.as_bytes()),
                            ConversationId::from_bytes(*_facts.page().page.as_bytes()),
                        )?,
                        crate::conversation::HistoricalPageAssociationInspection::HistoricalCandidate(_)
                    )
                {
                    return Ok(if _pixels.is_none() {
                        PageUse::Unresolved
                    } else if self.native_insert_with_swipes {
                        ordinary()
                    } else {
                        PageUse::ConfirmedNonBuddy
                    });
                }
                return Ok(PageUse::RelevantBuddy);
            }
            let previous = self.conversation.replace(Some(conversation));
            assert!(
                previous.is_none() || (self.successor.is_some() && previous == Some(conversation))
            );
            #[cfg(feature = "installed-resident-output")]
            if self.insertion_source.is_none()
                && self.rendered_text.is_some()
                && self
                    .successor
                    .as_ref()
                    .is_none_or(|probe| probe.position.exists())
            {
                return Ok(PageUse::RelevantBuddy);
            }
            Ok(if self.confirmed_source {
                PageUse::ConfirmedNonBuddy
            } else {
                PageUse::Unresolved
            })
        }

        #[cfg(feature = "installed-resident-output")]
        fn uses_stock_notebook_navigation(&self) -> Result<bool> {
            Ok(self.stock_notebook_page.is_some() || self.stock_navigation.is_some())
        }

        #[cfg(feature = "installed-resident-output")]
        fn requires_stock_append(&self) -> Result<bool> {
            Ok(self.stock_notebook_page.is_some()
                || (self.stock_navigation.is_some() && !self.native_insert_with_swipes))
        }

        #[cfg(feature = "installed-resident-output")]
        fn confirms_notebook_page_deleted(
            &self,
            source: &ReaderFacts,
            target: ConversationId,
        ) -> Result<bool> {
            let root = self
                .ordinary_source_fixture
                .as_ref()
                .context("fixture notebook absent")?;
            let saved = std::fs::read(root.join(format!("{}.content", source.page().document)))?;
            super::super::resident_output::development::NativeOutputBackend::notebook_page_deleted(
                &saved, source, target,
            )
        }

        #[cfg(feature = "installed-resident-output")]
        fn append_stock_notebook(
            &mut self,
            input: RequestInput,
            source: StockAppendSource<'_>,
            data: &std::path::Path,
            _: &RuntimeIdentity,
            _: Instant,
            observation: &mut dyn super::super::resident_output::StockNotebookObservation,
        ) -> Result<(RequestInput, Uuid, ConversationId)> {
            observation.progress()?;
            let probe = self.stock_notebook_page.as_ref().unwrap();
            assert_eq!(source.facts, &self.early_source.as_ref().unwrap().0);
            let operation = crate::device::stock_notebook::fixture_dispatch_claim(data, source)?;
            if let Some(order) = &probe.observed_order {
                if let Some((path, content)) = &self.stock_content_after_append {
                    std::fs::write(path, content)?;
                }
                std::fs::write(
                    &probe.selection,
                    serde_json::to_vec(&(
                        probe.target.to_string(),
                        order.iter().map(ToString::to_string).collect::<Vec<_>>(),
                    ))?,
                )?;
            }
            Ok((input, probe.target, operation))
        }

        #[cfg(feature = "installed-resident-output")]
        fn navigate_stock_adjacent(
            &mut self,
            input: RequestInput,
            source: &ReaderFacts,
            direction: LogicalDirection,
            runtime: &RuntimeIdentity,
            end: Instant,
            observation: &mut dyn super::super::resident_output::StockNotebookObservation,
        ) -> Result<RequestInput> {
            self.stock_navigation
                .as_ref()
                .context("unexpected stock swipe")?
                .borrow_mut()
                .push(direction);
            if let Some(events) = &self.stock_swipe_events {
                events.borrow_mut().push("stock swipe");
            }
            let input = self.navigate(input, direction, runtime, end, &mut || {
                observation.progress()
            })?;
            let probe = self
                .successor
                .as_ref()
                .context("stock navigation fixture absent")?;
            std::fs::write(
                probe.position.with_file_name("stock-selection-lag"),
                source.page().page.to_string(),
            )?;
            Ok(input)
        }

        fn navigate(
            &mut self,
            input: RequestInput,
            direction: LogicalDirection,
            _: &RuntimeIdentity,
            _: Instant,
            progress: &mut dyn FnMut() -> Result<()>,
        ) -> Result<RequestInput> {
            let probe = self.successor.as_ref().expect("unexpected navigation");
            progress()?;
            match direction {
                LogicalDirection::Next => {
                    assert!(!probe.position.exists());
                    std::fs::write(&probe.position, [])?;
                    #[cfg(feature = "installed-resident-output")]
                    if let Some(book) = &self.book_edit_on_navigation {
                        use std::io::Write;
                        std::fs::OpenOptions::new()
                            .append(true)
                            .open(book)?
                            .write_all(b"fixture book changed during navigation")?;
                    }
                }
                LogicalDirection::Previous => {
                    assert!(probe.position.exists());
                    anyhow::ensure!(!probe.interrupt_restore, "fixture navigation interrupted");
                    std::fs::remove_file(&probe.position)?;
                }
            }
            progress()?;
            Ok(input)
        }

        #[cfg(feature = "installed-resident-output")]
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
            let receipt = binding.receipt();
            assert_eq!(
                receipt.observed_document.as_bytes(),
                target.page().document.as_bytes()
            );
            assert_eq!(
                receipt.observed_page.as_bytes(),
                target.page().page.as_bytes()
            );
            if let Some(events) = &self.title_events {
                if first_write && events.borrow().contains(&"publish during heading") {
                    ledger.create(ConversationId::new_v4(), ConversationId::new_v4(), 1)?;
                }
                events.borrow_mut().push("opened renderer");
            }
            self.renderer(
                ledger,
                receipt.conversation,
                runtime,
                target,
                first_write,
                deadline,
                progress,
            )
        }

        fn renderer(
            &mut self,
            _ledger: &Ledger,
            _conversation: ConversationId,
            _: &RuntimeIdentity,
            _target: &ReaderFacts,
            _newly_created: bool,
            _: Instant,
            _: &mut dyn FnMut() -> Result<()>,
        ) -> Result<Box<dyn ResidentRenderer + '_>> {
            #[cfg(feature = "installed-resident-output")]
            if let Some(preview) = &self.rendered_text {
                if let Some(source) = self.insertion_source {
                    assert!(_newly_created);
                    assert_ne!(_target.page().page.as_bytes(), source.as_bytes());
                }
                let output = RecordedOutput {
                    text: preview.clone(),
                    pages: self.rendered_pages.clone(),
                    target: _target.page(),
                };
                if let Some(scene) = &self.saved_reader_scene {
                    if std::mem::take(&mut self.edit_before_reader_input) {
                        scene.borrow_mut().push("Change during the request".into());
                    }
                    return Ok(Box::new(shared_source_submission::SavedSceneOutput {
                        output,
                        newly_created: _newly_created,
                        ledger: Ledger::new(_ledger.store().clone()),
                        conversation: _conversation,
                        fail_after_answer_input: self.fail_after_answer_input,
                        expire_after_question: self.expire_after_question,
                        question_scene: self.save_question_on_input.then(|| scene.clone()),
                        editor_scene: self.editor_answer.then(|| scene.clone()),
                        fail_title_input: self.fail_title_input,
                        edit_at_release: self.saved_reader_procedure
                            == Some(crate::conversation::INSTALLED_SUBMITTED_READBACK),
                    }));
                }
                return Ok(Box::new(output));
            }
            panic!("unexpected renderer request");
        }
    }

    #[cfg(feature = "installed-resident-output")]
    #[test]
    fn writer_places_an_exact_fit_on_a_relevant_page_and_reports_refusal_before_insertion() {
        use crate::workflow::{
            resident_output::{
                development::fits_test_keyboard, format_exchange, ResidentOutputText,
            },
            selected_backend::RefusingBackend,
        };

        let question = "Make a note from this page.";
        let answer = format!(
            "Note\n\n{}",
            "a".repeat(512 - format_exchange(question, "Note\n\n").len())
        );
        assert!(fits_test_keyboard(ResidentOutputText::Plain(&answer), true));
        let draft = format_exchange(question, &answer);
        assert_eq!(draft.len(), 512);
        for role in [
            PageUse::RelevantBuddy,
            PageUse::ConfirmedNonBuddy,
            PageUse::Unresolved,
        ] {
            let (mut workflow, store, base, events, _notify) = workflow(
                "reconnect-source-handoff-current-rejected",
                vec![],
                Duration::ZERO,
            );
            let owner = workflow.resident_source.as_mut().unwrap();
            let health = workflow.service_health.as_mut().unwrap();
            owner.begin(released(Instant::now()), health).unwrap();
            owner.acquire(health).unwrap();
            owner.deliver(health).unwrap();
            let runtime = owner.session.as_ref().unwrap().identity();
            owner.selection = InstalledReaderSelection::fixture_for_output(
                &base.join("output-profile"),
                &runtime,
            )
            .unwrap();
            let ledger = Ledger::new(store.clone());
            let conversation = ConversationId::new_v4();
            ledger
                .create(conversation, ConversationId::new_v4(), 1)
                .unwrap();
            let written = Rc::new(RefCell::new(Vec::new()));
            let probe = RecognitionProbe {
                confirmed_source: role == PageUse::ConfirmedNonBuddy,
                rendered_text: (role == PageUse::RelevantBuddy).then(|| written.clone()),
                ..RecognitionProbe::default()
            };
            workflow.device = Box::new(
                RefusingBackend::with_resident_releases(vec![]).with_test_output(Box::new(probe)),
            );

            let result = workflow.place_resident_writer_draft(
                &ledger,
                conversation,
                ResidentOutputText::Plain(&draft),
                None,
                &ledger
                    .expected(crate::storage::Namespace::Conversation, conversation)
                    .unwrap(),
            );
            match role {
                PageUse::RelevantBuddy => {
                    result.unwrap();
                    assert_eq!(written.borrow().as_slice(), std::slice::from_ref(&draft));
                    assert_ne!(
                        events.borrow().last(),
                        Some(&"capture"),
                        "a backend without diagnostics must not capture the submitted draft"
                    );
                }
                PageUse::ConfirmedNonBuddy => {
                    assert_eq!(
                        result.unwrap_err().to_string(),
                        "Writer draft saved. Page output is unavailable."
                    );
                }
                _ => assert!(result
                    .unwrap_err()
                    .to_string()
                    .contains("placement is unresolved")),
            }
            assert!(!events.borrow().contains(&"insert"));
            assert!(resident_client::attempts(&store).unwrap().is_empty());
            drop(workflow);
            drop(ledger);
            drop(store);
            std::fs::remove_dir_all(base).unwrap();
        }
    }

    #[test]
    fn reader_records_the_original_insertion_reply_on_the_generated_answer() {
        use crate::conversation::{AttemptReason, Role};
        use crate::workflow::selected_backend::RefusingBackend;
        use remarkable_open_sdk::native_adapter::Rejection;

        for (mode, reply, outcome, reason, successor) in [
            (
                "reconnect-source-handoff-current-rejected",
                Some(Reply::Rejected(Rejection::ExecutorBeforeMutation)),
                Outcome::Failed,
                AttemptReason::NoSuccessor,
                None,
            ),
            (
                "reconnect-source-handoff-current-indeterminate",
                Some(Reply::Indeterminate),
                Outcome::ReconcileRequired,
                AttemptReason::DeviceUncertain,
                None,
            ),
            (
                "reconnect-source-handoff-current-rejected",
                None,
                Outcome::Failed,
                AttemptReason::NativeOutputUnavailable,
                None,
            ),
            (
                "reconnect-source-handoff-text-refusal",
                None,
                Outcome::Failed,
                AttemptReason::NativeOutputUnavailable,
                Some(false),
            ),
            (
                "reconnect-source-handoff-text-refusal",
                None,
                Outcome::ReconcileRequired,
                AttemptReason::DeviceUncertain,
                Some(true),
            ),
        ] {
            let (mut workflow, store, base, events, _notify) =
                workflow(mode, vec![], Duration::ZERO);
            let fixture = Fixture::new();
            let position = fixture.successor_position();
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
                observe_file_change: None,
                #[cfg(feature = "installed-resident-output")]
                writer_slot_fault: false,
                #[cfg(feature = "installed-resident-output")]
                refinement_slot: None,
                #[cfg(feature = "installed-resident-output")]
                writer_slot: None,
            }));
            let source = RecognitionProbe {
                confirmed_source: true,
                refuse_new_reader_text: reply.is_none(),
                successor: successor.map(|interrupt_restore| SuccessorProbe {
                    position: position.clone(),
                    interrupt_restore,
                }),
                ..RecognitionProbe::default()
            };
            let conversation = source.conversation.clone();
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
            if successor == Some(true) {
                assert!(result
                    .unwrap_err()
                    .to_string()
                    .contains("navigation interrupted"));
            } else if reply == Some(Reply::Indeterminate) {
                assert!(result.unwrap_err().to_string().contains("Indeterminate"));
            } else {
                result.unwrap();
            }
            assert_eq!(calls.get(), 2);
            assert_eq!(
                events.borrow().iter().filter(|e| **e == "insert").count(),
                usize::from(reply.is_some())
            );
            let attempts = resident_client::attempts(&store).unwrap();
            let conversation = conversation.get().unwrap();
            if let Some(reply) = reply {
                assert_eq!(attempts.len(), 1);
                assert_eq!(attempts[0].conversation, conversation);
                assert_eq!(attempts[0].reply.as_ref(), Some(&reply));
            } else {
                assert!(attempts.is_empty());
                assert!(!store
                    .paths
                    .data
                    .join("native-insertion-attempts-v1.json")
                    .exists());
            }
            let records = ledger.inspect(conversation, false).unwrap();
            if let Some(interrupted) = successor {
                assert_eq!(position.exists(), interrupted);
                assert!(records.iter().any(|record| matches!(
                    record,
                    Record::OutcomeFact(fact) if fact.reason == AttemptReason::OutputPending
                )));
            }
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
                    about: None,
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

            // Acquisition retired its socket, so output must reconnect before
            // observing the unchanged source on the same owned peer.
            if case == Prior::ExactEarlierBoot {
                assert_eq!(outcome, ResidentOutputOutcome::InsertionRefused);
                assert_eq!(
                    &*events.borrow(),
                    &["reconnect", "observe", "capture", "observe", "insert"]
                );
                assert_eq!(backend.conversation.get(), Some(next));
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
                    assert_eq!(backend.conversation.get(), None);
                    assert_eq!(std::fs::read(&journal).unwrap(), bytes);
                } else {
                    assert_eq!(&*events.borrow(), &["reconnect", "observe", "capture"]);
                    assert_eq!(backend.conversation.get(), Some(next));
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
        use crate::conversation::AttemptReason;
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
                observe_file_change: None,
                #[cfg(feature = "installed-resident-output")]
                writer_slot_fault: false,
                #[cfg(feature = "installed-resident-output")]
                refinement_slot: None,
                #[cfg(feature = "installed-resident-output")]
                writer_slot: None,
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
            let ledger = Ledger::new(store.clone());
            let mut reader = Orchestrator::new(workflow, model, Ledger::new(store.clone()));
            let result = reader.run_iteration();
            if blocked {
                assert!(result
                    .unwrap_err()
                    .to_string()
                    .contains(&original.0.to_string()));
                assert_eq!(calls.get(), 0);
            } else {
                result.unwrap();
                assert_eq!(calls.get(), 1);
            }
            assert_eq!(&*events.borrow(), &["reconnect", "observe", "capture"]);
            assert_eq!(std::fs::read(&journal).unwrap(), bytes);
            let entries = store
                .snapshot_heads_matching(&[Namespace::Source], 2, |_| true)
                .unwrap();
            assert_eq!(entries.len(), 1);
            let Record::ResidentCapture(capture) =
                serde_json::from_value(entries[0].payload.clone()).unwrap()
            else {
                panic!("expected the second notebook capture");
            };
            assert_ne!(
                capture.before.document.as_bytes(),
                source.document.as_bytes()
            );
            assert_ne!(capture.conversation, prior);
            let turns = ledger.inspect(capture.conversation, false).unwrap();
            let reason = if blocked {
                AttemptReason::NativeOutputUnavailable
            } else {
                AttemptReason::NoSelection
            };
            assert!(turns.iter().any(|r| matches!(r, Record::OutcomeFact(f) if f.outcome == Outcome::Failed && f.reason == reason)));
            assert!(!turns.iter().any(
                |r| matches!(r, Record::Turn(t) if t.role == crate::conversation::Role::Assistant)
            ));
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
            drop(ledger);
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
    fn selected_service_finalization_allows_new_release_after_clean_cancellation() {
        use crate::device::interaction::Interaction;
        let mut polls = (0..5).map(|_| Ok(vec![])).collect::<Vec<_>>();
        polls.push(Ok(vec![Interaction::Invalidated]));
        polls.extend((0..4096).map(|_| Ok(vec![])));
        let first = ReleasedReaderInput {
            released_at: Instant::now(),
            released_boot_second: Some(120),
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
        crate::workflow::selected_resident_reader::finish_selected_request(&mut workflow).unwrap();
        workflow.wait_for_reader().unwrap();
        let acquisition = workflow.acquire_reader_evidence().unwrap();
        let ledger = Ledger::new(store.clone());
        let attempt =
            crate::workflow::reader_attempt::Attempt::prepare(&ledger, acquisition).unwrap();
        let images = attempt.images(&ledger).unwrap();
        assert_eq!(images.len(), 4);
        workflow.deliver_reader_acquisition().unwrap();
        crate::workflow::selected_resident_reader::finish_selected_request(&mut workflow).unwrap();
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
    fn selected_service_finalization_stops_when_input_is_lost_during_cleanup() {
        let (mut workflow, store, base, _, _notify) = workflow(
            "reconnect-source-handoff",
            vec![released(Instant::now())],
            Duration::ZERO,
        );
        workflow.wait_for_reader().unwrap();
        assert!(!workflow.runtime_failed());
        workflow.resident_source.as_mut().unwrap().input = Some(RequestInput::scripted(vec![Err(
            anyhow::anyhow!("fixture input lost"),
        )]));
        let error =
            crate::workflow::selected_resident_reader::finish_selected_request(&mut workflow)
                .unwrap_err();
        assert!(!error.is::<FinalizedCancellation>());
        assert!(workflow.runtime_failed());
        assert!(workflow.resident_source.as_ref().unwrap().input.is_none());
        drop((workflow, store));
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
