//! Installed RM2 3.29 Reader backed by saved notebook observations and stock UI.
use super::super::selected_resident_reader::{bound::BoundAnalysis, feedback::RequestFailure};
use super::{AnalysisResult, Orchestrator, Workflow};
use crate::{
    config::Config,
    conversation::{
        AttemptReason, BindingAcquisition, BindingReceipt, ContextBudget, ExpectedHeads,
        HistoricalPageAssociation, HistoricalPageAssociationInspection, ImageUse, Ledger, Mode,
        Outcome, ReaderReadback, Record, Role, SourceObservation, Turn,
    },
    device::{
        keyboard::Keyboard,
        native_text,
        request_input::{RequestInput, ResidentGesture},
        screenshot::Screenshot,
        stock_reader::{Notebook, Selection, StockMetadataCache, PROCEDURE, SAVE_PROCEDURE},
    },
    llm::LLMEngine,
    storage::{digest, Media, Namespace, Uuid},
    workflow::{
        reader_intent::Intent,
        resident_output::{
            development::{
                saved_reader::{read_revision_at, InexactSave, SavedText, SceneEvents},
                unified_stock_reader_text, KEYBOARD_MAX_CHARACTERS,
            },
            format_answer_after_question, format_exchange, ReplyKeyboard, ResidentOutputText,
        },
    },
};
use anyhow::{ensure, Context, Result};
use base64::{engine::general_purpose::STANDARD, Engine};
use std::{
    path::PathBuf,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

const SAVE_BUDGET: Duration = Duration::from_secs(5);

#[derive(Clone)]
pub(in crate::workflow) struct StockTypedBaseline {
    observation: SourceObservation,
    binding_revision: Uuid,
    root_revision: Option<Uuid>,
    // Only a full, confirmed shared draft or its Save result can authorize Save.
    writer_display: Option<crate::conversation::selected_reviewed_save::WriterDisplay>,
    // A lost clear can leave an already retained question in the edit area.
    retained_draft: Option<(Uuid, String)>,
    // Moved into the live gesture owner only after this editor confirms a new answer.
    pub(in crate::workflow) shared_history: Option<Box<crate::storage::selection::SelectionToken>>,
    page: native_text::NativeText,
}

pub(in crate::workflow) mod exchange;
mod replacement;
#[cfg(feature = "development-rm1-observation")]
mod rm1_inputs;
#[cfg(feature = "development-rm1-observation")]
pub(crate) use rm1_inputs::prepare_rm1_inputs;
pub(crate) mod research;
pub(in crate::workflow) mod revisit;
mod selected;
pub(in crate::workflow) use selected::save as selected_save;
mod submission;
mod typed;
mod writer;
mod writer_display;
pub(crate) use selected::run_selected_stock_reader;
#[cfg(test)]
pub(crate) use selected::{run_selected_stock_fixture, writer_fixture as stock_writer_fixture};
pub use selected::{SharedStockReader, SharedStockSave};
#[cfg(test)]
pub(crate) use submission::selected_stock_note_fixture;

impl<M: LLMEngine> Orchestrator<M> {
    /// Dedicated stock package entry. Native payloads and their profile are separate.
    pub fn run_stock_notebook_reader(
        &mut self,
        config: &Config,
        local: Option<&super::Dispatch<'_>>,
    ) -> Result<()> {
        ensure!(
            config.reader_enabled()
                || local.is_some_and(|dispatch| dispatch.shared_source_writer_enabled()),
            "Stock notebook input requires Reader or an enabled local Writer"
        );
        if config.handwriting.enabled {
            self.set_local_handwriting(
                local.context("Stock Reader handwriting requires ordinary local dispatch")?,
            )?;
        }
        let notebook = Notebook::installed()?;
        let role = if config.reader_enabled() {
            "Reader"
        } else {
            "Writer"
        };
        log::info!("RM2 stock notebook {role} ready");
        loop {
            let _run = crate::measurement::Run::new();
            // Listen for the next hold as soon as the last key is released. The
            // previous answer can still be confirmed while another page is open.
            let released = self.workflow.wait_for_stock_reader(|| {
                if let Some(baseline) =
                    self.stock_reply_saves
                        .progress(&notebook, &self.ledger, |session| {
                            notebook.check_session(session)
                        })
                {
                    // A newer title, Writer draft or notice owns its own baseline.
                    self.stock_typed_baseline.get_or_insert(baseline);
                }
            })?;
            let deadline = released.released_at + Duration::from_secs(90);
            let result = match released.gesture {
                ResidentGesture::Reader => {
                    self.stock_question(config, local, &notebook, released.input, deadline)
                }
                ResidentGesture::BlankStart => self.stock_blank_start(
                    &notebook,
                    released.input,
                    deadline,
                    config.reader_enabled(),
                ),
                ResidentGesture::Undo | ResidentGesture::Redo => continue,
            };
            if let Err(err) = result {
                log::warn!("Stock notebook {role} stopped this request: {err:#}");
                self.workflow.check_request_progress()?;
            }
        }
    }

    fn stock_blank_start(
        &mut self,
        notebook: &Notebook,
        mut input: RequestInput,
        deadline: Instant,
        reader_enabled: bool,
    ) -> Result<()> {
        let (source, scene) = notebook.observe_blank_start(&mut input)?;
        if let Some(current) = stock_binding(&self.ledger, source.document(), source.page())? {
            ensure!(
                current.receipt().evidence_origin == PROCEDURE,
                "Current page is not a stock Reader conversation"
            );
            require_target(&mut self.workflow, notebook, &source, &mut input)?;
            if let (true, Some(scene)) = (reader_enabled, scene.as_deref()) {
                self.resume_stock_reader_answer(
                    notebook, &source, scene, &current, &mut input, deadline,
                )?;
            }
            return Ok(());
        }
        let (mut opened, layout) = open_blank_with_output(
            stock_adjacent_binding(&self.ledger, &source)?.is_none(),
            input,
            |input| {
                StockWrite::prepare_at(
                    notebook.scene_path(&source)?,
                    input,
                    true,
                    ResidentOutputText::Plain(""),
                )
            },
            |input| {
                self.open_stock_conversation(
                    notebook,
                    (&source, scene.as_deref(), None),
                    input,
                    deadline,
                )
            },
        )?;
        let Some((mut output, text)) = layout else {
            let binding = opened
                .existing_binding
                .as_ref()
                .context("Expected the existing stock conversation")?;
            if let (true, Some(scene)) = (reader_enabled, opened.initial_scene.as_deref()) {
                self.resume_stock_reader_answer(
                    notebook,
                    &opened.selection,
                    scene,
                    binding,
                    &mut opened.input,
                    deadline,
                )?;
            }
            return Ok(());
        };
        let insertion = opened
            .insertion
            .context("Blank conversation destination was not newly inserted")?;
        self.stock_typed_baseline = None;
        let OpenedStockConversation {
            mut input,
            selection,
            initial_scene,
            ..
        } = opened;
        let target = StockOutputTarget {
            notebook,
            opened: &selection,
            baseline: initial_scene.as_deref(),
            inserted: true,
        };
        output.write_blank(&mut self.workflow, &target, &mut input, &text)?;
        self.stock_reply_saves.track(output.submitted(
            &target,
            None,
            text,
            insertion.binding_revision,
            ReaderReadback::Baseline(insertion.root_revision),
        ));
        Ok(())
    }

    fn open_stock_conversation(
        &mut self,
        notebook: &Notebook,
        (source, scene, capture): (
            &Selection,
            Option<&[u8]>,
            Option<&crate::device::stock_reader::CapturedSource>,
        ),
        input: RequestInput,
        deadline: Instant,
    ) -> Result<OpenedStockConversation> {
        let order = source.order();
        let index = order
            .iter()
            .position(|page| *page == source.page())
            .context("Saved source outside order")?;
        let existing_binding = order
            .get(index + 1)
            .map(|page| stock_binding(&self.ledger, source.document(), *page))
            .transpose()?
            .flatten();
        let conversation = if let Some(binding) = &existing_binding {
            let receipt = binding.receipt();
            ensure!(
                receipt.evidence_origin == PROCEDURE
                    && receipt.source.document == source.document()
                    && receipt.source.page == source.page(),
                "Existing neighbor is not the bound stock Reader page"
            );
            receipt.conversation
        } else {
            Uuid::new_v4()
        };
        let target = existing_binding
            .as_ref()
            .map(|_| source.facts.order()[index + 1]);
        let after_deleted = if target.is_none() {
            replacement::ordinary_predecessor(&self.ledger, &source.facts, |page| {
                notebook.confirms_page_deleted(source, page)
            })?
        } else {
            None
        };
        if let Some(capture) = capture {
            notebook.check_captured_pdf(capture)?;
        }
        let (input, opened, operation) = notebook.open(
            (source, scene),
            input,
            &self.ledger.store().paths.data,
            (target, after_deleted),
            deadline,
            &mut || self.workflow.check_request_progress(),
        )?;
        if let Some(capture) = capture {
            notebook.check_captured_pdf(capture)?;
        }
        let initial_scene = notebook.scene(&opened)?;
        let source_observation = SourceObservation {
            document: source.document(),
            page: source.page(),
            session: source.session.clone(),
            visit: source.visit.clone(),
            content_revision: capture
                .map(|source| source.revision())
                .transpose()?
                .or_else(|| scene.map(digest)),
            order_revision: Some(digest(&serde_json::to_vec(&order)?)),
            capability_revision: PROCEDURE.into(),
            evidence_procedure: PROCEDURE.into(),
        };
        let insertion = if let Some(operation) = operation {
            Some(bind_stock_opening(
                &self.ledger,
                (conversation, operation),
                &opened,
                order,
                &source_observation,
                initial_scene.as_deref(),
            )?)
        } else {
            None
        };
        Ok(OpenedStockConversation {
            conversation,
            existing_binding,
            input,
            selection: opened,
            initial_scene,
            insertion,
            source: source_observation,
        })
    }

    fn recognize_stock_ink(
        &mut self,
        images: &[String],
        handwriting: Option<&crate::handwriting::runtime::Capture>,
        history: Option<&str>,
        routing: Option<crate::config::product::ExportDestination>,
        deadline: Instant,
    ) -> Result<String> {
        self.workflow.check_request_progress()?;
        if handwriting.is_some_and(|capture| capture.failure.is_some()) {
            return Err(RequestFailure(AttemptReason::RequestFailed).into());
        }
        let model = super::ModelContent(&mut self.llm);
        stock_recognition_inputs(
            model.0,
            images,
            handwriting.and_then(|capture| capture.context.as_deref()),
            history,
            routing,
        )
        .map_err(|_| RequestFailure(AttemptReason::RequestFailed))?;
        let workflow = std::cell::RefCell::new(&mut self.workflow);
        execute_stock_recognition(model.0, deadline, || {
            workflow.borrow_mut().check_request_progress()
        })
        .map_err(|err| RequestFailure::after_handoff(&err).into())
    }

    fn stock_question(
        &mut self,
        config: &Config,
        local: Option<&super::Dispatch<'_>>,
        notebook: &Notebook,
        mut input: RequestInput,
        deadline: Instant,
    ) -> Result<()> {
        let preference = config.request_personalization()?;
        let research_policy = config.research_policy_snapshot()?.policy();
        let captured = notebook.capture(&mut input)?;
        let source = &captured.selection;
        require_unbound_stock_source(self.ledger.store(), source)?;
        let scene = &captured.scene;
        let OpenedStockConversation {
            conversation,
            existing_binding,
            mut input,
            selection: opened,
            initial_scene,
            insertion,
            source: mut source_observation,
        } = self.open_stock_conversation(
            notebook,
            (source, Some(scene), Some(&captured)),
            input,
            deadline,
        )?;
        let inserted = insertion.is_some();
        self.stock_typed_baseline = None;
        let (history, unused_revision) = if let Some(binding) = &existing_binding {
            let prior = self.ledger.inspect(conversation, false)?;
            // The prompt can omit canceled or failed turns. Only the bound
            // conversation itself can show that no turn has ever been started.
            let unused = prior.iter().any(|record| {
                matches!(record, Record::Root(root)
                if root.id == conversation && root.next_sequence == 0)
            });
            (
                Ledger::source_page_history(&prior, binding.receipt())?.reader_history_prompt()?,
                unused.then_some(binding.receipt().persisted_revision.as_str()),
            )
        } else {
            (None, None)
        };
        log::info!("Stock Reader saved destination selected before model dispatch");
        let target = StockOutputTarget {
            notebook,
            opened: &opened,
            baseline: initial_scene.as_deref(),
            inserted,
        };
        // The opening owns the title. Keep its watcher for either the reply
        // or a rendering failure, without waiting for a save before recognition.
        self.workflow.check_request_progress()?;
        ensure!(Instant::now() < deadline, "Stock Reader request expired");
        let mut heading = if target.accepts_first_heading(unused_revision) {
            StockWrite::start_heading(&mut self.workflow, &target, &mut input)
        } else {
            None
        };
        let rendered = stock_source_images(&captured, deadline, &mut || {
            self.workflow.check_request_progress()
        });
        let (page, paper_revision) = report_stock_source_failure(rendered, || {
            ensure!(Instant::now() < deadline, "Stock Reader request expired");
            self.workflow.check_request_progress()?;
            present_source_failure(
                &mut self.workflow,
                &target,
                &mut input,
                heading.take(),
                deadline,
            )
        })?;
        if let Some(revision) = paper_revision {
            source_observation.content_revision = Some(revision);
        }
        let StockSourceImages {
            png,
            views: target_images,
        } = page;
        let images = target_images
            .iter()
            .map(|bytes| STANDARD.encode(bytes))
            .collect::<Vec<_>>();
        // The confirmed binding owns this captured request even after navigation.
        self.workflow.check_request_progress()?;
        let original_digest = digest(&png);
        let handwriting = self.handwriting.as_ref().map(|runtime| {
            let targets = std::iter::once(original_digest.clone())
                .chain(target_images.iter().map(|image| digest(image)))
                .collect();
            runtime.capture(self.ledger.store(), &targets, &mut || {
                self.workflow
                    .check_request_progress()
                    .map_err(|_| crate::handwriting::ContextFailure::Canceled)
            })
        });
        let expected_root = self
            .ledger
            .expected(Namespace::Conversation, conversation)?;
        // With Writer enabled one recognition call routes the request. Its
        // Reader result already contains the exact handwritten question.
        let shared_writer = local.filter(|dispatch| dispatch.shared_source_writer_enabled());
        let shared_reading = if let Some(dispatch) = shared_writer {
            let routed = self
                .recognize_stock_ink(
                    &images,
                    handwriting.as_ref(),
                    history.as_deref(),
                    Some(config.export_destination()),
                    deadline,
                )
                .and_then(|reply| submission::parse(&reply));
            match routed {
                Ok(submission::Routed::Note {
                    request,
                    guidance,
                    action,
                }) => {
                    let page_number = source
                        .facts
                        .order()
                        .iter()
                        .position(|page| *page == source.facts.page().page)
                        .context("Writer source is outside its notebook")?
                        + 1;
                    let operation = Uuid::new_v4();
                    let note = writer::DraftInput {
                        conversation,
                        operation,
                        answer_page: opened.page(),
                        expected_root,
                        source: &source_observation,
                        page_number: page_number.try_into()?,
                        png,
                        request: request.clone(),
                        guidance,
                        handwriting: handwriting.as_ref().and_then(|c| c.context.as_deref()),
                    };
                    let draft = match action {
                        submission::NoteAction::Notebook { export } => {
                            // A new conversation may have changed the order since capture.
                            // Keep the handwritten page as the request and guidance source.
                            let facts = remarkable_open_sdk::native_adapter::ReaderFacts::new(
                                source.facts.page(),
                                opened.facts.order().to_vec(),
                            )
                            .map_err(|error| anyhow::anyhow!("Notebook source order: {error:?}"))?;
                            writer::notebook::run(
                                self,
                                dispatch,
                                note,
                                export,
                                &facts,
                                deadline,
                                &mut || {
                                    input.require_quiet()?;
                                    let current = notebook.select_in(&opened.session)?;
                                    opened.require_same_visit(&current)?;
                                    ensure!(
                                        current.facts.order() == opened.facts.order(),
                                        "Notebook order changed"
                                    );
                                    notebook.check_writer_source(&captured)?;
                                    input.require_quiet()
                                },
                            )
                            .map(|(selection, result)| {
                                (selection, writer::AfterDraft::Notebook(result))
                            })
                        }
                        submission::NoteAction::Page { export } => {
                            writer::generate(self, dispatch, note, deadline).map(|selection| {
                                let after = export.map_or(writer::AfterDraft::Review, |export| {
                                    writer::AfterDraft::Save {
                                        scope: super::current_page_writer::NoteScope::Page,
                                        export,
                                        had_association: false,
                                    }
                                });
                                (selection, after)
                            })
                        }
                        submission::NoteAction::Circled {
                            target: outline,
                            export,
                        } => writer::generate_circled(
                            self,
                            dispatch,
                            note,
                            (outline, export),
                            deadline,
                        ),
                        submission::NoteAction::Clarify(message) => {
                            writer::decline(&self.ledger, &note, message)?;
                            return present_stock_result_failure(
                                &mut self.workflow,
                                &target,
                                &mut input,
                                heading,
                                deadline,
                                Some(&request),
                                message,
                            );
                        }
                    };
                    let (selection, after) = match draft {
                        Ok(selection) => selection,
                        Err(err) => {
                            self.workflow.check_request_progress()?;
                            if let Err(display) = present_stock_result_failure(
                                &mut self.workflow,
                                &target,
                                &mut input,
                                heading,
                                deadline,
                                Some(&request),
                                writer::notebook::failure_message(&err),
                            ) {
                                log::debug!(
                                    "Stock Writer could not show its failure reply: {display:#}"
                                );
                            }
                            return Err(err);
                        }
                    };
                    let (selection, status) = match after {
                        writer::AfterDraft::Save { scope, export, had_association } => {
                        let save = writer::PageSave {
                            source: &source_observation,
                            conversation,
                            answer_page: opened.page(),
                            operation,
                            scope,
                            export,
                            had_association,
                        };
                        match writer::export_stock_draft(
                            self,
                            dispatch,
                            selection,
                            save,
                            deadline,
                            || notebook.check_writer_source(&captured),
                        ) {
                            Ok((selection, status)) => (selection, Some(status)),
                            Err(err) => {
                                self.workflow.check_request_progress()?;
                                present_stock_result_failure(
                                    &mut self.workflow,
                                    &target,
                                    &mut input,
                                    heading,
                                    deadline,
                                    Some(&request),
                                    "Your draft is saved. Check the note destination before trying to save it again.",
                                )?;
                                return Err(err);
                            }
                        }
                        }
                        writer::AfterDraft::Review => (selection, None),
                        writer::AfterDraft::Notebook(result) => (selection, result),
                        writer::AfterDraft::AmbiguousRegion => (selection, Some("Draft saved. I couldn't match this selection to one earlier save. Check the earlier note or ask for a separate one.")),
                    };
                    let save = writer_display::present(
                        &self.ledger,
                        &mut self.workflow,
                        &target,
                        &mut input,
                        heading,
                        &selection,
                        &request,
                        status,
                        deadline,
                    )?;
                    self.stock_reply_saves.track(save);
                    return Ok(());
                }
                Ok(submission::Routed::Reader(reading)) => Some(Ok(reading)),
                Err(err) => Some(Err(err)),
            }
        } else {
            None
        };
        let source_id = Uuid::new_v4();
        let media = Media {
            sha256: original_digest,
            bytes: png.len() as u64,
            media_type: "image/png".into(),
        };
        self.ledger.stage_image(&media, png.as_slice())?;
        let mut question = turn(
            conversation,
            Uuid::new_v4(),
            Role::User,
            Outcome::Prepared,
            None,
        )?;
        question.sources.push(source_id);
        let prepared = self.ledger.append(
            Uuid::new_v4(),
            expected_root,
            question.clone(),
            vec![stock_reader_capture(
                &question,
                source_id,
                media,
                source_observation,
            )],
        )?;
        let stored = self
            .ledger
            .store()
            .value(Namespace::Conversation, question.id)?
            .context("Stock Reader prepared question missing")?;
        let Record::Turn(stored_turn) = Ledger::decode(&stored)? else {
            anyhow::bail!("Stock Reader prepared record differs");
        };
        ensure!(
            stored_turn.exchange == question.exchange && stored_turn.outcome == Outcome::Prepared,
            "Stock Reader prepared request changed"
        );
        question = stored_turn;
        let mut expected_turn = ExpectedHeads([stored.revision_id].into());
        let mut root = ExpectedHeads([prepared.historical.applied_root_revision].into());
        let mut staged_question = None;
        let mut question_notice = None;
        let mut research_evidence = None;
        let result = (|| -> Result<AnalysisResult> {
            let response = match shared_reading {
                Some(reading) => reading?,
                None => self
                    .recognize_stock_ink(
                        &images,
                        handwriting.as_ref(),
                        history.as_deref(),
                        None,
                        deadline,
                    )
                    .and_then(|raw| parse_stock_reader_metadata(&raw))?,
            };
            self.workflow.check_request_progress()?;
            let (interpretation, intent) = stock_interpretation::<M>(&response)?;
            let interpreted = retain_stock_interpretation(
                &self.ledger,
                root.clone(),
                expected_turn.clone(),
                &mut question,
                &interpretation,
                target_images,
                local,
            )?;
            root = ExpectedHeads([interpreted.historical.applied_root_revision].into());
            expected_turn = self.ledger.expected(Namespace::Conversation, question.id)?;
            let mut reading = admit_stock_reader(interpretation, config.reader_enabled())?;
            let staged = (|| {
                let previous = target.previous()?;
                // Decide before consuming the heading or sending any question keys.
                // The optional About line can be omitted by the normal formatter.
                question_notice = stock_question_notice(
                    previous.is_none() && heading.is_none(),
                    &reading.question,
                );
                if question_notice.is_some() {
                    return Ok(None);
                }
                if !target.inserted && target.baseline.is_none() {
                    return Ok(None);
                }
                // A pending heading save must not hold up the answer request.
                if let Some(Ok(output)) = heading.as_mut() {
                    require_target(&mut self.workflow, notebook, &opened, &mut input)?;
                    if !output.observe_heading(&target)? {
                        return Ok(None);
                    }
                }
                StockWrite::stage_question(
                    &target,
                    &mut self.workflow,
                    &mut input,
                    previous.as_ref(),
                    heading.take(),
                    &reading,
                    deadline,
                )
                .map(Some)
            })();
            if let Err(error) = &staged {
                log::warn!("Stock Reader question could not be displayed: {error:#}");
            }
            staged_question = staged.transpose();
            if let Some((answer, evidence)) =
                research::with_web_policy(local, research_policy, intent, |dispatch| {
                    dispatch.require_ledger(&self.ledger)?;
                    let evidence = research::prepare(
                        &self.ledger,
                        &question,
                        source_id,
                        (opened.document(), opened.page()),
                        &root,
                        &expected_turn,
                    )?;
                    root = evidence.1.root();
                    research::answer(
                        &self.ledger,
                        &mut self.llm,
                        dispatch,
                        &preference,
                        &mut || {
                            self.workflow.check_request_progress()?;
                            notebook.check_session(&opened.session)
                        },
                        research_policy,
                        deadline
                            + crate::workflow::resident_source::ORDINARY_RESEARCH_AFTER_ACQUISITION,
                        evidence,
                    )
                })?
            {
                reading.answer = answer;
                research_evidence = Some(evidence);
                return Ok(reading);
            }
            let memory = self
                .memory
                .as_ref()
                .map(|provider| -> Result<_> {
                    let mut query = crate::memory::Query::new(
                        question.text.clone().unwrap_or_default(),
                        clock_ms()?,
                    );
                    query.document = Some(source.document());
                    provider.query_for_reader(&query)
                })
                .transpose()?;
            let usable_memory = memory.as_ref().filter(|memory| {
                matches!(
                    memory.status,
                    crate::memory::Status::Complete | crate::memory::Status::Partial
                ) && !memory.context.facts.is_empty()
            });
            reading.answer = crate::memory::context::answer_from_saved_notebook(
                &mut self.llm,
                question
                    .text
                    .as_deref()
                    .context("Stock Reader question missing")?,
                &images,
                usable_memory,
                &preference,
                history.as_deref(),
                &mut || self.workflow.check_request_progress(),
            )
            .map_err(|err| RequestFailure::after_handoff(&err))?;
            Ok(reading)
        })();
        self.workflow.check_request_progress()?;
        let reading = match result {
            Ok(reading) => reading,
            Err(error) => {
                let Some(failure) = error.downcast_ref::<RequestFailure>() else {
                    return Err(error);
                };
                let message = crate::conversation_feedback::describe_reason(&failure.0, false).2;
                question.updated_ms = clock_ms()?;
                self.ledger.record_opened_reader_failure(
                    Uuid::new_v4(),
                    root,
                    expected_turn,
                    question.clone(),
                    failure.0.clone(),
                )?;
                let delivery = match staged_question {
                    Some(Ok((mut output, prefix))) => (|| {
                        let revision = output.wait_for_text(
                            &target,
                            target.previous()?.as_ref(),
                            &prefix,
                            Instant::now() + SAVE_BUDGET,
                            &mut || {
                                require_target(&mut self.workflow, notebook, &opened, &mut input)
                            },
                        )?;
                        output.write(
                            &mut self.workflow,
                            &target,
                            &mut input,
                            &format_answer_after_question(message),
                            Some(&revision),
                        )
                    })(),
                    Some(Err(error)) => Err(error),
                    None => present_stock_result_failure(
                        &mut self.workflow,
                        &target,
                        &mut input,
                        heading,
                        deadline,
                        question.text.as_deref(),
                        message,
                    ),
                };
                if let Err(error) = delivery {
                    log::warn!(
                        "Stock Reader failure reply remains in conversation history: {error:#}"
                    );
                }
                return Ok(());
            }
        };
        let stored_answer =
            Workflow::with_source_description(reading.answer.clone(), reading.about.as_deref());
        let mut result = turn(
            conversation,
            question.exchange,
            Role::Assistant,
            Outcome::Generated,
            Some(stored_answer.clone()),
        )?;
        let generated_root = if let Some(mut evidence) = research_evidence {
            evidence.generated(&self.ledger, Uuid::new_v4(), result.clone())?;
            evidence.root()
        } else {
            let commit = self
                .ledger
                .append(Uuid::new_v4(), root, result.clone(), vec![])?;
            ExpectedHeads([commit.historical.applied_root_revision].into())
        };
        let current = self
            .ledger
            .store()
            .value(Namespace::Conversation, result.id)?
            .context("Saved answer turn missing")?;
        let Record::Turn(saved) = Ledger::decode(&current)? else {
            anyhow::bail!("Saved answer record changed");
        };
        // The ledger assigned the sequence when it saved this exact generated answer.
        result.sequence = saved.sequence;
        ensure!(
            saved == result,
            "Saved stock answer changed before presentation"
        );
        let prepared = (|| {
            require_target(&mut self.workflow, notebook, &opened, &mut input)?;
            let previous = target.previous()?;
            // Research may legitimately finish after the acquisition deadline.
            let publication_deadline = Instant::now() + SAVE_BUDGET;
            if let Some(message) = &question_notice {
                let (output, text, revision) = StockWrite::prepare_result(
                    &target,
                    &mut self.workflow,
                    &mut input,
                    previous.as_ref(),
                    heading,
                    ResidentOutputText::Plain(message),
                    publication_deadline,
                )?;
                return Ok((previous, (output, text.clone(), text, revision, true)));
            }
            let staged = match (staged_question.take(), heading) {
                (None, Some(heading)) => Some(StockWrite::stage_question(
                    &target,
                    &mut self.workflow,
                    &mut input,
                    previous.as_ref(),
                    Some(heading),
                    &reading,
                    publication_deadline,
                )),
                (staged, _) => staged,
            };
            let prepared = match staged {
                Some(staged) => {
                    let (mut output, prefix) = staged?;
                    let (tail, notice) =
                        stock_answer_tail(&reading.answer, |text| output.supports_text(text));
                    let expected = prefix.clone() + &tail;
                    let revision = output.wait_for_text(
                        &target,
                        previous.as_ref(),
                        &prefix,
                        Instant::now() + SAVE_BUDGET,
                        &mut || require_target(&mut self.workflow, notebook, &opened, &mut input),
                    );
                    let revision = match revision {
                        Ok(revision) => revision,
                        Err(error) => {
                            // No answer input has started. Keep the staged question's
                            // original watch for one read-only deferral observation.
                            staged_question = Some(Ok((output, prefix)));
                            return Err(error);
                        }
                    };
                    (output, tail, expected, Some(revision), notice)
                }
                None => {
                    let (output, text, revision) = StockWrite::prepare_result(
                        &target,
                        &mut self.workflow,
                        &mut input,
                        previous.as_ref(),
                        None,
                        ResidentOutputText::Reader {
                            question: &reading.question,
                            answer: &reading.answer,
                            center: reading.selection.center,
                            about: reading.resident_about(true),
                        },
                        publication_deadline,
                    )?;
                    (output, text.clone(), text, revision, false)
                }
            };
            Ok((previous, prepared))
        })();
        let HistoricalPageAssociationInspection::HistoricalCandidate(binding) = self
            .ledger
            .inspect_page_association(conversation, opened.document(), opened.page())?
        else {
            anyhow::bail!("Stock Reader answer binding changed");
        };
        ensure!(
            match (existing_binding, insertion) {
                (Some(original), None) => binding.binding_revision() == original.binding_revision(),
                (None, Some(inserted)) => {
                    binding.receipt().operation == inserted.operation
                        && binding.binding_revision() == inserted.binding_revision
                }
                _ => false,
            },
            "Stock Reader answer binding changed"
        );
        let (previous, (mut output, text, expected, before, notice)) = keep_unwritten_stock_answer(
            prepared,
            &self.ledger,
            &question,
            &binding,
            &saved,
            || {
                let Some(Ok((mut output, prefix))) = staged_question else {
                    return Ok(None);
                };
                output.observe_staged_question(&target, &prefix, &mut || {
                    self.workflow.check_request_progress()?;
                    notebook.check_session(&opened.session)
                })
            },
        )?;
        let completion = if question_notice.is_some() {
            self.ledger.write_unstaged_reader_notice(
                saved,
                &question,
                &binding,
                &generated_root,
                |check| {
                    output.write_checked(
                        &mut self.workflow,
                        &target,
                        &mut input,
                        (&text, before.as_deref()),
                        check,
                        |recheck| recheck(),
                    )
                },
            )?
        } else if notice {
            let seal = before.as_deref().context("Saved question scene missing")?;
            let reply = self
                .ledger
                .deferred_reader_notice(saved, &question, &binding, seal)?;
            self.ledger.write_reader_return(reply, true, |start| {
                output.write_with_start(
                    &mut self.workflow,
                    &target,
                    &mut input,
                    &text,
                    Some(seal),
                    |recheck| {
                        recheck()?;
                        start()
                    },
                )
            })?
        } else {
            result = saved;
            result.outcome = Outcome::ReconcileRequired;
            result.updated_ms = clock_ms()?;
            let pending = self.ledger.record_resident_output_pending(
                Uuid::new_v4(),
                self.ledger
                    .expected(Namespace::Conversation, conversation)?,
                self.ledger.expected(Namespace::Conversation, result.id)?,
                result,
            )?;
            output.write(
                &mut self.workflow,
                &target,
                &mut input,
                &text,
                before.as_deref(),
            )?;
            ReaderReadback::Answer(pending, stored_answer)
        };
        self.stock_reply_saves.track(output.submitted(
            &target,
            previous,
            expected,
            binding.binding_revision(),
            completion,
        ));
        Ok(())
    }
}

#[derive(Debug)]
struct StockInsertion {
    operation: Uuid,
    binding_revision: Uuid,
    root_revision: Uuid,
}

struct OpenedStockConversation {
    conversation: Uuid,
    existing_binding: Option<HistoricalPageAssociation>,
    input: RequestInput,
    selection: Selection,
    initial_scene: Option<Vec<u8>>,
    insertion: Option<StockInsertion>,
    source: SourceObservation,
}

fn stock_adjacent_binding(
    ledger: &Ledger,
    source: &Selection,
) -> Result<Option<HistoricalPageAssociation>> {
    match source
        .order()
        .windows(2)
        .find_map(|pair| (pair[0] == source.page()).then_some(pair[1]))
    {
        Some(page) => stock_binding(ledger, source.document(), page),
        None => Ok(None),
    }
}

/// Only a bound conversation needs navigation alone. For any insertion, acquire
/// the output devices first so a setup failure leaves the source ready for retry.
fn open_blank_with_output<O, W>(
    inserting: bool,
    mut input: RequestInput,
    prepare: impl FnOnce(&mut RequestInput) -> Result<W>,
    open: impl FnOnce(RequestInput) -> Result<O>,
) -> Result<(O, Option<W>)> {
    let output = inserting.then(|| prepare(&mut input)).transpose()?;
    Ok((open(input)?, output))
}

fn stock_binding(
    ledger: &Ledger,
    document: Uuid,
    page: Uuid,
) -> Result<Option<HistoricalPageAssociation>> {
    let id = Ledger::binding_id(document, page);
    let Some(record) = ledger.store().value(Namespace::Conversation, id)? else {
        return Ok(None);
    };
    ensure!(
        record.actor_id == ledger.store().actor_id,
        "Saved page binding belongs to a different Store actor"
    );
    let Record::Binding(binding) = Ledger::decode(&record)? else {
        anyhow::bail!("Saved page binding variant changed");
    };
    let HistoricalPageAssociationInspection::HistoricalCandidate(current) =
        ledger.inspect_page_association(binding.conversation, document, page)?
    else {
        anyhow::bail!("Saved conversation binding is unresolved");
    };
    ensure!(
        current.receipt() == &binding.receipt,
        "Saved conversation owner changed"
    );
    Ok(Some(*current))
}

fn require_unbound_stock_source(store: &crate::storage::Store, source: &Selection) -> Result<()> {
    ensure!(
        store
            .heads(
                Namespace::Conversation,
                Ledger::binding_id(source.document(), source.page()),
            )?
            .is_empty(),
        "Stock Reader source is already a bound conversation page"
    );
    Ok(())
}

fn bind_stock_opening(
    ledger: &Ledger,
    (conversation, operation): (Uuid, Uuid),
    opened: &Selection,
    order: Vec<Uuid>,
    source_observation: &SourceObservation,
    initial_scene: Option<&[u8]>,
) -> Result<StockInsertion> {
    let receipt = BindingReceipt {
        operation,
        conversation,
        request_fingerprint: digest(&serde_json::to_vec(&source_observation)?),
        adapter_fingerprint: PROCEDURE.into(),
        source: source_observation.clone(),
        intended_target: Some(opened.page()),
        observed_document: opened.document(),
        observed_page: opened.page(),
        observed_order: opened.order(),
        expected_order: order,
        persisted_revision: revision(initial_scene),
        observed_ms: clock_ms()?,
        evidence_origin: PROCEDURE.into(),
        acquisition: BindingAcquisition::Inserted,
    };
    let published = ledger.create_bound_conversation(receipt)?;
    let [binding] = published.current_binding.as_slice() else {
        anyhow::bail!("New stock conversation binding is unresolved");
    };
    ensure!(
        matches!(Ledger::decode(binding)?, Record::Binding(current)
            if current.conversation == conversation && current.receipt.operation == operation),
        "New stock conversation binding changed"
    );
    Ok(StockInsertion {
        operation,
        binding_revision: binding.revision_id,
        root_revision: published.historical.applied_root_revision,
    })
}

#[derive(Debug)]
struct StockSourceImages {
    png: Vec<u8>,
    views: Vec<Vec<u8>>,
}

impl StockSourceImages {
    #[cfg(test)]
    fn from_blank(scene: &[u8]) -> Result<Self> {
        Self::from_blank_with_layout(scene, true)
    }

    fn from_blank_with_layout(scene: &[u8], default_text_layout: bool) -> Result<Self> {
        use crate::retrieval::notebook::saved_render::render_stock_reader_page;
        let png = render_stock_reader_page(scene, None, None, default_text_layout)?;
        Self::from_blank_png(&png)
    }

    fn from_blank_png(png: &[u8]) -> Result<Self> {
        let pixels = image::DynamicImage::ImageRgba8(
            image::load_from_memory_with_format(png, image::ImageFormat::Png)?.into_rgba8(),
        );
        let mut png = std::io::Cursor::new(Vec::new());
        pixels.write_to(&mut png, image::ImageFormat::Png)?;
        Ok(Self {
            png: png.into_inner(),
            views: Screenshot::reader_images_from_pixels(&pixels)?,
        })
    }

    fn from_png(png: Vec<u8>) -> Result<Self> {
        let views = Screenshot::reader_images_from_owned_png(&png)?;
        Ok(Self { png, views })
    }
}

fn encode_stock_views(views: Vec<Vec<u8>>) -> Vec<String> {
    views
        .into_iter()
        .map(|bytes| STANDARD.encode(bytes))
        .collect()
}

fn stock_source_images(
    captured: &crate::device::stock_reader::CapturedSource,
    deadline: Instant,
    progress: &mut dyn FnMut() -> Result<()>,
) -> Result<(StockSourceImages, Option<String>)> {
    use crate::{
        retrieval::notebook::saved_render::render_stock_reader_page,
        workflow::resident_source::original_pdf::saved_notebook::with_stock_template,
    };
    let scene = &captured.scene;
    #[cfg(feature = "stock-pdf-qualification")]
    if let Some(pdf) = &captured.pdf {
        ensure!(Instant::now() < deadline, "Stock PDF request expired");
        progress()?;
        let layout = captured
            .selection
            .pdf
            .as_ref()
            .context("Missing captured PDF layout")?;
        let index = layout.index.context("Missing original PDF index")?;
        let png = crate::retrieval::notebook::saved_render::render_stock_pdf_page(
            pdf,
            layout.count,
            index,
            scene,
        )?;
        progress()?;
        ensure!(Instant::now() < deadline, "Stock PDF request expired");
        let views = Screenshot::reader_images_from_owned_png(&png)?;
        return Ok((StockSourceImages { png, views }, Some(captured.revision()?)));
    }
    let template = &captured.selection.template;
    if template == "Blank" {
        return Ok((
            StockSourceImages::from_blank_with_layout(scene, captured.default_text_layout)?,
            None,
        ));
    }
    let (png, revision) = with_stock_template(template, deadline, progress, |svg, png| {
        let revision = digest(&serde_json::to_vec(&(
            "stock-reader-paper-inputs-v1",
            template,
            digest(scene),
            svg.map(digest),
            png.map(digest),
        ))?);
        ensure!(
            svg.is_some() || png.is_some(),
            "saved page stock template unavailable"
        );
        Ok((
            render_stock_reader_page(scene, svg, png, captured.default_text_layout)?,
            revision,
        ))
    })?;
    Ok((StockSourceImages::from_png(png)?, Some(revision)))
}

fn report_stock_source_failure<T>(
    rendered: Result<T>,
    show_failure: impl FnOnce() -> Result<()>,
) -> Result<T> {
    rendered.inspect_err(|_| {
        if let Err(error) = show_failure() {
            log::debug!("Stock Reader could not show saved-source failure: {error:#}");
        }
    })
}

pub(crate) fn stock_recognition_inputs(
    engine: &mut dyn LLMEngine,
    images: &[String],
    handwriting: Option<&crate::handwriting::ConfirmedContext>,
    history: Option<&str>,
    routing: Option<crate::config::product::ExportDestination>,
) -> Result<()> {
    engine.clear_content();
    let prompt = match routing {
        Some(destination) => {
            super::source_recognition::routing_with_reader_prompt(destination, true)
        }
        None => super::source_recognition::reader_metadata_prompt(true),
    };
    if let Some(context) = handwriting {
        let parts = crate::handwriting::runtime::researched_reader_payload(
            &prompt, false, images, context,
        )?;
        crate::handwriting::runtime::send_parts(engine, &parts);
    } else {
        engine.add_text_content(&prompt);
        for image in images {
            engine.add_image_content(image);
        }
    }
    if let Some(history) = history {
        engine.add_text_content(history);
    }
    Ok(())
}

fn parse_stock_reader_metadata(raw: &str) -> Result<String> {
    super::source_recognition::parse_reader_metadata(raw)
        .map_err(|_| RequestFailure(AttemptReason::RequestFailed).into())
}

fn stock_interpretation<M: LLMEngine>(response: &str) -> Result<(BoundAnalysis, Option<Intent>)> {
    match stock_recognition::<M>(response) {
        Ok((reading, intent)) => {
            let marked_region = Orchestrator::<M>::parse_marked_fragment(response)
                .filter(|marked| marked.text == reading.question)
                .map(|marked| marked.region);
            Ok((
                BoundAnalysis::Answer {
                    reading,
                    marked_region,
                },
                Some(intent),
            ))
        }
        Err(error) => match Orchestrator::<M>::validate_bound_reading(response) {
            Ok(marked @ (BoundAnalysis::MarkedOnly { .. }, None)) => Ok(marked),
            _ => Err(error),
        },
    }
}

fn stock_reader_capture(
    question: &Turn,
    id: Uuid,
    image: Media,
    observation: SourceObservation,
) -> ImageUse {
    ImageUse {
        id,
        conversation: question.conversation,
        turn: question.id,
        image,
        observation,
        stock_page_order: None,
        width: 1404,
        height: 1872,
        purpose: "reader-saved-source".into(),
        ordinal: 0,
        parent: None,
        parent_dimensions: None,
        crop: None,
        transform: [1.0 / 1404.0, 0.0, 0.0, 1.0 / 1872.0, 0.0, 0.0],
        target: None,
        captured_ms: question.created_ms,
    }
}

fn retain_stock_interpretation(
    ledger: &Ledger,
    root: ExpectedHeads,
    expected_turn: ExpectedHeads,
    user: &mut Turn,
    interpretation: &BoundAnalysis,
    views: Vec<Vec<u8>>,
    local: Option<&super::Dispatch<'_>>,
) -> Result<crate::conversation::WriteResult> {
    user.text = Some(interpretation.question().to_owned());
    user.outcome = Outcome::Interpreted;
    user.updated_ms = clock_ms()?;
    // The question box is independent of the subject the user circled.
    // Keep the latter on the original image even when there is no question box.
    let target = match interpretation {
        BoundAnalysis::Answer { reading, .. } => reading.target.as_ref(),
        BoundAnalysis::MarkedOnly { .. } => None,
    };
    let target = match target {
        Some(candidate) if ledger.store().source_target_generation()?.is_some() => {
            let [source] = user.sources.as_slice() else {
                anyhow::bail!("Stock Reader needs its original saved source");
            };
            let frame = ledger.target_source_frame(user.conversation, *source)?;
            ensure!(frame.expected_root() == root, "Stock Reader source changed");
            Some((frame, candidate))
        }
        _ => None,
    };
    let operation = Uuid::new_v4();
    match (interpretation.marked_region(), target) {
        (Some(region), target) => {
            let overview = views
                .into_iter()
                .next()
                .context("Stock Reader model overview absent")?;
            ledger.interpret_stock_marked_question(
                operation,
                user.clone(),
                (root, expected_turn),
                (region, overview),
                target
                    .as_ref()
                    .map(|(frame, candidate)| (frame, *candidate)),
                local.map(super::Dispatch::local_lifetime),
            )
        }
        (None, Some((mut frame, candidate))) => ledger.advance_with_source_target(
            operation,
            expected_turn,
            user.clone(),
            &mut frame,
            candidate,
            None,
        ),
        (None, None) => ledger.advance(operation, root, expected_turn, user.clone()),
    }
}

fn admit_stock_reader(
    interpretation: BoundAnalysis,
    reader_enabled: bool,
) -> Result<AnalysisResult> {
    if !reader_enabled {
        return Err(RequestFailure(AttemptReason::ReaderDisabled).into());
    }
    match interpretation {
        BoundAnalysis::Answer { reading, .. } => Ok(reading),
        BoundAnalysis::MarkedOnly { .. } => {
            Err(RequestFailure(AttemptReason::UnclearRequest).into())
        }
    }
}

fn stock_recognition<M: LLMEngine>(response: &str) -> Result<(AnalysisResult, Intent)> {
    let invalid = || RequestFailure(AttemptReason::RequestFailed);
    let mut reading = Orchestrator::<M>::parse_analysis_response(response).ok_or_else(invalid)?;
    let split = Orchestrator::<M>::analysis_separator(response).ok_or_else(invalid)?;
    let intent = super::super::reader_intent::parse_ordinary_pdf_header(&response[..split])
        .map_err(|_| invalid())?;
    if intent.question() != reading.question {
        return Err(invalid().into());
    }
    reading.about = Some(reading.source_target_about().map_err(|_| invalid())?);
    Ok((reading, intent.intent()))
}

struct StockOutputTarget<'a> {
    notebook: &'a Notebook,
    opened: &'a Selection,
    baseline: Option<&'a [u8]>,
    inserted: bool,
}

fn unchanged_blank(initial: &str, scene: Option<&[u8]>) -> bool {
    revision(scene) == initial
        && scene.is_none_or(|bytes| native_text::recognizes_empty_scene(bytes).unwrap_or(false))
}

impl StockOutputTarget<'_> {
    fn accepts_first_heading(&self, unused_revision: Option<&str>) -> bool {
        if self.inserted {
            self.baseline
                .is_none_or(|bytes| native_text::recognizes_empty_scene(bytes).unwrap_or(false))
        } else {
            unused_revision.is_some_and(|initial| unchanged_blank(initial, self.baseline))
        }
    }

    fn revision(&self) -> Option<String> {
        self.baseline.map(digest)
    }

    fn previous(&self) -> Result<Option<native_text::NativeText>> {
        let Some(bytes) = self.baseline else {
            return Ok(None);
        };
        if native_text::recognizes_empty_scene(bytes).unwrap_or(false) {
            return Ok(None);
        }
        let prior = native_text::read(bytes)?;
        ensure!(
            !self.inserted
                && prior.text().split_once("\n\n").is_some_and(
                    |(title, _)| title == crate::conversation_layout::CONVERSATION_TITLE
                ),
            "Selected successor contains unrelated content"
        );
        Ok(Some(prior))
    }
}

/// Only use for page preparation before any input for the answer has been sent.
fn keep_unwritten_stock_answer<T>(
    preparation: Result<T>,
    ledger: &Ledger,
    question: &Turn,
    opened: &HistoricalPageAssociation,
    saved: &Turn,
    observe_question: impl FnOnce() -> Result<Option<String>>,
) -> Result<T> {
    match preparation {
        Ok(prepared) => Ok(prepared),
        Err(error) => {
            let scene = observe_question().unwrap_or_else(|error| {
                log::debug!("Unwritten stock reply has no verified question scene: {error:#}");
                None
            });
            ledger
                .defer_resident_reader_answer(saved.clone(), question, opened, scene.as_deref())
                .with_context(|| {
                    format!("Could not retain the unwritten stock answer after: {error:#}")
                })?;
            Err(error)
        }
    }
}

pub(in crate::workflow) fn stock_question_fits(new: bool, question: &str) -> bool {
    let prefix = stock_page_text(
        new,
        &crate::workflow::resident_output::format_question(question),
    );
    prefix.chars().count() <= KEYBOARD_MAX_CHARACTERS && Keyboard::rm2_maps_text(&prefix)
}

fn stock_question_notice(new: bool, question: &str) -> Option<String> {
    (!stock_question_fits(new, question)).then(|| {
        format!(
            "A: {}\n",
            crate::conversation_feedback::SAVED_ANSWER_UNDISPLAYABLE
        )
    })
}

fn stock_answer_tail(answer: &str, supports: impl FnOnce(&str) -> bool) -> (String, bool) {
    let tail = format_answer_after_question(answer);
    if tail.chars().count() <= KEYBOARD_MAX_CHARACTERS && supports(&tail) {
        (tail, false)
    } else {
        (
            format_answer_after_question(crate::conversation_feedback::SAVED_ANSWER_UNDISPLAYABLE),
            true,
        )
    }
}

fn execute_stock_recognition(
    model: &mut dyn LLMEngine,
    deadline: Instant,
    progress: impl Fn() -> Result<()>,
) -> Result<String> {
    let submit = |call: &mut dyn FnMut() -> Result<()>| {
        progress()?;
        call()
    };
    super::super::conversation_dispatch::followup_research::once(&submit, |handoff| {
        model.execute_with_deadline(&mut || progress(), handoff, deadline)
    })
}

// None allows the ordinary first write. An error means title keys may
// already have reached the page, so never fall back to a second heading.
type EarlyStockHeading = Option<Result<StockWrite>>;

struct StockWrite {
    keyboard: ReplyKeyboard,
    scene: StockScene,
    cursor: StockCursor,
    heading: Option<(String, native_text::NativeText)>,
}

struct StockScene {
    path: PathBuf,
    watch: SceneEvents,
    scene_owner: (u32, u32),
    // Normally insert just below the heading. A resumed reply follows its saved question.
    before_paragraphs: usize,
}

#[derive(Clone, Copy)]
pub(in crate::workflow) enum StockCursor {
    Body,
    AfterHeading(usize),
    AfterOwnedPrefix,
    EditorOnly,
}

fn history_heading_steps(previous: &native_text::NativeText) -> Result<usize> {
    let [title, spacer, ..] = previous.paragraphs.as_slice() else {
        anyhow::bail!("Stock Reader heading is incomplete");
    };
    let heading = crate::conversation_layout::CONVERSATION_TITLE;
    ensure!(
        title.characters.iter().map(|c| c.value).eq(heading.chars())
            && spacer.characters.is_empty()
            && previous.paragraphs.len() >= 3,
        "Stock Reader heading or history separator changed"
    );
    Ok(heading.chars().count() + 2)
}

impl StockWrite {
    fn start_heading(
        workflow: &mut Workflow,
        target: &StockOutputTarget<'_>,
        input: &mut RequestInput,
    ) -> EarlyStockHeading {
        // Both callers checked the original blank scene before reaching here.
        // write_with_start verifies the live revision immediately before input.
        let prepared = Self::prepare_reader(target, input, true, ResidentOutputText::Plain(""));
        let (mut output, text) = match prepared {
            Ok(prepared) => prepared,
            Err(error) => {
                log::debug!("Stock heading was unavailable before writing: {error:#}");
                return None;
            }
        };
        let mut started = false;
        let sent = output.write_with_start(
            workflow,
            target,
            input,
            &text,
            target.revision().as_deref(),
            |_| {
                started = true;
                Ok(())
            },
        );
        if let Err(error) = sent {
            log::debug!("Stock heading write did not finish: {error:#}");
            return started.then_some(Err(error));
        }
        output.cursor = StockCursor::AfterOwnedPrefix;
        Some(Ok(output))
    }

    fn remember_heading(&mut self, target: &StockOutputTarget<'_>, revision: String) -> Result<()> {
        let scene = target
            .notebook
            .scene(target.opened)?
            .context("Saved heading disappeared")?;
        ensure!(
            digest(&scene) == revision,
            "Saved heading changed before publication"
        );
        let heading = native_text::read(&scene)?;
        ensure!(
            heading.text() == stock_page_text(true, ""),
            "Saved heading differs"
        );
        self.heading = Some((revision, heading));
        Ok(())
    }

    fn observe_heading(&mut self, target: &StockOutputTarget<'_>) -> Result<bool> {
        if self.heading.is_some() {
            return Ok(true);
        }
        let revision =
            self.observe_text(target, None, SavedText::Exact(&stock_page_text(true, "")))?;
        let Some((revision, _)) = revision else {
            return Ok(false);
        };
        self.remember_heading(target, revision)?;
        Ok(true)
    }

    fn resume_heading(
        mut self,
        target: &StockOutputTarget<'_>,
        workflow: &mut Workflow,
        input: &mut RequestInput,
        deadline: Instant,
    ) -> Result<(Self, String)> {
        let mut guard = || require_target(workflow, target.notebook, target.opened, input);
        guard()?;
        if self.heading.is_none() {
            let revision = self.wait_for_text(
                target,
                None,
                &stock_page_text(true, ""),
                deadline.min(Instant::now() + SAVE_BUDGET),
                &mut guard,
            )?;
            self.remember_heading(target, revision)?;
        }
        let (revision, _) = self
            .heading
            .as_ref()
            .context("Stock heading save missing")?;
        let revision = revision.clone();
        Ok((self, revision))
    }

    fn stage_question(
        target: &StockOutputTarget<'_>,
        workflow: &mut Workflow,
        input: &mut RequestInput,
        previous: Option<&native_text::NativeText>,
        heading: EarlyStockHeading,
        reading: &AnalysisResult,
        deadline: Instant,
    ) -> Result<(Self, String)> {
        let (mut output, prefix, revision) = Self::prepare_result(
            target,
            workflow,
            input,
            previous,
            heading,
            ResidentOutputText::ReaderQuestion {
                question: &reading.question,
                about: reading.resident_about(true),
            },
            deadline,
        )?;
        output.write(workflow, target, input, &prefix, revision.as_deref())?;
        Ok((output, prefix))
    }

    fn prepare_result(
        target: &StockOutputTarget<'_>,
        workflow: &mut Workflow,
        input: &mut RequestInput,
        previous: Option<&native_text::NativeText>,
        heading: EarlyStockHeading,
        content: ResidentOutputText<'_>,
        deadline: Instant,
    ) -> Result<(Self, String, Option<String>)> {
        ensure!(
            Instant::now() < deadline,
            "Stock request expired before publication"
        );
        let (mut output, text, revision) = match heading {
            Some(heading) => {
                let (output, revision) =
                    heading?.resume_heading(target, workflow, input, deadline)?;
                let text = unified_stock_reader_text(false, content, |text| {
                    output.check_text(text).is_ok()
                });
                (output, text, Some(revision))
            }
            None => {
                let (output, text) =
                    Self::prepare_reader(target, input, previous.is_none(), content)?;
                (output, text, target.revision())
            }
        };
        if let Some(previous) = previous {
            output.cursor = StockCursor::AfterHeading(history_heading_steps(previous)?);
        }
        output.check_text(&text)?;
        Ok((output, text, revision))
    }

    fn prepare_reader(
        target: &StockOutputTarget<'_>,
        input: &mut RequestInput,
        new: bool,
        reader: ResidentOutputText<'_>,
    ) -> Result<(Self, String)> {
        Self::prepare_at(
            target.notebook.scene_path(target.opened)?,
            input,
            new,
            reader,
        )
    }

    fn prepare_at(
        path: PathBuf,
        input: &mut RequestInput,
        new: bool,
        reader: ResidentOutputText<'_>,
    ) -> Result<(Self, String)> {
        let keyboard = Keyboard::try_new(false, true)?;
        let text = unified_stock_reader_text(new, reader, |text| {
            text.chars().count() <= KEYBOARD_MAX_CHARACTERS && keyboard.supports_text(text)
        });
        let output = Self::watch_keyboard(path, ReplyKeyboard::new(keyboard.into()))?;
        output.check_text(&text)?;
        let keyboard_path = output
            .keyboard
            .try_borrow_mut()?
            .owned_sysfs()?
            .context("Stock Reader keyboard unavailable")?;
        input.bind_owned_keyboard(&keyboard_path)?;
        Ok((output, text))
    }

    fn watch_keyboard(path: PathBuf, keyboard: ReplyKeyboard) -> Result<Self> {
        let watch = SceneEvents::new(path.clone())?;
        Ok(Self {
            keyboard,
            scene: StockScene {
                path,
                watch,
                scene_owner: (0, 0),
                before_paragraphs: 2,
            },
            cursor: StockCursor::Body,
            heading: None,
        })
    }

    fn write_blank(
        &mut self,
        workflow: &mut Workflow,
        target: &StockOutputTarget<'_>,
        input: &mut RequestInput,
        text: &str,
    ) -> Result<()> {
        ensure!(
            target.inserted && target.previous()?.is_none(),
            "New stock conversation page is occupied"
        );
        let path = target.notebook.scene_path(target.opened)?;
        self.scene.watch.select_created_sibling(&path)?;
        self.scene.path = path;
        self.write(workflow, target, input, text, target.revision().as_deref())
    }

    fn supports_text(&self, text: &str) -> bool {
        !matches!(self.cursor, StockCursor::EditorOnly)
            && self
                .keyboard
                .try_borrow()
                .is_ok_and(|keyboard| keyboard.supports_text(text))
    }

    fn check_text(&self, text: &str) -> Result<()> {
        ensure!(
            text.chars().count() <= KEYBOARD_MAX_CHARACTERS && self.supports_text(text),
            "Stock Reader output exceeds the keyboard's bounds"
        );
        Ok(())
    }

    fn write(
        &mut self,
        workflow: &mut Workflow,
        target: &StockOutputTarget<'_>,
        input: &mut RequestInput,
        text: &str,
        before: Option<&str>,
    ) -> Result<()> {
        self.write_with_start(workflow, target, input, text, before, |_| Ok(()))
    }

    fn write_with_start(
        &mut self,
        workflow: &mut Workflow,
        target: &StockOutputTarget<'_>,
        input: &mut RequestInput,
        text: &str,
        before: Option<&str>,
        starting: impl FnOnce(&mut dyn FnMut() -> Result<()>) -> Result<()>,
    ) -> Result<()> {
        self.write_checked(workflow, target, input, (text, before), || Ok(()), starting)
    }

    fn write_checked(
        &mut self,
        workflow: &mut Workflow,
        target: &StockOutputTarget<'_>,
        input: &mut RequestInput,
        (text, before): (&str, Option<&str>),
        mut check: impl FnMut() -> Result<()>,
        starting: impl FnOnce(&mut dyn FnMut() -> Result<()>) -> Result<()>,
    ) -> Result<()> {
        self.check_text(text)?;
        let mut metadata = StockMetadataCache::default();
        let mut guard = || {
            require_target_with(workflow, target.opened, input, || {
                target
                    .notebook
                    .select_in_for_write(&target.opened.session, &mut metadata)
            })?;
            check()
        };
        guard()?;
        self.scene.require_revision(target, before)?;
        if let StockCursor::AfterHeading(steps) = self.cursor {
            self.keyboard
                .try_borrow_mut()?
                .move_after_stock_heading(steps, &mut guard)?;
            guard()?;
            self.scene.require_revision(target, before)?;
        }
        let mut keyboard = self.keyboard.try_borrow_mut()?;
        write_stock(
            &mut keyboard,
            text,
            matches!(self.cursor, StockCursor::Body),
            &mut guard,
            |guard| {
                starting(&mut || {
                    guard()?;
                    self.scene.require_revision(target, before)
                })
            },
        )?;
        if matches!(self.cursor, StockCursor::AfterHeading(_)) {
            self.cursor = StockCursor::AfterOwnedPrefix;
        }
        Ok(())
    }

    fn wait_for_text(
        &mut self,
        target: &StockOutputTarget<'_>,
        previous: Option<&native_text::NativeText>,
        expected: &str,
        end: Instant,
        guard: &mut dyn FnMut() -> Result<()>,
    ) -> Result<String> {
        Ok(self
            .wait_for_observation(end, guard, |output| {
                output.observe_text(target, previous, SavedText::Exact(expected))
            })?
            .0)
    }

    /// Only after the last guarded keyboard write and its releases succeeded.
    /// Read only the original scene and retain its original submission visit.
    fn wait_for_submitted_answer(
        &mut self,
        target: &StockOutputTarget<'_>,
        previous: Option<&native_text::NativeText>,
        expected: &str,
        end: Instant,
        progress: &mut dyn FnMut() -> Result<()>,
    ) -> Result<(SourceObservation, native_text::NativeText)> {
        let (revision, page) =
            self.wait_for_submitted_text(target, previous, expected, end, progress)?;
        Ok((submitted_observation(target.opened, revision)?, page))
    }

    fn wait_for_submitted_text(
        &mut self,
        target: &StockOutputTarget<'_>,
        previous: Option<&native_text::NativeText>,
        expected: &str,
        end: Instant,
        progress: &mut dyn FnMut() -> Result<()>,
    ) -> Result<(String, native_text::NativeText)> {
        let saved = self.wait_for_observation(end, progress, |output| {
            output.observe_submitted_text(target, previous, SavedText::SubmittedReply(expected))
        })?;
        progress()?;
        Ok(saved)
    }

    fn observe_staged_question(
        &mut self,
        target: &StockOutputTarget<'_>,
        prefix: &str,
        progress: &mut dyn FnMut() -> Result<()>,
    ) -> Result<Option<String>> {
        progress()?;
        let revision = self.observe_submitted_text(
            target,
            target.previous()?.as_ref(),
            SavedText::Exact(prefix),
        )?;
        progress()?;
        Ok(revision.map(|(revision, _)| revision))
    }

    fn observe_submitted_text(
        &mut self,
        target: &StockOutputTarget<'_>,
        previous: Option<&native_text::NativeText>,
        expected: SavedText<'_>,
    ) -> Result<Option<(String, native_text::NativeText)>> {
        let Some(revision) = self.observe_text(target, previous, expected)? else {
            return Ok(None);
        };
        Ok(self
            .scene
            .saved_target(target.notebook, target.opened)?
            .then_some(revision))
    }

    fn wait_for_observation<T>(
        &mut self,
        end: Instant,
        progress: &mut dyn FnMut() -> Result<()>,
        mut observe: impl FnMut(&mut Self) -> Result<Option<T>>,
    ) -> Result<T> {
        loop {
            progress()?;
            if let Some(revision) = observe(self)? {
                return Ok(revision);
            }
            self.scene.watch.wait_for_save(end, progress)?;
        }
    }

    fn observe_text(
        &mut self,
        target: &StockOutputTarget<'_>,
        previous: Option<&native_text::NativeText>,
        expected: SavedText<'_>,
    ) -> Result<Option<(String, native_text::NativeText)>> {
        let (baseline, previous) = match &self.heading {
            Some((revision, heading)) => (Some(revision.clone()), Some(heading)),
            None => (target.revision(), previous),
        };
        self.scene.observe(baseline.as_deref(), previous, expected)
    }

    /// Consume the writer after the final key release. Only the readback
    /// state survives, so a late save can never move focus or replay input.
    fn submitted(
        self,
        target: &StockOutputTarget<'_>,
        previous: Option<native_text::NativeText>,
        expected: String,
        binding_revision: Uuid,
        completion: ReaderReadback,
    ) -> StockReplySave {
        let (baseline, previous) = match self.heading {
            Some((revision, heading)) => (Some(revision), Some(heading)),
            None => (target.revision(), previous),
        };
        StockReplySave {
            scene: self.scene,
            opened: target.opened.clone(),
            baseline,
            previous,
            expected,
            binding_revision,
            completion,
        }
    }
}

impl StockScene {
    fn require_revision(
        &mut self,
        target: &StockOutputTarget<'_>,
        before: Option<&str>,
    ) -> Result<()> {
        self.watch.strict_prewrite()?;
        ensure!(
            !self.watch.ready()?
                && target
                    .notebook
                    .scene(target.opened)?
                    .as_deref()
                    .map(digest)
                    .as_deref()
                    == before,
            "Stock Reader target changed before input"
        );
        Ok(())
    }

    fn saved_target(&mut self, notebook: &Notebook, opened: &Selection) -> Result<bool> {
        ensure!(
            self.path == notebook.scene_path(opened)?,
            "Submitted stock scene path differs"
        );
        notebook.check_saved_target(opened)?;
        self.watch.stable()
    }

    fn observe(
        &mut self,
        baseline: Option<&str>,
        previous: Option<&native_text::NativeText>,
        expected: SavedText<'_>,
    ) -> Result<Option<(String, native_text::NativeText)>> {
        self.watch
            .sample_after_input(|| {
                read_revision_at(
                    &self.path,
                    self.scene_owner,
                    baseline,
                    previous,
                    expected,
                    previous.is_none(),
                    self.before_paragraphs,
                )
            })
            .map(Option::flatten)
    }
}

fn submitted_observation(opened: &Selection, revision: String) -> Result<SourceObservation> {
    let mut observation = typed::stock_observation(opened, revision)?;
    observation.evidence_procedure = crate::conversation::STOCK_SUBMITTED_READBACK.into();
    Ok(observation)
}

/// Keep the current write and one overlapping save. A gesture alone never
/// retires a watch. Cache each confirmed page's draft boundary, but only
/// return the newest submission's baseline to the active editor.
#[derive(Default)]
pub(super) struct StockReplySaves {
    current: Option<Box<StockReplySave>>,
    previous: Option<Box<StockReplySave>>,
}

impl StockReplySaves {
    fn track(&mut self, save: StockReplySave) {
        if let Some(older) = self.current.replace(Box::new(save)) {
            self.previous = Some(older);
        }
    }

    fn progress(
        &mut self,
        notebook: &Notebook,
        ledger: &Ledger,
        check_session: impl Fn(&str) -> Result<()>,
    ) -> Option<StockTypedBaseline> {
        let poll = |slot: &mut Option<Box<StockReplySave>>| {
            let result = slot.as_mut()?.confirm(notebook, ledger, &check_session);
            let baseline = match result {
                Ok(None) => return None,
                Ok(done) => done,
                // A draft alongside a partial answer has no unique split yet.
                // Wait for another save event without replaying any input.
                Err(error) if error.is::<InexactSave>() => return None,
                Err(error) => {
                    log::warn!("Stock page save unconfirmed: {error:#}");
                    None
                }
            };
            *slot = None;
            baseline.and_then(|baseline| baseline.remember(ledger))
        };
        let _ = poll(&mut self.previous);
        poll(&mut self.current)
    }
}

struct StockReplySave<C = ReaderReadback> {
    scene: StockScene,
    opened: Selection,
    baseline: Option<String>,
    previous: Option<native_text::NativeText>,
    expected: String,
    binding_revision: Uuid,
    completion: C,
}

impl<C> StockReplySave<C> {
    fn read_saved(
        &mut self,
        notebook: &Notebook,
        check_session: impl Fn(&str) -> Result<()>,
    ) -> Result<Option<(String, native_text::NativeText)>> {
        if !self.scene.watch.submitted_save_ready()? {
            return Ok(None);
        }
        check_session(&self.opened.session)?;
        let Some((revision, page)) = self.scene.observe(
            self.baseline.as_deref(),
            self.previous.as_ref(),
            SavedText::SubmittedReply(&self.expected),
        )?
        else {
            return Ok(None);
        };
        if !self.scene.saved_target(notebook, &self.opened)? {
            return Ok(None);
        }
        check_session(&self.opened.session)?;
        Ok(Some((revision, page)))
    }
}

impl StockReplySave {
    fn confirm(
        &mut self,
        notebook: &Notebook,
        ledger: &Ledger,
        check_session: impl Fn(&str) -> Result<()>,
    ) -> Result<Option<StockTypedBaseline>> {
        let Some((revision, page)) = self.read_saved(notebook, check_session)? else {
            return Ok(None);
        };
        let (observation, root) = match &self.completion {
            ReaderReadback::Answer(pending, answer) => {
                let observation = submitted_observation(&self.opened, revision)?;
                let root = ledger.complete_saved_reader_output(
                    pending,
                    self.binding_revision,
                    &self.opened.session,
                    PROCEDURE,
                    observation.clone(),
                    answer,
                )?;
                (observation, root)
            }
            ReaderReadback::Baseline(root) => {
                (typed::stock_observation(&self.opened, revision)?, *root)
            }
        };
        Ok(Some(StockTypedBaseline {
            observation,
            binding_revision: self.binding_revision,
            root_revision: Some(root),
            writer_display: None,
            retained_draft: None,
            shared_history: None,
            page,
        }))
    }
}

fn stock_page_text(first: bool, body: &str) -> String {
    if first {
        format!(
            "{}\n\n{body}",
            crate::conversation_layout::CONVERSATION_TITLE
        )
    } else {
        body.to_owned()
    }
}

fn source_failure_message(
    target: &StockOutputTarget<'_>,
    heading_started: bool,
) -> Result<&'static str> {
    ensure!(
        target.previous()?.is_none() == (target.inserted || heading_started),
        "Source failure requires a new blank page or an existing Buddy heading"
    );
    Ok(crate::conversation_feedback::describe_reason(&AttemptReason::RequestFailed, false).2)
}

fn present_source_failure(
    workflow: &mut Workflow,
    target: &StockOutputTarget<'_>,
    input: &mut RequestInput,
    heading: EarlyStockHeading,
    deadline: Instant,
) -> Result<()> {
    let message = source_failure_message(target, heading.is_some())?;
    present_stock_result_failure(workflow, target, input, heading, deadline, None, message)
}

fn present_stock_result_failure(
    workflow: &mut Workflow,
    target: &StockOutputTarget<'_>,
    input: &mut RequestInput,
    heading: EarlyStockHeading,
    deadline: Instant,
    question: Option<&str>,
    message: &str,
) -> Result<()> {
    let Some(heading) = heading else {
        return present_stock_failure(workflow, target, input, question, message);
    };
    let started = Instant::now();
    let (mut output, revision) = heading?.resume_heading(target, workflow, input, deadline)?;
    let save_budget = SAVE_BUDGET.saturating_sub(started.elapsed());
    let reply = format!("A: {message}\n");
    let exchange = question.map(|question| format_exchange(question, message));
    let text = exchange
        .as_deref()
        .filter(|text| output.check_text(text).is_ok())
        .unwrap_or(&reply);
    output.write(workflow, target, input, text, Some(&revision))?;
    output.wait_for_text(
        target,
        None,
        text,
        deadline.min(Instant::now() + save_budget),
        &mut || require_target(workflow, target.notebook, target.opened, input),
    )?;
    Ok(())
}

fn present_stock_failure(
    workflow: &mut Workflow,
    target: &StockOutputTarget<'_>,
    input: &mut RequestInput,
    question: Option<&str>,
    message: &str,
) -> Result<()> {
    require_target(workflow, target.notebook, target.opened, input)?;
    let previous = target.previous()?;
    let first = previous.is_none();
    let mut keyboard = Keyboard::new(false, true);
    let reply = stock_page_text(first, &format!("A: {message}\n"));
    let exchange =
        question.map(|question| stock_page_text(first, &format_exchange(question, message)));
    let text = exchange
        .as_deref()
        .filter(|text| {
            text.chars().count() <= KEYBOARD_MAX_CHARACTERS && keyboard.supports_text(text)
        })
        .unwrap_or(&reply);
    ensure!(
        keyboard.supports_text(text),
        "Stock Reader feedback is unsupported"
    );
    let keyboard_path = keyboard
        .owned_sysfs()?
        .context("Stock Reader keyboard unavailable")?;
    input.bind_owned_keyboard(&keyboard_path)?;
    ensure!(
        target.notebook.scene(target.opened)?.as_deref() == target.baseline,
        "Stock Reader failure page was edited"
    );
    let mut guard = || require_target(workflow, target.notebook, target.opened, input);
    if let Some(previous) = &previous {
        keyboard.move_after_stock_heading(history_heading_steps(previous)?, &mut guard)?;
        guard()?;
        ensure!(
            target.notebook.scene(target.opened)?.as_deref() == target.baseline,
            "Stock Reader failure page was edited during cursor movement"
        );
    }
    write_stock(&mut keyboard, text, first, &mut guard, |_| Ok(()))
}

fn clock_ms() -> Result<u64> {
    Ok(SystemTime::now()
        .duration_since(UNIX_EPOCH)?
        .as_millis()
        .try_into()?)
}

fn turn(
    conversation: Uuid,
    exchange: Uuid,
    role: Role,
    outcome: Outcome,
    text: Option<String>,
) -> Result<Turn> {
    let now = clock_ms()?;
    Ok(Turn {
        id: Uuid::new_v4(),
        conversation,
        exchange,
        sequence: 0,
        role,
        mode: Mode::Reader,
        outcome,
        text,
        sources: vec![],
        correction_of: None,
        created_ms: now,
        updated_ms: now,
        completion: None,
    })
}

fn revision(scene: Option<&[u8]>) -> String {
    scene.map_or_else(|| "unwritten-stock-page".into(), digest)
}

fn require_target(
    workflow: &mut Workflow,
    notebook: &Notebook,
    target: &Selection,
    input: &mut RequestInput,
) -> Result<()> {
    require_target_with(workflow, target, input, || {
        notebook.select_in(&target.session)
    })
}

fn require_target_with(
    workflow: &mut Workflow,
    target: &Selection,
    input: &mut RequestInput,
    observe: impl FnOnce() -> Result<Selection>,
) -> Result<()> {
    workflow.check_request_progress()?;
    input.require_quiet()?;
    target.require_same_visit(&observe()?)?;
    input.require_quiet()
}

fn write_stock(
    keyboard: &mut Keyboard,
    text: &str,
    set_body: bool,
    guard: &mut dyn FnMut() -> Result<()>,
    starting: impl FnOnce(&mut dyn FnMut() -> Result<()>) -> Result<()>,
) -> Result<()> {
    let written = (|| -> Result<()> {
        guard()?;
        if set_body {
            keyboard.key_cmd_body()?;
            keyboard.release_all()?;
        }
        guard()?;
        keyboard.start_keypresses()?;
        let mut chars = text.chars();
        if let Some(first) = chars.next() {
            guard()?;
            starting(guard)?;
            keyboard.character_to_keypresses(first, true)?;
        }
        write_stock_characters(keyboard, chars.as_str(), guard)
    })();
    let cleanup = keyboard.release_all();
    written.and(cleanup)
}

fn write_stock_characters(
    keyboard: &mut Keyboard,
    text: &str,
    guard: &mut dyn FnMut() -> Result<()>,
) -> Result<()> {
    for ch in text.chars() {
        guard()?;
        keyboard.character_to_keypresses(ch, true)?;
    }
    guard()
}

#[cfg(test)]
pub(in crate::workflow) use tests::staged_question_scene;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn blank_reader_keeps_the_saved_png_and_all_four_provider_views() -> Result<()> {
        use crate::retrieval::notebook::saved_render::render_saved_blank_page_rows;

        let scene = include_bytes!("../../../tests/fixtures/notebook-ink/pens-small.rm");
        let pixels = render_saved_blank_page_rows(scene, 1872)?;
        let mut saved = std::io::Cursor::new(Vec::new());
        image::DynamicImage::ImageRgba8(pixels).write_to(&mut saved, image::ImageFormat::Png)?;
        let expected = Screenshot::reader_images_from_owned_png(saved.get_ref())?;

        let actual = StockSourceImages::from_blank(scene)?;
        assert!(actual.png.as_slice() == saved.get_ref().as_slice());
        assert_eq!(actual.views.len(), 4);
        assert!(actual.views == expected);
        #[cfg(feature = "development-rm1-observation")]
        {
            let mut encoded = encode_stock_views(actual.views);
            rm1_inputs::check_views(&actual.png, &encoded)?;
            encoded.swap(0, 1);
            assert!(rm1_inputs::check_views(&actual.png, &encoded).is_err());
            encoded.swap(0, 1);
            // Keep the geometry and valid PNG encoding but alter one source pixel.
            let mut strip = image::load_from_memory(&expected[1])?.into_rgba8();
            strip.get_pixel_mut(0, 0).0[0] ^= 1;
            let mut changed = std::io::Cursor::new(Vec::new());
            strip.write_to(&mut changed, image::ImageFormat::Png)?;
            encoded[1] = STANDARD.encode(changed.into_inner());
            assert!(rm1_inputs::check_views(&actual.png, &encoded).is_err());
            encoded[1] = STANDARD.encode(b"truncated");
            assert!(rm1_inputs::check_views(&actual.png, &encoded).is_err());
        }
        Ok(())
    }

    #[test]
    fn local_stock_marked_question_retains_exact_overview_and_source_on_reopen() -> Result<()> {
        check_local_stock_marked_question(StockMarkCase::Clarification)
    }

    #[test]
    fn local_stock_answerable_marked_question_retains_exact_overview_on_reopen() -> Result<()> {
        check_local_stock_marked_question(StockMarkCase::Answer)?;
        check_local_stock_marked_question(StockMarkCase::AnswerWithoutBox)
    }

    #[test]
    fn isolated_backup_stock_marked_question_keeps_answer_and_both_images_on_restore() -> Result<()>
    {
        check_local_stock_marked_question(StockMarkCase::IsolatedBackupAnswer)
    }

    enum StockMarkCase {
        Clarification,
        Answer,
        AnswerWithoutBox,
        IsolatedBackupAnswer,
    }

    fn check_local_stock_marked_question(case: StockMarkCase) -> Result<()> {
        use crate::storage::ordinary_restore::{tests::Fixture, Publication};
        use crate::storage::sync::mode::SyncModeChoice;
        use crate::storage::ObjectRef;
        use serde_json::json;

        let path = std::env::temp_dir().join(format!("stock-reader-mark-{}", Uuid::new_v4()));
        let config_path = path.join("config.json");
        let config = Config {
            paths: StorePaths {
                data: path.join("data"),
                cache: path.join("cache"),
                credentials: path.join("credentials"),
            },
            ..Default::default()
        };
        let answerable = !matches!(case, StockMarkCase::Clarification);
        let open = || -> Result<Ledger> {
            Ok(Ledger::new(Arc::new(Store::open_source_target_startup(
                &config,
            )?)))
        };
        let run = (|| {
            let mut binding: BindingReceipt =
                serde_json::from_slice(include_bytes!("../../../tests/fixtures/binding-v1.json"))?;
            binding.evidence_origin = PROCEDURE.into();
            binding.source.capability_revision = PROCEDURE.into();
            binding.source.evidence_procedure = PROCEDURE.into();
            binding.source.content_revision = Some(digest(b"source"));
            binding.source.order_revision = Some(digest(b"order"));
            let source = binding.source.clone();
            let conversation = binding.conversation;
            let ledger = open()?;
            let local = if matches!(case, StockMarkCase::IsolatedBackupAnswer) {
                std::fs::write(
                    &config_path,
                    serde_json::to_vec(
                        &json!({"paths": config.paths,"personalization":{"enabled":true,"text":"Keep the equations."}}),
                    )?,
                )?;
                let store = ledger.store();
                store.set_sync_mode(
                    &store.sync_mode_snapshot()?.token,
                    Uuid::new_v4(),
                    SyncModeChoice::IsolatedBackup {
                        binding_sha256: digest(b"fixture binding"),
                    },
                )?;
                assert!(store
                    .ordinary_mode_lease(&store.sync_mode_snapshot()?.token)
                    .is_err());
                Some(super::super::Dispatch::local(&config, &ledger)?)
            } else {
                None
            };
            ledger.create_bound_conversation(binding.clone())?;
            let root = || ledger.expected(Namespace::Conversation, conversation);

            let StockSourceImages { png, views } = StockSourceImages::from_blank(include_bytes!(
                "../../../tests/fixtures/notebook-ink/pens-small.rm"
            ))?;
            let overview = views
                .first()
                .context("fixture model overview absent")?
                .clone();
            let original = Media {
                sha256: digest(&png),
                bytes: png.len() as u64,
                media_type: "image/png".into(),
            };
            ledger.stage_image(&original, png.as_slice())?;
            let source_id = Uuid::new_v4();
            let mut user = turn(
                conversation,
                Uuid::new_v4(),
                Role::User,
                Outcome::Prepared,
                None,
            )?;
            user.sources.push(source_id);
            let capture = stock_reader_capture(&user, source_id, original.clone(), source.clone());
            ledger.append(Uuid::new_v4(), root()?, user.clone(), vec![capture])?;
            let saved = ledger
                .store()
                .value(Namespace::Conversation, user.id)?
                .context("prepared user absent")?;
            let Record::Turn(mut user) = Ledger::decode(&saved)? else {
                anyhow::bail!("prepared user differs");
            };

            let with_box = !matches!(case, StockMarkCase::AnswerWithoutBox);
            let header = if with_box {
                "QUESTION: G? unc. here\nQUESTION_BOX: 12,24,48,16\nHANDWRITTEN_QUESTION_MARK: present"
            } else {
                "QUESTION: G? unc. here"
            };
            let response = if answerable {
                format!(
                    r#"{header}
SELECTION_CENTER: 360,210
SELECTION_SUBJECT: acceleration
REQUEST_WEB_JSON: {{"version":1,"intent":"no-restriction"}}
TARGET_JSON: {{"subject":"acceleration","geometry":{{"components":[[[300000,100000],[600000,100000],[600000,300000],[300000,300000]]]}},"understanding":{{"status":"interpreted"}}}}
---
ANSWER: Deferred"#
                )
            } else {
                format!("{header}\n---\nANSWER: NONE")
            };
            let (interpretation, intent) = stock_interpretation::<crate::OpenAI>(&response)?;
            assert_eq!(intent, answerable.then_some(Intent::NoRestriction));
            assert_eq!(interpretation.marked_region().is_some(), with_box);
            let written = retain_stock_interpretation(
                &ledger,
                root()?,
                ExpectedHeads([saved.revision_id].into()),
                &mut user,
                &interpretation,
                views,
                local.as_ref(),
            )?;
            let interpreted = ledger
                .store()
                .value(Namespace::Conversation, user.id)?
                .context("interpreted user absent")?;
            if answerable {
                let reading = admit_stock_reader(interpretation, true)?;
                assert_eq!(reading.question, "G? unc. here");
                let answer = turn(
                    conversation,
                    user.exchange,
                    Role::Assistant,
                    Outcome::Generated,
                    Some("Use the alpha convention.".into()),
                )?;
                ledger.append(Uuid::new_v4(), root()?, answer, vec![])?;
            } else {
                let failure = admit_stock_reader(interpretation, true)
                    .err()
                    .context("marked fragment reached answer generation")?
                    .downcast::<RequestFailure>()?;
                assert_eq!(failure.0, AttemptReason::UnclearRequest);
                ledger.record_opened_reader_failure(
                    Uuid::new_v4(),
                    root()?,
                    ExpectedHeads([interpreted.revision_id].into()),
                    user.clone(),
                    failure.0,
                )?;
            }
            drop(local);
            let replacement;
            let reopened = if matches!(case, StockMarkCase::IsolatedBackupAnswer) {
                let store = ledger.store();
                let lease = store.sync_mode_lease(&store.sync_mode_snapshot()?.token)?;
                let package = path.join("isolated-package");
                let inspection = store
                    .export_isolated_package(&lease, &package, &config_path, &mut None)?
                    .context("isolated marked-question package absent")?;
                assert!(inspection.data.complete_media);
                let archive = package.join("data");
                replacement = Fixture::new();
                let destination = replacement.open();
                let plan = destination.prepare_replacement_restore(&archive, || Ok(()))?;
                assert!(matches!(
                    destination.apply_replacement_restore(&archive, &plan.conditions, || Ok(()))?,
                    Publication::Verified(_)
                ));
                drop(destination);
                Ledger::new(replacement.open())
            } else {
                drop(ledger);
                open()?
            };
            let records = reopened.inspect(conversation, false)?;
            assert!(records
                .iter()
                .any(|record| matches!(record, Record::Turn(turn)
                if turn.id == user.id && turn.text.as_deref() == Some("G? unc. here"))));
            if answerable {
                assert!(records
                    .iter()
                    .any(|record| matches!(record, Record::Turn(answer)
                    if answer.role == Role::Assistant && answer.outcome == Outcome::Generated
                    && answer.exchange == user.exchange && answer.sequence > user.sequence
                    && answer.text.as_deref() == Some("Use the alpha convention."))));
            }
            assert!(records.iter().any(|record| matches!(record, Record::Source(capture)
                if capture.id == source_id && capture.observation == source && capture.image == original)));
            let receipt = reopened
                .store()
                .value(
                    Namespace::Conversation,
                    Ledger::receipt_id(written.historical.operation),
                )?
                .context("stock marked question receipt absent")?;
            let Record::Receipt(receipt_record) = Ledger::decode(&receipt)? else {
                anyhow::bail!("stock marked question record differs");
            };
            if answerable {
                let followup = turn(
                    conversation,
                    Uuid::new_v4(),
                    Role::User,
                    Outcome::Interpreted,
                    Some("Make a note about just the circled part.".into()),
                )?;
                reopened.append(
                    Uuid::new_v4(),
                    reopened.expected(Namespace::Conversation, conversation)?,
                    followup.clone(),
                    vec![],
                )?;
                let saved = reopened
                    .store()
                    .value(Namespace::Conversation, followup.id)?
                    .context("follow-up absent")?;
                let Record::Turn(saved) = Ledger::decode(&saved)? else {
                    anyhow::bail!("follow-up is not a turn");
                };
                let prior =
                    Ledger::source_page_history(&reopened.inspect(conversation, false)?, &binding)?;
                assert_eq!(prior.handwritten, [user.id].into());
                let page = reopened.bound_reader_followup_context(&saved, &binding)?;
                let [view] = page.targets.as_slice() else {
                    anyhow::bail!("follow-up lost the circled subject");
                };
                assert_eq!(view.target.source.record.record, source_id);
                assert_eq!(view.target.introduced_by, user.id);
                assert_eq!(view.target.candidate.subject, "acceleration");
                assert!(view.target.candidate.geometry.is_some());
            } else {
                assert!(!records.iter().any(|r| matches!(r, Record::SourceTarget(_))));
            }
            if !with_box {
                assert!(receipt_record.marked_question.is_none());
                return Ok(());
            }
            let mark = serde_json::to_value(
                receipt_record
                    .marked_question
                    .context("stock marked region absent")?,
            )?;
            assert_eq!(mark["region"], json!([12, 24, 48, 16]));
            assert_eq!(mark["source"], serde_json::to_value(source)?);
            assert_eq!(mark["capture"]["record"], json!(source_id));
            assert_eq!(
                mark["interpreted_turn"]["revision"],
                json!(interpreted.revision_id)
            );
            let [retained] = receipt.media_descriptors.as_slice() else {
                anyhow::bail!("stock receipt must own exactly one overview");
            };
            assert_eq!(mark["overview"], serde_json::to_value(retained)?);
            let read = |media: &Media| {
                reopened.store().read_object(&ObjectRef {
                    sha256: media.sha256.clone(),
                    bytes: media.bytes,
                })
            };
            assert!(read(retained)? == overview, "model overview bytes changed");
            assert!(read(&original)? == png, "original source bytes changed");
            Ok(())
        })();
        run.and(std::fs::remove_dir_all(path).map_err(Into::into))
    }

    #[test]
    fn submitted_stock_answer_is_verified_on_its_original_page_after_departure() -> Result<()> {
        use serde_json::json;
        use std::{fs, os::unix::fs::MetadataExt as _};

        let root = std::env::temp_dir().join(format!("stock-save-departure-{}", Uuid::new_v4()));
        fs::create_dir(&root)?;
        let result = (|| {
            let notebook = Notebook::fixture(root.clone());
            let (a, b, question_page, answer_page) = (
                Uuid::new_v4(),
                Uuid::new_v4(),
                Uuid::new_v4(),
                Uuid::new_v4(),
            );
            // Give B the same page ID to exercise the document boundary.
            for (document, visit) in [(a, "1:2"), (b, "1:3")] {
                fs::create_dir(root.join(document.to_string()))?;
                fs::write(
                    root.join(format!("{document}.metadata")),
                    br#"{"type":"DocumentType","lastOpenedPage":1}"#,
                )?;
                fs::write(
                    root.join(format!("{document}.content")),
                    serde_json::to_vec(&json!({
                        "fileType": "notebook", "orientation": "portrait", "zoomMode": "bestFit",
                        "cPages": {
                            "lastOpened": {"value": answer_page, "timestamp": visit},
                            "pages": [
                                {"id": question_page, "idx": {"value": "a"}, "template": {"value": "Blank"}},
                                {"id": answer_page, "idx": {"value": "b"}, "template": {"value": "Blank"}}
                            ]
                        }
                    }))?,
                )?;
            }
            let foreground = |document| {
                fs::write(
                    root.join("xochitl.conf"),
                    format!(
                        "[General]
LastOpen=@ByteArray({document})
"
                    ),
                )
            };
            foreground(a)?;
            let opened = notebook.saved_selection("17:2".into())?;
            let target = StockOutputTarget {
                notebook: &notebook,
                opened: &opened,
                baseline: None,
                inserted: true,
            };
            let path = notebook.scene_path(&opened)?;
            let metadata = fs::metadata(path.parent().context("fixture notebook absent")?)?;
            let mut output = StockWrite {
                keyboard: ReplyKeyboard::new(Keyboard::try_new(true, true)?.into()),
                scene: StockScene {
                    watch: SceneEvents::new(path.clone())?,
                    path: path.clone(),
                    scene_owner: (metadata.uid(), metadata.gid()),
                    before_paragraphs: 2,
                },
                cursor: StockCursor::Body,
                heading: None,
            };

            // This complete save also contains pen strokes. They may have
            // arrived after the write on the formerly blank conversation page.
            let answer = include_bytes!("../../../tests/fixtures/native-history/applied.rm");
            let expected = native_text::read(answer)?.text();
            foreground(b)?;
            let other = notebook.saved_selection(opened.session.clone())?;
            let other_path = notebook.scene_path(&other)?;
            fs::write(&other_path, answer)?;
            let mut original_guard =
                || opened.require_same_visit(&notebook.saved_selection(opened.session.clone())?);
            assert_eq!(
                output
                    .wait_for_text(
                        &target,
                        None,
                        &expected,
                        Instant::now(),
                        &mut original_guard
                    )
                    .unwrap_err()
                    .to_string(),
                "Stock Reader destination changed"
            );
            assert!(
                output
                    .wait_for_submitted_answer(
                        &target,
                        None,
                        &expected,
                        Instant::now(),
                        &mut || Ok(())
                    )
                    .is_err(),
                "only B saved"
            );

            fs::write(&path, answer)?;
            let (saved, saved_page) = output.wait_for_submitted_answer(
                &target,
                None,
                &expected,
                Instant::now() + SAVE_BUDGET,
                &mut || Ok(()),
            )?;
            assert_eq!((saved.document, saved.page), (a, answer_page));
            assert_eq!(saved.visit, opened.visit);
            assert_ne!(saved.visit, other.visit);
            assert_eq!(
                saved.evidence_procedure,
                crate::conversation::STOCK_SUBMITTED_READBACK
            );
            assert_eq!(saved.content_revision, Some(digest(answer)));
            assert_eq!(saved_page, native_text::read(answer)?);
            assert!(fs::read(&path)? == answer.as_slice());

            fs::write(&path, b"interrupted scene save")?;
            assert!(output
                .wait_for_submitted_answer(
                    &target,
                    None,
                    &expected,
                    Instant::now() + SAVE_BUDGET,
                    &mut || Ok(()),
                )
                .is_err());
            fs::write(&path, answer)?;
            fs::write(
                root.join(format!("{a}.metadata")),
                br#"{"type":"DocumentType","deleted":true,"lastOpenedPage":1}"#,
            )?;
            assert!(output
                .wait_for_submitted_answer(
                    &target,
                    None,
                    &expected,
                    Instant::now() + SAVE_BUDGET,
                    &mut || Ok(()),
                )
                .is_err());
            assert_eq!(notebook.saved_selection(opened.session.clone())?, other);
            assert!(fs::read(&other_path)? == answer.as_slice());
            Ok(())
        })();
        result.and(fs::remove_dir_all(root).map_err(Into::into))
    }

    #[cfg(feature = "stock-pdf-qualification")]
    #[test]
    fn stock_pdf_capture_sends_redirected_print_and_saved_ink_together() -> Result<()> {
        use serde_json::json;
        use std::fs;

        #[derive(Default)]
        struct Recognition(Vec<String>);
        impl LLMEngine for Recognition {
            fn add_text_content(&mut self, _: &str) {}
            fn add_image_content(&mut self, image: &str) {
                self.0.push(image.into());
            }
            fn clear_content(&mut self) {
                self.0.clear();
            }
            fn execute(&mut self) -> Result<String> {
                panic!("offline fixture only records recognition inputs");
            }
        }

        fn recognize(views: &[Vec<u8>]) -> Result<image::RgbaImage> {
            let payload = views
                .iter()
                .map(|part| STANDARD.encode(part))
                .collect::<Vec<_>>();
            let mut recognition = Recognition::default();
            stock_recognition_inputs(&mut recognition, &payload, None, None, None)?;
            assert_eq!(recognition.0, payload);
            let overview = recognition
                .0
                .first()
                .context("Recognition overview is absent")?;
            Ok(image::load_from_memory(&STANDARD.decode(overview)?)?.into_rgba8())
        }

        let pdf = include_bytes!("../../../tests/fixtures/stock-pdf/page-turn.pdf");
        let ink = include_bytes!("../../../tests/fixtures/notebook-ink/pens-small.rm");
        let document = Uuid::new_v4();
        let source = Uuid::new_v4();
        let neighbor = Uuid::new_v4();
        let root = std::env::temp_dir().join(format!("stock-pdf-reader-{document}"));
        fs::create_dir_all(root.join(document.to_string()))?;
        let result = (|| -> Result<()> {
            let notebook = Notebook::fixture(root.clone());
            let content_path = root.join(format!("{document}.content"));
            let metadata_path = root.join(format!("{document}.metadata"));
            let pdf_path = root.join(format!("{document}.pdf"));
            let scene_path = root.join(format!("{document}/{source}.rm"));
            fs::write(
                root.join("xochitl.conf"),
                format!("[General]\nLastOpen=@ByteArray({document})\n"),
            )?;
            fs::write(
                &metadata_path,
                br#"{"type":"DocumentType","lastOpenedPage":0}"#,
            )?;
            let mut content = json!({
                "fileType": "pdf", "orientation": "portrait", "zoomMode": "bestFit",
                "cPages": {
                    "original": {"value": 2},
                    "lastOpened": {"value": source, "timestamp": "1:2"},
                    "pages": [
                        {"id": source, "idx": {"value": "a"}, "redir": {"value": 1}},
                        {"id": neighbor, "idx": {"value": "b"}, "template": {"value": "Blank"}}
                    ]
                }
            });
            fs::write(&content_path, serde_json::to_vec(&content)?)?;
            fs::write(&pdf_path, pdf)?;
            fs::write(&scene_path, ink)?;
            let capture = notebook.read_saved_capture("17:2")?;
            assert_eq!(capture.selection.page(), source);
            assert_eq!(capture.selection.order(), [source, neighbor]);
            assert_eq!(
                capture
                    .selection
                    .pdf
                    .as_ref()
                    .and_then(|layout| layout.index),
                Some(1)
            );
            notebook.check_captured_pdf(&capture)?;

            // Changing the printed page underneath identical ink changes the note source.
            content["cPages"]["pages"][0]["redir"]["value"] = json!(0);
            fs::write(&content_path, serde_json::to_vec(&content)?)?;
            assert!(notebook.check_writer_source(&capture).is_err());
            content["cPages"]["pages"][0]["redir"]["value"] = json!(1);
            fs::write(&content_path, serde_json::to_vec(&content)?)?;
            fs::write(&scene_path, [])?;
            assert!(notebook.check_writer_source(&capture).is_err());
            fs::write(&scene_path, ink)?;
            notebook.check_writer_source(&capture)?;

            let (images, revision) = stock_source_images(
                &capture,
                Instant::now() + Duration::from_secs(10),
                &mut || Ok(()),
            )?;
            assert_eq!(revision, Some(capture.revision()?));
            let composite = image::load_from_memory(&images.png)?.into_rgba8();
            let ink_only =
                crate::retrieval::notebook::saved_render::render_saved_blank_page_rows(ink, 1872)?;
            assert_eq!(composite.dimensions(), (1404, 1872));
            assert_eq!(ink_only.get_pixel(1068, 1404).0, [255; 4]);
            assert_eq!(composite.get_pixel(1068, 1404).0, [0, 0, 0, 255]);
            assert!(
                composite.pixels().zip(ink_only.pixels()).enumerate().any(
                    |(i, (combined, ink))| {
                        let (x, y) = (i % 1404, i / 1404);
                        (510..900).contains(&x)
                            && (350..800).contains(&y)
                            && combined == ink
                            && ink[0] < 150
                    }
                ),
                "saved ink should survive in an unprinted region"
            );

            let overview = recognize(&images.views)?;
            assert_eq!(overview.get_pixel(584, 768).0, [0, 0, 0, 255]);
            assert_eq!(fs::read(&pdf_path)?, pdf);
            assert_eq!(fs::read(&scene_path)?, ink);

            // Apply the same uniform change of units to page 2 and its drawing.
            // Hayro's convenience sizing would truncate this case to 1871 rows.
            let mut larger = lopdf::Document::load_mem(pdf)?;
            let page_id = larger.get_pages()[&2];
            let page = larger.get_object_mut(page_id)?.as_dict_mut()?;
            page.set(
                "MediaBox",
                vec![0.into(), 0.into(), 555.75_f32.into(), 741.into()],
            );
            let mut operators = b"q 1.1875 0 0 1.1875 0 0 cm\n".to_vec();
            operators.extend(larger.get_page_content(page_id));
            operators.extend(b"\nQ");
            larger.change_page_content(page_id, operators)?;
            let mut larger_pdf = Vec::new();
            larger.save_to(&mut larger_pdf)?;
            fs::write(&pdf_path, &larger_pdf)?;

            let larger_capture = notebook.read_saved_capture("17:2")?;
            let (larger_images, _) = stock_source_images(
                &larger_capture,
                Instant::now() + Duration::from_secs(10),
                &mut || Ok(()),
            )?;
            let larger_overview = recognize(&larger_images.views)?;
            assert_eq!(larger_overview.dimensions(), overview.dimensions());
            let ink_overview = Screenshot::rgba_overview(&ink_only);
            for (x, y, width, height, label) in [
                (500, 680, 180, 180, "printed square"),
                (280, 192, 213, 246, "saved ink"),
            ] {
                let landmark = |image: &image::RgbaImage| {
                    image::imageops::crop_imm(image, x, y, width, height).to_image()
                };
                let original = landmark(&overview);
                assert!(
                    original.pixels().any(|pixel| pixel[0] < 150),
                    "missing {label}"
                );
                assert!(landmark(&larger_overview) == original, "{label} moved");
                if label == "saved ink" {
                    assert!(
                        original == landmark(&ink_overview),
                        "printed layer altered the saved-ink landmark"
                    );
                }
            }
            assert_eq!(fs::read(&pdf_path)?, larger_pdf);
            assert_eq!(fs::read(&scene_path)?, ink);

            let rejects_geometry = |mut invalid: lopdf::Document| -> Result<()> {
                let mut bytes = Vec::new();
                invalid.save_to(&mut bytes)?;
                fs::write(&pdf_path, bytes)?;
                let capture = notebook.read_saved_capture("17:2")?;
                assert_eq!(
                    stock_source_images(
                        &capture,
                        Instant::now() + Duration::from_secs(10),
                        &mut || Ok(()),
                    )
                    .err()
                    .context("unsupported PDF geometry accepted")?
                    .to_string(),
                    "Unsupported stock PDF page geometry"
                );
                Ok(())
            };
            larger.get_object_mut(page_id)?.as_dict_mut()?.set(
                "MediaBox",
                vec![0.into(), 0.into(), 555.75_f32.into(), 740.into()],
            );
            rejects_geometry(larger)?;

            let mut rotated = lopdf::Document::load_mem(pdf)?;
            let page_id = rotated.get_pages()[&2];
            rotated
                .get_object_mut(page_id)?
                .as_dict_mut()?
                .set("Rotate", 90);
            rejects_geometry(rotated)?;

            content["zoomMode"] = json!("customFit");
            fs::write(&content_path, serde_json::to_vec(&content)?)?;
            assert!(notebook.read_saved_capture("17:2").is_err());
            content["zoomMode"] = json!("bestFit");
            content["cPages"]["pages"][1]["redir"] = json!({"value": 1});
            fs::write(&content_path, serde_json::to_vec(&content)?)?;
            assert!(notebook.read_saved_capture("17:2").is_err());
            fs::write(&pdf_path, b"changed")?;
            assert!(notebook.check_captured_pdf(&capture).is_err());
            Ok(())
        })();
        result.and(fs::remove_dir_all(root).map_err(Into::into))
    }

    #[test]
    fn stock_recognition_requires_one_admitted_submission() {
        use crate::llm::{ModelHandoff, ProviderRefused};
        use std::cell::Cell;

        struct Recognition<'a> {
            state: &'a Cell<u8>,
            start: bool,
            refuse: bool,
        }

        impl LLMEngine for Recognition<'_> {
            fn add_text_content(&mut self, _: &str) {}
            fn add_image_content(&mut self, _: &str) {}
            fn clear_content(&mut self) {}
            fn execute(&mut self) -> Result<String> {
                panic!("recognition must use the owned request handoff");
            }
            fn execute_with_deadline(
                &mut self,
                progress: &mut dyn FnMut() -> Result<()>,
                handoff: &mut ModelHandoff<'_>,
                _: Instant,
            ) -> Result<String> {
                progress()?;
                handoff(&mut || {
                    ensure!(self.start, "worker was not started");
                    assert_eq!(self.state.replace(1), 0);
                    Ok(())
                })?;
                assert_eq!(self.state.get(), 1, "request submitted once");
                if self.refuse {
                    return Err(ProviderRefused.into());
                }
                Ok("recognized".into())
            }
        }

        for (start, refuse) in [(true, false), (true, true), (false, false)] {
            let state = Cell::new(0);
            let result = execute_stock_recognition(
                &mut Recognition {
                    state: &state,
                    start,
                    refuse,
                },
                Instant::now() + SAVE_BUDGET,
                || Ok(()),
            );
            assert_eq!(state.get(), u8::from(start));
            match (start, refuse) {
                (true, false) => assert_eq!(result.unwrap(), "recognized"),
                (true, true) => assert!(result.unwrap_err().is::<ProviderRefused>()),
                (false, _) => assert!(result.is_err()),
            }
        }
    }

    #[test]
    fn admitted_ink_render_failure_reports_on_new_and_reused_conversations() -> Result<()> {
        use crate::device::stock_reader::CapturedSource;
        use remarkable_open_sdk::{native_adapter::ReaderFacts, PageKey, Uuid as PageUuid};
        use remarkable_rm::Pen;

        let page = PageKey {
            document: PageUuid::parse(&Uuid::new_v4().to_string()).unwrap(),
            page: PageUuid::parse(&Uuid::new_v4().to_string()).unwrap(),
        };
        let mut scene =
            include_bytes!("../../../tests/fixtures/notebook-ink/pens-small.rm").to_vec();
        // Keep the published RM2 scene and change only the tagged pen value
        // of its first fineliner stroke to the unapplied eraser tool.
        let pen = [0x03, 0x14, Pen::FinelinerV2 as u8, 0, 0, 0, 0x24];
        let start = scene
            .windows(pen.len())
            .position(|part| part == pen)
            .context("fineliner missing from published scene")?
            + 2;
        scene[start..start + 4].copy_from_slice(&(Pen::Eraser as u32).to_le_bytes());
        assert!(native_text::recognizes_ink_only(&scene)?);
        let source = CapturedSource {
            selection: Selection {
                facts: ReaderFacts::new(page, vec![page.page])
                    .map_err(|error| anyhow::anyhow!("{error:?}"))?,
                session: "test".into(),
                visit: "visit".into(),
                template: "Blank".into(),
                pdf: None,
            },
            scene,
            pdf: None,
            default_text_layout: true,
        };
        let notebook = Notebook::fixture(PathBuf::new());
        let old_text = stock_page_text(true, "Q: Previous question\nA: Saved answer\n");
        let history = staged_question_scene(&old_text);
        let unrelated = staged_question_scene("My personal notes");
        for (inserted, baseline, expected) in [
            (true, None, true),
            (false, Some(history.as_slice()), true),
            (false, Some(unrelated.as_slice()), false),
            (true, Some(history.as_slice()), false),
            (false, None, false),
        ] {
            let target = StockOutputTarget {
                notebook: &notebook,
                opened: &source.selection,
                baseline,
                inserted,
            };
            assert_eq!(
                target.accepts_first_heading(None),
                inserted && baseline.is_none()
            );
            assert_eq!(
                target.accepts_first_heading(Some(&revision(None))),
                baseline.is_none()
            );
            if !inserted && baseline.is_none() {
                assert!(source_failure_message(&target, true).is_ok());
            }
            let mut shown = None;
            let result = stock_source_images(
                &source,
                Instant::now() + Duration::from_secs(5),
                &mut || Ok(()),
            );
            let error = report_stock_source_failure(result, || {
                shown = Some(source_failure_message(&target, false)?);
                Ok(())
            })
            .unwrap_err();
            assert_eq!(
                error.to_string(),
                "saved scene contains an unapplied eraser"
            );
            assert_eq!(
                shown,
                expected.then_some("This request could not be completed.")
            );
        }
        report_stock_source_failure(Ok(()), || panic!("successful render showed feedback"))
    }

    #[test]
    fn stock_reader_model_overview_includes_saved_ink_and_typed_text() -> Result<()> {
        use crate::device::stock_reader::CapturedSource;
        use std::fs;

        use crate::retrieval::notebook::saved_render::tests::stock_text_scene;
        let ink = include_bytes!("../../../tests/fixtures/notebook-ink/pens-small.rm");
        let mixed = stock_text_scene(true);
        let text_only = stock_text_scene(false);
        let document = Uuid::new_v4();
        let page = Uuid::new_v4();
        let root = std::env::temp_dir().join(format!("stock-mixed-reader-{document}"));
        fs::create_dir_all(root.join(document.to_string()))?;
        let result = (|| -> Result<()> {
            let notebook = Notebook::fixture(root.clone());
            let metadata = root.join(format!("{document}.metadata"));
            let content = root.join(format!("{document}.content"));
            let scene_path = root.join(format!("{document}/{page}.rm"));
            fs::write(
                root.join("xochitl.conf"),
                format!("[General]\nLastOpen=@ByteArray({document})\n"),
            )?;
            fs::write(&metadata, br#"{"type":"DocumentType","lastOpenedPage":0}"#)?;
            let mut layout = serde_json::json!({
                "fileType": "notebook", "orientation": "portrait", "zoomMode": "bestFit",
                "cPages": {
                    "lastOpened": {"value": page, "timestamp": "1:2"},
                    "pages": [{"id": page, "idx": {"value": "a"}, "template": {"value": "Blank"}}]
                }
            });
            fs::write(&content, serde_json::to_vec(&layout)?)?;
            let capture = |scene: &[u8]| -> Result<CapturedSource> {
                fs::write(&scene_path, scene)?;
                notebook.read_saved_capture("17:2")
            };
            let render = |captured: &CapturedSource| {
                stock_source_images(
                    captured,
                    Instant::now() + Duration::from_secs(5),
                    &mut || Ok(()),
                )
            };
            let (composite, _) = render(&capture(&mixed)?)?;
            let (without_text, _) = render(&capture(ink)?)?;
            let (without_ink, _) = render(&capture(&text_only)?)?;
            let overview = &composite.views[0];
            assert_ne!(
                overview, &without_text.views[0],
                "typed text reaches the model"
            );
            assert_ne!(
                overview, &without_ink.views[0],
                "saved ink reaches the model"
            );

            layout["textScale"] = serde_json::json!(1.5);
            fs::write(&content, serde_json::to_vec(&layout)?)?;
            let unsupported = capture(&mixed)?;
            assert!(render(&unsupported)
                .unwrap_err()
                .to_string()
                .contains("stock document text settings"));
            layout.as_object_mut().unwrap().remove("textScale");
            fs::write(&content, serde_json::to_vec(&layout)?)?;
            let historical = include_bytes!("../../../tests/fixtures/native-history/ink-before.rm");
            let mut shown = 0;
            let failure = report_stock_source_failure(render(&capture(historical)?), || {
                shown += 1;
                Ok(())
            });
            assert!(failure.unwrap_err().to_string().contains("portrait page"));
            assert_eq!(shown, 1);
            Ok(())
        })();
        result.and(fs::remove_dir_all(root).map_err(Into::into))
    }

    #[test]
    fn blank_preset_can_retry_after_keyboard_setup_refuses_before_insertion() -> Result<()> {
        use std::cell::Cell;
        let appends = Cell::new(0);
        let fresh_input = || RequestInput::scripted(Vec::new());
        let append = |_| {
            appends.set(appends.get() + 1);
            Ok(())
        };
        let rejected = open_blank_with_output(
            true,
            fresh_input(),
            |_| -> Result<()> { anyhow::bail!("virtual keyboard unavailable") },
            append,
        );
        assert!(
            matches!(rejected, Err(error) if error.to_string() == "virtual keyboard unavailable")
        );
        assert_eq!(appends.get(), 0);
        let (_, keyboard) = open_blank_with_output(true, fresh_input(), |_| Ok(true), append)?;
        assert_eq!(keyboard, Some(true));
        assert_eq!(appends.get(), 1);

        let (_, keyboard) = open_blank_with_output(
            false,
            fresh_input(),
            |_| -> Result<()> { anyhow::bail!("existing conversation requested a keyboard") },
            |_| Ok(()),
        )?;
        assert_eq!(keyboard, None);
        Ok(())
    }

    #[test]
    fn stock_blank_opening_binds_an_empty_conversation_and_leaves_existing_turns() -> Result<()> {
        use crate::storage::{Store, StorePaths};
        use remarkable_open_sdk::{native_adapter::ReaderFacts, PageKey, Uuid as PageUuid};
        use std::sync::Arc;

        let receipt: BindingReceipt =
            serde_json::from_slice(include_bytes!("../../../tests/fixtures/binding-v1.json"))?;
        let source = SourceObservation {
            content_revision: None,
            ..receipt.source
        };
        let page =
            |id: Uuid| PageUuid::parse(&id.to_string()).context("invalid stock fixture page");
        let selection = Selection {
            facts: ReaderFacts::new(
                PageKey {
                    document: page(source.document)?,
                    page: page(receipt.observed_page)?,
                },
                receipt
                    .observed_order
                    .iter()
                    .copied()
                    .map(page)
                    .collect::<Result<Vec<_>>>()?,
            )
            .map_err(|error| anyhow::anyhow!("fixture blank destination: {error:?}"))?,
            session: "stock-blank-session".into(),
            visit: "stock-blank-visit".into(),
            template: "Blank".into(),
            pdf: None,
        };
        let path = std::env::temp_dir().join(format!("stock-blank-start-{}", Uuid::new_v4()));
        let result = (|| {
            let open = || {
                Store::open(StorePaths {
                    data: path.join("data"),
                    cache: path.join("cache"),
                    credentials: path.join("credentials"),
                })
            };
            let ledger = Ledger::new(Arc::new(open()?));
            require_unbound_stock_source(ledger.store(), &selection)?;
            let on_source = |order: &[Uuid]| -> Result<Selection> {
                Ok(Selection {
                    facts: ReaderFacts::new(
                        PageKey {
                            document: page(source.document)?,
                            page: page(source.page)?,
                        },
                        order
                            .iter()
                            .copied()
                            .map(page)
                            .collect::<Result<Vec<_>>>()?,
                    )
                    .map_err(|error| anyhow::anyhow!("fixture source order: {error:?}"))?,
                    ..selection.clone()
                })
            };
            // The ordinary page on the right must not skip keyboard preparation.
            let original = on_source(&receipt.expected_order)?;
            assert!(stock_adjacent_binding(&ledger, &original)?.is_none());
            // The observed neighbor was absent from this stale pre-insertion order.
            let stale = bind_stock_opening(
                &ledger,
                (receipt.conversation, receipt.operation),
                &selection,
                vec![source.page],
                &source,
                None,
            );
            assert_eq!(
                stale.unwrap_err().to_string(),
                "acquisition receipt order mismatch"
            );
            assert!(ledger
                .store()
                .value(Namespace::Conversation, receipt.conversation)?
                .is_none());
            let inserted = bind_stock_opening(
                &ledger,
                (receipt.conversation, receipt.operation),
                &selection,
                receipt.expected_order,
                &source,
                None,
            )?;
            assert!(require_unbound_stock_source(ledger.store(), &selection).is_err());
            let lookup = || stock_binding(&ledger, selection.document(), selection.page());
            let binding = lookup()?.context("blank binding was not saved")?;
            assert_eq!(inserted.binding_revision, binding.binding_revision());
            assert_eq!(inserted.operation, receipt.operation);
            assert_eq!(
                stock_adjacent_binding(&ledger, &on_source(&receipt.observed_order)?)?,
                Some(binding.clone())
            );
            assert_eq!(binding.receipt().observed_order, receipt.observed_order);
            assert_eq!(binding.receipt().source.content_revision, None);
            let first_root = ledger
                .store()
                .value(Namespace::Conversation, receipt.conversation)?
                .context("blank conversation missing")?;
            assert!(first_root.parents.is_empty());
            assert_eq!(first_root.revision_id, binding.root_revision());
            assert!(ledger
                .inspect(receipt.conversation, false)?
                .iter()
                .all(|record| !matches!(record, Record::Turn(_))));
            assert_eq!(
                unified_stock_reader_text(true, ResidentOutputText::Plain(""), |_| true),
                format!("{}\n\n", crate::conversation_layout::CONVERSATION_TITLE),
            );
            let title = format!("{}\n\n", crate::conversation_layout::CONVERSATION_TITLE);
            let original = staged_question_scene(&title);
            let initial = typed::stock_observation(&selection, digest(&original))?;
            let page = native_text::read(&original)?;
            let baseline = || {
                Some(StockTypedBaseline {
                    observation: initial.clone(),
                    binding_revision: binding.binding_revision(),
                    root_revision: Some(binding.root_revision()),
                    writer_display: None,
                    retained_draft: None,
                    shared_history: None,
                    page: page.clone(),
                })
            };
            let mut active = baseline();
            let draft = "  Existing question  ";
            let with_draft = |input: &str| {
                staged_question_scene(&title.replacen("\n\n", &format!("\n{input}\n"), 1))
            };
            let edited = with_draft(draft);
            let expected = typed::stock_observation(&selection, digest(&edited))?;
            let operation = Uuid::new_v4();
            let read_edit = || Ok((selection.clone(), edited.clone()));
            let reject_clear = |_: &SourceObservation| -> Result<()> { panic!("unexpected clear") };
            assert!(StockTypedBaseline::submit(
                &mut active,
                &ledger,
                operation,
                &initial,
                read_edit,
                reject_clear,
            )
            .is_err());
            let mut scenes = [edited.clone(), original.clone()].into_iter();
            let (submitted, cleared, scene) = StockTypedBaseline::submit(
                &mut active,
                &ledger,
                operation,
                &expected,
                || Ok((selection.clone(), scenes.next().unwrap())),
                |current| {
                    assert_eq!(current, &expected);
                    assert!(ledger.inspect(receipt.conversation, false)?.iter().any(
                        |record| matches!(record, Record::Turn(user) if user.text.as_deref() == Some(draft))
                    ));
                    Ok(())
                },
            )?;
            assert_eq!(cleared, initial);
            assert_eq!(scene, original);
            assert!(active.is_none());
            active = baseline();
            // A newer turn must invalidate the live baseline even if the editor
            // is still in the same visit and assigns a fresh operation.
            assert!(StockTypedBaseline::submit(
                &mut active,
                &ledger,
                Uuid::new_v4(),
                &expected,
                read_edit,
                reject_clear,
            )
            .is_err());
            let mut next = baseline().context("blank page unavailable")?;
            next.root_revision = Some(lookup()?.context("blank binding missing")?.root_revision());
            active = next.remember(&ledger);
            assert!(active.is_some());
            assert!(StockTypedBaseline::submit(
                &mut active,
                &ledger,
                operation,
                &expected,
                read_edit,
                reject_clear,
            )
            .is_err());
            submitted.check_current(&ledger)?;
            let question = submitted.turn();
            let reopened = lookup()?.context("existing binding missing")?;
            assert_eq!(reopened.binding_revision(), binding.binding_revision());
            // Whole-notebook Writer must exclude only this Buddy page from the three pages.
            assert_eq!(
                ledger.notebook_page_associations(
                    source.document,
                    &receipt.observed_order,
                    || Ok(())
                )?,
                [reopened]
            );
            assert!(ledger.inspect(receipt.conversation, false)?.iter().any(
                |record| matches!(record, Record::Turn(previous) if previous.id == question.id && previous.text == question.text)
            ));
            // Even an editor acknowledgement is insufficient if the text remains.
            let second = with_draft("Another question");
            let expected = typed::stock_observation(&selection, digest(&second))?;
            let read_edit = || Ok((selection.clone(), second.clone()));
            let failed = StockTypedBaseline::submit(
                &mut active,
                &ledger,
                Uuid::new_v4(),
                &expected,
                read_edit,
                |_| Ok(()),
            );
            assert_eq!(
                failed
                    .err()
                    .context("unchanged scene accepted")?
                    .to_string(),
                "Typed turn saved but draft clearing unconfirmed"
            );
            assert!(active.is_none());
            drop(ledger);
            let restarted = Ledger::new(Arc::new(open()?));
            // A new operation ID must not send that still-visible edit again.
            assert!(StockTypedBaseline::submit(
                &mut None,
                &restarted,
                Uuid::new_v4(),
                &expected,
                read_edit,
                reject_clear,
            )
            .is_err());
            assert_eq!(restarted.inspect(receipt.conversation, false)?.iter().filter(
                |record| matches!(record, Record::Turn(turn) if turn.text.as_deref() == Some("Another question"))
            ).count(), 1);
            Ok(())
        })();
        std::fs::remove_dir_all(path)?;
        result
    }

    #[test]
    fn stock_answer_tail_uses_the_saved_answer_notice_only_for_keyboard_refusal() {
        assert_eq!(stock_question_notice(true, "What is 24 / 6?"), None);
        let longest = "a".repeat(KEYBOARD_MAX_CHARACTERS - "Q: \n".len());
        assert_eq!(stock_question_notice(false, &longest), None);
        for rejected in [longest.as_str(), "24 ÷ 6?", "2 × 3?"] {
            let feedback = stock_question_notice(true, rejected).unwrap();
            assert_eq!(
                feedback,
                format!(
                    "A: {}\n",
                    crate::conversation_feedback::SAVED_ANSWER_UNDISPLAYABLE
                )
            );
            assert!(Keyboard::rm2_maps_text(&stock_page_text(true, &feedback)));
        }
        let notice =
            format_answer_after_question(crate::conversation_feedback::SAVED_ANSWER_UNDISPLAYABLE);
        let fits = "a".repeat(507);
        let supported = |text: &str| text.is_ascii();
        assert_eq!(
            stock_answer_tail(&fits, supported),
            (format_answer_after_question(&fits), false)
        );
        for rejected in ["a".repeat(508), "2 × 3 = 6".into()] {
            assert_eq!(
                stock_answer_tail(&rejected, supported),
                (notice.clone(), true)
            );
        }
    }

    #[test]
    fn stock_reader_counts_only_the_saved_heading_and_its_two_breaks() -> Result<()> {
        let paragraph = |text: &str, style| native_text::Paragraph {
            style,
            characters: text
                .chars()
                .map(|value| native_text::Character {
                    value,
                    bold: style != 0,
                    italic: false,
                })
                .collect(),
        };
        let heading = crate::conversation_layout::CONVERSATION_TITLE;
        let mut previous = native_text::NativeText {
            paragraphs: vec![
                paragraph(heading, 1),
                paragraph("", 0),
                paragraph("Q: edited older question", 0),
                paragraph("A: retained answer", 1),
            ],
            root_layout: vec![],
            scene_records: vec![],
        };
        let steps = history_heading_steps(&previous)?;
        let text = previous.text();
        let boundary = text
            .char_indices()
            .nth(steps)
            .context("missing first history character")?
            .0;
        assert_eq!(
            text.split_at(boundary),
            (
                format!("{heading}\n\n").as_str(),
                "Q: edited older question\nA: retained answer"
            )
        );
        previous.paragraphs[1] = paragraph("changed separator", 0);
        assert!(history_heading_steps(&previous).is_err());
        Ok(())
    }
    use crate::storage::{Store, StorePaths};
    use std::sync::Arc;

    #[test]
    fn stock_reader_formats_the_recognized_target_before_the_exact_question() -> Result<()> {
        use crate::llm::openai::OpenAI;

        // A combined-mode response came back with just the Reader fields.
        let metadata = serde_json::json!({
            "status":"complete","question":"What is the answer to this?",
            "question_box":[12,44,140,46],"handwritten_question_mark":"present",
            "selection_center":[360,210],"request_web":{"version":1,"intent":"no-restriction"},
            "target":{"subject":"24 / 6","understanding":{"status":"interpreted"},
                "geometry":{"components":[[[300000,100000],[600000,100000],[600000,300000],[300000,300000]]]}}
        });
        let bare = metadata.to_string();
        let labeled = serde_json::json!({"intent":"reader","reading":metadata}).to_string();
        let marked = parse_stock_reader_metadata(&bare)?;
        assert!(super::super::source_recognition::parse_source_submission(&bare, false).is_err());
        for reply in [&bare, &labeled] {
            let submission::Routed::Reader(decoded) = submission::parse(reply)? else {
                anyhow::bail!("a complete reading selected Writer");
            };
            assert_eq!(decoded, marked);
        }
        for (field, value) in [
            ("intent", serde_json::json!("writer-export-current-page")),
            ("request", serde_json::json!("Save this note")),
            ("guidance", serde_json::json!({"text":"Keep equations."})),
            ("answer", serde_json::json!("4")),
            ("separate_note", serde_json::json!(true)),
        ] {
            let mut mixed = metadata.clone();
            mixed[field] = value;
            assert!(submission::parse(&mixed.to_string()).is_err(), "{field}");
        }
        let mut incomplete = metadata.clone();
        incomplete.as_object_mut().unwrap().remove("request_web");
        assert!(submission::parse(&incomplete.to_string()).is_err());
        assert!(submission::parse(&bare.replacen('{', r#"{"status":"complete","#, 1)).is_err());
        let unmarked = marked.replace("HANDWRITTEN_QUESTION_MARK: present\n", "");
        let response = unmarked.as_str();
        let (BoundAnalysis::Answer { reading, .. }, Some(Intent::NoRestriction)) =
            stock_interpretation::<OpenAI>(response)?
        else {
            anyhow::bail!("expected an interpreted question with a selection");
        };
        assert_eq!(reading.question, "What is the answer to this?");
        let invalid_box = marked.replace("12,44,140,46", "750,44,140,46");
        let unclear_mark = marked.replace("MARK: present", "MARK: unclear");
        for (input, region) in [
            (response, None),
            (marked.as_str(), Some([12, 44, 140, 46])),
            (invalid_box.as_str(), None),
            (unclear_mark.as_str(), None),
        ] {
            let (interpretation, intent) = stock_interpretation::<OpenAI>(input)?;
            assert_eq!(interpretation.marked_region(), region);
            assert_eq!(intent, Some(Intent::NoRestriction));
            assert_eq!(
                admit_stock_reader(interpretation, true)?.question,
                reading.question
            );
        }
        let opted_out = response
            .replace(
                "QUESTION: What is the answer to this?",
                "QUESTION: What is the answer to this? Don't use the internet.",
            )
            .replace(
                r#""intent":"no-restriction""#,
                r#""intent":"no-internet","quote":"Don't use the internet.""#,
            );
        assert!(matches!(
            stock_interpretation::<OpenAI>(&opted_out)?,
            (BoundAnalysis::Answer { .. }, Some(Intent::NoInternet))
        ));
        let prefix = unified_stock_reader_text(
            true,
            ResidentOutputText::ReaderQuestion {
                question: &reading.question,
                about: reading.resident_about(true),
            },
            |_| true,
        );
        assert_eq!(
            prefix,
            "ReMarkableBuddies\n\nAbout: 24 / 6\nQ: What is the answer to this?\n"
        );
        let visible = unified_stock_reader_text(
            true,
            ResidentOutputText::Reader {
                question: &reading.question,
                answer: "4",
                center: reading.selection.center,
                about: reading.resident_about(true),
            },
            |_| true,
        );
        assert_eq!(visible, prefix + &format_answer_after_question("4"));
        assert_eq!(
            Workflow::with_source_description("4".into(), reading.about.as_deref()),
            "About: 24 / 6\n4"
        );

        let missing = response
            .lines()
            .filter(|line| !line.starts_with("TARGET_JSON:"))
            .collect::<Vec<_>>()
            .join("\n");
        let (reading, _) = stock_recognition::<OpenAI>(&missing)?;
        assert_eq!(
            reading.about.as_deref(),
            Some("About: Uncertain - Selected source could not be localized")
        );
        assert_eq!(reading.question, "What is the answer to this?");
        Ok(())
    }

    // One RMv6 text root sourced from the ordinary staged-question formatter.
    pub(in crate::workflow) fn staged_question_scene(text: &str) -> Vec<u8> {
        fn field(tag: u8, payload: &[u8]) -> Vec<u8> {
            let mut bytes = vec![tag];
            bytes.extend_from_slice(&(payload.len() as u32).to_le_bytes());
            bytes.extend_from_slice(payload);
            bytes
        }
        // RMv6 prefixes UTF-8 text with a variable-length byte count.
        let mut length = text.len();
        let mut string = Vec::new();
        while length >= 128 {
            string.push((length as u8 & 0x7f) | 0x80);
            length >>= 7;
        }
        string.extend([length as u8, 1]);
        string.extend_from_slice(text.as_bytes());
        let mut item = vec![0x2f, 1, 1, 0x3f, 0, 0, 0x4f, 0, 0, 0x54, 0, 0, 0, 0];
        item.extend(field(0x6c, &string));
        let mut sequence = vec![1];
        sequence.extend(field(0x0c, &item));
        let mut body = field(0x1c, &field(0x1c, &sequence));
        body.extend(field(0x2c, &field(0x1c, &[0])));
        let mut root = vec![0x1f, 0, 0];
        root.extend(field(0x2c, &body));
        root.extend(field(0x3c, &[0; 16]));
        root.push(0x44);
        root.extend(1.0_f32.to_le_bytes());
        let mut scene = b"reMarkable .lines file, version=6          ".to_vec();
        scene.extend_from_slice(&(root.len() as u32).to_le_bytes());
        scene.extend([0, 1, 1, 7]);
        scene.extend(root);
        scene
    }

    #[test]
    fn leaving_before_stock_answer_input_keeps_one_presentable_reply_on_reopen() -> Result<()> {
        let mut png = std::io::Cursor::new(Vec::new());
        image::DynamicImage::new_luma8(1404, 1872).write_to(&mut png, image::ImageFormat::Png)?;
        for (question_saved, answer_pending, answer) in [
            (true, false, "4"),
            (true, false, "24 ÷ 6 = 4"),
            (false, false, "4"),
            (true, true, "4"),
        ] {
            stock_deferral_after_departure(question_saved, answer_pending, answer, png.get_ref())?;
        }
        Ok(())
    }

    fn stock_deferral_after_departure(
        question_saved: bool,
        answer_pending: bool,
        generated: &str,
        png: &[u8],
    ) -> Result<()> {
        use serde_json::json;
        use std::{fs, os::unix::fs::MetadataExt as _};

        let path = std::env::temp_dir().join(format!("stock-answer-deferred-{}", Uuid::new_v4()));
        let open = || -> Result<Ledger> {
            Ok(Ledger::new(Arc::new(Store::open(StorePaths {
                data: path.join("data"),
                cache: path.join("cache"),
                credentials: path.join("credentials"),
            })?)))
        };
        let run = (|| {
            let mut receipt: BindingReceipt =
                serde_json::from_slice(include_bytes!("../../../tests/fixtures/binding-v1.json"))?;
            receipt.evidence_origin = PROCEDURE.into();
            receipt.source.capability_revision = PROCEDURE.into();
            receipt.source.evidence_procedure = PROCEDURE.into();
            receipt.source.content_revision = Some(digest(b"original handwriting"));
            receipt.source.order_revision =
                Some(digest(&serde_json::to_vec(&receipt.expected_order)?));
            let (conversation, document, page) = (
                receipt.conversation,
                receipt.observed_document,
                receipt.observed_page,
            );
            let ledger = open()?;
            ledger.create(conversation, Uuid::new_v4(), 1)?;
            let root = || ledger.expected(Namespace::Conversation, conversation);
            ledger.bind(
                receipt.operation,
                root()?,
                ExpectedHeads::default(),
                receipt,
            )?;
            let binding =
                stock_binding(&ledger, document, page)?.context("fixture binding missing")?;
            let exchange = Uuid::new_v4();
            let append = |role, outcome, text: &str| -> Result<Turn> {
                let mut turn = turn(conversation, exchange, role, outcome, Some(text.into()))?;
                let id = turn.id;
                let mut images = Vec::new();
                if turn.role == Role::User {
                    let media = Media {
                        sha256: digest(png),
                        bytes: png.len() as u64,
                        media_type: "image/png".into(),
                    };
                    ledger.stage_image(&media, png)?;
                    let source_id = Uuid::new_v4();
                    turn.sources.push(source_id);
                    images.push(stock_reader_capture(
                        &turn,
                        source_id,
                        media,
                        binding.receipt().source.clone(),
                    ));
                }
                ledger.append(Uuid::new_v4(), root()?, turn, images)?;
                let record = ledger
                    .store()
                    .value(Namespace::Conversation, id)?
                    .context("fixture turn missing")?;
                let Record::Turn(stored) = Ledger::decode(&record)? else {
                    anyhow::bail!("fixture turn changed")
                };
                Ok(stored)
            };
            let prompt = "What is the answer to this?";
            let about = "About: 24 / 6";
            let question = append(Role::User, Outcome::Interpreted, prompt)?;
            let question_revision = ledger
                .store()
                .value(Namespace::Conversation, question.id)?
                .context("interpreted question revision absent")?
                .revision_id;
            let prefix = unified_stock_reader_text(
                true,
                ResidentOutputText::ReaderQuestion {
                    question: prompt,
                    about: Some(crate::workflow::resident_output::ReaderAbout::PreparedLine(
                        about,
                    )),
                },
                str::is_ascii,
            );
            let scene = staged_question_scene(&prefix);
            assert_eq!(native_text::read(&scene)?.text(), prefix);

            let other_document = Uuid::new_v4();
            let order = &binding.receipt().observed_order;
            let index = order.iter().position(|id| *id == page).unwrap();
            for (document, visit) in [(document, "1:2"), (other_document, "1:3")] {
                fs::create_dir(path.join(document.to_string()))?;
                let pages = order.iter().enumerate().map(|(index, id)| json!({
                    "id": id, "idx": {"value": index.to_string()}, "template": {"value": "Blank"}
                })).collect::<Vec<_>>();
                fs::write(
                    path.join(format!("{document}.metadata")),
                    serde_json::to_vec(&json!({"type":"DocumentType","lastOpenedPage":index}))?,
                )?;
                fs::write(
                    path.join(format!("{document}.content")),
                    serde_json::to_vec(&json!({
                        "fileType": "notebook", "orientation": "portrait", "zoomMode": "bestFit",
                        "cPages": {"lastOpened": {"value": page, "timestamp": visit}, "pages": pages}
                    }))?,
                )?;
            }
            let foreground = |document| {
                fs::write(
                    path.join("xochitl.conf"),
                    format!("[General]\nLastOpen=@ByteArray({document})\n"),
                )
            };
            foreground(document)?;
            let notebook = Notebook::fixture(path.clone());
            let opened = notebook.saved_selection("17:2".into())?;
            let scene_path = notebook.scene_path(&opened)?;
            let metadata = fs::metadata(scene_path.parent().context("notebook absent")?)?;
            let target = StockOutputTarget {
                notebook: &notebook,
                opened: &opened,
                baseline: None,
                inserted: true,
            };
            let watch = |path: PathBuf, before_paragraphs| -> Result<StockScene> {
                Ok(StockScene {
                    watch: SceneEvents::new(path.clone())?,
                    path,
                    scene_owner: (metadata.uid(), metadata.gid()),
                    before_paragraphs,
                })
            };
            let mut output = StockWrite {
                keyboard: ReplyKeyboard::new(Keyboard::try_new(true, true)?.into()),
                scene: watch(scene_path.clone(), 2)?,
                cursor: StockCursor::Body,
                heading: None,
            };
            if question_saved {
                fs::write(&scene_path, &scene)?;
            }
            foreground(other_document)?;
            let other = notebook.saved_selection(opened.session.clone())?;
            let other_path = notebook.scene_path(&other)?;
            // A matching prefix on B cannot supply A's evidence.
            fs::write(&other_path, &scene)?;

            let stored = Workflow::with_source_description(generated.into(), Some(about));
            let answer = append(Role::Assistant, Outcome::Generated, &stored)?;
            if answer_pending {
                let mut pending = answer.clone();
                pending.outcome = Outcome::ReconcileRequired;
                ledger.record_resident_output_pending(
                    Uuid::new_v4(),
                    root()?,
                    ledger.expected(Namespace::Conversation, answer.id)?,
                    pending,
                )?;
            }
            let prepared =
                opened.require_same_visit(&notebook.saved_selection(opened.session.clone())?);
            let error = if generated.is_ascii() {
                keep_unwritten_stock_answer(prepared, &ledger, &question, &binding, &answer, || {
                    output.observe_staged_question(&target, &prefix, &mut || Ok(()))
                })
                .unwrap_err()
            } else {
                // Leave after preparing the foreground notice, before its first key.
                let reply = ledger.deferred_reader_notice(
                    answer.clone(),
                    &question,
                    &binding,
                    &digest(&scene),
                )?;
                let Err(error) = ledger.write_reader_return(reply, true, |_| prepared) else {
                    anyhow::bail!("A notice was submitted to the other document");
                };
                error
            };
            if answer_pending {
                assert!(format!("{error:#}").contains("Reader draft changed before deferral"));
            } else {
                assert_eq!(error.to_string(), "Stock Reader destination changed");
            }
            assert_eq!(notebook.saved_selection(opened.session.clone())?, other);
            assert_eq!(fs::read(&other_path)?, scene);
            if question_saved {
                assert_eq!(fs::read(&scene_path)?, scene);
            } else {
                assert!(!scene_path.exists());
            }
            drop(ledger);

            let reopened = open()?;
            let records = reopened.inspect(conversation, false)?;
            let turns = records
                .iter()
                .filter_map(|record| match record {
                    Record::Turn(turn) => Some(turn),
                    _ => None,
                })
                .collect::<Vec<_>>();
            let [user, reply] = turns.as_slice() else {
                anyhow::bail!("expected one question and one answer after reopening")
            };
            assert_eq!(user.id, question.id);
            assert_eq!(
                (reply.id, reply.exchange, reply.text.as_deref()),
                (answer.id, exchange, Some(stored.as_str()))
            );
            let outcome = if answer_pending {
                Outcome::ReconcileRequired
            } else {
                Outcome::AwaitingPage {
                    document,
                    page,
                    prewrite: question_saved.then(|| {
                        Box::new(crate::conversation::ReaderPrewrite {
                            binding_revision: binding.binding_revision(),
                            question: question.id,
                            question_revision,
                            scene_sha256: digest(&scene),
                        })
                    }),
                }
            };
            assert_eq!(reply.outcome, outcome);
            let binding = stock_binding(&reopened, document, page)?.context("lost binding")?;
            let returned = reopened.unwritten_reader_reply(&binding, &digest(&scene))?;
            if question_saved && !answer_pending {
                let returned = returned.context("saved handwritten reply missing on return")?;
                let (label, body) = returned.display_parts()?;
                assert_eq!((label, body), (Some(about), generated));
                let previous = native_text::read(&scene)?;
                let position =
                    typed::return_question_position(&previous, &returned.question, label)?;
                assert_eq!(position, (prefix.len(), 4));
                assert!(
                    typed::return_question_position(&previous, prompt, Some("About: wrong"))
                        .is_err()
                );
                let (tail, notice) = stock_answer_tail(body, str::is_ascii);
                assert_eq!(notice, !generated.is_ascii());
                let completion = reopened.write_reader_return(returned, notice, |start| start())?;
                assert_eq!(matches!(completion, ReaderReadback::Baseline(_)), notice);
                let bound = stock_binding(&reopened, document, page)?.context("lost binding")?;
                assert!(reopened
                    .unwritten_reader_reply(&bound, &digest(&scene))?
                    .is_none());
                // The stock editor saves only the new tail after the original question.
                foreground(document)?;
                let selected = notebook.saved_selection(opened.session.clone())?;
                let returning = StockOutputTarget {
                    notebook: &notebook,
                    opened: &selected,
                    baseline: Some(&scene),
                    inserted: false,
                };
                output.scene.before_paragraphs = position.1;
                let mut saves = StockReplySaves::default();
                saves.track(output.submitted(
                    &returning,
                    Some(previous),
                    tail.clone(),
                    bound.binding_revision(),
                    completion,
                ));
                foreground(other_document)?;
                let session = |value: &str| {
                    ensure!(value == selected.session, "unexpected render session");
                    Ok(())
                };
                assert!(saves.progress(&notebook, &reopened, session).is_none());
                let shown = if notice {
                    crate::conversation_feedback::SAVED_ANSWER_UNDISPLAYABLE
                } else {
                    generated
                };
                let text = format!("{prefix}\nA: {shown}\n");
                let answer_only = staged_question_scene(&text);
                // The editor can save a new top edit while the answer is arriving.
                let edited = if notice {
                    prefix.clone()
                } else {
                    prefix.replacen("\n\n", "\ndouble that\n", 1)
                };
                let full = staged_question_scene(&format!("{edited}\nA: {shown}\n"));
                if notice {
                    fs::write(&other_path, &full)?;
                    assert!(saves
                        .progress(&notebook, &reopened, |_| panic!("B woke A"))
                        .is_none());
                } else {
                    // B receives its own write before A's editor finishes saving.
                    let mut second = bound.receipt().clone();
                    second.operation = Uuid::new_v4();
                    second.conversation = Uuid::new_v4();
                    second.observed_document = other_document;
                    second.source.document = other_document;
                    reopened.create_bound_conversation(second)?;
                    let b = stock_binding(&reopened, other_document, page)?.context("B missing")?;
                    saves.track(StockReplySave {
                        scene: watch(other_path.clone(), position.1)?,
                        opened: other.clone(),
                        baseline: Some(digest(&scene)),
                        previous: Some(native_text::read(&scene)?),
                        expected: tail,
                        binding_revision: b.binding_revision(),
                        completion: ReaderReadback::Baseline(b.root_revision()),
                    });
                    fs::write(&other_path, &full)?;
                    let active = saves
                        .progress(&notebook, &reopened, session)
                        .context("B's save was not confirmed")?;
                    assert_eq!(active.observation.document, other_document);
                    assert_eq!(active.observation.content_revision, Some(digest(&full)));
                    assert_eq!(active.page, native_text::read(&answer_only)?);
                }
                fs::write(
                    &scene_path,
                    staged_question_scene(&format!("{edited}\nA: ")),
                )?;
                assert!(saves.progress(&notebook, &reopened, session).is_none());
                assert_eq!(saves.previous.is_some(), !notice);
                assert_eq!(saves.current.is_some(), notice);
                if notice {
                    // This turn wins before the editor saves the earlier notice.
                    reopened.append(
                        Uuid::new_v4(),
                        ExpectedHeads([bound.root_revision()].into()),
                        turn(
                            conversation,
                            Uuid::new_v4(),
                            Role::User,
                            Outcome::Interpreted,
                            Some("New question".into()),
                        )?,
                        vec![],
                    )?;
                }
                // A can be between files while B remains open. Neither the
                // retired scene nor an unrelated save can confirm the reply.
                fs::rename(&scene_path, scene_path.with_extension("old"))?;
                let replacement = path.join(document.to_string()).join("next.tmp");
                fs::write(&replacement, &full)?;
                assert!(saves
                    .progress(&notebook, &reopened, |_| panic!("read before replacement"))
                    .is_none());
                assert_eq!(saves.previous.is_some(), !notice);
                assert_eq!(saves.current.is_some(), notice);
                fs::rename(replacement, &scene_path)?;
                let baseline = saves.progress(&notebook, &reopened, session);
                assert!(saves.current.is_none());
                assert!(saves.previous.is_none());
                assert!(baseline.is_none());
                fs::write(&scene_path, &full)?;
                assert!(saves
                    .progress(&notebook, &reopened, |_| panic!("duplicate confirmation"))
                    .is_none());
                assert_eq!(notebook.saved_selection(opened.session.clone())?, other);
                assert_eq!(fs::read(&other_path)?, full);
                let latest = stock_binding(&reopened, document, page)?.context("lost binding")?;
                assert!(reopened
                    .unwritten_reader_reply(&latest, &digest(&full))?
                    .is_none());
                let saved = reopened
                    .store()
                    .value(Namespace::Conversation, answer.id)?
                    .unwrap();
                let expected = if notice {
                    Outcome::AwaitingPage {
                        document,
                        page,
                        prewrite: None,
                    }
                } else {
                    Outcome::Completed
                };
                assert!(matches!(Ledger::decode(&saved)?, Record::Turn(turn)
                    if turn.outcome == expected && turn.text.as_ref() == Some(&stored)));
                if notice {
                    assert_ne!(bound.root_revision(), latest.root_revision());
                } else {
                    drop(reopened);
                    let restarted = open()?;
                    foreground(document)?;
                    let selected = notebook.saved_selection("19:4".into())?;
                    let binding =
                        stock_binding(&restarted, document, page)?.context("lost binding")?;
                    let current = typed::stock_observation(&selected, digest(&full))?;
                    // A single save already contained both the reply and the next draft.
                    let restored =
                        StockTypedBaseline::for_visit(None, &restarted, &binding, &current, &full)?
                            .context("lost draft across restart")?;
                    assert_eq!(
                        restored
                            .draft(binding.binding_revision(), &current, &full)?
                            .as_deref(),
                        Some("double that")
                    );
                    assert_eq!(restored.page, native_text::read(&answer_only)?);
                    assert_eq!(fs::read(&scene_path)?, full);
                    assert!(!restarted.inspect(conversation, false)?.iter().any(
                        |record| matches!(record, Record::Turn(turn) if turn.text.as_deref() == Some("double that"))
                    ));
                    let changed = staged_question_scene(&format!("{edited}\nA: 5\n"));
                    let edit = typed::stock_observation(&selected, digest(&changed))?;
                    assert!(StockTypedBaseline::for_visit(
                        None, &restarted, &binding, &edit, &changed
                    )?
                    .is_none());
                    let continued = staged_question_scene(&format!(
                        "{}\nA: {shown}\n",
                        edited.replacen("double that", "double that please", 1)
                    ));
                    fs::write(&scene_path, &continued)?;
                    let current = typed::stock_observation(&selected, digest(&continued))?;
                    let (submitted, _, _) = StockTypedBaseline::submit(
                        &mut None,
                        &restarted,
                        Uuid::new_v4(),
                        &current,
                        || {
                            Ok((
                                notebook.saved_selection(selected.session.clone())?,
                                fs::read(&scene_path)?,
                            ))
                        },
                        |edit| {
                            assert_eq!(edit, &current);
                            fs::write(&scene_path, &answer_only)?;
                            Ok(())
                        },
                    )?;
                    assert_eq!(submitted.turn().text.as_deref(), Some("double that please"));
                    assert_eq!(fs::read(&scene_path)?, answer_only);
                }
            } else {
                assert!(returned.is_none());
            }
            Ok(())
        })();
        let cleanup = std::fs::remove_dir_all(path);
        run.and(cleanup.map_err(Into::into))
    }

    #[test]
    fn stock_reader_terminal_replies_keep_the_original_exchange_out_of_model_context() -> Result<()>
    {
        let path = std::env::temp_dir().join(format!("stock-reader-failure-{}", Uuid::new_v4()));
        let paths = || StorePaths {
            data: path.join("data"),
            cache: path.join("cache"),
            credentials: path.join("credentials"),
        };
        let result = (|| {
            let mut receipt: BindingReceipt =
                serde_json::from_slice(include_bytes!("../../../tests/fixtures/binding-v1.json"))?;
            receipt.evidence_origin = PROCEDURE.into();
            let conversation = receipt.conversation;
            let ledger = Ledger::new(Arc::new(Store::open(paths())?));
            let root = || ledger.expected(Namespace::Conversation, conversation);
            ledger.create(conversation, Uuid::new_v4(), 1)?;
            ledger.bind(
                receipt.operation,
                root()?,
                ExpectedHeads::default(),
                receipt,
            )?;

            let marked_response = "QUESTION: G? unc. here\nQUESTION_BOX: 12,24,48,16\nHANDWRITTEN_QUESTION_MARK: present\n---\nANSWER: NONE";
            let (BoundAnalysis::MarkedOnly { question, region }, None) =
                stock_interpretation::<crate::OpenAI>(marked_response)?
            else {
                anyhow::bail!("expected an exact marked question without an answer");
            };
            assert_eq!(question, "G? unc. here");
            assert_eq!(region, [12, 24, 48, 16]);
            assert!(stock_interpretation::<crate::OpenAI>(
                &marked_response.replace("present", "absent")
            )
            .is_err());

            let routed = serde_json::json!({
                "intent": "reader",
                "reading": {
                    "status": "complete",
                    "question": "Double that, please?",
                    "question_box": [12,44,140,46],
                    "handwritten_question_mark": "absent",
                    "selection_center": [360,210],
                    "request_web": {"version":1,"intent":"no-restriction"}
                },
            });
            let submission::Routed::Reader(response) = submission::parse(&routed.to_string())?
            else {
                anyhow::bail!("expected a classified Reader question");
            };
            let (reading, _) = stock_interpretation::<crate::OpenAI>(&response)?;
            let wording = reading.question().to_owned();
            assert_eq!(wording, "Double that, please?");
            let error = admit_stock_reader(reading, false)
                .err()
                .context("Disabled Reader admitted an answer")?;
            let reason = error.downcast::<RequestFailure>()?.0;
            assert_eq!(reason, AttemptReason::ReaderDisabled);
            let cases = [
                (
                    Outcome::Interpreted,
                    Some(question.as_str()),
                    AttemptReason::UnclearRequest,
                ),
                (Outcome::Prepared, None, AttemptReason::UnclearRequest),
                (Outcome::Prepared, None, AttemptReason::RequestFailed),
                (Outcome::Interpreted, Some(wording.as_str()), reason),
                (
                    Outcome::Interpreted,
                    Some("24 / 6"),
                    AttemptReason::ProviderFailure,
                ),
            ];
            let mut exchanges = Vec::new();
            for (outcome, recognized, reason) in cases {
                let exchange = Uuid::new_v4();
                let request = turn(
                    conversation,
                    exchange,
                    Role::User,
                    outcome,
                    recognized.map(str::to_owned),
                )?;
                let id = request.id;
                ledger.append(Uuid::new_v4(), root()?, request, vec![])?;
                let current = ledger
                    .store()
                    .value(Namespace::Conversation, id)?
                    .context("Test request missing")?;
                let Record::Turn(request) = Ledger::decode(&current)? else {
                    anyhow::bail!("Unexpected test request record");
                };
                ledger.record_opened_reader_failure(
                    Uuid::new_v4(),
                    root()?,
                    ExpectedHeads([current.revision_id].into()),
                    request,
                    reason.clone(),
                )?;
                exchanges.push((exchange, id, recognized, reason));
            }

            drop(ledger);
            let reopened = Ledger::new(Arc::new(Store::open(paths())?));
            let records = reopened.inspect(conversation, false)?;
            for (exchange, id, recognized, reason) in exchanges {
                assert!(records.iter().any(|record| matches!(record, Record::Turn(turn)
                    if turn.id == id && turn.outcome == Outcome::Failed && turn.text.as_deref() == recognized)));
                let mut replies = records.iter().filter_map(|record| match record {
                    Record::Turn(turn)
                        if turn.exchange == exchange && turn.role == Role::Assistant =>
                    {
                        Some(turn)
                    }
                    _ => None,
                });
                let reply = replies.next().context("Test failure reply missing")?;
                assert!(crate::conversation_feedback::is_opened_reply(reply));
                assert_eq!(
                    reply.text.as_deref(),
                    Some(crate::conversation_feedback::describe_reason(&reason, false).2)
                );
                assert!(replies.next().is_none());
                assert!(records.iter().any(|record| matches!(record, Record::OutcomeFact(fact)
                    if fact.turn == id && fact.reason == reason && fact.outcome == Outcome::Failed)));
            }
            let context = reopened.context(
                conversation,
                &ContextBudget {
                    max_text_bytes: 1024,
                    max_turns: 8,
                    provider_token_limit: Some(1024),
                },
                |turns| Ok(turns.len()),
            )?;
            assert!(context.turns.is_empty());
            Ok(())
        })();
        let cleanup = std::fs::remove_dir_all(path);
        result.and(cleanup.map_err(Into::into))
    }
}
