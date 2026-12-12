//! Current-page drafts from the selected stock notebook's original saved capture.
use super::*;
use crate::{
    conversation::{
        selected_stock_page_number, Mode, SelectedWriterImage, SelectedWriterPublication,
    },
    storage::sync::selected::NotebookPhase,
    writer::selected::{run_fresh_capture, Selection as WriterSelection, WriterImageRequest},
};
use std::cell::{Cell, RefCell};

#[allow(clippy::too_many_arguments)]
pub(super) fn recognize(
    workflow: &mut Workflow,
    policy: &ReaderPreferences,
    reader: &SelectedAdmission,
    notebook: &Notebook,
    opened: &Opened,
    input: &mut RequestInput,
    engine: &mut dyn LLMEngine,
    images: &[String],
) -> Result<submission::Routed> {
    let token = opened.binding.selection();
    let submitted = Cell::new(false);
    let interrupted = Cell::new(false);
    let runtime = RefCell::new(workflow);
    let input = RefCell::new(input);
    let submit = |send: &mut dyn FnMut() -> Result<()>| {
        let mut reads = policy.reads(ReaderPhase::Submission)?;
        let [catalog, preferences] = policy.gates();
        SelectedAdmission::with_gates(&[reader, catalog, preferences], |store| {
            policy.verify_locked(store, reader, token, &mut reads)?;
            policy.require_acquisition_time()?;
            confirm_stock(notebook, &opened.selection, &mut input.borrow_mut())?;
            runtime.borrow_mut().check_request_progress()?;
            policy.start_model_wait()?;
            send()?;
            submitted.set(true);
            Ok(())
        })
    };
    stock_recognition_inputs(
        engine,
        images,
        None,
        opened.history.as_deref(),
        Some(policy.config().export_destination()),
    )?;
    let reply =
        crate::workflow::conversation_dispatch::followup_research::once(&submit, |handoff| {
            engine.execute_with_deadline(
                &mut || {
                    runtime
                        .borrow_mut()
                        .check_request_progress()
                        .and_then(|()| notebook.check_session(&opened.selection.session))
                        .and_then(|()| policy.check_progress(reader, token))
                        .inspect_err(|_| interrupted.set(true))
                },
                handoff,
                policy.deadline(),
            )
        });
    engine.clear_content();
    if submitted.get() {
        policy.finish_model_wait();
    }
    let reply = reply.map_err(|error| {
        if submitted.get() && !interrupted.get() {
            RequestFailure::after_handoff(&error).into()
        } else {
            error
        }
    })?;
    submission::parse(&reply)
}

#[allow(clippy::too_many_arguments)]
pub(super) fn draft(
    workflow: &mut Workflow,
    ledger: &Ledger,
    reader: &SelectedAdmission,
    policy: &ReaderPreferences,
    notebook: &Notebook,
    opened: &Opened,
    input: &mut RequestInput,
    (observation, png): (&SourceObservation, Vec<u8>),
    engine: &mut impl LLMEngine,
    model: &str,
    request: String,
    guidance: Option<String>,
) -> Result<()> {
    policy.require_unfenced_document()?;
    crate::writer::validate_request(&request)?;
    let page = selected_stock_page_number(observation, opened.binding.receipt())?;
    let scene = notebook.scene(&opened.selection).ok();
    let token = opened.binding.selection();
    let operation = Uuid::new_v4();
    let [catalog, preferences] = policy.gates();
    let (accepted, prepared) = {
        let mut reads = policy.reads(ReaderPhase::Result)?;
        SelectedAdmission::with_gates(&[reader, catalog, preferences], |store| {
            policy.verify_locked(store, reader, token, &mut reads)?;
            confirm_stock(notebook, &opened.selection, input)?;
            workflow.check_request_progress()?;
            policy.require_result_time()?;
            ResidentPrepared::new_stock_bound(
                store,
                token,
                (observation, png),
                &opened.binding,
                operation,
                clock_ms()?,
                Some(request.clone()),
                &mut reads,
            )?
            .publish_locked(store, token, &mut reads)
        })?
    };
    let preferences = policy.writer_preferences();
    let config = preferences.config();
    let memory = config
        .memory
        .enabled
        .then(|| crate::memory::configured(ledger.store().clone(), &config.memory))
        .transpose()?;
    let runtime = RefCell::new(workflow);
    let report = run_fresh_capture(
        reader,
        &WriterSelection {
            accepted,
            root: prepared.root,
            refine: None,
        },
        &WriterImageRequest {
            operation,
            request: request.clone(),
            guidance,
            model_profile: model.to_owned(),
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
        // Source capture and mode custody outlive foreground moves. The stock
        // input guard still vetoes any keyboard output after a move or edit.
        &mut || false,
        &|| {
            runtime.borrow_mut().check_request_progress()?;
            notebook.check_session(&opened.selection.session)
        },
    )?;
    let workflow = runtime.into_inner();
    ensure!(
        matches!(report.report.status, crate::writer::Status::Generated),
        "selected stock Writer ended without a draft"
    );
    let Some(SelectedWriterPublication::Published {
        publication,
        acknowledgment,
    }) = report.publication
    else {
        return Ok(());
    };
    let draft = acknowledgment.written;
    ensure!(
        !publication.replayed
            && draft.conversation == opened.binding.receipt().conversation
            && draft.exchange == operation
            && draft.mode == Mode::Writer
            && draft.role == Role::Assistant
            && draft.outcome == Outcome::Generated,
        "selected stock Writer publication differs from the original operation"
    );
    let Some(scene) = scene else {
        return Ok(());
    };
    let target = StockOutputTarget {
        notebook,
        opened: &opened.selection,
        baseline: scene.as_deref(),
        inserted: opened.fresh,
    };
    if let Err(error) = present(
        workflow,
        reader,
        policy,
        opened,
        &target,
        input,
        publication.token,
        &request,
        &draft,
    ) {
        log::info!("Selected stock Writer draft retained without a confirmed page save: {error:#}");
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn present(
    workflow: &mut Workflow,
    reader: &SelectedAdmission,
    policy: &ReaderPreferences,
    opened: &Opened,
    target: &StockOutputTarget<'_>,
    input: &mut RequestInput,
    token: SelectionToken,
    request: &str,
    draft: &Turn,
) -> Result<()> {
    confirm_stock(target.notebook, target.opened, input)?;
    let previous = target.previous()?;
    use crate::workflow::resident_source::SelectedFirstOutputTarget;
    if target.inserted {
        ensure!(
            revision(target.baseline) == opened.binding.receipt().persisted_revision,
            "selected stock Writer first scene changed"
        );
        SelectedFirstOutputTarget::for_stock(&opened.binding, target.opened)?;
    } else {
        ensure!(
            previous.is_some(),
            "selected stock Writer page lacks an existing heading"
        );
        SelectedFirstOutputTarget::for_reused_stock(
            &opened.binding,
            target.opened,
            &target
                .revision()
                .context("selected stock Writer scene absent")?,
        )?;
    }
    let body = crate::conversation_layout::writer_draft_text(
        draft
            .text
            .as_deref()
            .context("selected stock Writer draft text missing")?,
        None,
    )?;
    let full = stock_page_text(target.inserted, &format_exchange(request, body));
    let (mut output, notice) = StockWrite::prepare_reader(
        target,
        input,
        target.inserted,
        ResidentOutputText::WriterSourceDraft("Full draft saved in Buddy history.\n"),
    )?;
    if let Some(previous) = previous.as_ref() {
        output.cursor = StockCursor::AfterHeading(history_heading_steps(previous)?);
    }
    let text = if output.check_text(&full).is_ok() {
        full
    } else {
        notice
    };
    let [catalog, preference] = policy.gates();
    let pin = policy.writer_preferences().with_document_phase(
        reader,
        Some(&token),
        NotebookPhase::Publication,
        None,
        None,
        |_, reads| {
            reader.writer_store().pin_selected_effect(
                &token,
                crate::writer::stage(draft.exchange, "selected-stock-writer-output"),
                &[catalog.scope(), preference.scope()],
                reads,
            )
        },
    )?;
    confirm_stock(target.notebook, target.opened, input)?;
    output.write(workflow, target, input, &text, target.revision().as_deref())?;
    drop(pin);
    output.wait_for_text(
        target,
        previous.as_ref(),
        &text,
        policy.deadline().min(Instant::now() + SAVE_BUDGET),
        &mut || {
            workflow.check_request_progress()?;
            confirm_stock(target.notebook, target.opened, input)
        },
    )?;
    Ok(())
}
