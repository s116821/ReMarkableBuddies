//! Ordinary installed Reader and the retained original-file qualification path.
use super::{
    encode_model_images,
    researched::{INTENT_INSTRUCTIONS, VERIFY_PROMPT},
    source_submission::{OpenedReaderFailureAt, RefusedSubmission},
    AnalysisResult, Attempt, MarkedFragment, ModelContent, Orchestrator, Workflow, ANALYSIS_PROMPT,
    MARKED_QUESTION_PROMPT, SOURCE_SUBJECT_PROMPT,
};
use crate::{
    config::researched_reader::OrdinarySearch,
    conversation::{
        evidence::FollowupRequestHead,
        receiving::{
            answer::AnswerImages, memory::research::ResearchRefusal, ReceivingBudget, RequestSource,
        },
        resolution::SourceDirective,
        AttemptReason, ContextBudget,
    },
    llm::LLMEngine,
    retrieval::{
        pdf_worker::{PendingIndex, Publication},
        IndexKey, Provider, Retrieved,
    },
    storage::{captured::Captured, Namespace},
    workflow::{
        conversation_dispatch::{followup_research, Dispatch},
        reader_intent::{self, Intent},
        resident_output::{format_exchange, ResidentOutputText},
        resident_source::original_pdf::{
            CapturedOriginalBook, ObservedOriginalBook, OrdinaryBookSource, OriginalFilePin,
        },
        AcquiredEvidence,
    },
};
use anyhow::{ensure, Context, Result};
use std::{
    cell::RefCell,
    time::{Instant, SystemTime, UNIX_EPOCH},
};

type Acquisition = (AcquiredEvidence, Result<Option<OrdinaryBookSource>>);

pub(super) const QUESTION_VERIFICATION_SCOPE: &str = "Use the page layout to distinguish the handwritten request from its subject. A circle, outline, or highlight can mark the material the request refers to. When a separate question is written nearby, transcribe only that question, even when it refers to the marked content as 'this'. A marked equation, label, or passage is source material even when handwritten. If the request itself is inside the outline, transcribe only the writing that forms the request.";

fn analysis_prompt(source_page: bool, targets: bool) -> String {
    let mut prompt = format!(
        "{}\n{INTENT_INSTRUCTIONS}\nTranscribe and locate the request only. Use ANSWER: Deferred as the format placeholder. The actual answer is generated later.",
        ANALYSIS_PROMPT.replace(
            "QUESTION: [question]\n",
            "QUESTION: [question]\nREQUEST_WEB_JSON: [one intent metadata JSON object]\n",
        )
    );
    if source_page {
        prompt.push_str(&format!("\n{MARKED_QUESTION_PROMPT}\nIf a readable marked fragment has no usable selection, retain it with ANSWER: NONE. Otherwise use ANSWER: Deferred."));
    }
    prompt.push('\n');
    prompt.push_str(if targets {
        crate::conversation::target::GEOMETRY_CONTRACT
    } else {
        SOURCE_SUBJECT_PROMPT
    });
    prompt
}

enum FirstReading {
    Images(Vec<Vec<u8>>),
    Shared(String),
}

pub(super) fn acquire(
    workflow: &mut Workflow,
    local: Option<&Dispatch<'_>>,
) -> Result<Acquisition> {
    let _timing = crate::measurement::Span::new("reader.source_capture");
    #[cfg(test)]
    if workflow
        .resident_source
        .as_ref()
        .is_some_and(|owner| owner.original_book_fixture_selected())
    {
        return acquire_original_file(workflow, local);
    }
    if local.is_some_and(|dispatch| dispatch.config.reader_enabled()) {
        return Ok((workflow.acquire_reader_evidence_for_opening()?, Ok(None)));
    }
    Ok((workflow.acquire_reader_evidence()?, Ok(None)))
}

// The original-file adapter needs explicit scope admission. Only the
// qualification fixture supplies that admission until a user flow exists.
#[cfg_attr(not(test), allow(dead_code))]
fn acquire_original_file(
    workflow: &mut Workflow,
    local: Option<&Dispatch<'_>>,
) -> Result<Acquisition> {
    if let Some(dispatch) = local.filter(|dispatch| {
        let reader = &dispatch.config.reader;
        workflow.uses_installed_reader_history()
            && dispatch.config.reader_enabled()
            && (reader.researched_pdf.is_some() || reader.researched_epub.is_some())
    }) {
        let owner = workflow
            .resident_source
            .as_mut()
            .context("Resident Reader owner absent")?;
        let health = workflow
            .service_health
            .as_mut()
            .context("Resident Reader health owner absent")?;
        let reader = &dispatch.config.reader;
        let (capture, book) = owner.acquire_ordinary_book(
            health,
            reader.researched_pdf.is_some(),
            reader.researched_epub.is_some(),
        )?;
        return Ok((
            AcquiredEvidence::ResidentHistorical(Box::new(capture)),
            book,
        ));
    }
    Ok((workflow.acquire_reader_evidence()?, Ok(None)))
}

pub(super) fn classify(
    workflow: &mut Workflow,
    source: Option<OrdinaryBookSource>,
) -> Result<Option<ObservedOriginalBook>> {
    let Some(source) = source else {
        return Ok(None);
    };
    let owner = workflow
        .resident_source
        .as_mut()
        .context("Resident Reader owner absent")?;
    let health = workflow
        .service_health
        .as_mut()
        .context("Resident Reader health owner absent")?;
    owner.read_ordinary_book(health, source)
}

struct OriginalBook {
    pin: RefCell<OriginalFilePin>,
    index: RefCell<Option<PendingIndex>>,
    key: IndexKey,
    deadline: Instant,
}

impl OriginalBook {
    fn new(book: CapturedOriginalBook, deadline: Instant) -> Self {
        let key = book.index.key().clone();
        Self {
            pin: RefCell::new(book.pin),
            index: RefCell::new(Some(book.index)),
            key,
            deadline,
        }
    }

    fn check_file(&self) -> Result<()> {
        self.pin.borrow_mut().check(self.deadline)
    }
}

struct OrdinarySource<'a> {
    book: Option<&'a OriginalBook>,
    deadline: Instant,
}

impl OrdinarySource<'_> {
    fn check_deadline(&self) -> Result<()> {
        ensure!(
            Instant::now() < self.deadline,
            "Ordinary Reader request expired"
        );
        Ok(())
    }

    fn check_file(&self) -> Result<()> {
        self.book.map_or(Ok(()), OriginalBook::check_file)
    }

    fn progress(&self, workflow: &mut Workflow) -> Result<()> {
        if self.book.is_none() {
            workflow.check_captured_reader_progress()
        } else {
            workflow.check_request_progress()
        }
    }

    fn require_current(&self, workflow: &mut Workflow) -> Result<()> {
        if self.book.is_none() && workflow.opened_submission().is_some() {
            self.check_deadline()?;
            return workflow.check_captured_reader_progress();
        }
        workflow.check_request_progress()?;
        let owner = workflow
            .resident_source
            .as_mut()
            .context("Resident Reader owner absent")?;
        let health = workflow
            .service_health
            .as_mut()
            .context("Resident Reader health owner absent")?;
        owner.require_ordinary_book_current(health, self.deadline)?;
        // Observe can block even when it returns the original page and order.
        // Sample both files after that wait, just before the Store boundary.
        self.check_file()
    }
}

struct ExactQuery<'a> {
    book: &'a OriginalBook,
    question: &'a str,
    progress: RefCell<&'a mut dyn FnMut() -> Result<()>>,
}

impl Provider for ExactQuery<'_> {
    fn query(
        &self,
        expected: &IndexKey,
        question: &str,
        max_passages: usize,
        max_bytes: usize,
        neighbors: bool,
    ) -> Result<Retrieved> {
        ensure!(
            expected == &self.book.key && question == self.question,
            "Original document query changed"
        );
        self.book.check_file()?;
        let mut progress = self.progress.borrow_mut();
        progress()?;
        let index = self
            .book
            .index
            .borrow_mut()
            .take()
            .context("Original document index already used")?;
        let passages = index.query(
            expected,
            question,
            max_passages,
            max_bytes,
            neighbors,
            self.book.deadline,
            &mut **progress,
        )?;
        self.book.check_file()?;
        Ok(passages)
    }
}

impl<M: LLMEngine> Orchestrator<M> {
    pub(super) fn run_ordinary_book(
        &mut self,
        attempt: &mut Attempt,
        observed: ObservedOriginalBook,
        dispatch: &Dispatch<'_>,
    ) -> Result<()> {
        // A refused or interrupted book request consumes the retained slot.
        let retained = self.ordinary_book_cache.take();
        dispatch.require_ledger(&self.ledger)?;
        let mut prepared = attempt.capture_pdf_reading(&self.ledger)?;
        let config = dispatch.config;
        let declaration = match observed.publication() {
            Publication::Pdf { .. } => config.reader.researched_pdf.as_ref(),
            Publication::Epub => config.reader.researched_epub.as_ref(),
        }
        .context("Ordinary document research is disabled for this format")?;
        let search = declaration
            .research_model
            .as_deref()
            .map(OrdinarySearch::for_installed_reader);
        let images = self.prepare_model_images(attempt)?;
        let owner = self
            .workflow
            .resident_source
            .as_mut()
            .context("Resident Reader owner absent")?;
        let health = self
            .workflow
            .service_health
            .as_mut()
            .context("Resident Reader health owner absent")?;
        let deadline = owner.ordinary_book_deadline()?;
        let (captured, cache) =
            owner.complete_ordinary_book(health, observed, deadline, retained)?;
        #[cfg(test)]
        super::researched_fixture::record_ordinary_pdf_worker(&captured.index);
        let book = OriginalBook::new(captured, deadline);
        self.run_ordinary_source(
            attempt,
            &mut prepared,
            &OrdinarySource {
                book: Some(&book),
                deadline,
            },
            dispatch,
            search,
            FirstReading::Images(images),
        )?;
        self.ordinary_book_cache = cache;
        Ok(())
    }

    pub(super) fn run_ordinary_captured_page(
        &mut self,
        attempt: &mut Attempt,
        dispatch: &Dispatch<'_>,
        reading: Option<String>,
    ) -> Result<()> {
        dispatch.require_ledger(&self.ledger)?;
        let mut prepared = attempt.capture_pdf_reading(&self.ledger)?;
        let deadline = self
            .workflow
            .resident_source
            .as_ref()
            .context("Resident Reader owner absent")?
            .ordinary_book_deadline()?;
        let reading = match reading {
            Some(reading) => FirstReading::Shared(reading),
            None => FirstReading::Images(self.prepare_model_images(attempt)?),
        };
        self.run_ordinary_source(
            attempt,
            &mut prepared,
            &OrdinarySource {
                book: None,
                deadline,
            },
            dispatch,
            Some(OrdinarySearch::for_installed_page()),
            reading,
        )
    }

    fn run_ordinary_source(
        &mut self,
        attempt: &mut Attempt,
        prepared: &mut Captured,
        source: &OrdinarySource<'_>,
        dispatch: &Dispatch<'_>,
        search: Option<OrdinarySearch<'_>>,
        reading: FirstReading,
    ) -> Result<()> {
        let policy = dispatch.config.research_policy_snapshot()?.policy();
        let source_page = attempt.current_reader_answer_page().is_none();
        let single_pass =
            source_page && source.book.is_none() && self.workflow.opened_submission().is_some();
        let proposed = match reading {
            FirstReading::Shared(proposed) => {
                ensure!(
                    single_pass,
                    "Shared Reader reading has no opened conversation"
                );
                source.require_current(&mut self.workflow)?;
                prepared.with_current(self.ledger.store(), || Ok(()))?;
                self.workflow
                    .resident_source
                    .as_mut()
                    .context("opened Reader source absent")?
                    .consume_opened_capture()?;
                proposed
            }
            FirstReading::Images(images) => {
                let targets = attempt.source_target_enabled();
                let prompt = if single_pass {
                    super::source_recognition::reader_metadata_prompt(targets)
                } else {
                    analysis_prompt(source_page, targets)
                };
                let reply =
                    self.read_ordinary_source(attempt, prepared, source, &prompt, images, false)?;
                if single_pass {
                    super::source_recognition::parse_reader_metadata(&reply)
                        .map_err(|_| RefusedSubmission(AttemptReason::NoSelection))?
                } else {
                    reply
                }
            }
        };
        if proposed.trim().eq_ignore_ascii_case("NONE") {
            source.require_current(&mut self.workflow)?;
            prepared.with_current(self.ledger.store(), || Ok(()))?;
            let opened = self.workflow.opened_submission().is_some();
            self.workflow.report_failure(super::Failure::Selection)?;
            attempt.outcome(
                &self.ledger,
                false,
                crate::conversation::Outcome::Failed,
                AttemptReason::NoSelection,
            )?;
            return if opened {
                Err(RefusedSubmission(AttemptReason::NoSelection).into())
            } else {
                Ok(())
            };
        }
        let marked = source_page
            .then(|| Self::parse_marked_fragment(&proposed))
            .flatten();
        let proposed_answer = (|| -> Result<_> {
            let separator = Self::analysis_separator(&proposed)
                .context("Reader interpretation delimiter absent")?;
            let analysis = reader_intent::parse_ordinary_pdf_header(&proposed[..separator])?;
            let result = Self::parse_analysis_response(&proposed)
                .context("Reader question or selection unavailable")?;
            Ok((analysis, result))
        })();
        let (analysis, mut result) = match (proposed_answer, &marked) {
            (Ok(value), _) => value,
            (Err(_), Some(marked)) => {
                return self.preserve_ordinary_marked_question(
                    attempt,
                    prepared,
                    source,
                    marked,
                    if single_pass {
                        AttemptReason::UnclearRequest
                    } else {
                        AttemptReason::NoSelection
                    },
                    single_pass,
                );
            }
            (Err(reason), None) if single_pass => {
                // Only fixed parser diagnostics. No response, text or coordinates.
                log::debug!("Reader interpretation rejected: {reason}");
                return Err(RefusedSubmission(AttemptReason::NoSelection).into());
            }
            (Err(error), None) => return Err(error),
        };
        let bounds = result
            ._question_box
            .as_ref()
            .context("Reader question bounds unavailable")?;
        ensure!(
            (0..1024).contains(&bounds.y) && bounds.height > 0,
            "Reader question bounds invalid"
        );

        let intent = if single_pass {
            ensure!(
                analysis.question() == result.question,
                "Reader question changed during parsing"
            );
            if analysis.intent() == Intent::Unclear {
                return Err(RefusedSubmission(AttemptReason::UnclearRequest).into());
            }
            analysis.intent()
        } else {
            // The independent reader receives the acknowledged images again and
            // none of the first reply, geometry or web-intent claims.
            let verification = attempt.images(&self.ledger)?;
            let verification = self.read_ordinary_source(
                attempt,
                prepared,
                source,
                &format!("{QUESTION_VERIFICATION_SCOPE} Report unclear if you cannot distinguish the request from its subject.\n{VERIFY_PROMPT}\n{INTENT_INSTRUCTIONS}"),
                verification,
                true,
            );
            let agreement = match (verification, &marked) {
                (Ok(verified), _) => reader_intent::parse_verification_response(&verified)
                    .and_then(|reading| reader_intent::agree(analysis, reading)),
                (Err(error), Some(marked)) if error.is::<crate::llm::ProviderRefused>() => {
                    return self.preserve_ordinary_marked_question(
                        attempt,
                        prepared,
                        source,
                        marked,
                        AttemptReason::ProviderFailure,
                        false,
                    );
                }
                (Err(error), _) => return Err(error),
            };
            let agreement = match agreement {
                Ok(value) => value,
                Err(error) => {
                    let reason = match error {
                        reader_intent::Refusal::TranscriptionDisagreement => {
                            AttemptReason::TranscriptionDisagreement
                        }
                        reader_intent::Refusal::Unclear
                        | reader_intent::Refusal::IntentDisagreement => {
                            AttemptReason::UnclearRequest
                        }
                        _ if marked.is_some() => AttemptReason::NoSelection,
                        _ => return Err(error.into()),
                    };
                    if let Some(marked) = &marked {
                        return self.preserve_ordinary_marked_question(
                            attempt, prepared, source, marked, reason, false,
                        );
                    }
                    return Err(RefusedSubmission(reason).into());
                }
            };
            ensure!(
                agreement.question() == result.question,
                "Verified Reader question changed"
            );
            agreement.intent()
        };
        let directive = match intent {
            Intent::NoInternet => {
                crate::conversation::receiving::memory::research::ResearchDirective::NoInternet
            }
            Intent::NoRestriction => {
                crate::conversation::receiving::memory::research::ResearchDirective::UsePolicy
            }
            Intent::Unclear => anyhow::bail!("Reader question web intent is unclear"),
        };
        source.require_current(&mut self.workflow)?;
        let marked_region = marked
            .as_ref()
            .filter(|mark| {
                !single_pass || (mark.text == result.question && mark.region != [0, 0, 768, 1024])
            })
            .map(|mark| mark.region);
        let (head, interpreted) = attempt.interpret_ordinary_pdf(
            &self.ledger,
            &result.question,
            result.target.as_ref(),
            Some(&result.selection),
            prepared,
            marked_region,
        )?;
        #[cfg(test)]
        super::researched_fixture::after_ordinary_pdf_interpret(&self.ledger, &attempt.user)?;
        if attempt.source_target_enabled() {
            result.about = Some(result.source_target_about()?);
        }
        let images = if source.book.is_some() {
            AnswerImages::History
        } else {
            let proof = attempt.interpreted_images(&interpreted)?;
            if single_pass {
                AnswerImages::InstalledPage(proof)
            } else {
                AnswerImages::Original(proof)
            }
        };
        let display_answer_space =
            if source.book.is_none() && self.workflow.opened_submission().is_some() {
                source.check_deadline()?;
                prepared.advance(interpreted)?;
                let ledger = &self.ledger;
                let displayed = self.workflow.render_resident_answer(
                    ledger,
                    attempt.user.conversation,
                    ResidentOutputText::ReaderQuestion {
                        question: &result.question,
                        about: result.resident_about(true),
                    },
                    attempt.resident_answer.as_ref(),
                    &mut || {
                        source.check_deadline()?;
                        prepared.with_current(ledger.store(), || Ok(()))
                    },
                );
                if let Err(error) = displayed {
                    if !self
                        .workflow
                        .resident_source
                        .as_ref()
                        .is_some_and(|owner| owner.opened_foreground_interrupted())
                    {
                        return Err(error);
                    }
                }
                self.workflow
                    .opened_reader_ascii_answer_space(&result.question, result.selection.center)
            } else {
                None
            };
        let research = followup_research::ResearchRequest {
            directive,
            search,
            deadline: source.deadline,
            images,
            display_answer_space,
        };
        self.answer_ordinary_source(
            attempt,
            source,
            dispatch,
            policy,
            research,
            &mut result,
            head,
            marked.is_some(),
        )?;
        if let (Some(region), Some(owner)) = (
            marked_region.filter(|_| single_pass),
            self.workflow.resident_source.as_mut(),
        ) {
            owner.attach_question_region(region, source.deadline);
        }
        Ok(())
    }

    fn preserve_ordinary_marked_question(
        &mut self,
        attempt: &mut Attempt,
        prepared: &Captured,
        source: &OrdinarySource<'_>,
        marked: &MarkedFragment,
        reason: AttemptReason,
        single_pass: bool,
    ) -> Result<()> {
        source.require_current(&mut self.workflow)?;
        let region = (!single_pass || marked.region != [0, 0, 768, 1024]).then_some(marked.region);
        let (head, _) = attempt.interpret_ordinary_pdf(
            &self.ledger,
            &marked.text,
            marked.target.as_ref().filter(|_| !single_pass),
            None,
            prepared,
            region,
        )?;
        let current = head.capture_interpreted(&self.ledger, &attempt.user)?;
        if self.workflow.opened_submission().is_some() {
            return Err(RefusedSubmission(reason).into());
        }
        self.present_ordinary_outcome(
            attempt,
            source,
            ResidentOutputText::ReaderQuestion {
                question: &marked.text,
                about: None,
            },
            &mut |ledger| current.with_current(ledger.store(), || Ok(())),
        )
    }

    fn present_ordinary_outcome(
        &mut self,
        attempt: &Attempt,
        source: &OrdinarySource<'_>,
        output: ResidentOutputText<'_>,
        current: &mut dyn FnMut(&crate::conversation::Ledger) -> Result<()>,
    ) -> Result<()> {
        source.require_current(&mut self.workflow)?;
        let ledger = &self.ledger;
        current(ledger)?;
        let mut source_checked_at_output = false;
        let outcome = self.workflow.render_resident_answer(
            ledger,
            attempt.user.conversation,
            output,
            attempt.resident_answer.as_ref(),
            &mut || {
                current(ledger)?;
                // Bound placement cannot insert. Keep checking the original
                // file across navigation. Only a fresh marked placement can
                // change the document table as part of Buddy's own insertion.
                if attempt.resident_answer.is_some() || !source_checked_at_output {
                    source.check_file()?;
                    source_checked_at_output = true;
                }
                Ok(())
            },
        )?;
        log::info!("Saved Reader outcome Buddy placement: {outcome:?}");
        Ok(())
    }

    fn read_ordinary_source(
        &mut self,
        attempt: &Attempt,
        prepared: &Captured,
        source: &OrdinarySource<'_>,
        prompt: &str,
        images: Vec<Vec<u8>>,
        verification: bool,
    ) -> Result<String> {
        let context = self
            .handwriting_operation
            .as_ref()
            .and_then(|capture| capture.context.as_deref());
        let model = ModelContent(&mut self.llm);
        model.0.clear_content();
        if let Some(context) = context {
            let parts = crate::handwriting::runtime::researched_reader_payload(
                prompt,
                verification,
                &encode_model_images(images),
                context,
            )?;
            crate::handwriting::runtime::send_parts(model.0, &parts);
        } else {
            model.0.add_text_content(prompt);
            for png in images {
                model.0.add_png_content(&png);
            }
        }
        if !verification {
            source.check_file()?;
            if source.book.is_none() && self.workflow.opened_submission().is_some() {
                self.workflow
                    .resident_source
                    .as_mut()
                    .context("opened Reader source absent")?
                    .consume_opened_capture()?;
            } else {
                self.workflow.deliver_reader_acquisition()?;
            }
        }
        let workflow = RefCell::new(&mut self.workflow);
        let store = self.ledger.store();
        let progress = || {
            source.check_deadline()?;
            attempt.model_progress()?;
            source.progress(&mut workflow.borrow_mut())?;
            prepared.with_current(store, || Ok(()))
        };
        let submit = |call: &mut dyn FnMut() -> Result<()>| {
            progress()?;
            source.require_current(&mut workflow.borrow_mut())?;
            prepared.with_current(store, call)?;
            // Optional presentation starts after the worker launches and Store admission releases.
            if !verification {
                workflow
                    .borrow_mut()
                    .show_recognition_feedback(&self.ledger)?;
            }
            Ok(())
        };
        let reply = followup_research::once(&submit, |handoff| {
            model
                .0
                .execute_with_deadline(&mut || progress(), handoff, source.deadline)
        });
        workflow.borrow_mut().finish_recognition_feedback();
        let reply = reply?;
        progress()?;
        Ok(reply)
    }

    #[allow(clippy::too_many_arguments)]
    fn answer_ordinary_source(
        &mut self,
        attempt: &mut Attempt,
        source: &OrdinarySource<'_>,
        dispatch: &Dispatch<'_>,
        policy: crate::conversation::receiving::memory::research::ResearchPolicy,
        research: followup_research::ResearchRequest<'_>,
        result: &mut AnalysisResult,
        head: FollowupRequestHead,
        marked: bool,
    ) -> Result<()> {
        let timestamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)?
            .as_millis()
            .try_into()?;
        let ledger = &self.ledger;
        let conversation = attempt.user.conversation;
        let user = attempt.user.id;
        let expected = head.expected_root();
        let generation = head.generation();
        let history_binding = self
            .workflow
            .opened_submission()
            .cloned()
            .filter(|binding| {
                source.book.is_none()
                    && attempt.current_reader_answer_page().is_none()
                    && binding.uses_installed_reader_source()
            });
        let prepared = {
            let mut progress = || {
                source.check_deadline()?;
                attempt.model_progress()?;
                source.progress(&mut self.workflow)?;
                let (live_generation, heads) = ledger
                    .store()
                    .conditional_snapshot(Namespace::Conversation, conversation)?;
                ensure!(
                    live_generation == generation
                        && matches!(heads.as_slice(), [head] if expected.0.contains(&head.revision_id)),
                    "Reader conversation changed during retrieval"
                );
                Ok(())
            };
            let provider = source.book.map(|book| ExactQuery {
                book,
                question: &result.question,
                progress: RefCell::new(&mut progress),
            });
            let source_record = attempt.retained_source();
            let directive = if let Some(book) = source.book {
                SourceDirective::Explicit(RequestSource::Original {
                    origin_turn: user,
                    source_record,
                    expected: book.key.clone(),
                })
            } else if let Some(binding) = attempt.current_reader_answer_page() {
                let original =
                    ledger.bound_resident_reader_capture(&attempt.user, binding, None)?;
                SourceDirective::Explicit(original.map_or(RequestSource::NoDocument, |capture| {
                    RequestSource::CapturedPage {
                        origin_turn: capture.turn,
                        source_record: capture.id,
                    }
                }))
            } else {
                SourceDirective::Explicit(RequestSource::CapturedPage {
                    origin_turn: user,
                    source_record,
                })
            };
            ledger.prepare_declared_evidence(
                conversation,
                user,
                None,
                directive,
                ReceivingBudget {
                    context: ContextBudget {
                        max_text_bytes: 16 * 1024,
                        max_turns: 64,
                        provider_token_limit: Some(96 * 1024),
                    },
                    max_encoded_bytes: 96 * 1024,
                    max_passages: 8,
                    max_passage_bytes: 16 * 1024,
                    neighbors: true,
                },
                provider.as_ref().map(|provider| provider as &dyn Provider),
                |text| Ok(text.len()),
                Some(head),
                None,
                if source.book.is_none() {
                    crate::conversation::receiving::FollowupMedia::BoundPage
                } else {
                    crate::conversation::receiving::FollowupMedia::All
                },
                history_binding.as_ref(),
            )?
        };
        ensure!(
            prepared.context().request() == &attempt.user
                && prepared.original_root() == expected
                && prepared.original_generation() == generation,
            "Interpreted Reader request changed"
        );
        source.require_current(&mut self.workflow)?;
        let (context, mut evidence) = ledger.persist_followup_evidence(
            crate::writer::stage(attempt.user.exchange, "reader-pdf-evidence"),
            timestamp,
            prepared,
        )?;
        let request_root = evidence.root();
        attempt.advance_pdf_evidence(ledger, &expected, request_root.clone())?;
        let answer = {
            let workflow = RefCell::new(&mut self.workflow);
            let offered = std::cell::Cell::new(false);
            let progress = || {
                source.check_deadline()?;
                source.progress(&mut workflow.borrow_mut())
            };
            let check = || {
                progress()?;
                // Do not wait for a save before starting the provider or hold
                // the evidence lock while committing a new user message.
                if offered.get() {
                    if let Some(root) = request_root.0.first() {
                        workflow.borrow_mut().check_handwritten_submit(
                            ledger,
                            dispatch.config,
                            *root,
                            None,
                        )?;
                    }
                }
                evidence.with_current(ledger, || Ok(()))
            };
            let submit = |call: &mut dyn FnMut() -> Result<()>| {
                progress()?;
                attempt.check_selected()?;
                source.require_current(&mut workflow.borrow_mut())?;
                evidence.with_current(ledger, call)?;
                // Start the provider first. Research and composition may both
                // dispatch, but they share a single question and progress label.
                if source.book.is_none() && !offered.replace(true) {
                    let workflow = &mut **workflow.borrow_mut();
                    if let (Some(owner), Some(health)) =
                        (&mut workflow.resident_source, &mut workflow.service_health)
                    {
                        owner.show_reader_progress(health);
                    }
                }
                Ok(())
            };
            followup_research::answer(
                ledger,
                &mut self.llm,
                context,
                dispatch.config,
                &self.personalization,
                dispatch.local_memory().as_deref(),
                timestamp,
                policy,
                &research,
                &check,
                submit,
            )
        };
        if self.workflow.has_editor_successor() {
            // The provider has unwound. Leave the draft and peer together for
            // the ordinary typed loop rather than publishing a late failure.
            return Err(crate::workflow::resident_source::editor::Submitted.into());
        }
        if let Some(owner) = self.workflow.resident_source.as_mut() {
            owner.clear_reader_progress();
        }
        if source.book.is_none() && answer.is_err() {
            self.workflow.end_next_message_wait();
        }
        let opened = self.workflow.opened_submission().is_some();
        let guard_failure = |error: anyhow::Error, root| {
            if opened {
                error.context(OpenedReaderFailureAt { generation, root })
            } else {
                error
            }
        };
        result.answer = match answer {
            Ok(answer) => answer,
            Err(error)
                if error.is::<crate::llm::ProviderRefused>()
                    || ((source.book.is_none() || marked)
                        && matches!(
                            error.downcast_ref::<ResearchRefusal>(),
                            Some(ResearchRefusal::Unavailable)
                        )) =>
            {
                attempt.check_selected()?;
                let timestamp = SystemTime::now()
                    .duration_since(UNIX_EPOCH)?
                    .as_millis()
                    .try_into()?;
                // A terminal provider refusal can arrive at the request deadline.
                // Keep its reason on the captured question even then. Nothing
                // here authorizes more model work or accepts a late answer.
                if opened && source.book.is_none() {
                    self.workflow.check_captured_reader_progress()
                } else {
                    source.require_current(&mut self.workflow)
                }
                .map_err(|error| guard_failure(error, evidence.root()))?;
                let (failed, fact) = evidence
                    .record_provider_failure(
                        ledger,
                        crate::writer::stage(attempt.user.exchange, "reader-pdf-provider-failure"),
                        attempt.user.clone(),
                        timestamp,
                    )
                    .map_err(|error| guard_failure(error, evidence.root()))?;
                attempt.user = failed;
                let current = &mut |ledger: &crate::conversation::Ledger| {
                    evidence.with_current(ledger, || Ok(()))
                };
                if opened {
                    return Err(guard_failure(error, evidence.root()));
                }
                if marked {
                    self.present_ordinary_outcome(
                        attempt,
                        source,
                        ResidentOutputText::ReaderQuestion {
                            question: &result.question,
                            about: None,
                        },
                        current,
                    )
                    .with_context(|| format!("Reader provider refused: {error:#}"))?;
                } else if attempt.resident_answer.is_some() {
                    let feedback = crate::conversation_feedback::describe(&fact)?
                        .context("Saved Reader provider failure has no feedback")?;
                    let text = format_exchange(&result.question, feedback.text);
                    if let Err(output_error) = self.present_ordinary_outcome(
                        attempt,
                        source,
                        ResidentOutputText::Plain(&text),
                        current,
                    ) {
                        // Leave the typed failure in the owned conversation and
                        // preserve the original provider result for the caller.
                        log::warn!("Reader failure feedback placement: {output_error:#}");
                    }
                }
                return Err(error);
            }
            Err(error) => return Err(guard_failure(error, evidence.root())),
        };
        let root = evidence.root();
        let published = (|| {
            attempt.check_selected()?;
            if opened {
                // The returned answer is bound to its retained source. The
                // output path checks current page authority separately.
                source.check_deadline()?;
                source.check_file()?;
            } else {
                source.require_current(&mut self.workflow)?;
            }
            let body =
                Workflow::with_source_description(result.answer.clone(), result.about.as_deref());
            attempt.generated_from_pdf(ledger, &mut evidence, body)?;
            // A Return may have reached the saved question's listener during
            // the commit. Consume it before claiming any answer page output.
            if opened && source.book.is_none() {
                if let (Some(&question), Some(&answer)) =
                    (root.0.first(), evidence.root().0.first())
                {
                    self.workflow.check_handwritten_submit(
                        ledger,
                        dispatch.config,
                        question,
                        Some(answer),
                    )?;
                }
            }
            Ok(())
        })();
        if source.book.is_none() {
            self.workflow.end_next_message_wait();
        }
        published.map_err(|error| guard_failure(error, root))?;
        self.place_answer(attempt, result, None, true, &mut |ledger| {
            source.check_file()?;
            evidence.with_current(ledger, || Ok(()))
        })
    }
}
