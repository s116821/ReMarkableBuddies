use anyhow::Result;
use log::{debug, error, info};

use super::conversation_dispatch::Dispatch;
use super::reader_attempt::Attempt;
use super::{indicator::Failure, AnswerPageType, ReturnOutcome, Workflow};
use crate::analysis::{
    BoundingBox, ReaderSelection, ReaderSourceSubject, ReaderSubject, SelectionCenter,
};
use crate::config::Config;
use crate::conversation::{AttemptReason, Ledger, Outcome};
use crate::device::screenshot::{SCREENSHOT_VIRTUAL_HEIGHT, SCREENSHOT_VIRTUAL_WIDTH};
use crate::llm::{openai::OpenAI, LLMEngine};
use base64::{engine::general_purpose::STANDARD, Engine};
#[cfg(all(target_os = "linux", feature = "installed-resident-output"))]
mod circled_writer;
#[cfg(all(target_os = "linux", feature = "installed-resident-output"))]
pub(super) mod current_page_writer;
#[cfg(all(target_os = "linux", feature = "installed-resident-output"))]
pub(super) mod ordinary_pdf;
#[cfg(target_os = "linux")]
mod researched;
#[cfg(any(test, all(target_os = "linux", feature = "installed-resident-output")))]
#[cfg_attr(
    not(all(target_os = "linux", feature = "installed-resident-output")),
    allow(dead_code)
)]
pub(super) mod source_recognition;
#[cfg(all(target_os = "linux", feature = "installed-resident-output"))]
mod source_submission;
#[cfg(all(target_os = "linux", feature = "installed-resident-output"))]
pub(super) mod stock_reader;
#[cfg(all(target_os = "linux", feature = "installed-resident-output"))]
pub(super) mod whole_notebook_writer;
#[cfg(all(test, target_os = "linux", feature = "development-resident-bootstrap"))]
pub(crate) use researched::fixture as researched_fixture;
#[cfg(all(test, target_os = "linux", feature = "installed-resident-output"))]
pub(crate) use stock_reader::research as stock_research_fixture;

pub(super) fn request_failure_reason(error: &anyhow::Error) -> AttemptReason {
    #[cfg(all(target_os = "linux", feature = "installed-resident-output"))]
    if let Some(refused) = error.downcast_ref::<source_submission::RefusedSubmission>() {
        return refused.0.clone();
    }
    if error.is::<crate::llm::ProviderRefused>() {
        AttemptReason::ProviderFailure
    } else {
        AttemptReason::RequestFailed
    }
}

/// Shared by the live workflow and bounded vision-comparison helper.
pub const ANALYSIS_PROMPT: &str = "Read the handwritten question on this tablet page and answer it \
             using the content selected by a hand-drawn closed outline or a deliberate highlight. \
             The source may be handwritten or printed and may include text, equations, or diagrams. \
             A highlight can select content without any surrounding outline and may appear gray \
             on a grayscale tablet. Handwriting may be neat uppercase block letters, connected \
             cursive, or abbreviated shorthand. The question may be near the selection, in a \
             margin, or inside the same outline.\n\
             The first image is the full-page overview; \
             the following three images are overlapping full-width detail strips in \
             top-to-bottom order. They show the SAME page.\n\
             Transcribe only the question as written, retaining abbreviations. Distinguish the \
             question from selected content and surrounding notes even when all are handwritten. \
             A nearby question may refer to the selection without repeating its contents. Use \
             the visible selection and placement to identify a clear referent, but do not add \
             that content to the transcription. If there is no readable handwritten question, \
             no clear user outline or highlight, or the question or its referent is ambiguous, \
             return NONE. If several distinct topics are marked and the question's association \
             is unclear, return NONE rather than choosing a topic arbitrarily. \
             Do not guess missing question words or confidently answer an uncertain reading. \
             Cross-check the question in the overview and full-width detail before answering. \
             Resolve shorthand only if its meaning is clear from the visible words and source. \
             If any essential word or abbreviation is unreadable or has competing meanings, \
             return NONE. Never substitute a general summary for an answer to an unclear question.\n\
             The selection identifies the subject. You may use the surrounding page and general \
             knowledge to answer the actual question. Distinguish general explanation from \
             claims about the source. Preserve source-specific numbers, uncertainties and units \
             rather than substituting remembered values or inventing measurements. \
             If a source detail is unreadable, say so rather than guessing.\n\
             An X mark, printed gray figure or document shading is not a user selection. \
             Do not infer a selection from these.\n\
             Reply in this exact format, with coordinates in the overview's 768x1024 space:\n\
             QUESTION: [question]\n\
             QUESTION_BOX: x,y,width,height\n\
             SELECTION_CENTER: x,y\n\
             ---\n\
             ANSWER: [concise answer about the selected content]\n\
             SELECTION_CENTER is the approximate center of the selected outlined OR highlighted content; \
             use the full-page overview pixel frame, not the question location or detail-strip coordinates.\n\
             Use plain ASCII notation: +/- for uncertainty, * for multiplication, ^ for powers, \
             spelled-out Greek letters. No LaTeX or Markdown.";

const MARKED_QUESTION_PROMPT: &str = "For this handwritten source request, add exactly one header field HANDWRITTEN_QUESTION_MARK: present, absent, or unclear. Use present only when a visible handwritten question mark belongs to the same fragment in QUESTION, anywhere within that fragment. Keep its written text, punctuation, and shorthand, and give one tight QUESTION_BOX for the fragment in the overview. Ignore printed question marks and marks in other writing. If you can read a marked fragment and localize it but cannot answer, retain QUESTION and QUESTION_BOX with the mark field and write ANSWER: NONE after the separator. For all other cases follow the original answer instructions.";

const SOURCE_SUBJECT_FIELD: &str = "SELECTION_SUBJECT:";

const SOURCE_SUBJECT_PROMPT: &str = "For this request, include one additional header line \
    before the --- separator: SELECTION_SUBJECT: [short description of the marked source]. \
    Name the selected content using only what is visibly supported by the images. \
    Describe the selected subject, not the handwritten question or the answer. \
    Use a single short phrase in plain ASCII, at most 120 characters. \
    If you cannot name the selected subject reliably, write SELECTION_SUBJECT: NONE. Keep the original \
    whole-response NONE rules for an absent or ambiguous question or selection.";

/// Reader proposal before independent question verification.
pub(super) struct AnalysisResult {
    pub(super) question: String,
    answer: String,
    _question_box: Option<BoundingBox>,
    selection: ReaderSelection,
    target: Option<crate::conversation::target::Candidate>,
    about: Option<String>,
}

/// Keep the source even when a lost foreground renderer cannot show the answer.
pub(super) struct BoundContext {
    #[cfg(any(target_os = "linux", test))]
    pub(super) history: Option<String>,
    #[cfg(all(target_os = "linux", feature = "installed-resident-output"))]
    pub(super) binding: crate::conversation::SelectedBindingCandidate,
    #[cfg(all(target_os = "linux", feature = "installed-resident-output"))]
    pub(super) intent: Option<super::reader_intent::Intent>,
}

impl AnalysisResult {
    fn source_target_about(&self) -> Result<String> {
        match self.target.as_ref() {
            Some(candidate) => candidate.about(),
            None => Ok("About: Uncertain - Selected source could not be localized".into()),
        }
    }

    #[cfg(target_os = "linux")]
    fn resident_about(&self, installed: bool) -> Option<super::resident_output::ReaderAbout<'_>> {
        use super::resident_output::ReaderAbout;
        self.about
            .as_deref()
            .map(ReaderAbout::PreparedLine)
            .or_else(|| {
                self.selection
                    .subject
                    .as_ref()
                    .filter(|_| installed)
                    .map(ReaderAbout::Subject)
            })
    }
}

struct MarkedFragment {
    text: String,
    region: [i32; 4],
    target: Option<crate::conversation::target::Candidate>,
}

fn encode_model_images(images: Vec<Vec<u8>>) -> Vec<String> {
    images
        .into_iter()
        .map(|image| STANDARD.encode(image))
        .collect()
}

/// High-level orchestrator for the complete workflow
pub struct Orchestrator<M: LLMEngine = OpenAI> {
    workflow: Workflow,
    llm: M,
    trigger_enabled: bool,
    ledger: Ledger,
    memory: Option<std::sync::Arc<dyn crate::memory::Provider>>,
    selected_subject_memory: bool,
    personalization: crate::config::PersonalizationSnapshot,
    handwriting: Option<crate::handwriting::runtime::Runtime>,
    handwriting_operation: Option<crate::handwriting::runtime::Capture>,
    #[cfg(all(target_os = "linux", feature = "installed-resident-output"))]
    ordinary_book_cache: Option<super::resident_source::original_pdf::OrdinaryBookCache>,
    #[cfg(all(target_os = "linux", feature = "installed-resident-output"))]
    stock_typed_baseline: Option<stock_reader::StockTypedBaseline>,
    #[cfg(all(target_os = "linux", feature = "installed-resident-output"))]
    stock_reply_saves: stock_reader::StockReplySaves,
    #[cfg(all(target_os = "linux", feature = "installed-resident-output"))]
    selected_first_answer: Option<super::selected_resident_reader::bound::FirstAnswerPage>,
}
struct ModelContent<'a, M: LLMEngine>(&'a mut M);
impl<M: LLMEngine> Drop for ModelContent<'_, M> {
    fn drop(&mut self) {
        self.0.clear_content();
    }
}

enum StandaloneOpening {
    Opened(AnswerPageType),
    Refused(AttemptReason),
}

impl<M: LLMEngine> Orchestrator<M> {
    #[cfg(any(target_os = "linux", test))]
    pub(crate) fn receive_resident_prepared(
        &mut self,
        token: crate::storage::selection::SelectionToken,
        acknowledgment: crate::conversation::selected_reader_prepare::ResidentPreparedAcknowledgment,
        policy: crate::storage::sync::selected::ReaderPreferences,
    ) -> Result<()> {
        let mut attempt = Attempt::prepare_resident(
            &self.ledger,
            &self.workflow,
            token,
            acknowledgment,
            policy,
            crate::storage::sync::selected::ReaderPhase::Acquisition,
        )?;
        self.run_prepared(&mut attempt)
    }

    #[cfg(all(target_os = "linux", feature = "installed-resident-output"))]
    pub(super) fn receive_bound_prepared(
        &mut self,
        token: crate::storage::selection::SelectionToken,
        acknowledgment: crate::conversation::selected_reader_prepare::ResidentPreparedAcknowledgment,
        policy: crate::storage::sync::selected::ReaderPreferences,
        reading: super::selected_resident_reader::bound::BoundReading,
    ) -> Result<()> {
        use super::selected_resident_reader::bound::BoundAnalysis;

        let mut attempt = Attempt::prepare_resident(
            &self.ledger,
            &self.workflow,
            token,
            acknowledgment,
            policy,
            crate::storage::sync::selected::ReaderPhase::Result,
        )?;
        let (analysis, source, context, first_answer) = reading.into_parts();
        attempt.accept_bound_interpretation(&analysis, context)?;
        self.selected_first_answer = first_answer;
        let result = match analysis {
            BoundAnalysis::Answer { reading, .. } => {
                self.run_prepared_with(&mut attempt, Some((reading, source)))
            }
            BoundAnalysis::MarkedOnly { question, .. } => {
                // Keep the question and ask for clarification on the opened
                // or verified reused page without dispatching an answer.
                (|| {
                    attempt.interpret_with_selection(&self.ledger, &question, None)?;
                    if let Some(page) = self.selected_first_answer.take() {
                        let selected = attempt.selected_first_answer()?;
                        let clarification = selected.retain_first_request_failure(
                            &page.binding,
                            AttemptReason::UnclearRequest,
                        )?;
                        let (policy, admission) = selected.first_output_admission()?;
                        if super::selected_resident_reader::feedback::present(
                            &mut self.workflow,
                            policy,
                            admission,
                            page,
                            clarification,
                        )
                        .is_err()
                        {
                            log::debug!(
                                "Selected Reader clarification retained without page output"
                            );
                        }
                    }
                    Ok(())
                })()
            }
        };
        // Errors before answer publication must also retire the question peer.
        if result.is_err() && self.selected_first_answer.is_some() {
            self.workflow.end_next_message_wait();
        }
        self.selected_first_answer = None;
        result
    }

    #[cfg(all(target_os = "linux", feature = "installed-resident-output"))]
    pub(super) fn validate_bound_reading(
        text: &str,
    ) -> Result<(
        super::selected_resident_reader::bound::BoundAnalysis,
        Option<super::reader_intent::Intent>,
    )> {
        use super::selected_resident_reader::bound::BoundAnalysis;
        use anyhow::Context as _;

        let separator =
            Self::analysis_separator(text).context("bound Reader question header absent")?;
        if text[separator + 3..]
            .trim()
            .strip_prefix("ANSWER:")
            .is_some_and(|answer| answer.trim().eq_ignore_ascii_case("NONE"))
        {
            let marked = Self::parse_marked_fragment(text)
                .context("bound Reader marked question unavailable")?;
            return Ok((
                BoundAnalysis::MarkedOnly {
                    question: marked.text,
                    region: marked.region,
                },
                None,
            ));
        }
        let header = super::reader_intent::parse_ordinary_pdf_header(&text[..separator])?;
        let result =
            Self::parse_analysis_response(text).context("bound Reader question unavailable")?;
        anyhow::ensure!(
            header.question() == result.question
                && result
                    ._question_box
                    .as_ref()
                    .is_some_and(|bounds| (0..1024).contains(&bounds.y) && bounds.height > 0),
            "bound Reader interpretation unclear"
        );
        let marked_region = Self::parse_marked_fragment(text)
            .filter(|mark| mark.text == result.question && mark.region != [0, 0, 768, 1024])
            .map(|mark| mark.region);
        Ok((
            BoundAnalysis::Answer {
                reading: result,
                marked_region,
            },
            Some(header.intent()),
        ))
    }

    #[cfg(target_os = "linux")]
    pub(super) fn into_workflow(self) -> Workflow {
        self.workflow
    }

    /// Continue an explicitly acknowledged selected input. This consumes current
    /// stored data only; installed acquisition and native output remain separate.
    pub fn run_selected_prepared(
        &mut self,
        token: crate::storage::selection::SelectionToken,
        root: crate::conversation::IntentRecordRef,
        user: crate::conversation::IntentRecordRef,
        capture: crate::storage::Uuid,
    ) -> Result<()> {
        anyhow::ensure!(
            self.handwriting.is_none(),
            "confirmed handwriting requires ordinary local Reader"
        );
        if let Some(memory) = &self.memory {
            let admission = self.workflow.selected_admission()?;
            memory.require_selected_reader(admission.as_ref())?;
        }
        let mut attempt =
            Attempt::prepare_selected(&self.ledger, &self.workflow, token, root, user, capture)?;
        self.workflow.begin_iteration()?;
        attempt.check_selected()?;
        self.run_prepared(&mut attempt)
    }
    pub fn new(workflow: Workflow, llm: M, ledger: Ledger) -> Self {
        Self {
            workflow,
            llm,
            trigger_enabled: true,
            ledger,
            memory: None,
            selected_subject_memory: false,
            handwriting: None,
            handwriting_operation: None,
            #[cfg(all(target_os = "linux", feature = "installed-resident-output"))]
            ordinary_book_cache: None,
            #[cfg(all(target_os = "linux", feature = "installed-resident-output"))]
            stock_typed_baseline: None,
            #[cfg(all(target_os = "linux", feature = "installed-resident-output"))]
            stock_reply_saves: stock_reader::StockReplySaves::default(),
            #[cfg(all(target_os = "linux", feature = "installed-resident-output"))]
            selected_first_answer: None,
            personalization: crate::config::Personalization::default()
                .snapshot()
                .expect("valid default preference"),
        }
    }

    pub fn set_trigger_enabled(&mut self, enabled: bool) {
        self.trigger_enabled = enabled;
    }

    /// Startup preference only; each request retains an immutable snapshot.
    pub fn set_personalization(&mut self, snapshot: crate::config::PersonalizationSnapshot) {
        self.personalization = snapshot;
    }

    /// Ordinary local context only.
    pub fn set_subject_memory(
        &mut self,
        memory: Option<std::sync::Arc<crate::memory::LocalMemory>>,
    ) {
        self.memory =
            memory.map(|provider| provider as std::sync::Arc<dyn crate::memory::Provider>);
        self.selected_subject_memory = false;
    }

    /// Set a provider for guarded selected publication. Admission still checks
    /// its exact receiving Store and selection before any model work.
    pub fn set_selected_subject_memory(
        &mut self,
        memory: std::sync::Arc<dyn crate::memory::Provider>,
    ) {
        self.memory = Some(memory);
        self.selected_subject_memory = true;
    }

    pub fn invalidate_history(&mut self) {
        self.workflow.invalidate_history();
    }
    pub fn history_state(&self) -> super::history::State {
        self.workflow.history_state()
    }
    pub fn history_action(&mut self, action: super::history::Action) -> Result<bool> {
        self.workflow.history_action(action)
    }

    /// Run one complete iteration of the reader buddy workflow
    /// Processes one outlined/highlighted concept and question per trigger.
    pub fn run_iteration(&mut self) -> Result<()> {
        let _run = crate::measurement::Run::new();
        self.run_iteration_with_trigger(self.trigger_enabled, None, None)
    }

    pub(super) fn run_iteration_with_trigger(
        &mut self,
        wait_for_trigger: bool,
        local: Option<&Dispatch<'_>>,
        config: Option<&Config>,
    ) -> Result<()> {
        anyhow::ensure!(
            self.handwriting_operation.is_none(),
            "prior handwriting operation unsettled"
        );
        let result = (|| -> Result<()> {
            let _timing = crate::measurement::Span::new("reader.iteration");
            self.workflow.begin_iteration()?;
            let result = self.run_iteration_inner(wait_for_trigger, local, config);
            // A failed input guard or service health cannot be cleared by cleanup.
            if self.workflow.runtime_failed() {
                return result.and(Err(anyhow::anyhow!(
                    "Runtime health or input lost; further activity stopped"
                )));
            }
            if let Err(error) = self.workflow.finish_request() {
                log::warn!("Request finalization failed: {error:#}");
                return result.and(Err(error));
            }
            if result.is_err() {
                self.workflow.report_failure(Failure::Device)?;
            }
            result
        })();
        // Keep successful/refused capture ownership through finalization and failure output.
        self.handwriting_operation = None;
        result
    }

    fn run_iteration_inner(
        &mut self,
        wait_for_trigger: bool,
        local: Option<&Dispatch<'_>>,
        config: Option<&Config>,
    ) -> Result<()> {
        #[cfg(not(target_os = "linux"))]
        let _ = local;
        info!("=== Starting Reader Buddy Iteration ===");

        // Step 1: Wait for trigger
        if wait_for_trigger {
            let _timing = crate::measurement::Span::new("reader.trigger_wait");
            self.workflow.wait_for_trigger()?;
        }
        // Freeze the last verified preference at the input boundary for every
        // model stage. Acceptance is independent of any save in progress.
        if let Some(settings) = config.or_else(|| local.map(|dispatch| dispatch.config)) {
            self.set_personalization(settings.request_personalization()?);
        }
        let _active = crate::measurement::Span::new("reader.active");
        log::debug!(
            "timing_origin run={} origin={}",
            crate::measurement::context(),
            if self.trigger_enabled {
                "trigger_observed"
            } else {
                "immediate_capture"
            }
        );

        // Step 2: Capture screenshot (of current/question page)
        #[cfg(all(target_os = "linux", feature = "installed-resident-output"))]
        let (acquired, observed_book) = ordinary_pdf::acquire(&mut self.workflow, local)?;
        #[cfg(not(all(target_os = "linux", feature = "installed-resident-output")))]
        let acquired = self.workflow.acquire_reader_evidence()?;
        #[cfg(target_os = "linux")]
        let selected = self.workflow.selected_resident_conversation(
            &acquired,
            config.is_none_or(|settings| settings.admits_writer(false)),
        );
        #[cfg(all(target_os = "linux", feature = "installed-resident-output"))]
        if !matches!(&selected, Ok(None)) {
            self.workflow.retire_capture_peer();
        }
        #[cfg(target_os = "linux")]
        if let Some(request) = selected? {
            use super::resident_output::SelectedConversationRequest;
            let super::AcquiredEvidence::ResidentHistorical(capture) = acquired else {
                anyhow::bail!("selected conversation requires the retained native source");
            };
            let writer_memory =
                request.installed_writer_memory(self.ledger.store(), self.memory.as_ref())?;
            return match request {
                SelectedConversationRequest::UnsupportedRegionalWriter => {
                    anyhow::bail!("fresh regional Writer requires the selected receiver")
                }
                SelectedConversationRequest::WriterCurrentTarget(request) => {
                    let dispatch = local.ok_or_else(|| {
                        anyhow::anyhow!("current-target Writer requires ordinary local dispatch")
                    })?;
                    self.run_resident_current_target_writer(request, &capture, dispatch)
                }
                SelectedConversationRequest::BlankStart(conversation) => {
                    self.run_blank_start(conversation, &capture)
                }
                SelectedConversationRequest::WriterRefinement {
                    request,
                    require_current_draft,
                } => self.run_resident_writer_refinement(
                    &request,
                    &capture,
                    require_current_draft,
                    writer_memory.as_deref(),
                ),
            };
        }
        #[cfg(all(target_os = "linux", feature = "installed-resident-output"))]
        if let super::AcquiredEvidence::ResidentHistorical(capture) = &acquired {
            use crate::conversation::Mode;
            let heading_mode = local
                .filter(|_| observed_book.as_ref().is_ok_and(Option::is_none))
                .and_then(|dispatch| {
                    if dispatch.config.reader_enabled() {
                        Some(Mode::Reader)
                    } else {
                        dispatch
                            .shared_source_writer_enabled()
                            .then_some(Mode::Writer)
                    }
                });
            let opening = self.workflow.open_installed_submission(
                &self.ledger,
                capture,
                current_page_writer::source_conversation(capture),
                heading_mode,
            );
            if opening.is_err() || self.workflow.opened_submission().is_none() {
                self.workflow.retire_capture_peer();
            }
            opening?;
        }
        #[cfg(all(target_os = "linux", feature = "installed-resident-output"))]
        {
            use crate::{conversation::Mode, storage::Uuid};
            let opened = self.workflow.opened_submission().cloned();
            let mut request = opened.as_ref().map(|_| source_submission::OpenedRequest {
                exchange: Uuid::new_v4(),
                mode: if config.is_some_and(|config| !config.reader_enabled()) {
                    Mode::Writer
                } else {
                    Mode::Reader
                },
                request: None,
                routing_source: None,
            });
            let result = self.run_source_submission(
                acquired,
                observed_book,
                local,
                config,
                request.as_mut(),
            );
            // Progress errors can be normalized by the model transport. Only a
            // retained successor, not arbitrary input, replaces this request.
            if self.workflow.has_editor_successor() {
                return Ok(());
            }
            if let (Some(binding), Some(request), Err(error)) = (opened, request, &result) {
                self.workflow.finish_recognition_feedback();
                if let Err(feedback_error) = self.present_opened_failure(&binding, request, error) {
                    return Err(anyhow::anyhow!(
                        "{error:#}; Buddy feedback could not be saved: {feedback_error:#}"
                    ));
                }
            }
            result
        }
        #[cfg(not(all(target_os = "linux", feature = "installed-resident-output")))]
        self.run_source_submission(acquired, local, config)
    }

    fn run_source_submission(
        &mut self,
        acquired: super::AcquiredEvidence,
        #[cfg(all(target_os = "linux", feature = "installed-resident-output"))]
        observed_book: Result<
            Option<super::resident_source::original_pdf::OrdinaryBookSource>,
        >,
        local: Option<&Dispatch<'_>>,
        config: Option<&Config>,
        #[cfg(all(target_os = "linux", feature = "installed-resident-output"))] mut opened: Option<
            &mut source_submission::OpenedRequest,
        >,
    ) -> Result<()> {
        #[cfg(not(all(target_os = "linux", feature = "installed-resident-output")))]
        let _ = local;
        #[cfg(all(target_os = "linux", feature = "installed-resident-output"))]
        let mut reader_reading = None;
        #[cfg(all(target_os = "linux", feature = "installed-resident-output"))]
        if let (Some(dispatch), super::AcquiredEvidence::ResidentHistorical(capture)) =
            (local, &acquired)
        {
            if self.workflow.uses_installed_reader_history()
                && dispatch.shared_source_writer_enabled()
            {
                use source_recognition::SourceIntent;
                let interpret_reader = self.workflow.opened_submission().is_some_and(|binding| {
                    let receipt = binding.receipt();
                    receipt.observed_document != capture.document()
                        || receipt.observed_page != capture.page()
                }) && dispatch.config.reader_enabled()
                    && observed_book.as_ref().is_ok_and(Option::is_none);
                let source_submission::ClassifiedSubmission {
                    intent,
                    guidance,
                    current_page_handwriting,
                } = self.classify_source_submission(
                    capture,
                    dispatch,
                    opened.as_deref_mut(),
                    interpret_reader,
                )?;
                if let (Some(opened), Some((request, stage))) =
                    (opened.as_deref_mut(), intent.writer_exchange())
                {
                    let (capture_operation, _) = capture.writer_page_input()?;
                    opened.exchange = crate::writer::stage(capture_operation, stage);
                    opened.mode = crate::conversation::Mode::Writer;
                    opened.request = Some(request.to_owned());
                }
                if interpret_reader && !matches!(intent, SourceIntent::Reader { .. }) {
                    self.workflow.check_request_progress()?;
                }
                match intent {
                    SourceIntent::Reader { reading } if !dispatch.config.reader_enabled() => {
                        if let Some(opened) = opened {
                            opened.mode = crate::conversation::Mode::Reader;
                            opened.request = reading
                                .as_deref()
                                .and_then(|raw| Self::validate_bound_reading(raw).ok())
                                .map(|(reading, _)| reading.question().to_owned());
                            return Err(source_submission::RefusedSubmission(
                                AttemptReason::ReaderDisabled,
                            )
                            .into());
                        }
                        return Ok(());
                    }
                    SourceIntent::Reader { reading } => {
                        if interpret_reader {
                            reader_reading = Some(reading.ok_or(
                                source_submission::RefusedSubmission(AttemptReason::UnclearRequest),
                            )?);
                        }
                    }
                    SourceIntent::WriterCurrentPage { request, .. } => {
                        return self.run_resident_current_page_writer(
                            request,
                            guidance,
                            capture,
                            dispatch,
                            current_page_handwriting,
                            None,
                        );
                    }
                    SourceIntent::WriterExportCurrentPage {
                        request,
                        separate_note,
                        ..
                    } => {
                        use current_page_writer::NoteExport;
                        let export = NoteExport::from_separate(separate_note);
                        return self.run_resident_current_page_writer(
                            request,
                            guidance,
                            capture,
                            dispatch,
                            current_page_handwriting,
                            Some(export),
                        );
                    }
                    SourceIntent::ClarifyExport { request } => {
                        return self.clarify_resident_export(&request, capture);
                    }
                    SourceIntent::WriterCircled {
                        request, target, ..
                    } => {
                        return self.run_resident_circled_writer(
                            request, guidance, target, capture, dispatch, None,
                        );
                    }
                    SourceIntent::WriterExportCircled {
                        request,
                        target,
                        separate_note,
                        ..
                    } => {
                        use current_page_writer::NoteExport;
                        return self.run_resident_circled_writer(
                            request,
                            guidance,
                            target,
                            capture,
                            dispatch,
                            Some(NoteExport::from_separate(separate_note)),
                        );
                    }
                    SourceIntent::WriterWholeNotebook { request, .. } => {
                        return self.run_resident_whole_notebook_writer(
                            request, guidance, capture, dispatch, None,
                        );
                    }
                    SourceIntent::WriterExportWholeNotebook {
                        request,
                        separate_note,
                        ..
                    } => {
                        use current_page_writer::NoteExport;
                        return self.run_resident_whole_notebook_writer(
                            request,
                            guidance,
                            capture,
                            dispatch,
                            Some(NoteExport::from_separate(separate_note)),
                        );
                    }
                    SourceIntent::Unresolved | SourceIntent::MissingCircledTarget { .. } => {
                        if self.workflow.opened_submission().is_some() {
                            let reason = if matches!(intent, SourceIntent::Unresolved) {
                                AttemptReason::UnclearRequest
                            } else {
                                AttemptReason::NoSelection
                            };
                            return Err(source_submission::RefusedSubmission(reason).into());
                        }
                        self.workflow.report_failure(Failure::Selection)?;
                        return Ok(());
                    }
                }
            }
        }
        if config.is_some_and(|settings| !settings.reader_enabled()) {
            return Ok(());
        }
        #[cfg(all(target_os = "linux", feature = "installed-resident-output"))]
        let observed_book = ordinary_pdf::classify(&mut self.workflow, observed_book?)?;
        #[cfg(all(target_os = "linux", feature = "installed-resident-output"))]
        let mut attempt = if let Some(binding) = self.workflow.opened_submission() {
            let request = opened.ok_or_else(|| anyhow::anyhow!("Opened Reader request absent"))?;
            request.mode = crate::conversation::Mode::Reader;
            Attempt::prepare_with_resident_association(
                &self.ledger,
                acquired,
                Some((binding.clone(), request.exchange)),
            )?
        } else {
            Attempt::prepare(&self.ledger, acquired)?
        };
        #[cfg(not(all(target_os = "linux", feature = "installed-resident-output")))]
        let mut attempt = Attempt::prepare(&self.ledger, acquired)?;
        #[cfg(all(target_os = "linux", feature = "installed-resident-output"))]
        let result = match observed_book {
            Some(book) => self.run_ordinary_book(
                &mut attempt,
                book,
                local.ok_or_else(|| anyhow::anyhow!("Ordinary Reader dispatch absent"))?,
            ),
            None if self.workflow.uses_installed_reader_history() && attempt.resident_output() => {
                if let Some(dispatch) = local {
                    self.run_ordinary_captured_page(&mut attempt, dispatch, reader_reading)
                } else {
                    self.run_prepared(&mut attempt)
                }
            }
            None => self.run_prepared(&mut attempt),
        };
        #[cfg(not(all(target_os = "linux", feature = "installed-resident-output")))]
        let result = self.run_prepared(&mut attempt);
        match &result {
            Err(error) if attempt.user.outcome == Outcome::Prepared => {
                let (outcome, reason) = if self.workflow.request_canceled() {
                    (Outcome::Canceled, AttemptReason::Canceled)
                } else {
                    (Outcome::Failed, request_failure_reason(error))
                };
                // Reader-only recognition already saved the capture. Leave it
                // prepared so present_opened_failure can commit the failure
                // and its reply together, just like a combined routing failure.
                #[cfg(all(target_os = "linux", feature = "installed-resident-output"))]
                if self.workflow.opened_submission().is_some()
                    && attempt.user.text.is_none()
                    && crate::conversation_feedback::recognition_failure_message(&reason).is_some()
                {
                    return result;
                }
                if let Err(recording) = attempt.outcome(&self.ledger, false, outcome, reason) {
                    return Err(anyhow::anyhow!(
                        "{}; terminal recording failed: {recording:#}",
                        error
                    ));
                }
            }
            _ => {}
        }
        result
    }
    #[cfg(target_os = "linux")]
    fn run_blank_start(
        &mut self,
        selected_conversation: Option<crate::storage::Uuid>,
        capture: &crate::conversation::ResidentSourceCapture,
    ) -> Result<()> {
        use super::resident_output::ResidentOutputOutcome;
        use crate::storage::{Namespace, Uuid};

        let association = self.ledger.resident_answer_association(capture)?;
        let conversation = selected_conversation
            .or_else(|| {
                association
                    .as_ref()
                    .map(|binding| binding.receipt().conversation)
            })
            .unwrap_or_else(Uuid::new_v4);
        if let Some(association) = &association {
            anyhow::ensure!(
                association.receipt().conversation == conversation,
                "blank start target belongs to a different conversation"
            );
        } else {
            // An existing unbound root can represent a previously interrupted
            // insertion. Only a fresh root may start a new blank page.
            anyhow::ensure!(
                self.ledger
                    .expected(Namespace::Conversation, conversation)?
                    .0
                    .is_empty(),
                "blank start already exists without a resolved page binding"
            );
            #[cfg(feature = "installed-resident-output")]
            if let Some(original) = self.blocked_unbound_insertion() {
                self.workflow.check_request_progress()?;
                anyhow::bail!(
                    "Blank start cannot insert a page until original operation {} is reconciled",
                    original.0
                );
            }
            let created_ms = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)?
                .as_millis()
                .try_into()?;
            self.ledger
                .create(conversation, Uuid::new_v4(), created_ms)?;
        }
        match self.workflow.render_resident_answer(
            &self.ledger,
            conversation,
            super::resident_output::ResidentOutputText::Plain(""),
            association.as_ref(),
            &mut || Ok(()),
        )? {
            ResidentOutputOutcome::SubmittedUnverified => {
                info!("Blank conversation page submitted")
            }
            ResidentOutputOutcome::ReusedWithoutWrite => {
                info!("Blank conversation reopened on existing bound page")
            }
            ResidentOutputOutcome::InsertionRefused => {
                anyhow::bail!("blank conversation page insertion was refused");
            }
            ResidentOutputOutcome::Unavailable | ResidentOutputOutcome::Unresolved => {
                anyhow::bail!("blank conversation page placement unresolved");
            }
        }
        Ok(())
    }

    #[cfg(target_os = "linux")]
    fn run_resident_writer_refinement(
        &mut self,
        request: &crate::writer::Request,
        capture: &crate::conversation::ResidentSourceCapture,
        require_current_draft: bool,
        memory: Option<&dyn crate::memory::Provider>,
    ) -> Result<()> {
        use crate::{storage::Namespace, writer};

        let writer::Request::Refine {
            conversation,
            draft,
            ..
        } = request
        else {
            anyhow::bail!("native Writer placement requires a refinement request");
        };
        let store = self.ledger.store().clone();
        let owner = writer::Owner::acquire(&store)
            .ok_or_else(|| anyhow::anyhow!("Writer is already active"))?;
        let expected = self
            .ledger
            .expected(Namespace::Conversation, *conversation)?;
        if require_current_draft {
            anyhow::ensure!(
                writer::latest_draft_id(&self.ledger, *conversation, None)? == Some(*draft),
                "Writer tablet request no longer names the current draft"
            );
        }
        let selection =
            self.ledger
                .select_writer_for_flow(*conversation, *draft, expected.clone())?;
        let (_, source) = selection.values()?;
        anyhow::ensure!(
            source.document.document == capture.document(),
            "Writer draft belongs to a different source document"
        );
        let association_before = self.ledger.resident_answer_association(capture)?;
        anyhow::ensure!(
            association_before
                .as_ref()
                .is_none_or(|association| association.receipt().conversation == *conversation),
            "Writer target belongs to a different conversation"
        );
        if require_current_draft {
            self.workflow.check_request_progress()?;
            #[cfg(all(
                feature = "development-resident-bootstrap",
                feature = "development-input-diagnostics"
            ))]
            let resident = {
                let resident =
                    self.workflow.resident_source.as_mut().ok_or_else(|| {
                        anyhow::anyhow!("installed Writer page owner unavailable")
                    })?;
                let health = self.workflow.service_health.as_mut().ok_or_else(|| {
                    anyhow::anyhow!("installed Writer service health unavailable")
                })?;
                resident.require_writer_page_current(health)?;
                resident
            };
            anyhow::ensure!(
                self.ledger
                    .expected(Namespace::Conversation, *conversation)?
                    == expected,
                "Writer conversation changed before claiming the current draft"
            );
            #[cfg(all(
                feature = "development-resident-bootstrap",
                feature = "development-input-diagnostics"
            ))]
            anyhow::ensure!(
                resident
                    .installed_writer_for_page(
                        capture,
                        super::resident_supervisor::writer_request::SlotAction::Claim
                    )?
                    .is_some(),
                "Writer request changed or expired before claiming the current draft"
            );
            info!(
                "Installed Writer refinement accepted: {}",
                request.operation()
            );
        }
        let mut produced = None;
        let report = writer::run_owned_with_memory(
            &self.ledger,
            &mut self.llm,
            request,
            &self.personalization,
            memory,
            &mut || self.workflow.check_request_progress().is_err(),
            writer::OwnedRun {
                owner: &owner,
                expected_root: Some(expected),
                // Preserve resident refinement's delivered text-only contract;
                // its current capture authorizes placement, not image opt-in.
                historical_images: false,
                produced: &mut produced,
            },
        );
        anyhow::ensure!(
            report.status == writer::Status::Generated,
            "Writer refinement did not generate a fresh draft"
        );
        self.present_resident_writer_draft(
            *conversation,
            capture,
            association_before.as_ref(),
            produced,
            false,
        )
    }

    #[cfg(target_os = "linux")]
    fn run_resident_current_target_writer(
        &mut self,
        request: crate::writer::target::CurrentRequest,
        capture: &crate::conversation::ResidentSourceCapture,
        dispatch: &super::conversation_dispatch::Dispatch<'_>,
    ) -> Result<()> {
        use crate::writer;

        dispatch.require_ledger(&self.ledger)?;
        let (config, model_profile) = dispatch.regional_writer_settings()?;
        let association = self
            .ledger
            .resident_answer_association(capture)?
            .ok_or_else(|| {
                anyhow::anyhow!("current-target Writer requires a bound conversation")
            })?;
        let receipt = association.receipt();
        let conversation = receipt.conversation;
        let request = request.resolve(
            &self.ledger,
            conversation,
            receipt.source.document,
            receipt.source.page,
        )?;
        let store = self.ledger.store().clone();
        let owner = writer::Owner::acquire(&store)
            .ok_or_else(|| anyhow::anyhow!("Writer is already active"))?;
        self.workflow.deliver_reader_acquisition()?;
        let mut produced = None;
        let report = writer::target::run_owned(
            &self.ledger,
            &mut self.llm,
            &request,
            &mut || self.workflow.check_request_progress().is_err(),
            writer::target::TargetRun {
                config,
                personalization: &self.personalization,
                model_profile,
                owner: &owner,
                limits: writer::target::StageLimits::with_reserves(
                    std::time::Instant::now() + std::time::Duration::from_secs(300),
                ),
                accepted: None,
                installed_region: None,
            },
            &mut produced,
        );
        anyhow::ensure!(
            report.status == writer::Status::Generated,
            "current-target Writer did not generate a fresh draft"
        );
        self.present_resident_writer_draft(
            conversation,
            capture,
            Some(&association),
            produced,
            false,
        )
    }

    #[cfg(target_os = "linux")]
    fn present_resident_writer_draft(
        &mut self,
        conversation: crate::storage::Uuid,
        capture: &crate::conversation::ResidentSourceCapture,
        association_before: Option<&crate::conversation::HistoricalPageAssociation>,
        produced: Option<crate::conversation::WriterSelection>,
        protect_source: bool,
    ) -> Result<()> {
        self.present_resident_writer_result(
            conversation,
            capture,
            association_before,
            produced,
            protect_source,
            None,
        )
    }

    #[cfg(target_os = "linux")]
    #[allow(clippy::too_many_arguments)]
    fn present_resident_writer_result(
        &mut self,
        conversation: crate::storage::Uuid,
        capture: &crate::conversation::ResidentSourceCapture,
        association_before: Option<&crate::conversation::HistoricalPageAssociation>,
        produced: Option<crate::conversation::WriterSelection>,
        protect_source: bool,
        result: Option<&str>,
    ) -> Result<()> {
        use super::resident_output::{format_exchange, ResidentOutputText};
        use crate::{conversation::Role, storage::Namespace, writer};
        use anyhow::Context;

        let selected = produced.context("fresh Writer selection unavailable")?;
        let (draft, document, about) = selected.presentation()?;
        // A refinement reuses the note's original source. Its request belongs to
        // the new draft's exchange, even when several drafts share that source.
        let user = self
            .ledger
            .writer_turn(writer::stage(draft.exchange, "user"), conversation)?;
        anyhow::ensure!(
            user.exchange == draft.exchange
                && user.role == Role::User
                && user.outcome == Outcome::Interpreted
                && user.sequence < draft.sequence,
            "Writer request does not precede the selected draft in its exchange"
        );
        anyhow::ensure!(
            document == capture.document()
                && self
                    .ledger
                    .expected(Namespace::Conversation, conversation)?
                    == selected.root,
            "Writer draft changed before page placement"
        );
        #[cfg(all(target_os = "linux", feature = "installed-resident-output"))]
        let association = self
            .workflow
            .installed_source_association(&self.ledger, capture)?;
        #[cfg(not(all(target_os = "linux", feature = "installed-resident-output")))]
        let association = self.ledger.resident_answer_association(capture)?;
        anyhow::ensure!(
            association.as_ref().map(|a| a.binding_revision())
                == association_before.map(|a| a.binding_revision()),
            "Writer page association changed during generation"
        );
        let request = user
            .text
            .as_deref()
            .context("Writer request text unavailable")?;
        let draft_text = crate::conversation_layout::writer_draft_text(
            draft
                .text
                .as_deref()
                .context("Writer draft text unavailable")?,
            about.as_deref(),
        )?;
        if let Some(result) = result {
            let full = format_exchange(request, format_args!("{result}\n\n{draft_text}"));
            let receipt = format!("{result}\n\nFull draft saved in Buddy history.\n");
            return self.workflow.place_resident_writer_export(
                &self.ledger,
                conversation,
                &full,
                &receipt,
                association.as_ref(),
                &selected.root,
            );
        }
        let text = format_exchange(request, draft_text);
        let output = if protect_source {
            ResidentOutputText::WriterSourceDraft(&text)
        } else {
            ResidentOutputText::Plain(&text)
        };
        self.workflow.place_resident_writer_draft(
            &self.ledger,
            conversation,
            output,
            association.as_ref(),
            &selected.root,
        )
    }

    #[cfg(all(target_os = "linux", feature = "installed-resident-output"))]
    fn blocked_unbound_insertion(&self) -> Option<remarkable_open_sdk::OperationId> {
        self.workflow
            .resident_source
            .as_ref()?
            .blocked_unbound_insertion()
    }

    #[cfg(all(target_os = "linux", feature = "installed-resident-output"))]
    fn prepare_model_images(&mut self, attempt: &mut Attempt) -> Result<Vec<Vec<u8>>> {
        let images = self.load_model_images(attempt)?;
        self.prepare_handwriting_context(attempt, &images)?;
        Ok(images)
    }

    fn load_model_images(&mut self, attempt: &mut Attempt) -> Result<Vec<Vec<u8>>> {
        anyhow::ensure!(
            self.handwriting_operation.is_none(),
            "handwriting context already captured for this operation"
        );
        #[cfg(all(target_os = "linux", feature = "installed-resident-output"))]
        if attempt.resident_output() && attempt.resident_answer.is_none() {
            if let Some(original) = self.blocked_unbound_insertion() {
                self.workflow.check_request_progress()?;
                attempt.outcome(
                    &self.ledger,
                    false,
                    Outcome::Failed,
                    AttemptReason::NativeOutputUnavailable,
                )?;
                anyhow::bail!(
                    "Reader cannot insert an answer page until original operation {} is reconciled",
                    original.0
                );
            }
        }
        let images = attempt.images(&self.ledger)?;
        anyhow::ensure!(!images.is_empty(), "prepared overview absent");
        Ok(images)
    }

    fn prepare_handwriting_context(
        &mut self,
        attempt: &mut Attempt,
        images: &[Vec<u8>],
    ) -> Result<()> {
        #[cfg(any(target_os = "linux", test))]
        if attempt.selected_resident() {
            let targets = images
                .iter()
                .map(|image| crate::storage::digest(image))
                .collect();
            attempt.capture_selected_handwriting(&targets)?;
        }
        let handwriting = self.handwriting.as_ref().map(|runtime| {
            let targets = images
                .iter()
                .map(|image| crate::storage::digest(image))
                .collect();
            runtime.capture(self.ledger.store(), &targets, &mut || {
                attempt
                    .check_selected()
                    .and_then(|_| self.workflow.check_captured_reader_progress())
                    .map_err(|_| crate::handwriting::ContextFailure::Canceled)
            })
        });

        if let Some(capture) = &handwriting {
            log::debug!("Handwriting selection {}", capture.diagnostic());
        }
        self.handwriting_operation = handwriting;
        anyhow::ensure!(
            self.handwriting_operation
                .as_ref()
                .is_none_or(|c| c.failure.is_none()),
            "handwriting context unavailable"
        );

        self.workflow.check_captured_reader_progress()
    }

    fn run_prepared(&mut self, attempt: &mut Attempt) -> Result<()> {
        self.run_prepared_with(attempt, None)
    }

    fn run_prepared_with(
        &mut self,
        attempt: &mut Attempt,
        bound_reading: Option<(AnalysisResult, BoundContext)>,
    ) -> Result<()> {
        let shared_interpretation = bound_reading.is_some();
        let personalization = self.personalization.clone();
        let images = self.load_model_images(attempt)?;
        // Selected memory publication may read a legacy capture but does not
        // have authority to navigate or write a standalone page.
        let standalone_page = if attempt.legacy_output() && !self.selected_subject_memory {
            let source = image::load_from_memory(&images[0])?;
            match self.open_standalone_page(&source)? {
                StandaloneOpening::Opened(page) => Some(page),
                StandaloneOpening::Refused(reason) => {
                    attempt.outcome(&self.ledger, false, Outcome::Failed, reason)?;
                    return Ok(());
                }
            }
        } else {
            None
        };
        let (result, marked, confirmed_context, retained, source) = if let Some((result, source)) =
            bound_reading
        {
            (Some(result), None, None, Some(images), Some(source))
        } else {
            self.prepare_handwriting_context(attempt, &images)?;
            let context = self
                .handwriting_operation
                .as_ref()
                .and_then(|c| c.context.clone());
            let (result, marked) =
                self.analyze_and_answer(attempt, encode_model_images(images), context.as_deref())?;
            (result, marked, context, None, None)
        };

        match result {
            None => {
                if let Some(marked) = marked {
                    self.workflow.check_request_progress()?;
                    let fresh = attempt.interpret_marked_question(
                        &self.ledger,
                        &marked.text,
                        marked.region,
                        marked.target.as_ref(),
                        None,
                    )?;
                    if let (Some(fresh), Some(destination)) = (fresh, attempt.marked_destination) {
                        return self.workflow.present_marked_question(
                            &self.ledger,
                            &attempt.user,
                            fresh,
                            attempt.marked_source.as_deref(),
                            destination,
                        );
                    }
                    info!("Marked question retained. User-only presentation unavailable");
                    self.workflow.report_failure(Failure::Selection)?;
                    return Ok(());
                }
                info!("No clear selected region or readable question detected");
                // Record a non-ink diagnostic (no text output)
                self.workflow.report_failure(Failure::Selection)?;
                attempt.outcome(
                    &self.ledger,
                    false,
                    Outcome::Failed,
                    AttemptReason::NoSelection,
                )?;
                return Ok(());
            }
            Some(mut result) => {
                // Re-read the acknowledged stored batch; never query the device again.
                let verification = encode_model_images(match retained {
                    Some(images) => images,
                    None => attempt.images(&self.ledger)?,
                });
                let failure = if shared_interpretation {
                    None
                } else {
                    self.verify_question(
                        attempt,
                        &result,
                        &verification,
                        confirmed_context.as_deref(),
                    )?
                };
                if let Some(failure) = failure {
                    info!("Independent question reading disagreed or was uncertain; no answer written");
                    self.workflow.report_failure(failure)?;
                    attempt.outcome(
                        &self.ledger,
                        false,
                        Outcome::Failed,
                        if failure == Failure::Provider {
                            AttemptReason::ProviderFailure
                        } else {
                            AttemptReason::TranscriptionDisagreement
                        },
                    )?;
                    return Ok(());
                }
                info!("Got verified Q&A");

                let installed_selection = (self.workflow.uses_installed_reader_history()
                    && attempt.resident_output())
                .then_some(&result.selection);
                let mut fresh =
                    if let Some(marked) = marked.filter(|marked| marked.text == result.question) {
                        self.workflow.check_request_progress()?;
                        attempt.interpret_marked_question(
                            &self.ledger,
                            &result.question,
                            marked.region,
                            result.target.as_ref(),
                            installed_selection,
                        )?
                    } else {
                        attempt.interpret_source_target(
                            &self.ledger,
                            &result.question,
                            result.target.as_ref(),
                            installed_selection,
                        )?;
                        None
                    };
                if attempt.source_target_enabled() {
                    result.about = Some(result.source_target_about()?);
                }
                let preserve_marked_user = fresh.is_some();
                #[cfg(all(target_os = "linux", feature = "installed-resident-output"))]
                self.show_selected_first_question(attempt, &result)?;
                let mut memory_view = None;
                if shared_interpretation
                    || self.memory.is_some()
                    || personalization.effective_text().is_some()
                {
                    let enriched = self.enrich_answer(
                        attempt,
                        &mut result,
                        &verification,
                        &personalization,
                        source.as_ref(),
                    );
                    // A submitted replacement is already the shared winner,
                    // even if the transport wrapped the cancellation error.
                    #[cfg(all(target_os = "linux", feature = "installed-resident-output"))]
                    if self.workflow.has_editor_successor() {
                        return Ok(());
                    }
                    if let Err(error) = enriched {
                        #[cfg(all(target_os = "linux", feature = "installed-resident-output"))]
                        if let Some(source) = source.as_ref() {
                            self.workflow.end_next_message_wait();
                            if self.workflow.runtime_failed() {
                                // The captured binding outlives the foreground renderer.
                                attempt
                                    .selected_first_answer()?
                                    .retain_first_request_failure(
                                        &source.binding,
                                        AttemptReason::Canceled,
                                    )?;
                                return Err(error);
                            }
                        }
                        #[cfg(all(target_os = "linux", feature = "installed-resident-output"))]
                        if let Some(failure) =
                            error.downcast_ref::<super::selected_resident_reader::feedback::RequestFailure>()
                        {
                            if let Some(page) = self.selected_first_answer.take() {
                                let selected = attempt.selected_first_answer()?;
                                let failed =
                                    selected.retain_first_request_failure(&page.binding, failure.0.clone())?;
                                let (policy, admission) = selected.first_output_admission()?;
                                if super::selected_resident_reader::feedback::present(
                                    &mut self.workflow,
                                    policy,
                                    admission,
                                    page,
                                    failed,
                                )
                                .is_err()
                                {
                                    log::debug!(
                                        "Selected Reader failure retained without page output"
                                    );
                                }
                                return Err(error);
                            }
                        }
                        log::warn!("Contextual answer was not completed");
                        self.workflow.report_failure(Failure::Provider)?;
                        if preserve_marked_user {
                            return Err(error);
                        }
                        let canceled = self.workflow.input_failed();
                        attempt.outcome(
                            &self.ledger,
                            false,
                            if canceled {
                                Outcome::Canceled
                            } else {
                                Outcome::Failed
                            },
                            if canceled {
                                AttemptReason::Canceled
                            } else {
                                AttemptReason::ProviderFailure
                            },
                        )?;
                        return Err(error);
                    }
                    memory_view = enriched?;
                    info!("Got verified Q&A with optional subject memory");
                }
                drop(verification);
                let memory = self.memory.clone();
                let mut prepared = None;
                let mut publication_called = false;
                if let (Some(memory), Some(view)) = (memory, memory_view.as_ref()) {
                    let published = if attempt.is_selected() {
                        self.publish_answer(
                            attempt,
                            &result,
                            standalone_page,
                            shared_interpretation,
                            Some((memory.as_ref(), view)),
                            shared_interpretation,
                        )
                    } else {
                        memory.with_current(view, &mut || {
                            if preserve_marked_user {
                                anyhow::ensure!(
                                    !std::mem::replace(&mut publication_called, true),
                                    "marked answer publication callback already consumed"
                                );
                            }
                            prepared = self.prepare_marked_answer(
                                attempt,
                                &result,
                                fresh.take(),
                                !view.selected(),
                            )?;
                            if prepared.is_some() {
                                return Ok(());
                            }
                            self.publish_answer(
                                attempt,
                                &result,
                                standalone_page,
                                !view.selected(),
                                None,
                                false,
                            )
                        })
                    };
                    if let Err(error) = published {
                        if attempt.assistant.is_none() && !preserve_marked_user {
                            let canceled = self.workflow.input_failed();
                            attempt.outcome(
                                &self.ledger,
                                false,
                                if canceled {
                                    Outcome::Canceled
                                } else {
                                    Outcome::Failed
                                },
                                if canceled {
                                    AttemptReason::Canceled
                                } else {
                                    AttemptReason::ProviderFailure
                                },
                            )?;
                        }
                        return Err(error);
                    }
                } else {
                    prepared = self.prepare_marked_answer(attempt, &result, fresh.take(), true)?;
                    if prepared.is_none() {
                        self.publish_answer(
                            attempt,
                            &result,
                            standalone_page,
                            true,
                            None,
                            shared_interpretation,
                        )?;
                    }
                }
                if let Some(prepared) = prepared {
                    self.workflow.present_marked_answer(
                        &self.ledger,
                        &attempt.user,
                        prepared,
                        attempt.marked_source.as_deref(),
                    )?;
                }
            }
        }

        info!("=== Iteration Complete ===");
        Ok(())
    }

    fn compose_result(result: &AnalysisResult) -> String {
        let body = Workflow::compose_qa(&result.question, &result.answer, result.selection.center);
        Workflow::with_source_description(body, result.about.as_deref())
    }

    fn prepare_marked_answer(
        &mut self,
        attempt: &mut Attempt,
        result: &AnalysisResult,
        fresh: Option<crate::conversation::marked_question::FreshMarkedQuestion>,
        allow_native: bool,
    ) -> Result<Option<crate::conversation::marked_question::MarkedAnswer>> {
        let (Some(fresh), Some(target)) = (fresh, attempt.marked_destination) else {
            return Ok(None);
        };
        if !allow_native || attempt.is_selected() {
            return Ok(None);
        }
        self.workflow.check_request_progress()?;
        let Some(binding) = self.workflow.marked_answer_binding(
            &self.ledger,
            target,
            fresh.presentation_head().0,
        )?
        else {
            info!("Marked question erase refused: pair presentation unavailable");
            return Ok(None);
        };
        attempt
            .prepare_marked_answer(
                &self.ledger,
                fresh,
                Self::compose_result(result),
                target,
                binding,
            )
            .map(Some)
    }
    fn publish_answer(
        &mut self,
        attempt: &mut Attempt,
        result: &AnalysisResult,
        standalone_page: Option<AnswerPageType>,
        allow_native: bool,
        memory: Option<(&dyn crate::memory::Provider, &crate::memory::QueryResult)>,
        bound_reader: bool,
    ) -> Result<()> {
        self.answer_progress_check(bound_reader)(&mut self.workflow)?;
        attempt.check_selected()?;
        let installed = self.workflow.uses_installed_reader_history() && attempt.resident_output();
        let stored_answer = if bound_reader {
            Workflow::with_source_description(result.answer.clone(), result.about.as_deref())
        } else if installed {
            result.answer.clone()
        } else {
            Self::compose_result(result)
        };
        attempt.generated_with_memory(&self.ledger, stored_answer, memory)?;
        #[cfg(all(target_os = "linux", feature = "installed-resident-output"))]
        if let Some(page) = self.selected_first_answer.as_mut() {
            // Return can arrive during the commit. Check the original peer
            // before claiming output, while the generated answer is current.
            let queued = self.workflow.check_shared_handwritten_submit(attempt, page);
            self.workflow.end_next_message_wait();
            if self.workflow.has_editor_successor() {
                return Ok(());
            }
            queued?;
        }
        self.place_answer(attempt, result, standalone_page, allow_native, &mut |_| {
            Ok(())
        })
    }

    #[cfg(all(target_os = "linux", feature = "installed-resident-output"))]
    fn show_selected_first_question(
        &mut self,
        attempt: &mut Attempt,
        result: &AnalysisResult,
    ) -> Result<()> {
        use anyhow::Context as _;
        let Some(page) = self.selected_first_answer.as_mut() else {
            return Ok(());
        };
        let selected = attempt.selected_first_answer()?;
        let binding = page.binding.clone();
        let owner = self
            .workflow
            .resident_source
            .as_mut()
            .context("selected output owner absent")?;
        let health = self
            .workflow
            .service_health
            .as_mut()
            .context("selected output service health absent")?;
        if owner.selected_foreground_interrupted() {
            return Ok(());
        }
        let mut pin = None;
        let mut claim = None;
        let reused = page.reused.is_some();
        let staged = owner.render_selected_first_output(
            health,
            page,
            super::resident_output::ResidentOutputText::ReaderQuestion {
                question: &result.question,
                about: result.resident_about(true),
            },
            selected.output_deadline()?,
            &mut |target| {
                let (effect, token) = selected.start_first_question(&binding, target)?;
                pin = Some(effect);
                claim = Some(token);
                Ok(None)
            },
        );
        drop(pin);
        if reused
            && !health.failed()
            && staged.as_ref().is_err_and(|error| {
                error
                    .chain()
                    .any(|cause| cause.is::<super::resident_output::ReaderTextUnavailable>())
            })
        {
            // A saved edit or a live draft prevented insertion. Keep answering
            // in history, without offering an answer-only edit or a retry.
            self.selected_first_answer = None;
        } else if !owner.selected_foreground_interrupted() || health.failed() {
            staged?;
        }
        if let Some(token) = claim {
            attempt.accept_selected_first_question(token)?;
        }
        Ok(())
    }

    fn place_answer(
        &mut self,
        attempt: &mut Attempt,
        result: &AnalysisResult,
        standalone_page: Option<AnswerPageType>,
        allow_native: bool,
        before_output: &mut dyn FnMut(&Ledger) -> Result<()>,
    ) -> Result<()> {
        #[cfg(not(target_os = "linux"))]
        let _ = before_output;
        if attempt.is_selected() {
            if attempt.selected_resident() {
                #[cfg(all(target_os = "linux", feature = "installed-resident-output"))]
                if allow_native {
                    if let Some(mut page) = self.selected_first_answer.take() {
                        use anyhow::Context as _;

                        let selected = attempt.selected_first_answer()?;
                        let binding = page.binding.clone();
                        let text = super::resident_output::ResidentOutputText::Reader {
                            question: &result.question,
                            answer: &result.answer,
                            center: result.selection.center,
                            about: result.resident_about(true),
                        };
                        let mut _pin = None;
                        let owner = self
                            .workflow
                            .resident_source
                            .as_mut()
                            .context("selected output owner absent")?;
                        let health = self
                            .workflow
                            .service_health
                            .as_mut()
                            .context("selected output service health absent")?;
                        let mut started = false;
                        let rendered = if owner.selected_foreground_interrupted() {
                            Ok(())
                        } else {
                            let deadline = selected.output_deadline()?;
                            let notice = page.saved_answer_notice(text)?;
                            let output = notice
                                .as_deref()
                                .map(super::resident_output::ResidentOutputText::Plain)
                                .unwrap_or(text);
                            owner.render_selected_first_output(
                                health,
                                &mut page,
                                output,
                                deadline,
                                &mut |target| {
                                    started = true;
                                    let (effect, save) = if notice.is_some() {
                                        selected.pin_saved_answer_notice(&binding, target)?
                                    } else {
                                        let (pin, pending) =
                                            selected.start_first_output(&binding, target)?;
                                        (
                                            pin,
                                            super::resident_source::SelectedSave::Answer(Box::new(
                                                pending,
                                            )),
                                        )
                                    };
                                    _pin = Some(effect);
                                    Ok(Some(save))
                                },
                            )
                        };
                        // The user's draft may first appear during the final
                        // save check, before any answer write has begun.
                        use super::resident_output::development::saved_reader::InexactSave;
                        let changed = rendered.as_ref().is_err_and(|e| e.is::<InexactSave>());
                        let interrupted = owner.selected_foreground_interrupted();
                        if !started && !health.failed() && (interrupted || changed) {
                            if interrupted {
                                owner.observe_selected_prefix(&mut page);
                            }
                            if owner.resume_shared_question(attempt, &mut page).is_err() {
                                log::debug!("No current Shared question to resume");
                            }
                            if let Some(saved) = page
                                .prefix
                                .as_ref()
                                .filter(|prefix| {
                                    interrupted
                                        && prefix.question.as_deref()
                                            == Some(result.question.as_str())
                                })
                                .and_then(|prefix| prefix.saved_question())
                            {
                                self.workflow
                                    .defer_shared_answer(selected.handwritten_return(
                                        &binding,
                                        saved,
                                        &result.question,
                                        &result.answer,
                                    )?);
                                return Ok(());
                            }
                        }
                        return rendered;
                    }
                }
                return Ok(());
            }
            anyhow::bail!("Selected Generated draft acknowledged; qualified Pending/native output unavailable");
        }
        if !allow_native || (attempt.legacy_output() && self.selected_subject_memory) {
            attempt.outcome(
                &self.ledger,
                true,
                Outcome::Failed,
                AttemptReason::NativeOutputUnavailable,
            )?;
            return Ok(());
        }
        #[cfg(target_os = "linux")]
        if attempt.resident_output() {
            let installed = self.workflow.uses_installed_reader_history();
            let text = super::resident_output::ResidentOutputText::Reader {
                question: &result.question,
                answer: &result.answer,
                center: result.selection.center,
                about: result.resident_about(installed),
            };
            let conversation = attempt.user.conversation;
            let association = attempt.resident_answer.clone();
            let mut pending_output = None;
            let rendered = self.workflow.render_resident_answer(
                &self.ledger,
                conversation,
                text,
                association.as_ref(),
                &mut || {
                    if pending_output.is_none() {
                        before_output(&self.ledger)?;
                        pending_output = Some(attempt.start_resident_output(&self.ledger)?);
                    }
                    Ok(())
                },
            );
            let recorded = match &rendered {
                Ok(super::resident_output::ResidentOutputOutcome::Unavailable) => {
                    if let Some(pending) = &pending_output {
                        // Placement can refuse text after successfully probing
                        // and restoring the source, before an insertion or write.
                        attempt.refuse_after_restored_page(
                            &self.ledger,
                            crate::conversation::ExpectedHeads(
                                [pending.acknowledgment.applied_root_revision].into(),
                            ),
                        )
                    } else {
                        attempt.outcome(
                            &self.ledger,
                            true,
                            Outcome::Failed,
                            AttemptReason::NativeOutputUnavailable,
                        )
                    }
                }
                Ok(super::resident_output::ResidentOutputOutcome::InsertionRefused) => attempt
                    .outcome(
                        &self.ledger,
                        true,
                        Outcome::Failed,
                        AttemptReason::NoSuccessor,
                    ),
                Ok(super::resident_output::ResidentOutputOutcome::Unresolved) => attempt.outcome(
                    &self.ledger,
                    true,
                    Outcome::ReconcileRequired,
                    AttemptReason::DeviceUncertain,
                ),
                Ok(super::resident_output::ResidentOutputOutcome::SubmittedUnverified) => {
                    #[cfg(feature = "installed-resident-output")]
                    if let (Some(pending), Some(owner), Some(stored_answer)) = (
                        &pending_output,
                        self.workflow.resident_source.as_mut(),
                        attempt
                            .assistant
                            .as_ref()
                            .and_then(|turn| turn.text.as_deref()),
                    ) {
                        if owner.defer_reader_save(pending, stored_answer) {
                            return Ok(());
                        }
                    }
                    attempt.outcome(
                        &self.ledger,
                        true,
                        Outcome::ReconcileRequired,
                        AttemptReason::SubmittedUnverified,
                    )
                }
                Ok(super::resident_output::ResidentOutputOutcome::ReusedWithoutWrite) => attempt
                    .outcome(
                        &self.ledger,
                        true,
                        Outcome::Failed,
                        AttemptReason::NativeOutputUnavailable,
                    ),
                Err(error)
                    if pending_output.is_none()
                        && error.is::<super::resident_output::ReaderTextUnavailable>() =>
                {
                    attempt.outcome(
                        &self.ledger,
                        true,
                        Outcome::Failed,
                        AttemptReason::NativeOutputUnavailable,
                    )
                }
                Err(_)
                    if pending_output.is_none()
                        && self.workflow.input_failed()
                        && !self.workflow.runtime_failed() =>
                {
                    #[cfg(feature = "installed-resident-output")]
                    if let Some(owner) = self
                        .workflow
                        .resident_source
                        .as_mut()
                        .filter(|owner| owner.opened_foreground_interrupted())
                    {
                        return owner.retain_opened_answer(attempt, &self.ledger);
                    }
                    attempt.outcome(
                        &self.ledger,
                        true,
                        Outcome::Canceled,
                        AttemptReason::Canceled,
                    )
                }
                Err(_) => attempt.outcome(
                    &self.ledger,
                    true,
                    Outcome::ReconcileRequired,
                    AttemptReason::DeviceUncertain,
                ),
            };
            if let Err(recording) = recorded {
                return Err(anyhow::anyhow!(
                    "resident output {:?}; terminal recording failed: {recording:#}",
                    rendered.as_ref().err()
                ));
            }
            let outcome = rendered?;
            #[cfg(all(target_os = "linux", feature = "installed-resident-output"))]
            if self.workflow.opened_submission().is_some() {
                anyhow::ensure!(
                    outcome == super::resident_output::ResidentOutputOutcome::SubmittedUnverified,
                    "Buddy answer could not be submitted on its opened page"
                );
            }
            let _ = outcome;
            return Ok(());
        }
        if !attempt.legacy_output() {
            attempt.outcome(
                &self.ledger,
                true,
                Outcome::Failed,
                AttemptReason::NativeOutputUnavailable,
            )?;
            return Ok(());
        }
        let page = standalone_page
            .ok_or_else(|| anyhow::anyhow!("Standalone Reader answer page was not opened"))?;
        // Persist uncertainty before the first text output effect.
        attempt.outcome(
            &self.ledger,
            true,
            Outcome::ReconcileRequired,
            AttemptReason::OutputPending,
        )?;
        let rendered = self.render_standalone_answer(result, page);
        let recorded = match &rendered {
            Ok(()) => attempt.outcome(
                &self.ledger,
                true,
                Outcome::ReconcileRequired,
                AttemptReason::SubmittedUnverified,
            ),
            Err(_) => attempt.outcome(
                &self.ledger,
                true,
                Outcome::ReconcileRequired,
                AttemptReason::DeviceUncertain,
            ),
        };
        if let Err(recording) = recorded {
            return Err(anyhow::anyhow!(
                "output result {:?}; terminal recording failed: {recording:#}",
                rendered.as_ref().err()
            ));
        }
        if let Err(e) = rendered {
            error!("Error rendering answer: {}", e);
            if self.workflow.runtime_failed() {
                return Err(e);
            }
            // On error, retain the typed diagnostic without source feedback
            self.workflow.report_failure(Failure::Device)?;
            return Err(e);
        }
        Ok(())
    }

    /// First pass:
    /// 1. Detects outlined or highlighted content
    /// 2. Extracts handwritten question
    /// 3. Generates answer
    /// 4. Provides bounding boxes
    ///
    /// Returns None if no clear selection/question is found.
    fn analyze_and_answer(
        &mut self,
        attempt: &Attempt,
        images: Vec<String>,
        context: Option<&crate::handwriting::ConfirmedContext>,
    ) -> Result<(Option<AnalysisResult>, Option<MarkedFragment>)> {
        #[cfg(any(target_os = "linux", test))]
        let context = context.or_else(|| attempt.selected_handwriting());
        attempt.check_selected()?;
        info!("Sending analysis + answer proposal");

        let prompt = if self.workflow.uses_installed_reader_history()
            && attempt.resident_output()
            && !attempt.source_target_enabled()
        {
            std::borrow::Cow::Owned(format!("{ANALYSIS_PROMPT}\n\n{SOURCE_SUBJECT_PROMPT}"))
        } else {
            std::borrow::Cow::Borrowed(ANALYSIS_PROMPT)
        };
        let payload = context
            .map(|context| {
                crate::handwriting::runtime::reader_payload(&prompt, false, &images, context)
            })
            .transpose()?;
        let owned = ModelContent(&mut self.llm);
        owned.0.clear_content();
        if let Some(parts) = payload {
            crate::handwriting::runtime::send_parts(owned.0, &parts);
        } else {
            owned.0.add_text_content(&prompt);
            for image in &images {
                owned.0.add_image_content(image);
            }
        }
        drop(images);

        if attempt.source_target_enabled() {
            owned
                .0
                .add_text_content(crate::conversation::target::GEOMETRY_CONTRACT);
        }
        if !attempt.is_selected() {
            owned.0.add_text_content(MARKED_QUESTION_PROMPT);
        }
        let mut progress_failed = false;
        // Stored source readback, recipe verification, base64 encoding and model
        // payload assembly all consume the original acquisition budget. Retire
        // that deadline only at the actual first provider-admission boundary.
        self.workflow.deliver_reader_acquisition()?;
        let response = match attempt.execute_model(&mut *owned.0, &mut || {
            let result = attempt
                .model_progress()
                .and_then(|_| self.workflow.check_request_progress());
            progress_failed |= result.is_err();
            result
        }) {
            Ok(response) => response,
            Err(error) => {
                if !progress_failed {
                    self.workflow.report_failure(Failure::Provider)?;
                }
                return Err(error);
            }
        };
        self.workflow.check_request_progress()?;
        info!("Analysis response received ({} bytes)", response.len());
        attempt.check_selected()?;
        let marked = if attempt.is_selected() {
            None
        } else {
            Self::parse_marked_fragment(&response)
        };
        Ok((Self::parse_analysis_response(&response), marked))
    }

    fn analysis_separator(response: &str) -> Option<usize> {
        response.match_indices("---").find_map(|(start, marker)| {
            let header = &response[..start];
            let line = header.rsplit('\n').next()?.trim();
            let rest = &response[start + marker.len()..];
            let standalone = line.is_empty() && rest.split('\n').next()?.trim().is_empty();
            // A compact question can end the header only after the required selection center.
            // In the usual field order even literal "---ANSWER:" belongs to the handwritten question.
            let final_question = line.starts_with("QUESTION:")
                && header
                    .lines()
                    .any(|field| field.trim_start().starts_with("SELECTION_CENTER:"));
            // Older responses can attach the answer boundary to the final question or coordinate field.
            // The JSON and subject fields can themselves contain literal "---ANSWER:" text.
            let compact = (line.is_empty()
                || final_question
                || line.starts_with("QUESTION_BOX:")
                || line.starts_with("SELECTION_CENTER:"))
                && rest.trim_start().starts_with("ANSWER:");
            (standalone || compact).then_some(start)
        })
    }

    fn parse_marked_fragment(response: &str) -> Option<MarkedFragment> {
        let separator = Self::analysis_separator(response)?;
        let answer = response[separator + 3..]
            .trim()
            .strip_prefix("ANSWER:")?
            .trim();
        if answer.is_empty() {
            return None;
        }
        let header = &response[..separator];
        let field = |prefix: &str| {
            let mut values = header
                .lines()
                .filter_map(|line| line.trim().strip_prefix(prefix));
            let value = values.next()?.trim();
            values.next().is_none().then_some(value)
        };
        if field("HANDWRITTEN_QUESTION_MARK:")? != "present" {
            return None;
        }
        let question = field("QUESTION:")?;
        if question.trim().is_empty()
            || question.len() > 4096
            || question.eq_ignore_ascii_case("NONE")
            || question.chars().any(char::is_control)
        {
            return None;
        }
        let bounds = Self::parse_bounding_box(field("QUESTION_BOX:")?)?;
        let region = [bounds.x, bounds.y, bounds.width, bounds.height];
        crate::conversation::reader_plan::checked_region(region).ok()?;
        Some(MarkedFragment {
            text: question.to_owned(),
            region,
            target: field("TARGET_JSON:").and_then(crate::conversation::target::parse_candidate),
        })
    }

    fn parse_target_candidate(
        header: &str,
        bounds: Option<&BoundingBox>,
        center: SelectionCenter,
    ) -> Option<crate::conversation::target::Candidate> {
        use crate::conversation::{reader_plan::checked_region, target};
        use target::geometry::SCALE;

        let mut fields = header
            .lines()
            .filter_map(|line| line.trim().strip_prefix("TARGET_JSON:"));
        let mut candidate = target::parse_candidate(fields.next()?.trim())?;
        if fields.next().is_some() {
            return None;
        }
        // Only new Reader observations carry both regions in the same frame.
        // The question rectangle is independent of permission to erase ink.
        if let (target::Understanding::Interpreted, Some(outline), Some(b)) = (
            &candidate.understanding,
            &candidate.geometry,
            bounds.and_then(|b| checked_region([b.x, b.y, b.width, b.height]).ok()),
        ) {
            let min = [
                b.x as u32 * SCALE / SCREENSHOT_VIRTUAL_WIDTH,
                b.y as u32 * SCALE / SCREENSHOT_VIRTUAL_HEIGHT,
            ];
            let max = [
                ((b.x + b.width) as u32 * SCALE).div_ceil(SCREENSHOT_VIRTUAL_WIDTH),
                ((b.y + b.height) as u32 * SCALE).div_ceil(SCREENSHOT_VIRTUAL_HEIGHT),
            ];
            let subject = center
                .normalized()
                .map(|v| (v * f64::from(SCALE)).round() as u32);
            if let Some(trimmed) = outline.without_question(subject, min, max) {
                candidate.geometry = Some(trimmed);
            }
        }
        Some(candidate)
    }

    fn parse_analysis_response(response: &str) -> Option<AnalysisResult> {
        // Parse the response
        if response.trim().to_uppercase().starts_with("NONE") {
            return None;
        }

        // Parse the structured response
        // Missing fields or explicit abstention must never become typed Q&A.
        let separator = Self::analysis_separator(response)?;
        let (header, body) = (&response[..separator], &response[separator + 3..]);
        let answer_text = body.trim().strip_prefix("ANSWER:")?.trim();

        // Extract question text
        let question_text = Self::extract_field(header, "QUESTION:");
        if [question_text.as_str(), answer_text]
            .iter()
            .any(|value| value.is_empty() || value.eq_ignore_ascii_case("NONE"))
        {
            return None;
        }

        // Extract bounding boxes
        let question_box = Self::parse_bounding_box(&Self::extract_field(header, "QUESTION_BOX:"));
        let mut centers = header
            .lines()
            .filter_map(|line| line.trim().strip_prefix("SELECTION_CENTER:"));
        let raw_center = centers.next()?;
        if centers.next().is_some() {
            return None;
        }
        let parts: Vec<_> = raw_center.split(',').map(str::trim).collect();
        if parts.len() != 2 {
            return None;
        }
        let selection_center = SelectionCenter::from_pixels(
            parts[0].parse().ok()?,
            parts[1].parse().ok()?,
            SCREENSHOT_VIRTUAL_WIDTH,
            SCREENSHOT_VIRTUAL_HEIGHT,
        )?;

        let mut subjects = header
            .lines()
            .filter_map(|line| line.trim().strip_prefix(SOURCE_SUBJECT_FIELD));
        let subject = subjects
            .next()
            .map(str::trim)
            .filter(|text| subjects.next().is_none() && !text.eq_ignore_ascii_case(&question_text))
            .and_then(|text| {
                if text.eq_ignore_ascii_case("NONE") {
                    Some(ReaderSubject::Uncertain)
                } else {
                    ReaderSourceSubject::from_proposal(text).map(ReaderSubject::Recognized)
                }
            });

        debug!("Parsed question ({} bytes)", question_text.len());
        debug!("Question box: {:?}", question_box);
        debug!("Selected-content center: {}", selection_center);

        let target = Self::parse_target_candidate(header, question_box.as_ref(), selection_center);
        Some(AnalysisResult {
            question: question_text,
            answer: answer_text.to_string(),
            _question_box: question_box,
            selection: ReaderSelection {
                center: selection_center,
                subject,
            },
            target,
            about: None,
        })
    }

    fn verify_question(
        &mut self,
        attempt: &Attempt,
        result: &AnalysisResult,
        images: &[String],
        context: Option<&crate::handwriting::ConfirmedContext>,
    ) -> Result<Option<Failure>> {
        #[cfg(any(target_os = "linux", test))]
        let context = context.or_else(|| attempt.selected_handwriting());
        attempt.check_selected()?;
        let Some(bounds) = &result._question_box else {
            return Ok(Some(Failure::Transcription));
        };
        if !(0..1024).contains(&bounds.y) || bounds.height <= 0 {
            return Ok(Some(Failure::Transcription));
        }
        let prompt = "Transcribe only the handwritten question in these images of the same page. \
             Use the outline or highlight and placement to identify the question, which may \
             be nearby or inside the outline and may refer to the selection without repeating it. \
             Distinguish the question from selected content and surrounding notes whether they \
             are handwritten or printed. Preserve only the visible question text, including \
             shorthand, fragments, and abbreviations. Do not add words from the selection \
             or expand or guess text from context. Do not answer the question. If an essential \
             handwritten word is uncertain, overstruck or unreadable, or the question is absent \
             or cannot be distinguished from the source, return only NONE. Otherwise \
             return one line: TRANSCRIPTION: [exact handwritten text].";
        let payload = context
            .map(|c| crate::handwriting::runtime::reader_payload(prompt, true, images, c))
            .transpose()?;
        let owned = ModelContent(&mut self.llm);
        owned.0.clear_content();
        if let Some(parts) = payload {
            crate::handwriting::runtime::send_parts(owned.0, &parts);
        } else {
            owned.0.add_text_content(prompt);
            for image in images {
                owned.0.add_image_content(image);
            }
        }
        let mut progress_failed = false;
        let reading = match attempt.execute_model(&mut *owned.0, &mut || {
            let result = attempt
                .model_progress()
                .and_then(|_| self.workflow.check_request_progress());
            progress_failed |= result.is_err();
            result
        }) {
            Ok(reading) => reading,
            Err(err) if progress_failed => {
                return Err(err.context("Question verification progress failed"));
            }
            Err(err) => {
                log::warn!("Question verification unavailable: {}", err);
                return Ok(Some(Failure::Provider));
            }
        };
        self.workflow.check_request_progress()?;
        info!(
            "Independent question reading received ({} bytes)",
            reading.len()
        );
        attempt.check_selected()?;
        Ok((!Self::transcriptions_agree(&result.question, &reading))
            .then_some(Failure::Transcription))
    }

    fn transcriptions_agree(question: &str, reading: &str) -> bool {
        let independent = Self::extract_field(reading, "TRANSCRIPTION:");
        crate::analysis::transcriptions_agree(question, &independent)
    }

    /// Extract a field value from the response
    fn extract_field(text: &str, field_name: &str) -> String {
        for line in text.lines() {
            if let Some(value) = line.trim().strip_prefix(field_name) {
                return value.trim().to_string();
            }
        }
        "".to_string()
    }

    /// Parse bounding box from "x,y,width,height" format
    fn parse_bounding_box(text: &str) -> Option<BoundingBox> {
        let parts: Vec<&str> = text.split(',').collect();
        if parts.len() == 4 {
            if let (Ok(x), Ok(y), Ok(w), Ok(h)) = (
                parts[0].trim().parse::<i32>(),
                parts[1].trim().parse::<i32>(),
                parts[2].trim().parse::<i32>(),
                parts[3].trim().parse::<i32>(),
            ) {
                return Some(BoundingBox {
                    x,
                    y,
                    width: w,
                    height: h,
                });
            }
        }
        None
    }

    fn answer_progress_check(&self, bound_reader: bool) -> fn(&mut Workflow) -> Result<()> {
        #[cfg(not(all(target_os = "linux", feature = "installed-resident-output")))]
        let _ = bound_reader;
        #[cfg(all(target_os = "linux", feature = "installed-resident-output"))]
        if bound_reader {
            return Workflow::check_captured_selected_answer_progress;
        }
        Workflow::check_request_progress
    }

    fn enrich_answer(
        &mut self,
        attempt: &Attempt,
        result: &mut AnalysisResult,
        images: &[String],
        preference: &crate::config::PersonalizationSnapshot,
        source: Option<&BoundContext>,
    ) -> Result<Option<crate::memory::QueryResult>> {
        let require_answer = source.is_some();
        #[cfg(all(target_os = "linux", feature = "installed-resident-output"))]
        let lookup = if let Some(source) = source {
            let (policy, _) = attempt.selected_first_answer()?.first_output_admission()?;
            let saved = policy.config().research_policy_snapshot()?.policy();
            stock_reader::research::uses_web_policy(saved, source.intent)?
                .then_some(&source.binding)
        } else {
            None
        };
        #[cfg(all(target_os = "linux", feature = "installed-resident-output"))]
        let answering = std::cell::Cell::new(false);
        #[cfg(all(target_os = "linux", feature = "installed-resident-output"))]
        let progress_page = self
            .selected_first_answer
            .as_ref()
            .filter(|page| {
                page.prefix
                    .as_ref()
                    .is_some_and(|shown| shown.question.is_some())
            })
            .map(|page| page.target.page());
        let progress_check = self.answer_progress_check(require_answer);
        #[cfg(all(target_os = "linux", feature = "installed-resident-output"))]
        let mut progress_check = |workflow: &mut Workflow| -> Result<()> {
            progress_check(workflow)?;
            if let (Some(page), Some(owner)) = (
                self.selected_first_answer.as_mut(),
                workflow.resident_source.as_mut(),
            ) {
                // After a touch, only the one-time handoff check can use the save.
                if !owner.selected_foreground_interrupted() {
                    owner.observe_selected_prefix(page);
                }
                if answering.get() {
                    workflow.check_shared_handwritten_submit(attempt, page)?;
                }
            }
            Ok(())
        };
        let (_query, retrieved) = self
            .memory
            .as_ref()
            .map(|memory| -> Result<_> {
                attempt.check_selected()?;
                progress_check(&mut self.workflow)?;
                let now = std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)?
                    .as_millis()
                    .try_into()?;
                let mut query = crate::memory::Query::new(result.question.clone(), now);
                query.document =
                    attempt.memory_document(self.workflow.uses_installed_reader_history())?;
                #[cfg(all(target_os = "linux", feature = "installed-resident-output"))]
                if lookup.is_some() {
                    let view = attempt.selected_first_answer()?.query_memory(
                        memory.as_ref(),
                        &query,
                        true,
                    )?;
                    return Ok((query, view));
                }
                let view = attempt
                    .query_memory(memory.as_ref(), &query)
                    .map_err(|_| anyhow::anyhow!("subject memory retrieval failed"))?;
                Ok((query, view))
            })
            .transpose()?
            .unzip();
        attempt.check_selected()?;
        progress_check(&mut self.workflow)?;
        use crate::memory::Status;
        if let Some(view) = &retrieved {
            match view.status {
                Status::Disabled | Status::CompleteEmpty
                    if !require_answer && preference.effective_text().is_none() =>
                {
                    return Ok(retrieved)
                }
                Status::Unavailable => anyhow::bail!("subject memory retrieval unavailable"),
                Status::Partial if view.context.facts.is_empty() => {
                    anyhow::bail!("subject memory retrieval incomplete without usable facts")
                }
                _ => {}
            }
        }
        let usable = retrieved.as_ref().filter(|view| {
            matches!(view.status, Status::Complete | Status::Partial)
                && !view.context.facts.is_empty()
        });
        let workflow = &mut self.workflow;
        #[cfg(any(target_os = "linux", test))]
        if attempt.selected_resident() {
            let prior_history = source.and_then(|source| source.history.as_deref());
            let joined = self.memory.as_deref().zip(retrieved.as_ref());
            let target = if require_answer {
                crate::memory::context::AnswerTarget::Notebook
            } else {
                crate::memory::context::AnswerTarget::Ascii
            };
            let workflow = std::cell::RefCell::new(workflow);
            let started = |_deadline: std::time::Instant| {
                #[cfg(all(target_os = "linux", feature = "installed-resident-output"))]
                if let Some(page) = progress_page.filter(|_| !answering.replace(true)) {
                    let workflow = &mut **workflow.borrow_mut();
                    if let (Some(owner), Some(health)) =
                        (&mut workflow.resident_source, &mut workflow.service_health)
                    {
                        let region = attempt
                            .selected_first_answer()
                            .ok()
                            .and_then(|selected| selected.saved_question_region());
                        owner.offer_reader_progress(health, page, _deadline, region);
                    }
                }
            };
            let direct = |engine: &mut dyn LLMEngine, poll: &mut dyn FnMut() -> Result<()>| {
                #[cfg(all(target_os = "linux", feature = "installed-resident-output"))]
                let mut request_failure = None;
                let answer = crate::memory::context::answer_with_resident_handoff(
                    engine,
                    &result.question,
                    images,
                    usable,
                    preference,
                    (prior_history, target),
                    &mut || attempt.model_progress().and_then(|_| poll()),
                    &mut |engine, progress| {
                        let result = attempt.execute_enrichment(engine, progress, joined, started);
                        #[cfg(all(target_os = "linux", feature = "installed-resident-output"))]
                        if let Err(error) = &result {
                            request_failure = error.downcast_ref::<super::selected_resident_reader::feedback::RequestFailure>().cloned();
                        }
                        result
                    },
                );
                #[cfg(all(target_os = "linux", feature = "installed-resident-output"))]
                if let Some(failure) = request_failure {
                    return Err(failure.into());
                }
                answer
            };
            let mut poll = || progress_check(&mut workflow.borrow_mut());
            #[cfg(all(target_os = "linux", feature = "installed-resident-output"))]
            let answer = if let Some(binding) = lookup {
                stock_reader::research::answer_selected(
                    &self.ledger,
                    &mut self.llm,
                    attempt,
                    binding,
                    (&result.question, preference),
                    joined
                        .zip(_query.as_ref())
                        .map(|((provider, view), query)| (provider, query, view)),
                    stock_reader::research::SelectedProgress {
                        poll: &mut poll,
                        confirm: &mut || {
                            workflow
                                .borrow_mut()
                                .check_captured_selected_answer_progress()
                        },
                        started: &started,
                    },
                )
            } else {
                direct(&mut self.llm, &mut poll)
            };
            #[cfg(not(all(target_os = "linux", feature = "installed-resident-output")))]
            let answer = direct(&mut self.llm, &mut poll);
            #[cfg(all(target_os = "linux", feature = "installed-resident-output"))]
            {
                let workflow = workflow.into_inner();
                if let Some(owner) = workflow.resident_source.as_mut() {
                    owner.clear_reader_progress();
                }
                // Keep the saved question's listener through publication.
                answering.set(false);
            }
            result.answer = answer?;
            attempt.check_selected()?;
            progress_check(&mut self.workflow)?;
            return Ok(retrieved);
        }
        result.answer = if let Some(view) = usable.filter(|view| view.selected()) {
            crate::memory::context::answer_with_selected_view(
                &mut self.llm,
                &result.question,
                images,
                view,
                self.ledger.store(),
                Some(preference),
                &mut || {
                    attempt
                        .check_selected()
                        .and_then(|_| workflow.check_request_progress())
                },
            )
        } else {
            crate::memory::context::answer_with_preference(
                &mut self.llm,
                &result.question,
                images,
                usable,
                Some(preference),
                &mut || {
                    attempt
                        .check_selected()
                        .and_then(|_| workflow.check_request_progress())
                },
            )
        }?;
        attempt.check_selected()?;
        self.workflow.check_request_progress()?;
        Ok(retrieved)
    }

    /// Transfer the source request guard to its confirmed, existing adjacent page.
    fn open_standalone_page(&mut self, source: &image::DynamicImage) -> Result<StandaloneOpening> {
        anyhow::ensure!(
            !self.workflow.is_selected(),
            "Selected branch-dependent answer rendering unsupported"
        );
        info!("Opening the adjacent Reader page before model dispatch");
        let completion = self.workflow.navigate_to_next_page()?;
        if completion == crate::device::backend::NavigationCompletion::Legacy {
            // Unverified backends retain the bounded transition fallback.
            self.workflow.delay(std::time::Duration::from_millis(800));
        }

        let unchanged = self.workflow.verify_navigation_to(source)?;
        if completion == crate::device::backend::NavigationCompletion::NoMovement && !unchanged {
            self.workflow.invalidate_captured_viewport();
            anyhow::bail!(
                "Unconfirmed source after navigation reported no movement; classification stopped"
            );
        }
        if unchanged {
            info!("No page movement detected; no source feedback input");
            self.workflow.report_failure(Failure::NoSuccessor)?;
            return Ok(StandaloneOpening::Refused(AttemptReason::NoSuccessor));
        }

        if completion == crate::device::backend::NavigationCompletion::Legacy {
            self.workflow.delay(std::time::Duration::from_millis(500));
        }
        let page_type = self.workflow.is_valid_answer_page()?;

        if page_type == AnswerPageType::Invalid {
            // Page exists but is not suitable - return to original
            info!("Unbound successor is occupied; returning to the source");

            // Navigate back and verify we're on original
            let returned = self.workflow.return_to_original_page(source)?;
            self.workflow
                .report_failure(if returned == ReturnOutcome::Unconfirmed {
                    Failure::Device
                } else {
                    Failure::InvalidSuccessor
                })?;
            anyhow::ensure!(
                returned != ReturnOutcome::Unconfirmed,
                "Unconfirmed return after invalid successor"
            );
            return Ok(StandaloneOpening::Refused(AttemptReason::InvalidSuccessor));
        }
        self.workflow.check_request_progress()?;
        Ok(StandaloneOpening::Opened(page_type))
    }

    fn render_standalone_answer(
        &mut self,
        result: &AnalysisResult,
        page: AnswerPageType,
    ) -> Result<()> {
        // Navigation already handed the request guard to this exact visit.
        self.workflow.check_request_progress()?;
        anyhow::ensure!(
            page == AnswerPageType::Blank && self.workflow.prepared_scene_is_empty()?,
            "Standalone Reader answer page is no longer blank"
        );
        self.workflow.set_body_text_mode()?;
        self.workflow
            .render_text("=== Reader Buddy Answers ===\n\n\n")?;

        // Render the Q&A
        let formatted_output = Self::compose_result(result);

        self.workflow.render_qa(&formatted_output)?;

        info!("Q&A rendered successfully");
        Ok(())
    }

    pub(crate) fn set_local_handwriting(
        &mut self,
        dispatch: &super::conversation_dispatch::Dispatch<'_>,
    ) -> Result<()> {
        anyhow::ensure!(
            self.handwriting_operation.is_none(),
            "handwriting operation still active"
        );
        self.handwriting = dispatch.handwriting_runtime(&self.ledger)?;
        Ok(())
    }

    /// Run the main loop
    pub fn run_loop(&mut self) -> Result<()> {
        self.run_loop_with_settings(None, None)
    }

    pub fn run_local_loop(&mut self, mut dispatch: Dispatch<'_>) -> Result<()> {
        dispatch.require_ledger(&self.ledger)?;
        self.set_local_handwriting(&dispatch)?;
        let config = dispatch.config;
        self.run_loop_with_settings(Some(&mut dispatch), Some(config))
    }

    pub fn run_reader_loop(&mut self, config: &Config) -> Result<()> {
        anyhow::ensure!(
            config.reader_enabled(),
            "Reader route requires the Reader module"
        );
        self.run_loop_with_settings(None, Some(config))
    }

    fn run_loop_with_settings(
        &mut self,
        #[allow(unused_mut)] mut dispatch: Option<&mut Dispatch<'_>>,
        config: Option<&Config>,
    ) -> Result<()> {
        info!("Starting Reader Buddy main loop");

        loop {
            let _run = crate::measurement::Run::new();
            // History remains owned until another trigger or invalidating input.
            if self.trigger_enabled && !self.workflow.wait_for_idle_batch(None, config)? {
                continue;
            }
            #[cfg(all(target_os = "linux", feature = "installed-resident-output"))]
            if let Some(mut offer) = self.workflow.take_editor_offer() {
                let Some(local) = dispatch.as_deref_mut() else {
                    self.workflow.end_next_message_wait();
                    continue;
                };
                // A successor is already durable. Consume it only after the
                // superseded provider call has unwound and joined its worker.
                let delivery = loop {
                    let result = self.submit_live_typed_followup(local, offer);
                    if self.workflow.runtime_failed() {
                        break result;
                    }
                    match self.workflow.take_editor_offer() {
                        Some(next) => offer = next,
                        None => break result,
                    }
                };
                if let Err(error) = self.workflow.finish_editor_offer(delivery) {
                    if self.workflow.runtime_failed() {
                        return Err(error);
                    }
                    error!("Typed reply interrupted: {error:#}");
                }
                continue;
            }
            match self.run_iteration_with_trigger(false, dispatch.as_deref(), config) {
                Ok(_) => info!("Iteration completed successfully"),
                Err(e) => {
                    error!("Error in iteration: {}", e);
                    if self.workflow.runtime_failed() {
                        return Err(e);
                    }
                    // The iteration already attempted the non-ink failure diagnostic.
                    // Diagnostics belong in logs, never in the user document.
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{Orchestrator, ReaderSubject};
    use crate::OpenAI;

    #[test]
    fn marked_fragment_preserves_nonterminal_shorthand_even_without_an_answer() {
        let response = "QUESTION: G? unc. here\nQUESTION_BOX: 12,24,48,16\nHANDWRITTEN_QUESTION_MARK: present\n---\nANSWER: NONE";
        let marked = Orchestrator::<OpenAI>::parse_marked_fragment(response).unwrap();
        assert_eq!(marked.text, "G? unc. here");
        assert_eq!(marked.region, [12, 24, 48, 16]);
        assert!(Orchestrator::<OpenAI>::parse_analysis_response(response).is_none());
        for (old, new) in [
            ("present", "absent"), // Printed punctuation alone remains absent.
            ("present", "unclear"),
            ("HANDWRITTEN_QUESTION_MARK: present\n", ""),
            ("present", "present\nHANDWRITTEN_QUESTION_MARK: present"),
            ("12,24,48,16", "12,24,48,16\nQUESTION_BOX: 12,24,48,16"),
            ("12,24,48,16", "-1,24,48,16"),
            ("12,24,48,16", "12,24,0,16"),
            ("12,24,48,16", "762,24,48,16"),
            ("12,24,48,16", "12,1020,48,16"),
            ("12,24,48,16", "2147483647,24,48,16"),
        ] {
            assert!(
                Orchestrator::<OpenAI>::parse_marked_fragment(&response.replace(old, new))
                    .is_none(),
                "{new}"
            );
        }
    }

    #[test]
    fn source_target_header_preserves_subject_dashes_and_refuses_duplicate_candidates() {
        let candidate = serde_json::json!({"subject":"A---B relation","geometry":{"components":[[[0,0],[1000000,0],[1000000,1000000],[0,1000000]]]},"understanding":{"status":"interpreted"}});
        let response=format!("QUESTION: Why?\nQUESTION_BOX: 1,2,3,4\nSELECTION_CENTER: 100,100\nTARGET_JSON: {candidate}\n---\nANSWER: Because.");
        let result = Orchestrator::<OpenAI>::parse_analysis_response(&response).unwrap();
        assert_eq!(result.target.unwrap().subject, "A---B relation");
        let duplicate = response.replace("\n---", &format!("\nTARGET_JSON: {candidate}\n---"));
        assert!(Orchestrator::<OpenAI>::parse_analysis_response(&duplicate)
            .unwrap()
            .target
            .is_none());

        // Reproduce a clear subject whose outline reaches into a separate
        // handwritten request. Preserve the selected material on both sides.
        let outline = [
            [125000, 125000],
            [875000, 125000],
            [875000, 625000],
            [125000, 625000],
        ];
        let mut selected = candidate;
        selected["geometry"]["components"] = serde_json::json!([outline]);
        let read = |bounds: &str, mark: &str| {
            let text = format!("QUESTION: Explain this\nQUESTION_BOX: {bounds}\nHANDWRITTEN_QUESTION_MARK: {mark}\nSELECTION_CENTER: 384,256\nTARGET_JSON: {selected}\n---\nANSWER: Deferred");
            let reading = Orchestrator::<OpenAI>::parse_analysis_response(&text).unwrap();
            assert_eq!(reading.question, "Explain this");
            assert_eq!(
                reading.source_target_about().unwrap(),
                "About: A---B relation"
            );
            reading.target.unwrap().geometry.unwrap().components
        };
        for mark in ["absent", "present"] {
            assert_eq!(
                read("288,512,192,384", mark),
                [vec![
                    [125000, 125000],
                    [875000, 125000],
                    [875000, 625000],
                    [625000, 625000],
                    [625000, 500000],
                    [375000, 500000],
                    [375000, 625000],
                    [125000, 625000]
                ]]
            );
        }
        for bounds in [
            "288,700,192,200",        // disjoint
            "288,400,192,100",        // within the outline
            "288,256,192,768",        // includes the subject center
            "288,512,192,2147483647", // overflow
        ] {
            assert_eq!(read(bounds, "absent"), [outline]);
        }
    }
    #[test]
    fn independent_transcription_requires_the_same_words() {
        assert!(Orchestrator::<OpenAI>::transcriptions_agree(
            "G unc.?",
            "TRANSCRIPTION: g unc?"
        ));
        assert!(!Orchestrator::<OpenAI>::transcriptions_agree(
            "why not atom?",
            "TRANSCRIPTION: why rot. attr.?"
        ));
        assert!(!Orchestrator::<OpenAI>::transcriptions_agree(
            "G unc?", "NONE"
        ));
        assert!(!Orchestrator::<OpenAI>::transcriptions_agree(
            "G unc?",
            "TRANSCRIPTION: NONE"
        ));
        assert!(!Orchestrator::<OpenAI>::transcriptions_agree(
            "G unc?",
            "TRANSCRIPTION: G value?"
        ));
        assert!(!Orchestrator::<OpenAI>::transcriptions_agree(
            "",
            "TRANSCRIPTION:"
        ));
        assert!(Orchestrator::<OpenAI>::transcriptions_agree(
            "Is G=5?",
            "TRANSCRIPTION: is G = 5?"
        ));
        assert!(Orchestrator::<OpenAI>::transcriptions_agree(
            "What's the answer to this? Don't browse.",
            "TRANSCRIPTION: What’s the answer to this? Don’t browse."
        ));
        assert!(Orchestrator::<OpenAI>::transcriptions_agree(
            "See Fig.2, Eq.3 and Ref.4?",
            "TRANSCRIPTION: see Fig 2 Eq 3 and Ref 4"
        ));
        assert!(Orchestrator::<OpenAI>::transcriptions_agree(
            "Is the ratio 2:3?",
            "TRANSCRIPTION: Is the ratio 2 : 3?"
        ));
        for (first, second) in [
            ("2+2?", "2-2?"),
            ("Is G=1.0?", "Is G=10?"),
            ("Divide .5 by two?", "Divide 5 by two?"),
            ("Is G=-,5?", "Is G=-5?"),
            ("Evaluate x.5", "Evaluate x 5"),
            ("Evaluate config.5", "Evaluate config 5"),
            ("Is G=−.５?", "Is G=−５?"),
            ("Is the ratio 2:3?", "Is the ratio 2 3?"),
            ("Transpose [1; 2]", "Transpose [1 2]"),
            ("Don't browse.", "Dont browse."),
            ("Is 5’ the same?", "Is 5' the same?"),
            ("why not able?", "why notable?"),
            ("(2+3)*4?", "2+3*4?"),
        ] {
            assert!(!Orchestrator::<OpenAI>::transcriptions_agree(
                first,
                &format!("TRANSCRIPTION: {second}")
            ));
        }
    }

    #[test]
    fn abstention_and_malformed_responses_never_render() {
        for response in [
            "NONE",
            "QUESTION: NONE\nQUESTION_BOX: 0,0,0,0\nOUTLINE_BOX: 0,0,0,0\n---\nANSWER: NONE",
            "QUESTION: readable?\n---\nANSWER: none",
            "QUESTION: NONE\n---\nANSWER: A plausible summary",
            "A plausible summary without a question",
            "QUESTION: readable?\n---\nAn unlabelled answer",
            "QUESTION_BOX: 1,2,3,4\n---\nANSWER: 4",
        ] {
            assert!(Orchestrator::<OpenAI>::parse_analysis_response(response).is_none());
        }
    }

    #[test]
    fn valid_indented_response_preserves_question_and_complete_answer() {
        let response = "  QUESTION: G unc.?\n  QUESTION_BOX: 1,2,3,4\n  SELECTION_CENTER: 384,512\n---\n  ANSWER: G = (6.674215 +/- 0.000092) * 10^-11 m^3 kg^-1 s^-2.\n---\nExtra answer line.";
        let result = Orchestrator::<OpenAI>::parse_analysis_response(response).unwrap();
        assert_eq!(result.question, "G unc.?");
        assert!(result.answer.ends_with("---\nExtra answer line."));
        assert!(result._question_box.is_some());
        assert_eq!(result.selection.center.to_string(), "(0.5, 0.5)");
    }

    #[test]
    fn source_subject_stays_separate_from_question_and_answer() {
        let first = "QUESTION: why?\nQUESTION_BOX: 130,35,200,50\nSELECTION_CENTER: 385,230";
        let parse = |field| {
            let response = format!("{first}\n{field}\n---\nANSWER: The result is 4.");
            Orchestrator::<OpenAI>::parse_analysis_response(&response).unwrap()
        };
        let result = parse("SELECTION_SUBJECT: 24 / 6");
        assert_eq!(result.question, "why?");
        assert_eq!(result.answer, "The result is 4.");
        assert_eq!(
            result.selection.recognized_subject().unwrap().as_str(),
            "24 / 6"
        );
        let uncertain = parse("SELECTION_SUBJECT: NONE");
        assert!(matches!(
            uncertain.selection.subject.as_ref(),
            Some(ReaderSubject::Uncertain)
        ));
        assert!(uncertain.selection.recognized_subject().is_none());
        assert_eq!(uncertain.question, "why?");
        assert_eq!(uncertain.answer, "The result is 4.");
        for invalid in [
            "",
            "SELECTION_SUBJECT: Why?",
            "SELECTION_SUBJECT: 24 / 6\nSELECTION_SUBJECT: NONE",
            "SELECTION_SUBJECT: 24\u{2028}/ 6",
        ] {
            let result = parse(invalid);
            assert!(result.selection.subject.is_none(), "{invalid:?}");
            assert_eq!(result.question, "why?");
            assert_eq!(result.answer, "The result is 4.");
        }
        assert!(parse(&format!("SELECTION_SUBJECT: {}", "x".repeat(161)))
            .selection
            .subject
            .is_none());
    }

    #[test]
    fn reader_keeps_literal_markers_in_the_subject_and_answer() {
        let header = "QUESTION: why?\nQUESTION_BOX: 130,35,200,50\nSELECTION_CENTER: 385,230";
        let answer = "Keep --- and\n---\nANSWER: literal text.";
        for (field, subject) in [
            ("", None),
            ("\nSELECTION_SUBJECT: A---B\n", Some("A---B")),
            (
                "\r\nSELECTION_SUBJECT: A---ANSWER: B\r\n",
                Some("A---ANSWER: B"),
            ),
        ] {
            let response = format!("{header}{field}---\nANSWER: {answer}");
            let result = Orchestrator::<OpenAI>::parse_analysis_response(&response).unwrap();
            assert_eq!(result.question, "why?");
            assert_eq!(result.answer, answer);
            assert_eq!(
                result
                    .selection
                    .recognized_subject()
                    .map(|subject| subject.as_str()),
                subject
            );
        }
    }

    #[test]
    fn compact_answer_can_follow_the_question_as_the_last_header() {
        let coordinates = "QUESTION_BOX: 130,35,200,50\nSELECTION_CENTER: 385,230";
        let literal = "Does A---ANSWER: B mean four?";
        for (response, question) in [
            (
                format!("{coordinates}\nQUESTION: How much?---ANSWER: Four."),
                "How much?",
            ),
            (
                format!("QUESTION: {literal}\n{coordinates}\n---\nANSWER: Four."),
                literal,
            ),
        ] {
            let result = Orchestrator::<OpenAI>::parse_analysis_response(&response).unwrap();
            assert_eq!(result.question, question);
            assert_eq!(result.answer, "Four.");
        }
    }

    #[test]
    fn missing_ambiguous_or_invalid_selection_centers_decline() {
        for center in [
            "",
            "SELECTION_CENTER: 1",
            "SELECTION_CENTER: 1,2,3",
            "SELECTION_CENTER: NaN,2",
            "SELECTION_CENTER: 1,inf",
            "SELECTION_CENTER: -1,2",
            "SELECTION_CENTER: 769,2",
            "SELECTION_CENTER: 1,1025",
            "SELECTION_CENTER: 384,512\nSELECTION_CENTER: 1,2",
            "OUTLINE_BOX: 1,2,3,4",
        ] {
            let response = format!(
                "QUESTION: G unc.?\nQUESTION_BOX: 130,35,200,50\n{center}\n---\nANSWER: About 14 ppm."
            );
            assert!(
                Orchestrator::<OpenAI>::parse_analysis_response(&response).is_none(),
                "{center}"
            );
        }
    }
}
