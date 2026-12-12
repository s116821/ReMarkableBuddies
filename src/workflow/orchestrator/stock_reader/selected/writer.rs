//! Drafts from the selected stock notebook's original saved capture.
use super::*;
use crate::{
    conversation::{
        selected_stock_page_number, target::Candidate, Mode, SelectedDomainProjection,
        SelectedReaderText, SelectedReaderWrite, SelectedWriterImage, SelectedWriterPublication,
    },
    storage::sync::selected::NotebookPhase,
    writer::selected::{
        run_fresh_capture, run_fresh_stock_target, Selection as WriterSelection,
        WriterImageRequest, WriterTargetRequest,
    },
};
use std::cell::{Cell, RefCell};

fn with_ink_context<T>(
    reader: &SelectedAdmission,
    policy: &ReaderPreferences,
    token: &SelectionToken,
    handwriting: Option<&ConfirmedContext>,
    reads: &mut crate::storage::selection::SelectedReadBudget,
    run: impl FnOnce(&Store, &mut crate::storage::selection::SelectedReadBudget) -> Result<T>,
) -> Result<T> {
    let owner = handwriting
        .map(ConfirmedContext::selected_owner)
        .transpose()?;
    let [catalog, preferences] = policy.gates();
    let mut gates = vec![reader, catalog, preferences];
    if let Some(owner) = owner {
        owner.join_gates(&mut gates);
    }
    SelectedAdmission::with_gates(&gates, |store| {
        let _checkpoint = owner
            .map(|owner| owner.verify_locked(store, reads))
            .transpose()?;
        policy.verify_locked(store, reader, token, reads)?;
        run(store, reads)
    })
}

pub(super) fn recognize(
    workflow: &mut Workflow,
    policy: &ReaderPreferences,
    reader: &SelectedAdmission,
    notebook: &Notebook,
    opened: &Opened,
    (display, engine): (&mut Display<'_, '_>, &mut dyn LLMEngine),
    (images, handwriting): (&[String], Option<&ConfirmedContext>),
) -> Result<submission::Routed> {
    let token = opened.binding.selection();
    let submitted = Cell::new(false);
    let interrupted = Cell::new(false);
    let runtime = RefCell::new(workflow);
    let display = RefCell::new(display);
    let submit = |send: &mut dyn FnMut() -> Result<()>| {
        submit_before_heading(
            || {
                let mut reads = policy.reads(ReaderPhase::Submission)?;
                with_ink_context(reader, policy, token, handwriting, &mut reads, |_, _| {
                    policy.require_acquisition_time()?;
                    notebook.check_session(&opened.selection.session)?;
                    runtime.borrow_mut().check_request_progress()?;
                    policy.start_model_wait()?;
                    send()?;
                    submitted.set(true);
                    Ok(())
                })
            },
            || {
                display.borrow_mut().start_heading(
                    &mut runtime.borrow_mut(),
                    &opened.binding,
                    policy,
                    reader,
                    token,
                );
            },
        )
    };
    stock_recognition_inputs(
        engine,
        images,
        handwriting.filter(|context| !context.identity().examples.is_empty()),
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
    display: Display<'_, '_>,
    (observation, png, order): (&SourceObservation, Vec<u8>, Vec<Uuid>),
    engine: &mut impl LLMEngine,
    model: &str,
    (request, guidance, outline): (String, Option<String>, Option<Candidate>),
    handwriting: Option<&ConfirmedContext>,
    save: Option<super::save::Save<'_>>,
) -> Result<()> {
    policy.require_unfenced_document()?;
    crate::writer::validate_request(&request)?;
    let page = selected_stock_page_number(observation, opened.binding.receipt(), &order)?;
    let about = if let Some(outline) = &outline {
        ensure!(
            reader.writer_store().source_target_generation()?.is_some()
                && matches!(
                    outline.understanding,
                    crate::conversation::target::Understanding::Interpreted
                ),
            "Selected stock circle requires the selected target family and a clear outline"
        );
        Some(outline.about()?)
    } else {
        None
    };
    let token = opened.binding.selection();
    let operation = Uuid::new_v4();
    let (accepted, prepared) = {
        let mut reads = policy.reads(ReaderPhase::Result)?;
        with_ink_context(
            reader,
            policy,
            token,
            handwriting,
            &mut reads,
            |store, reads| {
                notebook.check_session(&opened.selection.session)?;
                workflow.check_request_progress()?;
                policy.require_result_time()?;
                ResidentPrepared::new_stock_bound(
                    store,
                    token,
                    (observation, png),
                    &opened.binding,
                    operation,
                    clock_ms()?,
                    Some((request.clone(), order)),
                    reads,
                )?
                .publish_locked(store, token, reads)
            },
        )?
    };
    let preferences = policy.writer_preferences();
    let config = preferences.config();
    let memory = config
        .memory
        .enabled
        .then(|| crate::memory::configured(ledger.store().clone(), &config.memory))
        .transpose()?;
    let runtime = RefCell::new(workflow);
    // Source capture and mode custody outlive foreground moves. The stock
    // input guard still vetoes keyboard output after a move or edit.
    let progress = || {
        runtime.borrow_mut().check_request_progress()?;
        notebook.check_session(&opened.selection.session)
    };
    let report = if let Some(outline) = outline {
        (|| {
            let interpreted = SelectedReaderWrite {
                operation: crate::writer::stage(operation, "target-interpretation"),
                root: prepared.root.clone(),
                user: prepared.user.clone(),
                updated_ms: clock_ms()?,
                text: request.clone(),
                kind: SelectedReaderText::InterpretTarget { candidate: outline },
            };
            let (accepted, prepared, target) = {
                let mut reads = policy.reads(ReaderPhase::Result)?;
                with_ink_context(
                    reader,
                    policy,
                    &accepted,
                    handwriting,
                    &mut reads,
                    |store, reads| {
                        reader.interpret_fresh_writer_locked(
                            store,
                            &accepted,
                            &prepared,
                            &interpreted,
                            reads,
                            &mut || {
                                policy.require_result_time()?;
                                progress()
                            },
                        )
                    },
                )?
            };
            run_fresh_stock_target(
                reader,
                &WriterSelection {
                    accepted,
                    root: prepared.root,
                    refine: None,
                },
                (
                    &WriterTargetRequest {
                        operation,
                        request: request.clone(),
                        target,
                        guidance,
                        model_profile: model.to_owned(),
                    },
                    &prepared.user,
                    save.is_some(),
                ),
                engine,
                preferences,
                memory.as_deref(),
                &mut || false,
                &progress,
            )
        })()
    } else {
        run_fresh_capture(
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
            &mut || false,
            &progress,
        )
    };
    let workflow = runtime.into_inner();
    let Display {
        target,
        input,
        heading,
    } = display;
    let report = match report {
        Ok(report) if report.report.status == crate::writer::Status::Generated => report,
        report => {
            if let Some(target) = target {
                if let Err(error) = present_failure(
                    workflow,
                    reader,
                    policy,
                    opened,
                    target,
                    (input, heading),
                    operation,
                    &request,
                ) {
                    log::debug!(
                        "Selected stock Writer request retained without page feedback: {error:#}"
                    );
                }
            }
            report?;
            return Ok(());
        }
    };
    let Some(SelectedWriterPublication::Published {
        publication,
        acknowledgment,
    }) = report.publication
    else {
        return Ok(());
    };
    let draft = &acknowledgment.written;
    ensure!(
        !publication.replayed
            && draft.conversation == opened.binding.receipt().conversation
            && draft.exchange == operation
            && draft.mode == Mode::Writer
            && draft.role == Role::Assistant
            && draft.outcome == Outcome::Generated,
        "selected stock Writer publication differs from the original operation"
    );
    let (token, message) = if let Some(save) = save {
        let (token, message) = super::save::stock_note(
            ledger,
            (reader, policy),
            &opened.binding,
            publication.token,
            &acknowledgment,
            (notebook, save),
            || {
                crate::note_export::dispatch::ConfiguredDestination::selected(
                    policy.config(),
                    Some(&policy.saved_config_revision()),
                    Some(ledger.store()),
                )
            },
        );
        (token, Some(message))
    } else {
        (publication.token, None)
    };
    let Some(target) = target else {
        return Ok(());
    };
    let markdown = draft
        .text
        .as_deref()
        .context("selected stock Writer draft text missing")?;
    let mut body = crate::conversation_layout::writer_draft_text(markdown, about.as_deref())?;
    let mut fallback = String::from("Full draft saved in Buddy history.\n");
    if let Some(message) = message {
        body.push_str("\n\n");
        body.push_str(message);
        fallback.push_str(message);
        fallback.push('\n');
    }
    if let Err(error) = present(
        workflow,
        reader,
        policy,
        opened,
        target,
        (input, heading),
        (token, operation),
        (&request, &body, &fallback),
    ) {
        log::info!("Selected stock Writer draft retained without a confirmed page save: {error:#}");
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn present_failure(
    workflow: &mut Workflow,
    reader: &SelectedAdmission,
    policy: &ReaderPreferences,
    opened: &Opened,
    target: &StockOutputTarget<'_>,
    (input, heading): (&mut RequestInput, EarlyStockHeading),
    operation: Uuid,
    request: &str,
) -> Result<()> {
    confirm_stock(target.notebook, target.opened, input)?;
    let token = policy.writer_preferences().with_document_phase(
        reader, None, NotebookPhase::Publication, None, None, |store, reads| {
            let snapshot = store.selected_snapshot_with_budget(reader.scope(), crate::storage::MAX_ITEMS, reads)?
                .context("selected stock Writer conversation absent after failure")?.snapshot;
            let projection = SelectedDomainProjection::from_snapshot(&snapshot)?;
            let receipt = opened.binding.receipt();
            let binding_id = Ledger::binding_id(receipt.observed_document, receipt.observed_page);
            ensure!(
                projection.current_reference(Namespace::Conversation, binding_id)?.revision_id
                    == opened.binding.binding_revision(),
                "selected stock Writer binding changed"
            );
            let records = projection.inspect(receipt.conversation)?;
            let latest_request = records.iter().filter_map(|record| match record {
                Record::Turn(turn) if turn.role == Role::User => Some(turn),
                _ => None,
            }).max_by_key(|turn| turn.sequence);
            ensure!(
                latest_request.is_some_and(|turn| turn.exchange == operation && turn.mode == Mode::Writer
                    && turn.text.as_deref() == Some(request))
                    && !records.iter().any(|record| matches!(record, Record::Turn(turn)
                        if turn.exchange == operation && turn.role == Role::Assistant && turn.outcome == Outcome::Generated)),
                "selected stock Writer failure was superseded or already saved a draft"
            );
            Ok(snapshot.token)
        },
    )?;
    let message = super::super::writer::draft_failure_message();
    let notice = format!("A: {message}\n");
    present(
        workflow,
        reader,
        policy,
        opened,
        target,
        (input, heading),
        (token, operation),
        (request, message, &notice),
    )
}

#[allow(clippy::too_many_arguments)]
fn present(
    workflow: &mut Workflow,
    reader: &SelectedAdmission,
    policy: &ReaderPreferences,
    opened: &Opened,
    target: &StockOutputTarget<'_>,
    (input, heading): (&mut RequestInput, EarlyStockHeading),
    (token, operation): (SelectionToken, Uuid),
    (request, body, notice): (&str, &str, &str),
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
    let full = stock_page_text(
        target.inserted && heading.is_none(),
        &format_exchange(request, body),
    );
    let (mut output, notice, before) = StockWrite::prepare_result(
        target,
        workflow,
        input,
        previous.as_ref(),
        heading,
        ResidentOutputText::WriterSourceDraft(notice),
        policy.deadline(),
    )?;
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
                crate::writer::stage(operation, "selected-stock-writer-output"),
                &[catalog.scope(), preference.scope()],
                reads,
            )
        },
    )?;
    confirm_stock(target.notebook, target.opened, input)?;
    output.write(workflow, target, input, &text, before.as_deref())?;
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
