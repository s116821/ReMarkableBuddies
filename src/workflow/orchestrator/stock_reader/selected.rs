//! Stock saved-notebook producer for the selected Reader receiver.
use super::*;
use crate::{
    config::{self, Environment, Overrides},
    conversation::{
        selected_reader_prepare::ResidentPrepared, SelectedAdmission, SelectedBindingCandidate,
    },
    llm::openai::OpenAI,
    storage::{
        selection::SelectionToken,
        sync::{
            selected::{ReaderPhase, ReaderPreferences},
            Worker,
        },
        Store,
    },
    workflow::{
        reader_attempt::Attempt, resident_supervisor::health::ServiceHealth,
        selected_resident_reader::verify_acquisition,
    },
};
use std::{path::Path, sync::Arc};

pub(crate) fn run_selected_stock_reader(
    store: Arc<Store>,
    reader: Arc<SelectedAdmission>,
    config_path: &Path,
    health: Option<ServiceHealth>,
    startup: ReaderPreferences,
    startup_token: SelectionToken,
) -> Result<()> {
    verify_acquisition(&startup, &reader, &startup_token)?;
    stock_memory(&reader, &startup)?;
    let effective = config::resolve(
        startup.config(),
        Overrides::default(),
        Environment::current(),
    )?;
    let mut workflow = Workflow::selected_stock_runtime(
        reader.clone(),
        effective.trigger_corner,
        effective.debug_dump,
    )?;
    if let Some(health) = health {
        workflow.enable_service_health(health)?;
    }
    let notebook = Notebook::installed()?;
    let _worker = Worker::google(store.clone(), startup.config().sync.clone())?;
    let mode = startup.mode_token().clone();
    drop(startup);
    log::info!("RM2 selected stock notebook Reader ready");
    loop {
        let _run = crate::measurement::Run::new();
        let released = workflow.wait_for_stock_reader()?;
        let result = (|| {
            let (policy, token) = ReaderPreferences::open(
                store.clone(),
                config_path.to_owned(),
                &reader,
                released.released_at,
            )?;
            ensure!(
                policy.mode_token() == &mode,
                "selected stock Reader mode changed"
            );
            let effective = config::resolve(
                policy.config(),
                Overrides::default(),
                Environment::current(),
            )?;
            let mut engine = OpenAI::new(
                effective.model,
                effective.key.into_string(),
                effective.base_url,
            )
            .with_single_request();
            receive(
                &mut workflow,
                &Ledger::new(store.clone()),
                &notebook,
                &mut engine,
                policy,
                token,
                released.input,
            )
        })();
        ensure!(
            store.sync_mode_snapshot()?.token == mode,
            "selected stock Reader mode changed"
        );
        if let Err(error) = result {
            log::warn!("Selected stock Reader stopped this request: {error:#}");
            workflow.check_request_progress()?;
        }
    }
}

struct Opened {
    selection: Selection,
    binding: SelectedBindingCandidate,
    fresh: bool,
    history: Option<String>,
}

fn stock_memory(
    reader: &SelectedAdmission,
    policy: &ReaderPreferences,
) -> Result<Option<Arc<dyn crate::memory::Provider>>> {
    let config = &policy.config().memory;
    if !config.enabled {
        return Ok(None);
    }
    ensure!(
        config.selection.is_some(),
        "selected stock Reader requires selected memory configuration"
    );
    let memory = crate::memory::configured(reader.writer_store().clone(), config)?;
    memory.require_selected_reader(reader)?;
    Ok(Some(memory))
}

fn open_bound(
    workflow: &mut Workflow,
    notebook: &Notebook,
    policy: &ReaderPreferences,
    reader: &SelectedAdmission,
    token: &SelectionToken,
    captured: &crate::device::stock_reader::CapturedSource,
    input: RequestInput,
) -> Result<(RequestInput, Opened, SourceObservation)> {
    let source = &captured.selection;
    ensure!(
        policy.admitted_document()? == source.document(),
        "stock source differs from selected Reader document"
    );
    let [catalog, preference] = policy.gates();
    let gates = [reader, catalog, preference];
    let store_owner = reader.writer_store();
    let bound = {
        let mut reads = policy.reads(ReaderPhase::Acquisition)?;
        SelectedAdmission::with_gates(&gates, |store| {
            let snapshot = policy.verify_snapshot_locked(store, reader, token, &mut reads)?;
            let bound = reader.stock_successor_locked(store, token, &source.facts, &mut reads)?;
            if bound.is_none() {
                policy.require_unfenced_document()?;
                ensure!(
                    source.order().last() == Some(&source.page()),
                    "selected stock neighbor is not an admitted Buddy page"
                );
                let (_, prior) = reader.selected_first_page_locked(
                    store,
                    token,
                    &snapshot,
                    (source.document(), source.page()),
                    None,
                    &mut reads,
                )?;
                ensure!(
                    prior.is_empty(),
                    "selected stock source has an earlier binding"
                );
            }
            Ok(bound)
        })?
    };
    let adjacent = bound
        .as_ref()
        .map(|_| {
            let order = source.facts.order();
            let index = order
                .iter()
                .position(|page| *page == source.facts.page().page)
                .context("selected stock source absent from order")?;
            order
                .get(index + 1)
                .copied()
                .context("selected stock neighbor absent from order")
        })
        .transpose()?;
    let mut pin = None;
    let (mut input, selection, operation) = notebook.open_admitted(
        captured,
        input,
        &store_owner.paths.data,
        adjacent,
        policy.acquisition_deadline(),
        &mut || workflow.check_request_progress(),
        &mut |operation| {
            let mut reads = policy.reads(ReaderPhase::Acquisition)?;
            pin = Some(SelectedAdmission::with_gates(&gates, |store| {
                policy.verify_locked(store, reader, token, &mut reads)?;
                policy.require_acquisition_time()?;
                store_owner.pin_selected_effect(
                    token,
                    operation,
                    &[catalog.scope(), preference.scope()],
                    &mut reads,
                )
            })?);
            Ok(())
        },
    )?;
    let observation = SourceObservation {
        document: source.document(),
        page: source.page(),
        session: source.session.clone(),
        visit: source.visit.clone(),
        content_revision: Some(digest(&captured.scene)),
        order_revision: Some(digest(&serde_json::to_vec(&source.order())?)),
        capability_revision: PROCEDURE.into(),
        evidence_procedure: PROCEDURE.into(),
    };
    let fresh = operation.is_some();
    let mut reads = policy.reads(ReaderPhase::Acquisition)?;
    let (binding, prior) = SelectedAdmission::with_gates(&gates, |store| {
        let snapshot = policy.verify_snapshot_locked(store, reader, token, &mut reads)?;
        workflow.check_request_progress()?;
        confirm_stock(notebook, &selection, &mut input)?;
        match (operation, bound) {
            (None, Some((binding, history, _))) => Ok((binding, history)),
            (Some(operation), None) => {
                let initial = notebook.scene(&selection)?;
                ensure!(
                    initial
                        .as_deref()
                        .is_none_or(
                            |scene| native_text::recognizes_empty_scene(scene).unwrap_or(false)
                        ),
                    "Selected stock first page is no longer blank"
                );
                let receipt = BindingReceipt {
                    operation,
                    conversation: crate::writer::stage(operation, "selected-stock-root"),
                    request_fingerprint: digest(&serde_json::to_vec(&observation)?),
                    adapter_fingerprint: PROCEDURE.into(),
                    source: observation.clone(),
                    intended_target: Some(selection.page()),
                    observed_document: selection.document(),
                    observed_page: selection.page(),
                    expected_order: source.order(),
                    observed_order: selection.order(),
                    persisted_revision: revision(initial.as_deref()),
                    observed_ms: clock_ms()?,
                    evidence_origin: PROCEDURE.into(),
                    acquisition: BindingAcquisition::Inserted,
                };
                let binding = reader.publish_stock_first_page_locked(
                    store,
                    snapshot,
                    receipt,
                    &mut reads,
                    &mut || {
                        policy.require_acquisition_time()?;
                        workflow.check_request_progress()?;
                        confirm_stock(notebook, &selection, &mut input)
                    },
                )?;
                Ok((binding, vec![]))
            }
            _ => anyhow::bail!("selected stock opening does not match the accepted binding"),
        }
    })?;
    drop(pin);
    let history = if prior.is_empty() {
        None
    } else {
        let transcript =
            serde_json::to_string(&crate::conversation::receiving::model_history(&prior))?;
        ensure!(
            transcript.len() <= 64 * 1024,
            "selected stock Reader transcript exceeds bound"
        );
        Some(format!("Previous turns are conversation context only. Use the current request and source as authority. Give user corrections priority. Delivery can be unconfirmed.\nPRIOR_CONVERSATION: {transcript}"))
    };
    Ok((
        input,
        Opened {
            selection,
            binding,
            fresh,
            history,
        },
        observation,
    ))
}

fn receive<M: LLMEngine>(
    workflow: &mut Workflow,
    ledger: &Ledger,
    notebook: &Notebook,
    engine: &mut M,
    policy: ReaderPreferences,
    token: SelectionToken,
    mut input: RequestInput,
) -> Result<()> {
    let reader = workflow.selected_admission()?;
    let provider = stock_memory(&reader, &policy)?;
    let preference = policy.config().personalization_snapshot()?;
    let captured = notebook.capture(&mut input)?;
    let (mut input, opened, observation) = open_bound(
        workflow, notebook, &policy, &reader, &token, &captured, input,
    )?;
    let original = crate::retrieval::notebook::saved_render::render_saved_blank_page_rows(
        &captured.scene,
        1872,
    )?;
    let mut png = std::io::Cursor::new(Vec::new());
    image::DynamicImage::ImageRgba8(original).write_to(&mut png, image::ImageFormat::Png)?;
    let png = png.into_inner();
    let (attempt, images) = prepare(
        workflow,
        ledger,
        &reader,
        policy,
        &opened.binding,
        &observation,
        png,
        &mut || confirm_stock(notebook, &opened.selection, &mut input),
    )?;
    answer(
        workflow,
        ledger,
        notebook,
        engine,
        (opened, &mut input),
        attempt,
        &images,
        &preference,
        provider.as_deref(),
    )
}

#[allow(clippy::too_many_arguments)]
fn prepare(
    workflow: &mut Workflow,
    ledger: &Ledger,
    reader: &SelectedAdmission,
    policy: ReaderPreferences,
    binding: &SelectedBindingCandidate,
    observation: &SourceObservation,
    png: Vec<u8>,
    confirm: &mut dyn FnMut() -> Result<()>,
) -> Result<(Attempt, Vec<String>)> {
    let images = Screenshot::reader_images_from_owned_png(&png)?
        .into_iter()
        .map(|bytes| STANDARD.encode(bytes))
        .collect::<Vec<_>>();
    let png_sha256 = digest(&png);
    let (token, acknowledgment) = {
        let token = binding.selection();
        let mut reads = policy.reads(ReaderPhase::Acquisition)?;
        let [catalog, preference] = policy.gates();
        SelectedAdmission::with_gates(&[reader, catalog, preference], |store| {
            policy.verify_locked(store, reader, token, &mut reads)?;
            policy.require_acquisition_time()?;
            workflow.check_request_progress()?;
            confirm()?;
            ResidentPrepared::new_stock_bound(
                store,
                token,
                (observation, png),
                binding,
                Uuid::new_v4(),
                clock_ms()?,
                &mut reads,
            )?
            .publish_locked(store, token, &mut reads)
        })?
    };
    let attempt =
        Attempt::prepare_stock(ledger, workflow, token, acknowledgment, policy, &png_sha256)?;
    Ok((attempt, images))
}

fn confirm_stock(notebook: &Notebook, target: &Selection, input: &mut RequestInput) -> Result<()> {
    input.require_quiet()?;
    ensure!(
        notebook.select_in(&target.session)? == *target,
        "selected stock destination changed"
    );
    input.require_quiet()
}

#[allow(clippy::too_many_arguments)]
fn answer<M: LLMEngine>(
    workflow: &mut Workflow,
    ledger: &Ledger,
    notebook: &Notebook,
    engine: &mut M,
    (opened, input): (Opened, &mut RequestInput),
    mut attempt: Attempt,
    images: &[String],
    preference: &crate::config::PersonalizationSnapshot,
    provider: Option<&dyn crate::memory::Provider>,
) -> Result<()> {
    let reading = recognize(
        ledger,
        engine,
        &mut attempt,
        images,
        &mut || workflow.check_request_progress(),
        &mut || confirm_stock(notebook, &opened.selection, input),
    )?;
    let initial = notebook.scene(&opened.selection)?;
    let target = StockOutputTarget {
        notebook,
        opened: &opened.selection,
        baseline: initial.as_deref(),
        inserted: opened.fresh,
    };
    let staged = if opened.fresh {
        stage_question(
            workflow,
            &target,
            input,
            &mut attempt,
            &opened.binding,
            &reading,
        )
        .inspect_err(|error| {
            log::debug!("Selected stock question kept without page output: {error:#}")
        })
        .ok()
    } else {
        None
    };
    let answer = compose_answer(
        ledger,
        engine,
        &mut attempt,
        &reading,
        images,
        (
            opened.selection.document(),
            preference,
            opened.history.as_deref(),
        ),
        provider,
        &mut || workflow.check_request_progress(),
    )?;
    if let Some((output, prefix)) = staged {
        if let Err(error) = finish_page(
            workflow,
            &target,
            input,
            &attempt,
            &opened.binding,
            output,
            &prefix,
            &answer,
        ) {
            log::debug!("Selected stock answer retained without confirmed page save: {error:#}");
        }
    }
    Ok(())
}

fn recognize<M: LLMEngine>(
    ledger: &Ledger,
    engine: &mut M,
    attempt: &mut Attempt,
    images: &[String],
    progress: &mut dyn FnMut() -> Result<()>,
    confirm: &mut dyn FnMut() -> Result<()>,
) -> Result<AnalysisResult> {
    engine.clear_content();
    engine.add_text_content(&ordinary_pdf::analysis_prompt(true, true, true));
    engine.add_text_content(crate::conversation::target::GEOMETRY_CONTRACT);
    for image in images {
        engine.add_image_content(image);
    }
    let response = attempt.selected_first_answer()?.execute_model_with_guard(
        engine,
        &mut || {
            attempt.model_progress()?;
            progress()
        },
        None,
        confirm,
    );
    engine.clear_content();
    let reading = stock_recognition::<M>(&response?)?;
    attempt.interpret_with_selection(ledger, &reading.question, None)?;
    Ok(reading)
}

#[allow(clippy::too_many_arguments)]
fn compose_answer<M: LLMEngine>(
    ledger: &Ledger,
    engine: &mut M,
    attempt: &mut Attempt,
    reading: &AnalysisResult,
    images: &[String],
    (document, preference, history): (Uuid, &crate::config::PersonalizationSnapshot, Option<&str>),
    provider: Option<&dyn crate::memory::Provider>,
    progress: &mut dyn FnMut() -> Result<()>,
) -> Result<String> {
    let memory = provider
        .map(|provider| {
            let mut query = crate::memory::Query::new(reading.question.clone(), clock_ms()?);
            query.document = Some(document);
            let view = attempt.query_memory(provider, &query)?;
            ensure!(
                view.selected()
                    && matches!(
                        view.status,
                        crate::memory::Status::Complete | crate::memory::Status::Partial
                    ),
                "Selected stock Reader memory unavailable"
            );
            Ok::<_, anyhow::Error>((provider, view))
        })
        .transpose()?;
    let memory = memory.as_ref().map(|(provider, view)| (*provider, view));
    let usable = memory
        .map(|(_, view)| view)
        .filter(|view| !view.context.facts.is_empty());
    let answer = crate::memory::context::answer_with_resident_handoff(
        engine,
        &reading.question,
        images,
        usable,
        preference,
        history,
        &mut || {
            attempt.model_progress()?;
            progress()
        },
        &mut |engine, progress| {
            attempt.selected_first_answer()?.execute_model_with_guard(
                engine,
                progress,
                memory,
                &mut || Ok(()),
            )
        },
    )?;
    let text = Workflow::with_source_description(answer.clone(), reading.about.as_deref());
    attempt.generated_with_memory(ledger, text, memory)?;
    Ok(answer)
}

fn stage_question(
    workflow: &mut Workflow,
    target: &StockOutputTarget<'_>,
    input: &mut RequestInput,
    attempt: &mut Attempt,
    binding: &SelectedBindingCandidate,
    reading: &AnalysisResult,
) -> Result<(StockWrite, String)> {
    use crate::workflow::resident_source::SelectedFirstOutputTarget;
    confirm_stock(target.notebook, target.opened, input)?;
    ensure!(
        target.previous()?.is_none()
            && revision(target.baseline) == binding.receipt().persisted_revision,
        "selected stock first scene changed"
    );
    let (mut output, prefix) = StockWrite::prepare_reader(
        target,
        input,
        true,
        ResidentOutputText::ReaderQuestion {
            question: &reading.question,
            about: reading.resident_about(true),
        },
    )?;
    let proof = SelectedFirstOutputTarget::for_stock(binding, target.opened)?;
    let (written, token) = {
        let (pin, token) = attempt
            .selected_first_answer()?
            .start_first_question(binding, &proof)?;
        let written = confirm_stock(target.notebook, target.opened, input).and_then(|()| {
            output.write(
                workflow,
                target,
                input,
                &prefix,
                target.revision().as_deref(),
            )
        });
        drop(pin);
        (written, token)
    };
    attempt.accept_selected_first_question(token)?;
    written?;
    Ok((output, prefix))
}

#[allow(clippy::too_many_arguments)]
fn finish_page(
    workflow: &mut Workflow,
    target: &StockOutputTarget<'_>,
    input: &mut RequestInput,
    attempt: &Attempt,
    binding: &SelectedBindingCandidate,
    mut output: StockWrite,
    prefix: &str,
    answer: &str,
) -> Result<()> {
    use crate::workflow::resident_source::SelectedFirstOutputTarget;
    let selected = attempt.selected_first_answer()?;
    let end = selected
        .output_deadline()?
        .min(Instant::now() + SAVE_BUDGET);
    let tail = format_answer_after_question(answer);
    let full = format!("{prefix}{tail}");
    output.check_text(&full)?;
    let before = output.wait_for_text(target, None, prefix, end, &mut || {
        workflow.check_request_progress()?;
        confirm_stock(target.notebook, target.opened, input)
    })?;
    let proof = SelectedFirstOutputTarget::for_stock(binding, target.opened)?;
    let (pin, pending) = selected.start_first_output(binding, &proof)?;
    confirm_stock(target.notebook, target.opened, input)?;
    output.write(workflow, target, input, &tail, Some(&before))?;
    let saved = output.wait_for_text(target, None, &full, end, &mut || {
        workflow.check_request_progress()?;
        confirm_stock(target.notebook, target.opened, input)
    })?;
    confirm_stock(target.notebook, target.opened, input)?;
    // The live effect pin admits only the Pending operation. Settlement
    // rechecks the exact Pending token and original turn before its own commit.
    drop(pin);
    pending.complete(SourceObservation {
        document: target.opened.document(),
        page: target.opened.page(),
        session: target.opened.session.clone(),
        visit: target.opened.visit.clone(),
        content_revision: Some(saved),
        order_revision: Some(digest(&serde_json::to_vec(&target.opened.order())?)),
        capability_revision: PROCEDURE.into(),
        evidence_procedure: SAVE_PROCEDURE.into(),
    })?;
    Ok(())
}

#[cfg(test)]
pub(crate) fn run_selected_stock_fixture(
    reader: Arc<SelectedAdmission>,
    policy: ReaderPreferences,
    token: SelectionToken,
    receipt: BindingReceipt,
    engine: &mut impl LLMEngine,
    validate_handoff: &mut dyn FnMut() -> Result<()>,
) -> Result<()> {
    let store = reader.writer_store().clone();
    let ledger = Ledger::new(store);
    let mut workflow = Workflow::selected_owned_reader_fixture(reader.clone());
    let source = receipt.source.clone();
    let preference = policy.config().personalization_snapshot()?;
    let provider = stock_memory(&reader, &policy)?.context("fixture memory disabled")?;
    let binding = {
        let mut reads = policy.reads(ReaderPhase::Acquisition)?;
        let [catalog, preference] = policy.gates();
        SelectedAdmission::with_gates(&[reader.as_ref(), catalog, preference], |store| {
            let snapshot = policy.verify_snapshot_locked(store, &reader, &token, &mut reads)?;
            reader.publish_stock_first_page_locked(
                store,
                snapshot,
                receipt,
                &mut reads,
                &mut || Ok(()),
            )
        })?
    };
    let scene = include_bytes!("../../../../../tests/fixtures/notebook-ink/pens-small.rm");
    ensure!(
        source.content_revision.as_deref() == Some(digest(scene).as_str()),
        "fixture stock scene revision differs"
    );
    let mut png = std::io::Cursor::new(Vec::new());
    let image =
        crate::retrieval::notebook::saved_render::render_saved_blank_page_rows(scene, 1872)?;
    image::DynamicImage::ImageRgba8(image).write_to(&mut png, image::ImageFormat::Png)?;
    let (mut attempt, images) = prepare(
        &mut workflow,
        &ledger,
        &reader,
        policy,
        &binding,
        &source,
        png.into_inner(),
        &mut || Ok(()),
    )?;
    let reading = recognize(
        &ledger,
        engine,
        &mut attempt,
        &images,
        &mut || Ok(()),
        validate_handoff,
    )?;
    compose_answer(
        &ledger,
        engine,
        &mut attempt,
        &reading,
        &images,
        (source.document, &preference, None),
        Some(provider.as_ref()),
        &mut || Ok(()),
    )?;
    Ok(())
}
