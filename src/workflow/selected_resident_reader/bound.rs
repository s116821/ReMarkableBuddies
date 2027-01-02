//! One already-bound adjacent conversation, opened before intent recognition.
use super::super::{
    conversation_dispatch::followup_research,
    orchestrator::{
        current_page_writer::NoteExport,
        source_recognition::{parse_source_submission, routing_with_reader_prompt, SourceIntent},
        stock_reader::selected_save,
        AnalysisResult, BoundContext, Orchestrator,
    },
    resident_output::development::NativeOutputBackend,
};
use super::*;
use crate::{
    conversation::{
        selected_reader_prepare::ResidentPreparedAcknowledgment,
        selected_reviewed_save::WriterDisplay, target::Candidate, AttemptReason,
        ResidentSourceCapture, SelectedBindingCandidate,
    },
    handwriting::ConfirmedContext,
    llm::LLMEngine,
    storage::sync::selected::NotebookPhase,
};
use remarkable_open_sdk::{native_adapter::ReaderFacts, PageKey};
use std::{cell::RefCell, time::Instant};

mod notebook;

pub(in crate::workflow) struct BoundReading {
    analysis: BoundAnalysis,
    source: BoundContext,
    handwriting: Option<crate::handwriting::ConfirmedContext>,
    first_answer: Option<FirstAnswerPage>,
}

pub(in crate::workflow) enum BoundAnalysis {
    Answer {
        reading: AnalysisResult,
        marked_region: Option<[i32; 4]>,
    },
    MarkedOnly {
        question: String,
        region: [i32; 4],
    },
}

impl BoundAnalysis {
    pub(in crate::workflow) fn question(&self) -> &str {
        match self {
            Self::Answer { reading, .. } => &reading.question,
            Self::MarkedOnly { question, .. } => question,
        }
    }

    pub(in crate::workflow) fn marked_region(&self) -> Option<[i32; 4]> {
        match self {
            Self::Answer { marked_region, .. } => *marked_region,
            Self::MarkedOnly { region, .. } => Some(*region),
        }
    }
}

pub(in crate::workflow) struct FirstAnswerPage {
    pub binding: SelectedBindingCandidate,
    pub target: ReaderFacts,
    pub backend: Box<dyn super::super::resident_output::ResidentOutputBackend>,
    pub reused: Option<Box<super::super::resident_output::SelectedReusedRenderer>>,
    pub(in crate::workflow) prefix: Option<resident_source::SelectedReaderPrefix>,
}

impl FirstAnswerPage {
    /// A staged question may already have an exact editor insertion point.
    /// Consult the keyboard only for a renderer that uses it.
    pub(in crate::workflow) fn saved_answer_notice(
        &self,
        text: super::super::resident_output::ResidentOutputText<'_>,
    ) -> Result<Option<String>> {
        use super::super::resident_output::{
            format_answer_after_question, format_exchange, ResidentOutputText,
        };
        use crate::conversation_feedback::SAVED_ANSWER_UNDISPLAYABLE as NOTICE;

        let ResidentOutputText::Reader {
            question, answer, ..
        } = text
        else {
            anyhow::bail!("Expected a generated Reader answer");
        };
        let new_page = self.prefix.is_none() && self.reused.is_none();
        let fits = |body: ResidentOutputText<'_>| {
            if self
                .prefix
                .as_ref()
                .is_some_and(|p| p.heading_edit(body).is_some())
            {
                return Ok(true);
            }
            self.backend
                .supports_bound_reader_text(self.binding.receipt(), body, new_page)
        };
        let fits_tail = |tail: &str, answer| match self
            .prefix
            .as_ref()
            .and_then(|p| p.editor_tail_fits(tail, answer))
        {
            Some(fits) => Ok(fits),
            None => fits(ResidentOutputText::Plain(tail)),
        };
        let notice = if let Some(shown) = self.prefix.as_ref().and_then(|p| p.question.as_deref()) {
            ensure!(shown == question, "Shared Reader question changed");
            if fits_tail(&format_answer_after_question(answer), true)? {
                return Ok(None);
            }
            format_answer_after_question(NOTICE)
        } else {
            if fits(text)? {
                return Ok(None);
            }
            let exchange = format_exchange(question, NOTICE);
            if fits(ResidentOutputText::Plain(&exchange))? {
                return Ok(Some(exchange));
            }
            format!("A: {NOTICE}\n")
        };
        ensure!(
            fits_tail(&notice, false)?,
            "The saved-answer notice does not fit the page"
        );
        Ok(Some(notice))
    }
}

impl BoundReading {
    pub(in crate::workflow) fn into_parts(
        self,
    ) -> (
        BoundAnalysis,
        BoundContext,
        Option<crate::handwriting::ConfirmedContext>,
        Option<FirstAnswerPage>,
    ) {
        (
            self.analysis,
            self.source,
            self.handwriting,
            self.first_answer,
        )
    }
}

pub(in crate::workflow) type ReaderInput = (
    ReaderPreferences,
    SelectionToken,
    ResidentPreparedAcknowledgment,
    Option<BoundReading>,
);

enum Intent {
    Reader(Box<BoundReading>),
    Writer(Box<WriterIntent>),
    Notebook(Box<notebook::Request>),
}

struct WriterIntent {
    request: String,
    guidance: Option<String>,
    outline: Option<Candidate>,
    export: Option<NoteExport>,
    handwriting: Option<ConfirmedContext>,
}

pub(in crate::workflow) struct Opened {
    binding: SelectedBindingCandidate,
    target: ReaderFacts,
    history: Option<String>,
    backend: Option<Box<dyn super::super::resident_output::ResidentOutputBackend>>,
    first: bool,
    context_only: bool,
}

pub(super) fn open(
    workflow: &mut Workflow,
    policy: &ReaderPreferences,
    reader: &SelectedAdmission,
    token: &SelectionToken,
    capture: &ResidentSourceCapture,
    corner: &TriggerCorner,
) -> Result<Option<Opened>> {
    open_using(workflow, policy, reader, token, capture, |owner| {
        let output = owner
            .installed_output()?
            .context("selected output profile unavailable")?;
        let backend =
            NativeOutputBackend::selected(output, corner.clone(), owner.shared_keyboard()?)?;
        if !backend.supports_selected_notebook_source(capture.notebook_source().0)? {
            return Ok(None);
        }
        Ok(Some(Box::new(backend)))
    })
}

pub(in crate::workflow) fn open_using(
    workflow: &mut Workflow,
    policy: &ReaderPreferences,
    reader: &SelectedAdmission,
    token: &SelectionToken,
    capture: &ResidentSourceCapture,
    output: impl FnOnce(
        &resident_source::ResidentSourceOwner,
    )
        -> Result<Option<Box<dyn super::super::resident_output::ResidentOutputBackend>>>,
) -> Result<Option<Opened>> {
    let owner = workflow
        .resident_source
        .as_mut()
        .context("selected source owner absent")?;
    let health = workflow
        .service_health
        .as_mut()
        .context("selected service health absent")?;
    let source = capture.notebook_source().0;
    let mut reads = policy.reads(ReaderPhase::Acquisition)?;
    let [catalog, preference] = policy.gates();
    let gates = [reader, catalog, preference];
    let Some((binding, history, context_only)) = SelectedAdmission::with_gates(&gates, |store| {
        let snapshot = policy.verify_snapshot_locked(store, reader, token, &mut reads)?;
        policy.require_acquisition_time()?;
        reader.selected_successor_locked(store, token, &snapshot, source, &mut reads)
    })?
    else {
        return Ok(None);
    };
    let Some(mut backend) = output(owner)? else {
        return Ok(None);
    };
    let page = remarkable_open_sdk::Uuid::parse(&binding.receipt().observed_page.to_string())
        .context("invalid bound neighbor ID")?;
    let target = owner.open_selected_neighbor(
        health,
        backend.as_mut(),
        source,
        PageKey {
            document: source.page().document,
            page,
        },
        policy.acquisition_deadline(),
        &mut || {
            let guard = SelectedAdmission::lock_gates(&gates)?;
            policy.verify_locked(reader.writer_store(), reader, token, &mut reads)?;
            policy.require_acquisition_time()?;
            Ok(guard)
        },
    )?;
    SelectedAdmission::with_gates(&gates, |store| {
        policy.verify_locked(store, reader, token, &mut reads)
    })?;
    // An interrupted opening can leave a binding before its first output.
    // Only the original blank page may use the initial renderer on a later hold.
    let blank_start = owner.blank_start_requested();
    if !blank_start
        && owner.unstarted_shared_heading == Some(binding.binding_revision())
        && !context_only
        && binding.binding_actor() == reader.writer_store().actor_id
        && binding.receipt().acquisition.is_inserted()
        && matches!(binding.unused_page_revision(), Some(bound)
            if backend.resume_blank_notebook(&target, bound)?)
    {
        policy.require_unfenced_document()?;
        return Ok(Some(Opened::first(binding, target, backend)));
    }
    let history = if blank_start {
        None
    } else {
        history.reader_history_prompt()?
    };
    Ok(Some(Opened {
        binding,
        target,
        history,
        backend: Some(backend),
        first: false,
        context_only,
    }))
}

impl Opened {
    pub(super) fn first(
        binding: SelectedBindingCandidate,
        target: ReaderFacts,
        backend: Box<dyn super::super::resident_output::ResidentOutputBackend>,
    ) -> Self {
        Self {
            binding,
            target,
            history: None,
            backend: Some(backend),
            first: true,
            context_only: false,
        }
    }

    fn owns_reused_page(&self, reader: &SelectedAdmission) -> bool {
        !self.first
            && !self.context_only
            && self.binding.binding_actor() == reader.writer_store().actor_id
    }

    #[allow(clippy::too_many_arguments)]
    pub(in crate::workflow) fn receive(
        mut self,
        workflow: &mut Workflow,
        policy: ReaderPreferences,
        reader: &SelectedAdmission,
        capture: &ResidentSourceCapture,
        timestamp: u64,
        model_profile: String,
        engine: &mut impl LLMEngine,
    ) -> Result<Option<ReaderInput>> {
        let operation = Uuid::new_v4();
        let mut first = self.take_first_page();
        if let Some(page) = first.as_mut() {
            let _timing = crate::measurement::Span::new("resident.opening_heading");
            if let Err(error) = Self::show_heading(workflow, &policy, reader, page, None) {
                if workflow.runtime_failed() {
                    return Err(error);
                }
                // A key may already have landed. Keep the result in history
                // without retrying output on this visit.
                first.take();
                log::debug!("Shared heading could not be confirmed: {error:#}");
            }
        }
        let intent = match self.interpret(workflow, &policy, reader, capture, engine) {
            Ok(intent) => intent,
            Err(error) => {
                if let Some(failure) = error.downcast_ref::<super::feedback::RequestFailure>() {
                    // A lost session cannot inspect or edit the page again.
                    let canceled = failure.0 == AttemptReason::Canceled;
                    let page = if canceled {
                        None
                    } else {
                        self.take_output_page(workflow, reader, first)?
                    };
                    if canceled || self.first || page.is_some() {
                        let failed = self.retain_recognition_failure(
                            &policy,
                            reader,
                            capture,
                            operation,
                            timestamp,
                            failure.0.clone(),
                        )?;
                        if let Some(page) = page {
                            if super::feedback::present(workflow, &policy, reader, page, failed)
                                .is_err()
                            {
                                log::debug!("Selected Reader failure retained without page output");
                            }
                        }
                    }
                }
                return Err(error);
            }
        };
        let page = self.take_output_page(workflow, reader, first)?;
        match intent {
            Intent::Reader(mut reading) => {
                let (token, acknowledgment) = self.publish(
                    workflow, &policy, reader, capture, operation, timestamp, None,
                )?;
                reading.first_answer = page;
                Ok(Some((policy, token, acknowledgment, Some(*reading))))
            }
            Intent::Notebook(note) => {
                // Notebook admission publishes the user turn with the complete
                // normalized source. Publishing a page first would duplicate it.
                note.draft(
                    page.context("Shared notebook conversation unavailable")?,
                    workflow,
                    reader,
                    &policy,
                    capture,
                    operation,
                    &model_profile,
                    engine,
                )?;
                Ok(None)
            }
            Intent::Writer(note) => {
                let (token, acknowledgment) = self.publish(
                    workflow,
                    &policy,
                    reader,
                    capture,
                    operation,
                    timestamp,
                    Some(&note),
                )?;
                Self::draft(
                    page,
                    workflow,
                    reader,
                    &policy,
                    capture,
                    (token, acknowledgment),
                    operation,
                    *note,
                    model_profile,
                    engine,
                )?;
                Ok(None)
            }
        }
    }

    pub(in crate::workflow) fn start_blank(
        mut self,
        workflow: &mut Workflow,
        policy: &ReaderPreferences,
        reader: &Arc<SelectedAdmission>,
    ) -> Result<()> {
        let page = self.take_first_page();
        let owner = workflow
            .resident_source
            .as_mut()
            .context("selected source owner absent")?;
        ensure!(owner.blank_start_requested(), "Blank Start gesture absent");
        let Some(mut page) = page else {
            owner.revisit_shared_blank();
            return Ok(());
        };
        let blank = resident_source::SelectedSave::Blank {
            reader: reader.clone(),
            binding: Box::new(page.binding.clone()),
        };
        Self::show_heading(workflow, policy, reader, &mut page, Some(blank))
    }

    fn show_heading(
        workflow: &mut Workflow,
        policy: &ReaderPreferences,
        reader: &SelectedAdmission,
        page: &mut FirstAnswerPage,
        mut blank_start: Option<resident_source::SelectedSave>,
    ) -> Result<()> {
        use crate::{
            conversation::{
                selected_reader_output::first_reader_scene_operation, Record,
                SelectedDomainProjection,
            },
            storage::Namespace,
            workflow::resident_output::ResidentOutputText,
        };

        let owner = workflow
            .resident_source
            .as_mut()
            .context("selected source owner absent")?;
        let health = workflow
            .service_health
            .as_mut()
            .context("selected service health absent")?;
        let binding = page.binding.clone();
        let receipt = binding.receipt();
        let store_owner = reader.writer_store();
        let [catalog, preference] = policy.gates();
        let mut pin = None;
        owner.render_selected_first_output(
            health,
            page,
            ResidentOutputText::Plain(""),
            policy.result_deadline(),
            &mut |target| {
                ensure!(
                    target.conversation() == receipt.conversation
                        && target.source() == &receipt.source,
                    "heading target differs from the opened page"
                );
                let mut reads = policy.reads(ReaderPhase::Result)?;
                pin = Some(SelectedAdmission::with_gates(
                    &[reader, catalog, preference],
                    |store| {
                        let snapshot = policy.verify_snapshot_locked(
                            store,
                            reader,
                            binding.selection(),
                            &mut reads,
                        )?;
                        let projection = SelectedDomainProjection::from_snapshot(&snapshot)?;
                        let claim = Ledger::receipt_id(first_reader_scene_operation(&binding));
                        ensure!(
                            binding.binding_actor() == store.actor_id
                                && projection.head(Namespace::Conversation, claim).is_none()
                                && matches!(
                                    projection.head(Namespace::Conversation, receipt.conversation),
                                    Some((head, Some(Record::Root(root))))
                                        if head.revision_id == binding.root_revision()
                                            && root.next_sequence == 0
                                            && root.binding == Some(Ledger::binding_id(
                                                receipt.observed_document, receipt.observed_page,
                                            ))
                                ),
                            "first heading requires its unchanged empty conversation"
                        );
                        store_owner.pin_selected_effect(
                            binding.selection(),
                            crate::writer::stage(receipt.operation, "selected-blank-heading"),
                            &[catalog.scope(), preference.scope()],
                            &mut reads,
                        )
                    },
                )?);
                // Only Blank Start should arm the editor from the heading.
                Ok(blank_start.take())
            },
        )?;
        drop(pin);
        Ok(())
    }

    // A new exchange and a recognition notice both need the previous saved
    // input boundary before publishing the next conversation revision.
    fn take_output_page(
        &mut self,
        workflow: &Workflow,
        reader: &SelectedAdmission,
        first: Option<FirstAnswerPage>,
    ) -> Result<Option<FirstAnswerPage>> {
        if !self.owns_reused_page(reader) {
            return Ok(first);
        }
        let mut backend = self
            .backend
            .take()
            .context("shared output backend absent")?;
        let owner = workflow
            .resident_source
            .as_ref()
            .context("shared source absent")?;
        let output = owner
            .prepare_selected_reuse(backend.as_mut(), &self.target, &self.binding, reader)
            .unwrap_or_else(|_| {
                // A changed editor cannot authorize typing. Keep a recognized question.
                log::debug!("Shared page unavailable for a new handwritten exchange");
                None
            });
        Ok(output.map(|output| FirstAnswerPage {
            binding: self.binding.clone(),
            target: self.target.clone(),
            backend,
            reused: Some(Box::new(output)),
            prefix: None,
        }))
    }

    fn take_first_page(&mut self) -> Option<FirstAnswerPage> {
        if !self.first {
            return None;
        }
        self.backend.take().map(|backend| FirstAnswerPage {
            binding: self.binding.clone(),
            target: self.target.clone(),
            backend,
            reused: None,
            prefix: None,
        })
    }

    fn retain_recognition_failure(
        &self,
        policy: &ReaderPreferences,
        reader: &SelectedAdmission,
        capture: &ResidentSourceCapture,
        operation: Uuid,
        timestamp: u64,
        reason: AttemptReason,
    ) -> Result<crate::conversation::selected_reader_output::feedback::FailureReply> {
        let token = self.binding.selection();
        let [catalog, preference] = policy.gates();
        let mut reads = policy.reads(ReaderPhase::Result)?;
        SelectedAdmission::with_gates(&[reader, catalog, preference], |store| {
            policy.verify_locked(store, reader, token, &mut reads)?;
            let (prepared, notice_revision) = ResidentPrepared::new_bound(
                store,
                token,
                capture,
                &self.binding,
                operation,
                timestamp,
                None,
                &mut reads,
            )?
            .into_request_failure(store.actor_id, &reason)?;
            let (selection, acknowledgment) = prepared.publish_locked(store, token, &mut reads)?;
            let recognition_notice = Some((acknowledgment.root.revision_id, notice_revision));
            Ok(
                crate::conversation::selected_reader_output::feedback::FailureReply {
                    selection,
                    question: None,
                    message: crate::conversation_feedback::describe_reason(&reason, false).2,
                    reason,
                    locally_owned_binding: false,
                    recognition_notice,
                },
            )
        })
    }

    fn check_target(&self, workflow: &mut Workflow, deadline: Instant) -> Result<()> {
        let owner = workflow
            .resident_source
            .as_mut()
            .context("selected source owner absent")?;
        let health = workflow
            .service_health
            .as_mut()
            .context("selected service health absent")?;
        owner.confirm_selected_neighbor(health, &self.target, deadline)
    }

    fn interpret<M: LLMEngine>(
        &self,
        workflow: &mut Workflow,
        policy: &ReaderPreferences,
        reader: &SelectedAdmission,
        capture: &ResidentSourceCapture,
        engine: &mut M,
    ) -> Result<Intent> {
        use base64::{engine::general_purpose::STANDARD, Engine as _};

        let token = self.binding.selection();
        let png = capture.original_source_png();
        let handwriting = policy
            .capture_handwriting(
                reader,
                token,
                &[crate::storage::digest(png)].into_iter().collect(),
            )?
            .map(|captured| captured.context);
        let handwriting_owner = handwriting
            .as_ref()
            .map(crate::handwriting::ConfirmedContext::selected_owner)
            .transpose()?;
        let workflow = RefCell::new(workflow);
        let submitted = std::cell::Cell::new(false);
        let progress_failed = std::cell::Cell::new(false);
        let submit = |send: &mut dyn FnMut() -> Result<()>| {
            let mut reads = policy.reads(ReaderPhase::Submission)?;
            let [catalog, preference] = policy.gates();
            let mut gates = vec![reader, catalog, preference];
            if let Some(owner) = handwriting_owner {
                owner.join_gates(&mut gates);
            }
            SelectedAdmission::with_gates(&gates, |store| {
                let _checkpoint = handwriting_owner
                    .map(|owner| owner.verify_locked(store, &mut reads))
                    .transpose()?;
                policy.verify_locked(store, reader, token, &mut reads)?;
                self.check_target(&mut workflow.borrow_mut(), policy.acquisition_deadline())?;
                policy.require_acquisition_time()?;
                workflow.borrow_mut().deliver_reader_acquisition()?;
                send()?;
                submitted.set(true);
                Ok(())
            })?;
            drop(reads);
            // Offer progress on existing conversations only after releasing the gates.
            if self.owns_reused_page(reader) {
                let workflow = &mut **workflow.borrow_mut();
                if let (Some(owner), Some(health)) =
                    (&mut workflow.resident_source, &mut workflow.service_health)
                {
                    owner.offer_reader_progress(
                        health,
                        self.target.page(),
                        policy.deadline(),
                        None,
                    );
                }
            }
            Ok(())
        };
        let targets = reader.writer_store().source_target_generation()?.is_some();
        let prompt = routing_with_reader_prompt(policy.config().export_destination(), targets);
        engine.clear_content();
        if let Some(context) = &handwriting {
            let parts = crate::handwriting::runtime::researched_reader_payload(
                &prompt,
                false,
                &[STANDARD.encode(png)],
                context,
            )?;
            crate::handwriting::runtime::send_parts(engine, &parts);
        } else {
            engine.add_text_content(&prompt);
            engine.add_png_content(png);
        }
        if let Some(history) = &self.history {
            engine.add_text_content(history);
        }
        policy.start_model_wait()?;
        let reply = followup_research::once(&submit, |handoff| {
            engine.execute_with_deadline(
                &mut || {
                    policy
                        .check_progress(reader, token)
                        .and_then(|_| {
                            let mut workflow = workflow.borrow_mut();
                            if submitted.get() {
                                workflow.check_captured_selected_answer_progress()
                            } else {
                                workflow.check_request_progress()
                            }
                        })
                        .inspect_err(|_| progress_failed.set(true))
                },
                handoff,
                policy.deadline(),
            )
        });
        policy.finish_model_wait();
        let workflow = workflow.into_inner();
        if let Some(owner) = workflow.resident_source.as_mut() {
            owner.clear_reader_progress();
        }
        engine.clear_content();
        let admitted = (self.first || self.owns_reused_page(reader)) && submitted.get();
        if admitted && workflow.runtime_failed() {
            return Err(super::feedback::RequestFailure(AttemptReason::Canceled).into());
        }
        let can_report = admitted && !progress_failed.get();
        let reply = reply.map_err(|error| {
            if can_report {
                super::feedback::RequestFailure::after_handoff(&error).into()
            } else {
                error
            }
        })?;
        ensure!(submitted.get(), "selected recognition was not submitted");
        // An unusable model reply is still the outcome of the submitted capture.
        // Retain it through the same notice path as a failed request, without
        // promoting any of the unverified text to a question or Writer request.
        let report_reading = can_report && policy.config().reader_enabled();
        let unreadable = |error: anyhow::Error| {
            if report_reading {
                error.context(super::feedback::RequestFailure(
                    AttemptReason::RequestFailed,
                ))
            } else {
                error
            }
        };
        if reply.len() > 8192 {
            return Err(unreadable(anyhow::anyhow!(
                "selected source intent exceeds bound"
            )));
        }
        let (intent, guidance) = parse_source_submission(&reply, true).map_err(unreadable)?;
        let notebook = |request: String, export, guidance, handwriting| {
            self.admit_writer(policy, &request)?;
            Ok(Intent::Notebook(Box::new(notebook::Request {
                request,
                export,
                guidance,
                handwriting,
            })))
        };
        let (request, outline, export) = match intent {
            SourceIntent::WriterWholeNotebook { request } => {
                return notebook(request, None, guidance, handwriting);
            }
            SourceIntent::WriterExportWholeNotebook {
                request,
                separate_note,
            } => {
                return notebook(
                    request,
                    Some(NoteExport::from_separate(separate_note)),
                    guidance,
                    handwriting,
                );
            }
            SourceIntent::WriterCurrentPage { request } => (request, None, None),
            SourceIntent::WriterCircled { request, target } if targets => {
                (request, Some(target), None)
            }
            SourceIntent::WriterExportCurrentPage {
                request,
                separate_note,
            } => (
                request,
                None,
                Some(NoteExport::from_separate(separate_note)),
            ),
            SourceIntent::WriterExportCircled {
                request,
                target,
                separate_note,
            } if targets => (
                request,
                Some(target),
                Some(NoteExport::from_separate(separate_note)),
            ),
            SourceIntent::Reader {
                reading: Some(text),
            } => {
                if report_reading && text.trim().eq_ignore_ascii_case("NONE") {
                    return Err(super::feedback::RequestFailure(AttemptReason::NoSelection).into());
                }
                let (analysis, intent) =
                    Orchestrator::<M>::validate_bound_reading(&text).map_err(unreadable)?;
                return Ok(Intent::Reader(Box::new(BoundReading {
                    analysis,
                    source: BoundContext {
                        binding: self.binding.clone(),
                        history: self.history.clone(),
                        intent,
                    },
                    handwriting,
                    first_answer: None,
                })));
            }
            SourceIntent::Reader { reading: None } | SourceIntent::Unresolved => {
                return Err(unreadable(anyhow::anyhow!(
                    "selected Reader interpretation absent"
                )))
            }
            SourceIntent::MissingCircledTarget { .. } if report_reading => {
                return Err(super::feedback::RequestFailure(AttemptReason::NoSelection).into());
            }
            // Never widen a missing mark to a whole page or turn Save into a draft.
            _ => {
                return Err(unreadable(anyhow::anyhow!(
                    "selected handwritten intent is unavailable"
                )))
            }
        };
        self.admit_writer(policy, &request)?;
        Ok(Intent::Writer(Box::new(WriterIntent {
            request,
            guidance,
            outline,
            export,
            handwriting,
        })))
    }

    fn admit_writer(&self, policy: &ReaderPreferences, request: &str) -> Result<()> {
        ensure!(
            !self.context_only,
            "earlier active pending intent unresolved"
        );
        ensure!(
            policy.config().admits_writer(false),
            "selected Writer disabled"
        );
        crate::writer::validate_request(request)
    }

    #[allow(clippy::too_many_arguments)]
    fn publish(
        &self,
        workflow: &mut Workflow,
        policy: &ReaderPreferences,
        reader: &SelectedAdmission,
        capture: &ResidentSourceCapture,
        operation: Uuid,
        timestamp: u64,
        writer: Option<&WriterIntent>,
    ) -> Result<(SelectionToken, ResidentPreparedAcknowledgment)> {
        let token = self.binding.selection();
        let mut reads = policy.reads(ReaderPhase::Result)?;
        let owner = workflow
            .resident_source
            .as_mut()
            .context("selected source owner absent")?;
        let health = workflow
            .service_health
            .as_mut()
            .context("selected service health absent")?;
        owner.resume_after_recognition(health, policy.deadline())?;
        super::writer::with_ink_context(
            reader,
            policy,
            token,
            writer.and_then(|note| note.handwriting.as_ref()),
            &mut reads,
            |store, reads| {
                if writer.is_some() {
                    owner.confirm_selected_neighbor(health, &self.target, policy.deadline())?;
                } else {
                    owner.continue_selected_reader_capture(
                        health,
                        &self.target,
                        policy.deadline(),
                    )?;
                }
                policy.require_result_time()?;
                ResidentPrepared::new_bound(
                    store,
                    token,
                    capture,
                    &self.binding,
                    operation,
                    timestamp,
                    writer.map(|note| note.request.clone()),
                    reads,
                )?
                .publish_locked(store, token, reads)
            },
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn draft(
        first: Option<FirstAnswerPage>,
        workflow: &mut Workflow,
        reader: &SelectedAdmission,
        policy: &ReaderPreferences,
        capture: &ResidentSourceCapture,
        (accepted, prepared): (SelectionToken, ResidentPreparedAcknowledgment),
        operation: Uuid,
        note: WriterIntent,
        model_profile: String,
        engine: &mut impl LLMEngine,
    ) -> Result<()> {
        let WriterIntent {
            request,
            guidance,
            outline,
            export,
            handwriting,
        } = note;
        let regional = outline.is_some();
        let about = outline.as_ref().map(Candidate::about).transpose()?;
        let (_, page) = capture.writer_page_input()?;
        let preferences = policy.writer_preferences();
        let config = preferences.config();
        let memory = config
            .memory
            .enabled
            .then(|| crate::memory::configured(reader.writer_store().clone(), &config.memory))
            .transpose()?;
        let runtime = RefCell::new(workflow);
        let mut canceled = || {
            runtime
                .borrow()
                .resident_source
                .as_ref()
                .is_none_or(|owner| owner.canceled())
        };
        let progress = || runtime.borrow_mut().check_request_progress();
        let report = super::writer::CapturedNote {
            operation,
            request: &request,
            guidance,
            model: &model_profile,
            page,
            outline,
            for_export: export.is_some(),
        }
        .generate(
            reader,
            policy,
            (accepted, prepared),
            handwriting.as_ref(),
            engine,
            memory.as_deref(),
            &mut canceled,
            &progress,
        )?;
        use crate::writer::{Failure, Status};
        let failed = matches!(
            (report.report.status, report.report.failure),
            (
                Status::Failed,
                Some(Failure::Provider | Failure::InvalidOutput)
            )
        );
        ensure!(
            failed || report.report.status == Status::Generated,
            "selected Writer ended without a generated draft"
        );
        let Some(page) = first else {
            // A returning page may contain earlier exchanges or user edits.
            return Ok(());
        };
        let Some(crate::conversation::SelectedWriterPublication::Published {
            publication,
            acknowledgment,
        }) = report.publication
        else {
            return Ok(());
        };
        let draft = &acknowledgment.written;
        ensure!(
            !publication.replayed
                && draft.conversation == page.binding.receipt().conversation
                && draft.exchange == operation
                && draft.mode == crate::conversation::Mode::Writer
                && draft.role == crate::conversation::Role::Assistant,
            "published Writer result differs from the opened conversation"
        );
        let workflow = runtime.into_inner();
        if failed {
            ensure!(
                draft.outcome == crate::conversation::Outcome::Failed
                    && draft.text.is_none()
                    && report.report.draft.is_none(),
                "expected a failed Writer result without a draft"
            );
            return show_writer_failure(
                workflow,
                policy,
                reader,
                page,
                publication.token,
                operation,
                (
                    &request,
                    crate::conversation_feedback::draft_failure_message(),
                    Some(WriterBoundary {
                        root: acknowledgment.root.revision_id,
                        display: WriterDisplay::Notice(acknowledgment.turn.revision_id),
                    }),
                ),
            );
        }
        ensure!(
            draft.outcome == crate::conversation::Outcome::Generated,
            "expected a generated Writer draft"
        );
        let (token, message) = if let Some(choice) = export {
            workflow.check_request_progress()?;
            let owner = workflow
                .resident_source
                .as_mut()
                .context("selected source owner absent")?;
            let health = workflow
                .service_health
                .as_mut()
                .context("selected service health absent")?;
            owner.resume_after_recognition(health, policy.deadline())?;
            owner.confirm_selected_neighbor(health, &page.target, policy.deadline())?;
            let (token, message) = selected_save::resident_note(
                reader,
                policy,
                &page.binding,
                publication.token,
                &acknowledgment,
                regional,
                choice,
            );
            (token, Some(message))
        } else {
            (publication.token, None)
        };
        present_writer(
            workflow,
            policy,
            reader,
            page,
            token,
            (&request, about.as_deref(), message),
            DisplayDraft {
                written: draft,
                root: acknowledgment.root.revision_id,
                revision: acknowledgment.turn.revision_id,
            },
        )
    }
}

struct DisplayDraft<'a> {
    written: &'a crate::conversation::Turn,
    root: Uuid,
    revision: Uuid,
}

pub(in crate::workflow) struct WriterBoundary {
    pub root: Uuid,
    pub display: WriterDisplay,
}

fn show_writer_failure(
    workflow: &mut Workflow,
    policy: &ReaderPreferences,
    reader: &SelectedAdmission,
    page: FirstAnswerPage,
    token: SelectionToken,
    exchange: Uuid,
    (request, message, boundary): (&str, &str, Option<WriterBoundary>),
) -> Result<()> {
    workflow.check_request_progress()?;
    let full = crate::workflow::resident_output::format_exchange(request, message);
    let notice = if writer_text_fits(&page, &full)? {
        full
    } else {
        format!("A: {message}\n")
    };
    render_writer(
        workflow,
        policy,
        reader,
        page,
        token,
        exchange,
        (&notice, boundary),
    )
}

fn present_writer(
    workflow: &mut Workflow,
    policy: &ReaderPreferences,
    reader: &SelectedAdmission,
    page: FirstAnswerPage,
    token: SelectionToken,
    (request, about, message): (&str, Option<&str>, Option<&str>),
    published: DisplayDraft<'_>,
) -> Result<()> {
    use crate::workflow::resident_output::format_exchange;

    let markdown = published
        .written
        .text
        .as_deref()
        .context("published Writer draft has no text")?;
    let (draft, fallback) = selected_save::draft_display(markdown, about, message)?;
    let full = format_exchange(request, draft);
    let exchange = published.written.exchange;
    let (text, display) = if writer_text_fits(&page, &full)? {
        (full.as_str(), WriterDisplay::Draft(published.revision))
    } else {
        (
            fallback.as_str(),
            WriterDisplay::saved_writer_notice(published.revision),
        )
    };
    let boundary = WriterBoundary {
        root: published.root,
        display,
    };
    render_writer(
        workflow,
        policy,
        reader,
        page,
        token,
        exchange,
        (text, Some(boundary)),
    )
}

fn writer_text_fits(page: &FirstAnswerPage, full: &str) -> Result<bool> {
    use crate::workflow::resident_output::ResidentOutputText;
    if let Some(previous) = &page.reused {
        // Reopened pages use one guarded editor insertion. Keyboard mappings
        // do not constrain the draft, but the SDK validates the entire span.
        let history = previous
            .output
            .watch
            .prior_transcript()
            .context("missing Writer transcript on the reopened page")?;
        Ok(!full.contains('\0')
            && full.len() <= 16_384
            && history.len() + full.len() <= crate::workflow::resident_source::EDIT_BYTES)
    } else if page.prefix.as_ref().is_some_and(|shown| {
        shown
            .heading_edit(ResidentOutputText::WriterSourceDraft(full))
            .is_some()
    }) {
        Ok(true)
    } else {
        page.backend.supports_bound_reader_text(
            page.binding.receipt(),
            ResidentOutputText::WriterSourceDraft(full),
            page.prefix.is_none(),
        )
    }
}

fn render_writer(
    workflow: &mut Workflow,
    policy: &ReaderPreferences,
    reader: &SelectedAdmission,
    page: FirstAnswerPage,
    token: SelectionToken,
    exchange: Uuid,
    (text, boundary): (&str, Option<WriterBoundary>),
) -> Result<()> {
    let owner = workflow
        .resident_source
        .as_mut()
        .context("selected source owner absent")?;
    if owner.selected_foreground_interrupted() {
        return Ok(());
    }
    let health = workflow
        .service_health
        .as_mut()
        .context("selected service health absent")?;
    let receipt = page.binding.receipt().clone();
    let (source, operation) = if let Some(previous) = &page.reused {
        (
            previous.admission.source().clone(),
            crate::writer::stage(exchange, "shared-reused-writer-output"),
        )
    } else {
        (
            receipt.source.clone(),
            crate::writer::stage(receipt.operation, "shared-first-writer-output"),
        )
    };

    let [catalog, preference] = policy.gates();
    let store_owner = reader.writer_store();
    let mut pin = None;
    let result = owner.render_selected_first_writer(
        health,
        page,
        text,
        boundary.map(|published| (reader, published)),
        policy.deadline(),
        &mut |target| {
            ensure!(
                receipt.conversation == target.conversation() && target.source() == &source,
                "selected Writer target differs from the opened request"
            );
            pin = Some(policy.writer_preferences().with_document_phase(
                reader,
                Some(&token),
                NotebookPhase::Publication,
                None,
                None,
                |_, reads| {
                    store_owner.pin_selected_effect(
                        &token,
                        operation,
                        &[catalog.scope(), preference.scope()],
                        reads,
                    )
                },
            )?);
            Ok(())
        },
    );
    drop(pin);
    if !owner.selected_foreground_interrupted() || health.failed() {
        result?;
    }
    Ok(())
}
