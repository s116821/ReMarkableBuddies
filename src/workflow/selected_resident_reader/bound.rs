//! One already-bound adjacent conversation, opened before intent recognition.
use super::super::{
    conversation_dispatch::followup_research,
    orchestrator::{
        source_recognition::{parse_source_submission, routing_with_reader_prompt, SourceIntent},
        AnalysisResult, BoundContext, Orchestrator,
    },
    resident_output::development::NativeOutputBackend,
};
use super::*;
use crate::{
    conversation::{
        selected_reader_prepare::ResidentPreparedAcknowledgment, AttemptReason,
        ResidentSourceCapture, SelectedBindingCandidate, SelectedWriterImage,
    },
    llm::LLMEngine,
    storage::sync::selected::NotebookPhase,
    writer::selected::{Selection, WriterImageRequest},
};
use remarkable_open_sdk::{native_adapter::ReaderFacts, PageKey};
use std::{cell::RefCell, time::Instant};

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
    /// Check only the keys still needed. A staged heading or question is
    /// already part of the foreground page and must never be repeated.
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
            self.backend
                .supports_bound_reader_text(self.binding.receipt(), body, new_page)
        };
        let notice = if let Some(shown) = self.prefix.as_ref().and_then(|p| p.question.as_deref()) {
            ensure!(shown == question, "Shared Reader question changed");
            if fits(ResidentOutputText::Plain(&format_answer_after_question(
                answer,
            )))? {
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
            fits(ResidentOutputText::Plain(&notice))?,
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
    Writer {
        request: String,
        guidance: Option<String>,
    },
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
                    let page = self.take_reader_page(workflow, reader, first)?;
                    if self.first || page.is_some() {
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
        let (writer_request, page) = match &intent {
            Intent::Writer { request, .. } => (Some(request.clone()), first),
            Intent::Reader(_) => (None, self.take_reader_page(workflow, reader, first)?),
        };
        let (token, acknowledgment) = self.publish(
            workflow,
            &policy,
            reader,
            capture,
            operation,
            timestamp,
            writer_request,
        )?;
        match intent {
            Intent::Reader(mut reading) => {
                reading.first_answer = page;
                Ok(Some((policy, token, acknowledgment, Some(*reading))))
            }
            Intent::Writer { request, guidance } => {
                Self::draft(
                    page,
                    workflow,
                    reader,
                    &policy,
                    capture,
                    (token, acknowledgment),
                    operation,
                    request,
                    guidance,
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
    fn take_reader_page(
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
                    owner.offer_reader_progress(health, self.target.page(), policy.deadline());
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
        if let Some(owner) = workflow.into_inner().resident_source.as_mut() {
            owner.clear_reader_progress();
        }
        engine.clear_content();
        let can_report = (self.first || self.owns_reused_page(reader))
            && submitted.get()
            && !progress_failed.get();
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
        match parse_source_submission(&reply, true).map_err(unreadable)? {
            (SourceIntent::WriterCurrentPage { request }, guidance) => {
                ensure!(
                    !self.context_only,
                    "earlier active pending intent unresolved"
                );
                ensure!(
                    policy.config().admits_writer(false),
                    "selected Writer disabled"
                );
                crate::writer::validate_request(&request)?;
                Ok(Intent::Writer { request, guidance })
            }
            (
                SourceIntent::Reader {
                    reading: Some(text),
                },
                _,
            ) => {
                if report_reading && text.trim().eq_ignore_ascii_case("NONE") {
                    return Err(super::feedback::RequestFailure(AttemptReason::NoSelection).into());
                }
                let (analysis, intent) =
                    Orchestrator::<M>::validate_bound_reading(&text).map_err(unreadable)?;
                Ok(Intent::Reader(Box::new(BoundReading {
                    analysis,
                    source: BoundContext {
                        binding: self.binding.clone(),
                        history: self.history.clone(),
                        intent,
                    },
                    handwriting,
                    first_answer: None,
                })))
            }
            (SourceIntent::Reader { reading: None } | SourceIntent::Unresolved, _) => Err(
                unreadable(anyhow::anyhow!("selected Reader interpretation absent")),
            ),
            // The common parser also accepts routes this page cannot handle,
            // including a circled note without a usable target.
            _ => Err(unreadable(anyhow::anyhow!(
                "selected handwritten intent is unavailable"
            ))),
        }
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
        request: Option<String>,
    ) -> Result<(SelectionToken, ResidentPreparedAcknowledgment)> {
        let token = self.binding.selection();
        let [catalog, preference] = policy.gates();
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
        SelectedAdmission::with_gates(&[reader, catalog, preference], |store| {
            policy.verify_locked(store, reader, token, &mut reads)?;
            if request.is_some() {
                owner.confirm_selected_neighbor(health, &self.target, policy.deadline())?;
            } else {
                owner.continue_selected_reader_capture(health, &self.target, policy.deadline())?;
            }
            policy.require_result_time()?;
            ResidentPrepared::new_bound(
                store,
                token,
                capture,
                &self.binding,
                operation,
                timestamp,
                request,
                &mut reads,
            )?
            .publish_locked(store, token, &mut reads)
        })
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
        request: String,
        guidance: Option<String>,
        model_profile: String,
        engine: &mut impl LLMEngine,
    ) -> Result<()> {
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
        let report = crate::writer::selected::run_fresh_capture(
            reader,
            &Selection {
                accepted,
                root: prepared.root,
                refine: None,
            },
            &WriterImageRequest {
                operation,
                request: request.clone(),
                guidance,
                model_profile,
                image: SelectedWriterImage {
                    source: prepared.capture,
                    turn: prepared.user,
                    ordinal: 0,
                    page,
                },
            },
            engine,
            preferences,
            memory.as_deref(),
            &mut canceled,
            &progress,
        )?;
        ensure!(
            matches!(report.report.status, crate::writer::Status::Generated),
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
                && draft.role == crate::conversation::Role::Assistant
                && draft.outcome == crate::conversation::Outcome::Generated,
            "published Writer draft differs from the opened conversation"
        );
        present_first_writer(
            runtime.into_inner(),
            policy,
            reader,
            page,
            publication.token,
            &request,
            &acknowledgment,
        )
    }
}

fn present_first_writer(
    workflow: &mut Workflow,
    policy: &ReaderPreferences,
    reader: &SelectedAdmission,
    page: FirstAnswerPage,
    token: SelectionToken,
    request: &str,
    acknowledgment: &crate::conversation::SelectedWriterAcknowledgment,
) -> Result<()> {
    use crate::workflow::resident_output::{format_exchange, ResidentOutputText};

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
    let markdown = acknowledgment
        .written
        .text
        .as_deref()
        .context("published Writer draft has no text")?;
    let draft = crate::conversation_layout::writer_draft_text(markdown, None)?;
    let full = format_exchange(request, draft);
    let (text, draft) = if page.backend.supports_bound_reader_text(
        &receipt,
        ResidentOutputText::WriterSourceDraft(&full),
        true,
    )? {
        (full.as_str(), Some((reader, acknowledgment)))
    } else {
        ("Full draft saved in Buddy history.\n", None)
    };

    let [catalog, preference] = policy.gates();
    let store_owner = reader.writer_store();
    let operation = crate::writer::stage(receipt.operation, "shared-first-writer-output");
    let mut pin = None;
    let result = owner.render_selected_first_writer(
        health,
        page,
        text,
        draft,
        policy.deadline(),
        &mut |target| {
            ensure!(
                receipt.conversation == target.conversation() && &receipt.source == target.source(),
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
