use anyhow::Result;
use log::{debug, error, info};

use super::reader_attempt::Attempt;
use super::{indicator::Failure, AnswerPageType, ReturnOutcome, Workflow};
use crate::analysis::{
    BoundingBox, ReaderSelection, ReaderSourceSubject, ReaderSubject, SelectionCenter,
};
use crate::conversation::{AttemptReason, Ledger, Outcome};
use crate::device::screenshot::{SCREENSHOT_VIRTUAL_HEIGHT, SCREENSHOT_VIRTUAL_WIDTH};
use crate::llm::{openai::OpenAI, LLMEngine};
use base64::{engine::general_purpose::STANDARD, Engine};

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

const SOURCE_SUBJECT_FIELD: &str = "SELECTION_SUBJECT:";

const SOURCE_SUBJECT_PROMPT: &str = "For this request, include one additional header line \
    before the --- separator: SELECTION_SUBJECT: [short description of the marked source]. \
    Name the selected content using only what is visibly supported by the images. \
    Describe the selected subject, not the handwritten question or the answer. \
    Use a single short phrase in plain ASCII, at most 120 characters. \
    If you cannot name the selected subject reliably, write SELECTION_SUBJECT: NONE. Keep the original \
    whole-response NONE rules for an absent or ambiguous question or selection.";

/// Reader proposal before independent question verification.
struct AnalysisResult {
    question: String,
    answer: String,
    _question_box: Option<BoundingBox>,
    selection: ReaderSelection,
    _screenshot_data: Vec<u8>, // PNG data for downstream processing (reserved for future use)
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
        self.run_iteration_with_trigger(self.trigger_enabled)
    }

    fn run_iteration_with_trigger(&mut self, wait_for_trigger: bool) -> Result<()> {
        anyhow::ensure!(
            self.handwriting_operation.is_none(),
            "prior handwriting operation unsettled"
        );
        let result = (|| -> Result<()> {
            let _timing = crate::measurement::Span::new("reader.iteration");
            self.workflow.begin_iteration()?;
            let result = self.run_iteration_inner(wait_for_trigger);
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

    fn run_iteration_inner(&mut self, wait_for_trigger: bool) -> Result<()> {
        info!("=== Starting Reader Buddy Iteration ===");

        // Step 1: Wait for trigger
        if wait_for_trigger {
            let _timing = crate::measurement::Span::new("reader.trigger_wait");
            self.workflow.wait_for_trigger()?;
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
        let acquired = self.workflow.acquire_reader_evidence()?;
        #[cfg(target_os = "linux")]
        if let Some(request) = self.workflow.selected_resident_conversation(&acquired)? {
            use super::resident_output::SelectedConversationRequest;
            let super::AcquiredEvidence::ResidentHistorical(capture) = acquired else {
                anyhow::bail!("selected conversation requires the retained native source");
            };
            return match request {
                SelectedConversationRequest::BlankStart(conversation) => {
                    self.run_blank_start(conversation, &capture)
                }
                SelectedConversationRequest::WriterRefinement {
                    request,
                    require_current_draft,
                } => self.run_resident_writer_refinement(&request, &capture, require_current_draft),
            };
        }
        #[cfg(all(target_os = "linux", feature = "installed-resident-output"))]
        let opened = if self.workflow.uses_installed_reader_history() {
            match &acquired {
                super::AcquiredEvidence::ResidentHistorical(capture) => {
                    Some(self.open_installed_reader(capture)?)
                }
                _ => None,
            }
        } else {
            None
        };
        #[cfg(all(target_os = "linux", feature = "installed-resident-output"))]
        let mut attempt = if let Some(binding) = opened {
            use anyhow::Context;
            let conversation = binding.receipt().conversation;
            Attempt::prepare_with_resident_association(&self.ledger, acquired, Some(binding))
                .with_context(|| format!("prepare opened Reader conversation {conversation}"))?
        } else {
            Attempt::prepare(&self.ledger, acquired)?
        };
        #[cfg(not(all(target_os = "linux", feature = "installed-resident-output")))]
        let mut attempt = Attempt::prepare(&self.ledger, acquired)?;
        let result = self.run_prepared(&mut attempt);
        match &result {
            Err(error) if attempt.user.outcome == Outcome::Prepared => {
                if let Err(recording) = attempt.outcome(
                    &self.ledger,
                    false,
                    if self.workflow.input_failed() {
                        Outcome::Canceled
                    } else {
                        Outcome::Failed
                    },
                    if self.workflow.input_failed() {
                        AttemptReason::Canceled
                    } else {
                        AttemptReason::RequestFailed
                    },
                ) {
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
    ) -> Result<()> {
        use super::resident_output::ResidentOutputOutcome;
        use crate::{storage::Namespace, writer};

        let writer::Request::Refine {
            conversation,
            draft,
            ..
        } = request
        else {
            anyhow::bail!("native Writer placement requires a refinement request");
        };
        let owner = writer::Owner::acquire(self.ledger.store())
            .ok_or_else(|| anyhow::anyhow!("Writer is already active"))?;
        let expected = self
            .ledger
            .expected(Namespace::Conversation, *conversation)?;
        if require_current_draft {
            use crate::conversation::{Mode, Outcome, Record, Role};
            let records = self.ledger.inspect(*conversation, false)?;
            let latest = records
                .iter()
                .filter_map(|record| match record {
                    Record::Turn(turn)
                        if turn.mode == Mode::Writer
                            && turn.role == Role::Assistant
                            && turn.outcome == Outcome::Generated =>
                    {
                        Some(turn)
                    }
                    _ => None,
                })
                .max_by_key(|turn| turn.sequence);
            anyhow::ensure!(
                latest.is_some_and(|turn| turn.id == *draft),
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
            info!(
                "Installed Writer refinement accepted: {}",
                request.operation()
            );
        }
        let mut produced = None;
        let report = writer::run_owned(
            &self.ledger,
            &mut self.llm,
            request,
            &self.personalization,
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
        let selected =
            produced.ok_or_else(|| anyhow::anyhow!("fresh Writer selection unavailable"))?;
        let (draft, source) = selected.values()?;
        anyhow::ensure!(
            source.document.document == capture.document()
                && self
                    .ledger
                    .expected(Namespace::Conversation, *conversation)?
                    == selected.root,
            "Writer draft changed before page placement"
        );
        let association = self.ledger.resident_answer_association(capture)?;
        anyhow::ensure!(
            association.as_ref().map(|a| a.binding_revision())
                == association_before.as_ref().map(|a| a.binding_revision()),
            "Writer page association changed during refinement"
        );
        let (title, body) = writer::parse_draft(
            draft
                .text
                .as_deref()
                .ok_or_else(|| anyhow::anyhow!("Writer draft text unavailable"))?,
        )?;
        let text = format!("{title}\n\n{body}\n");
        self.workflow.validate_resident_new_page_text(&text)?;
        match self.workflow.render_resident_answer(
            &self.ledger,
            *conversation,
            super::resident_output::ResidentOutputText::Plain(&text),
            association.as_ref(),
            &mut || Ok(()),
        )? {
            ResidentOutputOutcome::SubmittedUnverified => {
                info!("Writer refinement submitted to the resident page");
            }
            ResidentOutputOutcome::InsertionRefused => {
                anyhow::bail!("Writer draft generated, but page insertion was refused");
            }
            _ => anyhow::bail!("Writer draft generated but native placement is unresolved"),
        }
        Ok(())
    }

    #[cfg(all(target_os = "linux", feature = "installed-resident-output"))]
    fn blocked_unbound_insertion(&self) -> Option<remarkable_open_sdk::OperationId> {
        self.workflow
            .resident_source
            .as_ref()?
            .blocked_unbound_insertion()
    }

    #[cfg(all(target_os = "linux", feature = "installed-resident-output"))]
    fn open_installed_reader(
        &mut self,
        capture: &crate::conversation::ResidentSourceCapture,
    ) -> Result<crate::conversation::HistoricalPageAssociation> {
        use crate::storage::Uuid;

        self.workflow.check_request_progress()?;
        let association = self.ledger.resident_answer_association(capture)?;
        let conversation = if let Some(binding) = &association {
            binding.receipt().conversation
        } else {
            if let Some(original) = self.blocked_unbound_insertion() {
                anyhow::bail!(
                    "Reader cannot insert an answer page until original operation {} is reconciled",
                    original.0
                );
            }
            let conversation = Uuid::new_v4();
            let created_ms = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)?
                .as_millis()
                .try_into()?;
            self.ledger
                .create(conversation, Uuid::new_v4(), created_ms)?;
            conversation
        };
        self.workflow.open_installed_reader_page(
            &self.ledger,
            conversation,
            association.as_ref(),
            capture.original_capture(),
        )
    }

    fn fail_reader_request(&mut self, attempt: &mut Attempt, reason: AttemptReason) -> Result<()> {
        let opened = self.workflow.uses_installed_reader_history() && attempt.resident_output();
        attempt.fail_request(&self.ledger, reason.clone(), opened)?;
        #[cfg(all(target_os = "linux", feature = "installed-resident-output"))]
        if opened && !self.workflow.input_failed() && !self.workflow.runtime_failed() {
            use super::resident_output::{ResidentOutputOutcome, ResidentOutputText};

            let message = crate::conversation_feedback::opened_reader_message(&reason);
            let result = self.workflow.render_resident_answer(
                &self.ledger,
                attempt.user.conversation,
                ResidentOutputText::ReaderFeedback {
                    question: attempt.user.text.as_deref(),
                    message,
                },
                attempt.resident_answer.as_ref(),
                &mut || Ok(()),
            );
            if !matches!(result, Ok(ResidentOutputOutcome::SubmittedUnverified)) {
                log::warn!("Reader failure reply remains in conversation history: {result:?}");
            }
        }
        Ok(())
    }

    fn run_prepared(&mut self, attempt: &mut Attempt) -> Result<()> {
        self.workflow.check_request_progress()?;
        let personalization = self.personalization.clone();
        anyhow::ensure!(
            self.handwriting_operation.is_none(),
            "handwriting context already captured for this operation"
        );
        let images = attempt.images(&self.ledger)?;
        let overview = images
            .first()
            .ok_or_else(|| anyhow::anyhow!("prepared overview absent"))?;
        // Selected memory publication may read a legacy capture but does not
        // have authority to navigate or write a standalone page.
        let standalone_page = if attempt.legacy_output() && !self.selected_subject_memory {
            let source = image::load_from_memory(overview)?;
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
        let encoded: Vec<String> = images.iter().map(|bytes| STANDARD.encode(bytes)).collect();
        let screenshot_base64 = &encoded[0];
        let handwriting = self.handwriting.as_ref().map(|runtime| {
            let targets = images
                .iter()
                .map(|image| crate::storage::digest(image))
                .collect();
            runtime.capture(self.ledger.store(), &targets, &mut || {
                attempt
                    .check_selected()
                    .and_then(|_| self.workflow.check_request_progress())
                    .map_err(|_| crate::handwriting::ContextFailure::Canceled)
            })
        });

        if let Some(capture) = &handwriting {
            log::debug!("Handwriting selection {}", capture.diagnostic());
        }
        let confirmed_context = handwriting.as_ref().and_then(|c| c.context.clone());
        self.handwriting_operation = handwriting;
        anyhow::ensure!(
            self.handwriting_operation
                .as_ref()
                .is_none_or(|c| c.failure.is_none()),
            "handwriting context unavailable"
        );

        // Analyze the retained source and independently verify the question:
        // - Detect outlined or highlighted region
        // - Extract question text
        // - Generate answer
        let result = self.analyze_and_answer(
            attempt,
            screenshot_base64,
            overview.clone(),
            &encoded[1..],
            confirmed_context.as_deref(),
        )?;

        match result {
            None => {
                info!("No clear selected region or readable question detected");
                self.workflow.report_failure(Failure::Selection)?;
                self.fail_reader_request(attempt, AttemptReason::NoSelection)?;
                return Ok(());
            }
            Some(mut result) => {
                // Re-read the acknowledged stored batch; never query the device again.
                let verification: Vec<String> = attempt
                    .images(&self.ledger)?
                    .iter()
                    .map(|bytes| STANDARD.encode(bytes))
                    .collect();
                if let Some(failure) = self.verify_question(
                    attempt,
                    &result,
                    &verification,
                    confirmed_context.as_deref(),
                )? {
                    info!(
                        "Independent question reading disagreed or was uncertain; no answer written"
                    );
                    self.workflow.report_failure(failure)?;
                    self.fail_reader_request(
                        attempt,
                        if failure == Failure::Provider {
                            AttemptReason::ProviderFailure
                        } else {
                            AttemptReason::TranscriptionDisagreement
                        },
                    )?;
                    return Ok(());
                }
                info!("Got verified Q&A");

                if self.workflow.uses_installed_reader_history() && attempt.resident_output() {
                    attempt.interpret_with_selection(
                        &self.ledger,
                        &result.question,
                        Some(&result.selection),
                    )?;
                } else {
                    attempt.interpret(&self.ledger, &result.question)?;
                }
                let mut memory_view = None;
                if self.memory.is_some() || personalization.effective_text().is_some() {
                    let enriched =
                        self.enrich_answer(attempt, &mut result, &verification, &personalization);
                    if let Err(error) = enriched {
                        log::warn!("Contextual answer was not completed");
                        self.workflow.report_failure(Failure::Provider)?;
                        if self.workflow.input_failed() {
                            attempt.outcome(
                                &self.ledger,
                                false,
                                Outcome::Canceled,
                                AttemptReason::Canceled,
                            )?;
                        } else {
                            self.fail_reader_request(attempt, AttemptReason::ProviderFailure)?;
                        }
                        return Err(error);
                    }
                    memory_view = enriched?;
                    info!("Got verified Q&A with optional subject memory");
                }
                let memory = self.memory.clone();
                if let (Some(memory), Some(view)) = (memory, memory_view.as_ref()) {
                    let published = if attempt.is_selected() {
                        self.publish_answer(
                            attempt,
                            &result,
                            standalone_page,
                            false,
                            Some((memory.as_ref(), view)),
                        )
                    } else {
                        memory.with_current(view, &mut || {
                            self.publish_answer(
                                attempt,
                                &result,
                                standalone_page,
                                !view.selected(),
                                None,
                            )
                        })
                    };
                    if let Err(error) = published {
                        if attempt.assistant.is_none() {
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
                    self.publish_answer(attempt, &result, standalone_page, true, None)?;
                }
            }
        }

        info!("=== Iteration Complete ===");
        Ok(())
    }

    fn publish_answer(
        &mut self,
        attempt: &mut Attempt,
        result: &AnalysisResult,
        standalone_page: Option<AnswerPageType>,
        allow_native: bool,
        memory: Option<(&dyn crate::memory::Provider, &crate::memory::QueryResult)>,
    ) -> Result<()> {
        self.workflow.check_request_progress()?;
        attempt.check_selected()?;
        let installed = self.workflow.uses_installed_reader_history() && attempt.resident_output();
        let stored_answer = if installed {
            result.answer.clone()
        } else {
            Workflow::compose_qa(&result.question, &result.answer, result.selection.center)
        };
        attempt.generated_with_memory(&self.ledger, stored_answer, memory)?;
        if attempt.is_selected() {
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
            let text = super::resident_output::ResidentOutputText::Reader {
                question: &result.question,
                answer: &result.answer,
                center: result.selection.center,
                subject: result.selection.subject.as_ref().filter(|_| installed),
            };
            let conversation = attempt.user.conversation;
            let association = attempt.resident_answer.clone();
            let mut output_started = false;
            let rendered = self.workflow.render_resident_answer(
                &self.ledger,
                conversation,
                text,
                association.as_ref(),
                &mut || {
                    if !output_started {
                        attempt.outcome(
                            &self.ledger,
                            true,
                            Outcome::ReconcileRequired,
                            AttemptReason::OutputPending,
                        )?;
                        output_started = true;
                    }
                    Ok(())
                },
            );
            if installed
                && !output_started
                && rendered
                    .as_ref()
                    .is_err_and(|error| error.is::<super::resident_output::ReaderTextUnavailable>())
            {
                return self.fail_reader_request(attempt, AttemptReason::NativeOutputUnavailable);
            }
            let recorded = match &rendered {
                Ok(super::resident_output::ResidentOutputOutcome::Unavailable) => attempt.outcome(
                    &self.ledger,
                    true,
                    Outcome::Failed,
                    AttemptReason::NativeOutputUnavailable,
                ),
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
                Ok(super::resident_output::ResidentOutputOutcome::SubmittedUnverified) => attempt
                    .outcome(
                        &self.ledger,
                        true,
                        Outcome::ReconcileRequired,
                        AttemptReason::SubmittedUnverified,
                    ),
                Ok(super::resident_output::ResidentOutputOutcome::ReusedWithoutWrite) => attempt
                    .outcome(
                        &self.ledger,
                        true,
                        Outcome::Failed,
                        AttemptReason::NativeOutputUnavailable,
                    ),
                Err(_)
                    if !output_started
                        && self.workflow.input_failed()
                        && !self.workflow.runtime_failed() =>
                {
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
            rendered?;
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
        attempt: &mut Attempt,
        screenshot_base64: &str,
        screenshot_png_data: Vec<u8>,
        details: &[String],
        context: Option<&crate::handwriting::ConfirmedContext>,
    ) -> Result<Option<AnalysisResult>> {
        attempt.check_selected()?;
        info!("Sending analysis + answer proposal");

        let prompt = if self.workflow.uses_installed_reader_history() && attempt.resident_output() {
            std::borrow::Cow::Owned(format!("{ANALYSIS_PROMPT}\n\n{SOURCE_SUBJECT_PROMPT}"))
        } else {
            std::borrow::Cow::Borrowed(ANALYSIS_PROMPT)
        };
        let payload = context
            .map(|context| {
                let targets = std::iter::once(screenshot_base64.to_owned())
                    .chain(details.iter().cloned())
                    .collect::<Vec<_>>();
                crate::handwriting::runtime::reader_payload(&prompt, false, &targets, context)
            })
            .transpose()?;
        let owned = ModelContent(&mut self.llm);
        owned.0.clear_content();
        if let Some(parts) = payload {
            crate::handwriting::runtime::send_parts(owned.0, &parts);
        } else {
            owned.0.add_text_content(&prompt);
            owned.0.add_image_content(screenshot_base64);
            for detail in details {
                owned.0.add_image_content(detail);
            }
        }

        let mut progress_failed = false;
        // Stored source readback, recipe verification, base64 encoding and model
        // payload assembly all consume the original acquisition budget. Retire
        // that deadline only at the actual first provider-admission boundary.
        self.workflow.deliver_reader_acquisition()?;
        let response = owned.0.execute_with_progress(&mut || {
            let result = attempt
                .check_selected()
                .and_then(|_| self.workflow.check_request_progress());
            progress_failed |= result.is_err();
            result
        });
        drop(owned);
        let response = match response {
            Ok(response) => response,
            Err(error) => {
                if !progress_failed {
                    self.workflow.report_failure(Failure::Provider)?;
                    if self.workflow.uses_installed_reader_history() && attempt.resident_output() {
                        self.fail_reader_request(attempt, AttemptReason::ProviderFailure)?;
                    }
                }
                return Err(error);
            }
        };
        self.workflow.check_request_progress()?;
        info!("Analysis response received ({} bytes)", response.len());
        attempt.check_selected()?;
        Ok(Self::parse_analysis_response(
            &response,
            screenshot_png_data,
        ))
    }

    fn parse_analysis_response(
        response: &str,
        screenshot_png_data: Vec<u8>,
    ) -> Option<AnalysisResult> {
        // Parse the response
        if response.trim().to_uppercase().starts_with("NONE") {
            return None;
        }

        // Parse the structured response
        // Missing fields or explicit abstention must never become typed Q&A.
        let (header, body) = response
            .match_indices("---")
            .map(|(offset, marker)| (&response[..offset], &response[offset + marker.len()..]))
            .find(|(header, _)| {
                // The optional subject is literal through the end of its own line.
                let line = header.rsplit_once('\n').map_or(*header, |(_, line)| line);
                !line.trim_start().starts_with(SOURCE_SUBJECT_FIELD)
            })?;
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
                    ReaderSourceSubject::try_from(text.to_owned())
                        .ok()
                        .map(ReaderSubject::Recognized)
                }
            });

        debug!("Parsed question ({} bytes)", question_text.len());
        debug!("Question box: {:?}", question_box);
        debug!("Selected-content center: {}", selection_center);

        Some(AnalysisResult {
            question: question_text,
            answer: answer_text.to_string(),
            _question_box: question_box,
            selection: ReaderSelection {
                center: selection_center,
                subject,
            },
            _screenshot_data: screenshot_png_data,
        })
    }

    fn verify_question(
        &mut self,
        attempt: &Attempt,
        result: &AnalysisResult,
        images: &[String],
        context: Option<&crate::handwriting::ConfirmedContext>,
    ) -> Result<Option<Failure>> {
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
        let reading = match owned.0.execute_with_progress(&mut || {
            let result = attempt
                .check_selected()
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

    fn enrich_answer(
        &mut self,
        attempt: &Attempt,
        result: &mut AnalysisResult,
        images: &[String],
        preference: &crate::config::PersonalizationSnapshot,
    ) -> Result<Option<crate::memory::QueryResult>> {
        attempt.check_selected()?;
        self.workflow.check_request_progress()?;
        let retrieved = self
            .memory
            .as_ref()
            .map(|memory| -> Result<_> {
                let now = std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)?
                    .as_millis()
                    .try_into()?;
                // Selected ownership supplies historical data scope only, never
                // native authority. Ordinary capture supplies no association.
                let mut query = crate::memory::Query::new(result.question.clone(), now);
                query.document = attempt.memory_document()?;
                memory
                    .query(&query)
                    .map_err(|_| anyhow::anyhow!("subject memory retrieval failed"))
            })
            .transpose()?;
        attempt.check_selected()?;
        self.workflow.check_request_progress()?;
        use crate::memory::Status;
        if let Some(view) = &retrieved {
            match view.status {
                Status::Disabled | Status::CompleteEmpty
                    if preference.effective_text().is_none() =>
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
            info!("Next page is not valid (not blank and not a QA page) - returning to original");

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
        match page {
            AnswerPageType::Invalid => anyhow::bail!("Standalone Reader answer page is invalid"),
            AnswerPageType::Blank => {
                // Step 5a: Blank page - render header first, then Q&A
                info!("Blank page found, rendering header and Q&A");

                // Switch to body text mode once before all rendering
                self.workflow.set_body_text_mode()?;

                // Header with two blank lines before first Q&A block
                self.workflow
                    .render_text("=== Reader Buddy Answers ===\n\n\n")?;

                // Save header pattern for future detection (only on first blank page)
                self.workflow.delay(std::time::Duration::from_millis(500));
                let new_png = self.workflow.capture_page_data()?;
                if let Ok(new_img) = image::load_from_memory(&new_png) {
                    const HEADER_HEIGHT: u32 = 150; // Capture full header region from top
                    let header_img = new_img.crop_imm(
                        0,
                        0,
                        new_img.width(),
                        HEADER_HEIGHT.min(new_img.height()),
                    );
                    if let Err(e) = self.workflow.save_header_pattern(&header_img) {
                        log::warn!("Failed to save header pattern: {}", e);
                    }
                }
            }
            AnswerPageType::ExistingQA => {
                // Step 5b: Existing QA page - just append Q&A content (no header)
                info!("Existing QA page found, appending Q&A (no header needed)");

                // Switch to body text mode
                self.workflow.set_body_text_mode()?;
            }
        }

        // Render the Q&A
        let formatted_output =
            Workflow::compose_qa(&result.question, &result.answer, result.selection.center);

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
        self.run_loop_with_dispatch(None)
    }

    pub fn run_local_loop(
        &mut self,
        dispatch: super::conversation_dispatch::Dispatch<'_>,
    ) -> Result<()> {
        dispatch.require_ledger(&self.ledger)?;
        self.set_local_handwriting(&dispatch)?;
        self.run_loop_with_dispatch(Some(dispatch))
    }

    fn run_loop_with_dispatch(
        &mut self,
        dispatch: Option<super::conversation_dispatch::Dispatch<'_>>,
    ) -> Result<()> {
        info!("Starting Reader Buddy main loop");

        loop {
            let _run = crate::measurement::Run::new();
            if self.trigger_enabled {
                // History remains owned until another Reader trigger or an
                // invalidating input. Do not begin an iteration while idle.
                if let Some(dispatch) = &dispatch {
                    if !self
                        .workflow
                        .wait_for_idle_batch(None, |events| dispatch.reader_trigger(events))?
                    {
                        continue;
                    }
                } else {
                    self.workflow.wait_for_reader()?;
                }
            }
            match self.run_iteration_with_trigger(false) {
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
            assert!(Orchestrator::<OpenAI>::parse_analysis_response(response, vec![]).is_none());
        }
    }

    #[test]
    fn valid_indented_response_preserves_question_and_complete_answer() {
        let response = "  QUESTION: G unc.?\n  QUESTION_BOX: 1,2,3,4\n  SELECTION_CENTER: 384,512\n---\n  ANSWER: G = (6.674215 +/- 0.000092) * 10^-11 m^3 kg^-1 s^-2.\n---\nExtra answer line.";
        let result = Orchestrator::<OpenAI>::parse_analysis_response(response, vec![]).unwrap();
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
            Orchestrator::<OpenAI>::parse_analysis_response(&response, vec![]).unwrap()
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
            let result =
                Orchestrator::<OpenAI>::parse_analysis_response(&response, vec![]).unwrap();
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
                Orchestrator::<OpenAI>::parse_analysis_response(&response, vec![]).is_none(),
                "{center}"
            );
        }
    }
}
