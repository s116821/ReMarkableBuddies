//! Stock saved-notebook producer for the selected Reader and Writer receivers.
use super::*;
use crate::{
    config::{self, Environment, Overrides},
    conversation::{
        selected_reader_output::feedback::FailureReply, selected_reader_prepare::ResidentPrepared,
        SelectedAdmission, SelectedBindingCandidate,
    },
    handwriting::ConfirmedContext,
    llm::openai::OpenAI,
    storage::{
        selection::{SelectedEffectPin, SelectedReadBudget, SelectionToken},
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
use std::{cell::RefCell, path::Path, sync::Arc};

mod save;
mod typed;
pub use typed::{SharedStockReader, SharedStockSave};
mod writer;
#[cfg(test)]
pub(crate) mod writer_fixture;

pub(super) fn pin_output<'a, T>(
    reader: &'a SelectedAdmission,
    policy: &ReaderPreferences,
    token: &SelectionToken,
    operation: Uuid,
    claim: impl FnOnce(&Store, &mut SelectedReadBudget) -> Result<T>,
) -> Result<(SelectedEffectPin<'a>, T)> {
    let mut reads = policy.reads(ReaderPhase::Result)?;
    let [catalog, preference] = policy.gates();
    SelectedAdmission::with_gates(&[reader, catalog, preference], |store| {
        policy.verify_locked(store, reader, token, &mut reads)?;
        policy.require_result_time()?;
        let pin = reader.writer_store().pin_selected_effect(
            token,
            operation,
            &[catalog.scope(), preference.scope()],
            &mut reads,
        )?;
        Ok((pin, claim(store, &mut reads)?))
    })
}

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
    log::info!("RM2 selected stock notebook service ready");
    loop {
        let _run = crate::measurement::Run::new();
        let released = workflow.wait_for_stock_reader(|| {})?;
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
            if released.gesture == ResidentGesture::BlankStart {
                return blank_start(
                    &mut workflow,
                    &notebook,
                    &policy,
                    &reader,
                    &token,
                    released.input,
                );
            }
            let effective = config::resolve(
                policy.config(),
                Overrides::default(),
                Environment::current(),
            )?;
            let model = effective.model.clone();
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
                (&mut engine, &model),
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

impl Opened {
    // An interrupted blank start can leave a binding with its original,
    // verified empty scene. A new question can supply the missing title.
    fn original_empty_scene(&self, target: &StockOutputTarget<'_>) -> bool {
        self.history.is_none()
            && unchanged_blank(&self.binding.receipt().persisted_revision, target.baseline)
    }

    fn prewrite(
        &self,
        target: &StockOutputTarget<'_>,
        previous: Option<&native_text::NativeText>,
    ) -> Result<crate::workflow::resident_source::SelectedFirstOutputTarget> {
        use crate::workflow::resident_source::SelectedFirstOutputTarget;
        if target.inserted {
            ensure!(
                previous.is_none()
                    && revision(target.baseline) == self.binding.receipt().persisted_revision,
                "selected stock first scene changed"
            );
        } else {
            ensure!(
                previous.is_some() || self.original_empty_scene(target),
                "selected reused stock page lacks a saved heading"
            );
            if let Some(revision) = target.revision() {
                return SelectedFirstOutputTarget::for_reused_stock(
                    &self.binding,
                    target.opened,
                    &revision,
                );
            }
        }
        // Without a saved scene there is no digest for a reuse proof. Require
        // the original session and complete page order, just as on first open.
        SelectedFirstOutputTarget::for_stock(&self.binding, target.opened)
    }
}

fn unchanged_blank(initial: &str, scene: Option<&[u8]>) -> bool {
    revision(scene) == initial
        && scene.is_none_or(|bytes| native_text::recognizes_empty_scene(bytes).unwrap_or(false))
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

fn blank_start(
    workflow: &mut Workflow,
    notebook: &Notebook,
    policy: &ReaderPreferences,
    reader: &SelectedAdmission,
    token: &SelectionToken,
    mut input: RequestInput,
) -> Result<()> {
    let (source, scene) = notebook.observe_blank_start(&mut input)?;
    if blank_on_current(policy, reader, token, &source)? {
        return require_target(workflow, notebook, &source, &mut input);
    }
    open_bound(
        workflow,
        notebook,
        policy,
        reader,
        token,
        Opening::Blank(&source, scene.as_deref()),
        input,
    )?;
    Ok(())
}

fn blank_on_current(
    policy: &ReaderPreferences,
    reader: &SelectedAdmission,
    token: &SelectionToken,
    source: &Selection,
) -> Result<bool> {
    let [catalog, preference] = policy.gates();
    let current = SelectedAdmission::with_gates(&[reader, catalog, preference], |store| {
        let mut reads = policy.reads(ReaderPhase::Acquisition)?;
        let snapshot = policy.verify_snapshot_locked(store, reader, token, &mut reads)?;
        reader.current_stock_conversation(&snapshot, source.document(), source.page())
    })?;
    // The store index also contains selected bindings. Only an ordinary
    // source needs to be clear of historical or unselected owners.
    if !current {
        require_unbound_stock_source(reader.writer_store(), source)?;
    }
    Ok(current)
}

enum Opening<'a> {
    Question(&'a crate::device::stock_reader::CapturedSource),
    Blank(&'a Selection, Option<&'a [u8]>),
}

fn open_bound(
    workflow: &mut Workflow,
    notebook: &Notebook,
    policy: &ReaderPreferences,
    reader: &SelectedAdmission,
    token: &SelectionToken,
    opening: Opening<'_>,
    mut input: RequestInput,
) -> Result<(RequestInput, Opened, SourceObservation)> {
    let (source, scene, captured) = match opening {
        Opening::Question(capture) => (
            &capture.selection,
            Some(capture.scene.as_slice()),
            Some(capture),
        ),
        Opening::Blank(source, scene) => (source, scene, None),
    };
    ensure!(
        policy.admitted_document()? == source.document(),
        "stock source differs from selected Reader document"
    );
    let [catalog, preference] = policy.gates();
    let gates = [reader, catalog, preference];
    let store_owner = reader.writer_store();
    let (bound, history) = {
        let mut reads = policy.reads(ReaderPhase::Acquisition)?;
        SelectedAdmission::with_gates(&gates, |store| {
            let snapshot = policy.verify_snapshot_locked(store, reader, token, &mut reads)?;
            let bound = reader.stock_successor_locked(
                store,
                token,
                &snapshot,
                &source.facts,
                &mut reads,
            )?;
            let history = if bound.is_none() {
                policy.require_unfenced_document()?;
                let neighbor = source
                    .order()
                    .windows(2)
                    .find_map(|pair| (pair[0] == source.page()).then_some(pair[1]));
                let (_, prior) = reader.selected_first_page_locked(
                    store,
                    token,
                    &snapshot,
                    (source.document(), source.page()),
                    neighbor,
                    &mut reads,
                )?;
                prior
            } else {
                Vec::new()
            };
            Ok((bound, history))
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
    let after_deleted = if bound.is_none() {
        deleted_predecessor(notebook, source, &store_owner.paths.data, &history)?
    } else {
        None
    };
    let blank_output = if let Some(capture) = captured {
        notebook.check_captured_pdf(capture)?;
        None
    } else if adjacent.is_none() {
        ensure!(
            source.order().last() == Some(&source.page()),
            "Shared stock blank start requires an existing conversation or the last page"
        );
        Some(StockWrite::prepare_at(
            notebook.scene_path(source)?,
            &mut input,
            true,
            ResidentOutputText::Plain(""),
        )?)
    } else {
        None
    };
    let mut pin = None;
    let (mut input, selection, operation) = notebook.open_admitted(
        (source, scene),
        input,
        &store_owner.paths.data,
        (adjacent, after_deleted),
        policy.acquisition_deadline(),
        &mut || workflow.check_request_progress(),
        &mut |operation| {
            if let Some(deleted) = after_deleted {
                ensure!(
                    notebook.confirms_page_deleted(source, deleted)?,
                    "selected stock predecessor deletion changed"
                );
            }
            if let Some((claimed, _)) = &pin {
                ensure!(
                    *claimed == operation,
                    "selected stock opening operation changed"
                );
                return policy.require_acquisition_time();
            }
            let mut reads = policy.reads(ReaderPhase::Acquisition)?;
            let effect = SelectedAdmission::with_gates(&gates, |store| {
                policy.verify_locked(store, reader, token, &mut reads)?;
                policy.require_acquisition_time()?;
                store_owner.pin_selected_effect(
                    token,
                    operation,
                    &[catalog.scope(), preference.scope()],
                    &mut reads,
                )
            })?;
            pin = Some((operation, effect));
            Ok(())
        },
    )?;
    if let Some(capture) = captured {
        notebook.check_captured_pdf(capture)?;
    }
    let observation = SourceObservation {
        document: source.document(),
        page: source.page(),
        session: source.session.clone(),
        visit: source.visit.clone(),
        content_revision: match captured {
            Some(capture) => Some(capture.revision()?),
            None => scene.map(digest),
        },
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
                    &history,
                    &mut reads,
                    &mut || {
                        policy.require_acquisition_time()?;
                        workflow.check_request_progress()?;
                        confirm_stock(notebook, &selection, &mut input)
                    },
                )?;
                Ok((binding, Default::default()))
            }
            _ => anyhow::bail!("selected stock opening does not match the accepted binding"),
        }
    })?;
    drop(pin);
    if let Some((mut output, text)) = blank_output {
        use crate::workflow::resident_source::SelectedFirstOutputTarget;
        SelectedFirstOutputTarget::for_stock(&binding, &selection)?;
        let initial = notebook.scene(&selection)?;
        ensure!(
            fresh && revision(initial.as_deref()) == binding.receipt().persisted_revision,
            "Shared blank page changed before its heading was written"
        );
        let target = StockOutputTarget {
            notebook,
            opened: &selection,
            baseline: initial.as_deref(),
            inserted: true,
        };
        let pin = pin_stock_feedback(policy, reader, binding.selection())?;
        output.write_blank(workflow, &target, &mut input, &text)?;
        drop(pin);
        let end = policy.result_deadline().min(Instant::now() + SAVE_BUDGET);
        output.wait_for_submitted_text(&target, None, &text, end, &mut || {
            workflow.check_request_progress()?;
            notebook.check_session(&selection.session)
        })?;
    }
    let history = if captured.is_some() {
        prior.reader_history_prompt()?
    } else {
        None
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

fn deleted_predecessor(
    notebook: &Notebook,
    source: &Selection,
    data: &Path,
    history: &[BindingReceipt],
) -> Result<Option<Uuid>> {
    use crate::device::stock_notebook::retained_operation;
    let mut prior = None;
    let mut remaining = history.iter().collect::<Vec<_>>();
    while !remaining.is_empty() {
        let operation = retained_operation(data, &source.facts, prior)?
            .flatten()
            .context("selected stock prior append has no exact local journal")?;
        let index = remaining
            .iter()
            .position(|receipt| receipt.operation == operation)
            .context("selected stock prior journal has no matching binding")?;
        let receipt = remaining.remove(index);
        prior = Some(replacement::deleted_target(
            &source.facts,
            receipt,
            |page| notebook.confirms_page_deleted(source, page),
        )?);
    }
    Ok(prior)
}

// The blank scene belongs to the opening, even if the heading has already
// saved by the time routing completes. Keep the keyboard and watcher together.
struct Display<'request, 'page> {
    target: Option<&'request StockOutputTarget<'page>>,
    input: &'request mut RequestInput,
    heading: EarlyStockHeading,
}

impl Display<'_, '_> {
    fn start_heading(
        &mut self,
        workflow: &mut Workflow,
        binding: &SelectedBindingCandidate,
        policy: &ReaderPreferences,
        reader: &SelectedAdmission,
        token: &SelectionToken,
    ) {
        let Some(target) = self.target.filter(|target| target.inserted) else {
            return;
        };
        let start = (|| {
            use crate::workflow::resident_source::SelectedFirstOutputTarget;
            ensure!(
                revision(target.baseline) == binding.receipt().persisted_revision,
                "selected stock heading scene changed"
            );
            SelectedFirstOutputTarget::for_stock(binding, target.opened)?;
            confirm_stock(target.notebook, target.opened, self.input)?;
            let _pin = pin_stock_feedback(policy, reader, token)?;
            self.heading = StockWrite::start_heading(workflow, target, self.input);
            Ok::<_, anyhow::Error>(())
        })();
        if let Err(error) = start {
            log::debug!("Selected stock heading remained unwritten: {error:#}");
        }
    }
}

fn receive<M: LLMEngine>(
    workflow: &mut Workflow,
    ledger: &Ledger,
    notebook: &Notebook,
    (engine, model): (&mut M, &str),
    policy: ReaderPreferences,
    token: SelectionToken,
    mut input: RequestInput,
) -> Result<()> {
    let reader = workflow.selected_admission()?;
    let provider = stock_memory(&reader, &policy)?;
    let preference = policy.config().personalization_snapshot()?;
    let captured = notebook.capture(&mut input)?;
    super::require_unbound_stock_source(ledger.store(), &captured.selection)?;
    let (mut input, opened, mut observation) = open_bound(
        workflow,
        notebook,
        &policy,
        &reader,
        &token,
        Opening::Question(&captured),
        input,
    )?;
    let rendered = stock_source_images(&captured, policy.acquisition_deadline(), &mut || {
        workflow.check_request_progress()
    });
    let scene = notebook.scene(&opened.selection).ok();
    let target = scene.as_ref().map(|scene| StockOutputTarget {
        notebook,
        opened: &opened.selection,
        baseline: scene.as_deref(),
        inserted: opened.fresh,
    });
    let (page, paper_revision) = report_stock_source_failure(rendered, || {
        use crate::workflow::resident_source::SelectedFirstOutputTarget;
        workflow.check_request_progress()?;
        policy.require_acquisition_time()?;
        confirm_stock(notebook, &opened.selection, &mut input)?;
        let target = target
            .as_ref()
            .context("Selected stock destination unreadable")?;
        if opened.fresh {
            SelectedFirstOutputTarget::for_stock(&opened.binding, &opened.selection)?;
            ensure!(
                revision(target.baseline) == opened.binding.receipt().persisted_revision,
                "Selected stock source failure destination changed"
            );
        } else {
            policy.require_unfenced_document()?;
            ensure!(
                opened.binding.binding_actor() == reader.writer_store().actor_id,
                "Reused stock conversation belongs to another tablet"
            );
            SelectedFirstOutputTarget::for_reused_stock(
                &opened.binding,
                &opened.selection,
                &target.revision().context("Reused stock scene absent")?,
            )?;
        }
        let _pin = pin_stock_feedback(&policy, &reader, opened.binding.selection())?;
        present_source_failure(workflow, target, &mut input)
    })?;
    if let Some(revision) = paper_revision {
        observation.content_revision = Some(revision);
    }
    let handwriting =
        capture_stock_handwriting(&page, &policy, &reader, opened.binding.selection())?;
    let StockSourceImages { png, views } = page;
    let images = views
        .into_iter()
        .map(|bytes| STANDARD.encode(bytes))
        .collect::<Vec<_>>();
    let mut display = Display {
        target: target.as_ref(),
        input: &mut input,
        heading: None,
    };
    let routed = if policy.config().admits_writer(false) {
        let token = opened.binding.selection();
        let heading = |workflow: &mut Workflow| {
            display.start_heading(workflow, &opened.binding, &policy, &reader, token);
        };
        match writer::recognize(
            workflow,
            &policy,
            &reader,
            || notebook.check_session(&opened.selection.session),
            (token, opened.history.as_deref()),
            (heading, engine),
            (&images, handwriting.as_ref()),
        ) {
            Ok(submission::Routed::Reader(reading)) => Some(Ok(reading)),
            Ok(submission::Routed::Note {
                request,
                guidance,
                action,
            }) => {
                if let Some(draft) = action.into_draft() {
                    let save = draft.export.map(|choice| save::Save {
                        choice,
                        regional: draft.outline.is_some(),
                        capture: &captured,
                    });
                    return writer::draft(
                        workflow,
                        ledger,
                        &reader,
                        &policy,
                        notebook,
                        &opened,
                        display,
                        (&observation, png, captured.selection.order()),
                        engine,
                        model,
                        (request, guidance, draft.outline),
                        handwriting.as_ref(),
                        save,
                    );
                }
                Some(Err(RequestFailure(AttemptReason::UnclearRequest).into()))
            }
            Err(error) if error.is::<RequestFailure>() => Some(Err(error)),
            Err(error) => return Err(error),
        }
    } else {
        None
    };
    let attempt = prepare(
        workflow,
        ledger,
        &reader,
        (policy, handwriting),
        &opened.binding,
        &observation,
        (png, routed.is_some()),
    )?;
    answer(
        workflow,
        ledger,
        notebook,
        engine,
        (&opened, display),
        attempt,
        (&images, routed),
        &preference,
        provider.as_deref(),
    )
}

fn capture_stock_handwriting(
    page: &StockSourceImages,
    policy: &ReaderPreferences,
    reader: &SelectedAdmission,
    token: &SelectionToken,
) -> Result<Option<ConfirmedContext>> {
    if !policy.config().handwriting.enabled {
        return Ok(None);
    }
    let targets = std::iter::once(digest(&page.png))
        .chain(page.views.iter().map(|view| digest(view)))
        .collect();
    policy
        .capture_handwriting(reader, token, &targets)?
        .map(|capture| {
            ensure!(
                capture.selection.status() != "partial-empty",
                "selected handwriting context incomplete"
            );
            Ok(capture.context)
        })
        .transpose()
}

fn prepare(
    workflow: &mut Workflow,
    ledger: &Ledger,
    reader: &SelectedAdmission,
    (policy, handwriting): (ReaderPreferences, Option<ConfirmedContext>),
    binding: &SelectedBindingCandidate,
    observation: &SourceObservation,
    (png, routed): (Vec<u8>, bool),
) -> Result<Attempt> {
    let png_sha256 = digest(&png);
    let (token, acknowledgment) = {
        let token = binding.selection();
        let phase = if routed {
            ReaderPhase::Result
        } else {
            ReaderPhase::Acquisition
        };
        let mut reads = policy.reads(phase)?;
        let [catalog, preference] = policy.gates();
        SelectedAdmission::with_gates(&[reader, catalog, preference], |store| {
            policy.verify_locked(store, reader, token, &mut reads)?;
            policy.require_phase_time(phase)?;
            workflow.check_request_progress()?;
            // The opening already confirmed this binding. The retained
            // source and current selected token own Prepare after navigation.
            ResidentPrepared::new_stock_bound(
                store,
                token,
                (observation, png),
                binding,
                Uuid::new_v4(),
                clock_ms()?,
                None,
                &mut reads,
            )?
            .publish_locked(store, token, &mut reads)
        })?
    };
    Attempt::prepare_stock(
        ledger,
        workflow,
        token,
        acknowledgment,
        policy,
        (&png_sha256, routed),
        handwriting,
    )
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
    (opened, mut display): (&Opened, Display<'_, '_>),
    mut attempt: Attempt,
    (images, routed): (&[String], Option<Result<String>>),
    preference: &crate::config::PersonalizationSnapshot,
    provider: Option<&dyn crate::memory::Provider>,
) -> Result<()> {
    let runtime = RefCell::new(workflow);
    let interpretation = recognize_for_display(
        ledger,
        engine,
        &mut attempt,
        &opened.binding,
        (images, opened.history.as_deref(), routed),
        &mut || runtime.borrow_mut().check_request_progress(),
        &mut || notebook.check_session(&opened.selection.session),
        |policy, reader, token| {
            display.start_heading(
                &mut runtime.borrow_mut(),
                &opened.binding,
                policy,
                reader,
                token,
            );
        },
    )?;
    let workflow = runtime.into_inner();
    let Display {
        target,
        input,
        mut heading,
    } = display;
    let (reading, intent) = match interpretation {
        StockRecognition::Read(BoundAnalysis::Answer { reading, .. }, intent) => (reading, intent),
        StockRecognition::Read(BoundAnalysis::MarkedOnly { .. }, _) => {
            let failure = attempt
                .selected_first_answer()?
                .retain_first_request_failure(&opened.binding, AttemptReason::UnclearRequest)?;
            return present_feedback(
                workflow,
                target,
                (input, heading),
                &attempt,
                opened,
                Feedback::Failed(&failure),
            );
        }
        StockRecognition::Failed(failure) => {
            return present_feedback(
                workflow,
                target,
                (input, heading),
                &attempt,
                opened,
                Feedback::Failed(&failure),
            );
        }
    };
    // Only a known refusal before question input can use the original scene.
    let notice = target.and_then(|target| {
        stock_question_notice(
            heading.is_none() && (target.inserted || opened.original_empty_scene(target)),
            &reading.question,
        )
    });
    let staged = target.and_then(|target| {
        if notice.is_some() {
            return None;
        }
        (|| {
            if let Some(Ok(output)) = heading.as_mut() {
                confirm_stock(target.notebook, target.opened, input)?;
                if !output.observe_heading(target)? {
                    return Ok(None);
                }
            }
            stage_question(
                workflow,
                target,
                (input, heading.take()),
                &mut attempt,
                opened,
                &reading,
            )
            .map(Some)
        })()
        .inspect_err(|error| {
            log::debug!("Selected stock question kept without page output: {error:#}");
        })
        .ok()
        .flatten()
    });
    let answer = compose_answer(
        ledger,
        engine,
        &mut attempt,
        &opened.binding,
        (&reading, intent),
        images,
        (
            opened.selection.document(),
            preference,
            opened.history.as_deref(),
        ),
        provider,
        |text| {
            notice.is_none()
                && staged
                    .as_ref()
                    .map(|(output, _)| output)
                    .or_else(|| heading.as_ref().and_then(|heading| heading.as_ref().ok()))
                    .is_some_and(|output| output.supports_text(text))
        },
        &mut || {
            workflow.check_request_progress()?;
            notebook.check_session(&opened.selection.session)
        },
    )?;
    let Some(target) = target else {
        return Ok(());
    };
    if let Some(text) = notice {
        let feedback = match &answer {
            StockAnswer::Generated { .. } => Feedback::Saved(text),
            StockAnswer::Failed(failure) => Feedback::Failed(failure),
        };
        return present_feedback(
            workflow,
            Some(target),
            (input, heading),
            &attempt,
            opened,
            feedback,
        );
    }
    if let Some((mut output, prefix)) = staged {
        let display = match answer {
            StockAnswer::Generated { tail, notice } => finish_page(
                workflow,
                target,
                input,
                &attempt,
                &opened.binding,
                output,
                (&prefix, None),
                (&tail, notice),
            ),
            StockAnswer::Failed(failed) => (|| {
                ensure!(
                    failed.question.as_deref() == Some(reading.question.as_str()),
                    "selected stock failure differs from its staged question"
                );
                let message =
                    crate::conversation_feedback::describe_reason(&failed.reason, false).2;
                let tail = format_answer_after_question(message);
                let selected = attempt.selected_first_answer()?;
                let end = selected
                    .output_deadline()?
                    .min(Instant::now() + SAVE_BUDGET);
                let previous = target.previous()?;
                let before =
                    output.wait_for_text(target, previous.as_ref(), &prefix, end, &mut || {
                        workflow.check_request_progress()?;
                        confirm_stock(notebook, &opened.selection, input)
                    })?;
                let pin = pin_stock_failure(&attempt, &failed)?;
                output.write(workflow, target, input, &tail, Some(&before))?;
                drop(pin);
                output.wait_for_text(
                    target,
                    previous.as_ref(),
                    &(prefix + &tail),
                    end,
                    &mut || {
                        workflow.check_request_progress()?;
                        confirm_stock(notebook, &opened.selection, input)
                    },
                )?;
                Ok(())
            })(),
        };
        if let Err(error) = display {
            log::debug!("Selected stock reply retained without confirmed page save: {error:#}");
        }
        return Ok(());
    }
    if let Some(heading) = heading {
        let display = match answer {
            StockAnswer::Generated { tail, notice } => (|| {
                let end = attempt.selected_first_answer()?.output_deadline()?;
                let (output, prefix, before) = StockWrite::prepare_result(
                    target,
                    workflow,
                    input,
                    None,
                    Some(heading),
                    ResidentOutputText::ReaderQuestion {
                        question: &reading.question,
                        about: reading.resident_about(true),
                    },
                    end,
                )?;
                let before = before.context("selected stock heading save absent")?;
                finish_page(
                    workflow,
                    target,
                    input,
                    &attempt,
                    &opened.binding,
                    output,
                    (&prefix, Some(&before)),
                    (&tail, notice),
                )
            })(),
            StockAnswer::Failed(failed) => present_feedback(
                workflow,
                Some(target),
                (input, Some(heading)),
                &attempt,
                opened,
                Feedback::Failed(&failed),
            ),
        };
        if let Err(error) = display {
            log::debug!("Selected stock reply retained without confirmed page save: {error:#}");
        }
    }
    Ok(())
}

enum StockRecognition {
    Read(BoundAnalysis, Option<Intent>),
    Failed(FailureReply),
}

#[cfg(test)]
fn recognize<M: LLMEngine>(
    ledger: &Ledger,
    engine: &mut M,
    attempt: &mut Attempt,
    binding: &SelectedBindingCandidate,
    (images, history, routed): (&[String], Option<&str>, Option<Result<String>>),
    progress: &mut dyn FnMut() -> Result<()>,
    confirm: &mut dyn FnMut() -> Result<()>,
) -> Result<StockRecognition> {
    recognize_for_display(
        ledger,
        engine,
        attempt,
        binding,
        (images, history, routed),
        progress,
        confirm,
        |_, _, _| {},
    )
}

#[allow(clippy::too_many_arguments)]
fn recognize_for_display<M: LLMEngine>(
    ledger: &Ledger,
    engine: &mut M,
    attempt: &mut Attempt,
    binding: &SelectedBindingCandidate,
    (images, history, routed): (&[String], Option<&str>, Option<Result<String>>),
    progress: &mut dyn FnMut() -> Result<()>,
    confirm: &mut dyn FnMut() -> Result<()>,
    mut heading: impl FnMut(&ReaderPreferences, &SelectedAdmission, &SelectionToken),
) -> Result<StockRecognition> {
    let response = if let Some(routed) = routed {
        // The shared router already decoded the reading from its intent object.
        routed
    } else {
        stock_recognition_inputs(
            engine,
            images,
            attempt.selected_handwriting(),
            history,
            None,
        )?;
        let selected = attempt.selected_first_answer()?;
        let raw = selected.run_model_with_guard(
            &mut || {
                attempt.model_progress()?;
                progress()
            },
            None,
            confirm,
            |progress, handoff, deadline| {
                engine.execute_with_deadline(
                    progress,
                    &mut |submit| {
                        submit_before_heading(
                            || handoff(submit),
                            || {
                                if let (Ok((policy, reader)), Ok(token)) = (
                                    selected.first_output_admission(),
                                    selected.stock_heading_selection(),
                                ) {
                                    heading(policy, reader, token);
                                }
                            },
                        )
                    },
                    deadline,
                )
            },
        );
        raw.and_then(|raw| parse_stock_reader_metadata(&raw))
    };
    engine.clear_content();
    match response.and_then(|reading| stock_interpretation::<M>(&reading)) {
        Ok((interpretation, intent)) => {
            let question = interpretation.question();
            if let Some(region) = interpretation.marked_region() {
                let overview = images
                    .first()
                    .context("stock recognition overview absent")?;
                let overview =
                    crate::conversation::StockMarkedOverview::from_png(STANDARD.decode(overview)?)?;
                attempt.interpret_selected_marked(question, region, Some(overview))?;
            } else {
                attempt.interpret_with_selection(ledger, question, None)?;
            }
            Ok(StockRecognition::Read(interpretation, intent))
        }
        Err(error) => {
            let Some(failure) = error.downcast_ref::<RequestFailure>() else {
                return Err(error);
            };
            progress()?;
            confirm()?;
            let reply = attempt
                .selected_first_answer()?
                .retain_first_request_failure(binding, failure.0.clone())?;
            Ok(StockRecognition::Failed(reply))
        }
    }
}

enum Feedback<'a> {
    Failed(&'a FailureReply),
    Saved(String),
}

fn present_feedback(
    workflow: &mut Workflow,
    target: Option<&StockOutputTarget<'_>>,
    (input, heading): (&mut RequestInput, EarlyStockHeading),
    attempt: &Attempt,
    opened: &Opened,
    feedback: Feedback<'_>,
) -> Result<()> {
    let Some(target) = target else {
        return Ok(());
    };
    let display = (|| -> Result<()> {
        confirm_stock(target.notebook, target.opened, input)?;
        let previous = target.previous()?;
        let selected = attempt.selected_first_answer()?;
        if !target.inserted {
            let local = match &feedback {
                Feedback::Failed(failed) => failed.locally_owned_binding,
                Feedback::Saved(_) => {
                    opened.binding.binding_actor()
                        == selected.first_output_admission()?.1.writer_store().actor_id
                }
            };
            ensure!(
                local,
                "selected stock feedback lacks its original owned destination"
            );
        }
        opened.prewrite(target, previous.as_ref())?;
        let text = match &feedback {
            Feedback::Saved(text) => text.clone(),
            Feedback::Failed(failed) => {
                let message =
                    crate::conversation_feedback::describe_reason(&failed.reason, false).2;
                failed
                    .question
                    .as_deref()
                    .map(|question| format_exchange(question, message))
                    .filter(|exchange| {
                        let page =
                            stock_page_text(previous.is_none() && heading.is_none(), exchange);
                        page.chars().count() <= KEYBOARD_MAX_CHARACTERS
                            && Keyboard::rm2_maps_text(&page)
                    })
                    .unwrap_or_else(|| format!("A: {message}\n"))
            }
        };
        let deadline = selected.output_deadline()?;
        let (mut output, text, before) = StockWrite::prepare_result(
            target,
            workflow,
            input,
            previous.as_ref(),
            heading,
            ResidentOutputText::Plain(&text),
            deadline,
        )?;
        let pin = match feedback {
            Feedback::Failed(failed) => pin_stock_failure(attempt, failed)?,
            Feedback::Saved(_) => selected.pin_stock_answer_notice()?,
        };
        confirm_stock(target.notebook, target.opened, input)?;
        output.write(workflow, target, input, &text, before.as_deref())?;
        drop(pin);
        let end = deadline.min(Instant::now() + SAVE_BUDGET);
        output.wait_for_text(target, previous.as_ref(), &text, end, &mut || {
            workflow.check_request_progress()?;
            confirm_stock(target.notebook, target.opened, input)
        })?;
        Ok(())
    })();
    if let Err(error) = display {
        log::info!("Selected stock feedback retained without confirmed page output: {error:#}");
    }
    Ok(())
}

fn pin_stock_failure<'a>(
    attempt: &'a Attempt,
    failed: &FailureReply,
) -> Result<crate::storage::selection::SelectedEffectPin<'a>> {
    let (policy, reader) = attempt.selected_first_answer()?.first_output_admission()?;
    pin_stock_feedback(policy, reader, &failed.selection)
}

fn pin_stock_feedback<'a>(
    policy: &ReaderPreferences,
    reader: &'a SelectedAdmission,
    token: &SelectionToken,
) -> Result<crate::storage::selection::SelectedEffectPin<'a>> {
    let mut reads = policy.reads(ReaderPhase::Result)?;
    let [catalog, preference] = policy.gates();
    SelectedAdmission::with_gates(&[reader, catalog, preference], |store| {
        policy.verify_locked(store, reader, token, &mut reads)?;
        policy.require_result_time()?;
        reader.writer_store().pin_selected_effect(
            token,
            Uuid::new_v4(),
            &[catalog.scope(), preference.scope()],
            &mut reads,
        )
    })
}

enum StockAnswer {
    Generated { tail: String, notice: bool },
    Failed(FailureReply),
}

#[allow(clippy::too_many_arguments)]
fn compose_answer<M: LLMEngine>(
    ledger: &Ledger,
    engine: &mut M,
    attempt: &mut Attempt,
    binding: &SelectedBindingCandidate,
    (reading, intent): (&AnalysisResult, Option<Intent>),
    images: &[String],
    (document, preference, history): (Uuid, &crate::config::PersonalizationSnapshot, Option<&str>),
    provider: Option<&dyn crate::memory::Provider>,
    supports: impl FnOnce(&str) -> bool,
    progress: &mut dyn FnMut() -> Result<()>,
) -> Result<StockAnswer> {
    let selected = attempt.selected_first_answer()?;
    let (policy, _) = selected.first_output_admission()?;
    let saved = policy.config().research_policy_snapshot()?.policy();
    let research = research::requires_lookup(saved, intent);
    let web_lookup = matches!(&research, Ok(true));
    let memory = provider
        .map(|provider| {
            let mut query = crate::memory::Query::new(reading.question.clone(), clock_ms()?);
            query.document = Some(document);
            let view = selected.query_memory(provider, &query, web_lookup)?;
            ensure!(
                view.selected()
                    && match view.status {
                        crate::memory::Status::Complete | crate::memory::Status::CompleteEmpty =>
                            true,
                        crate::memory::Status::Partial => !view.context.facts.is_empty(),
                        _ => false,
                    },
                "Selected stock Reader memory unavailable"
            );
            Ok::<_, anyhow::Error>((provider, query, view))
        })
        .transpose()?;
    let memory = memory
        .as_ref()
        .map(|(provider, query, view)| (*provider, query, view));
    let joined = memory.map(|(provider, _, view)| (provider, view));
    let usable = joined
        .map(|(_, view)| view)
        .filter(|view| !view.context.facts.is_empty());
    let mut request_failure = None;
    let answer = match research {
        Ok(true) => research::answer_selected(
            ledger,
            engine,
            attempt,
            binding,
            (&reading.question, preference),
            memory,
            progress,
        ),
        Ok(false) => crate::memory::context::answer_with_resident_handoff(
            engine,
            &reading.question,
            images,
            usable,
            preference,
            (history, crate::memory::context::AnswerTarget::StockNotebook),
            &mut || {
                attempt.model_progress()?;
                progress()
            },
            &mut |engine, progress| {
                let result = attempt.selected_first_answer()?.execute_model_with_guard(
                    engine,
                    progress,
                    joined,
                    &mut || Ok(()),
                );
                if let Err(error) = &result {
                    request_failure = error.downcast_ref::<RequestFailure>().cloned();
                }
                result
            },
        ),
        Err(error) => Err(error),
    };
    let failure_reason = request_failure.map(|failure| failure.0).or_else(|| {
        let error = answer.as_ref().err()?;
        error
            .downcast_ref::<RequestFailure>()
            .map(|failure| failure.0.clone())
            .or_else(|| {
                error
                    .is::<crate::memory::context::InvalidAnswer>()
                    .then_some(AttemptReason::RequestFailed)
            })
    });
    if let Some(reason) = failure_reason {
        progress()?;
        let failed = attempt
            .selected_first_answer()?
            .retain_first_request_failure(binding, reason)?;
        return Ok(StockAnswer::Failed(failed));
    }
    let answer = answer?;
    let (tail, notice) = stock_answer_tail(&answer, supports);
    if notice {
        attempt.defer_selected_stock_answer()?;
    }
    let text = Workflow::with_source_description(answer, reading.about.as_deref());
    attempt.generated_with_memory(ledger, text, joined)?;
    Ok(StockAnswer::Generated { tail, notice })
}

fn stage_question(
    workflow: &mut Workflow,
    target: &StockOutputTarget<'_>,
    (input, heading): (&mut RequestInput, EarlyStockHeading),
    attempt: &mut Attempt,
    opened: &Opened,
    reading: &AnalysisResult,
) -> Result<(StockWrite, String)> {
    let binding = &opened.binding;
    confirm_stock(target.notebook, target.opened, input)?;
    let previous = target.previous()?;
    let proof = opened.prewrite(target, previous.as_ref())?;
    let deadline = attempt.selected_first_answer()?.output_deadline()?;
    let (mut output, prefix, before) = StockWrite::prepare_result(
        target,
        workflow,
        input,
        previous.as_ref(),
        heading,
        ResidentOutputText::ReaderQuestion {
            question: &reading.question,
            about: reading.resident_about(true),
        },
        deadline,
    )?;
    let (written, token) = {
        let (pin, token) = attempt
            .selected_first_answer()?
            .start_first_question(binding, &proof)?;
        let written = confirm_stock(target.notebook, target.opened, input)
            .and_then(|()| output.write(workflow, target, input, &prefix, before.as_deref()));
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
    (prefix, heading_revision): (&str, Option<&str>),
    (tail, notice): (&str, bool),
) -> Result<()> {
    use crate::workflow::resident_source::SelectedFirstOutputTarget;
    let selected = attempt.selected_first_answer()?;
    let deadline = selected.output_deadline()?;
    let full = format!("{prefix}{tail}");
    output.check_text(tail)?;
    let previous = target.previous()?;
    let mut save_budget = SAVE_BUDGET;
    let before = match heading_revision {
        Some(revision) => revision.to_owned(),
        None => {
            wait_for_question(
                workflow,
                target,
                input,
                &mut output,
                previous.as_ref(),
                prefix,
                (deadline, &mut save_budget),
            )?
            .0
        }
    };
    let proof = if target.inserted {
        SelectedFirstOutputTarget::for_stock(binding, target.opened)?
    } else {
        SelectedFirstOutputTarget::for_reused_stock(binding, target.opened, &before)?
    };
    let (pin, pending) = if notice {
        (selected.pin_stock_answer_notice()?, None)
    } else {
        let (pin, pending) = selected.start_first_output(binding, &proof)?;
        (pin, Some(pending))
    };
    let before = if heading_revision.is_some() {
        // Recognition finished before the title saved. The answer was already
        // generated. Its one output admission now covers both pieces.
        confirm_stock(target.notebook, target.opened, input)?;
        output.write(workflow, target, input, prefix, Some(&before))?;
        wait_for_question(
            workflow,
            target,
            input,
            &mut output,
            previous.as_ref(),
            prefix,
            (deadline, &mut save_budget),
        )?
        .0
    } else {
        before
    };
    confirm_stock(target.notebook, target.opened, input)?;
    output.write(workflow, target, input, tail, Some(&before))?;
    let end = deadline.min(Instant::now() + save_budget);
    let Some(pending) = pending else {
        output.wait_for_text(target, previous.as_ref(), &full, end, &mut || {
            workflow.check_request_progress()?;
            confirm_stock(target.notebook, target.opened, input)
        })?;
        return confirm_stock(target.notebook, target.opened, input);
    };
    let (saved, _) =
        output.wait_for_submitted_answer(target, previous.as_ref(), &full, end, &mut || {
            workflow.check_request_progress()?;
            target.notebook.check_session(&target.opened.session)
        })?;
    // The live effect pin admits only the Pending operation. Settlement
    // rechecks the exact Pending token and original turn before its own commit.
    drop(pin);
    pending.complete(saved)
}

fn wait_for_question(
    workflow: &mut Workflow,
    target: &StockOutputTarget<'_>,
    input: &mut RequestInput,
    output: &mut StockWrite,
    previous: Option<&native_text::NativeText>,
    prefix: &str,
    (deadline, save_budget): (Instant, &mut Duration),
) -> Result<(String, native_text::NativeText)> {
    let started = Instant::now();
    let before = output.wait_for_observation(
        deadline.min(started + *save_budget),
        &mut || {
            workflow.check_request_progress()?;
            confirm_stock(target.notebook, target.opened, input)
        },
        |output| output.observe_text(target, previous, SavedText::Exact(prefix)),
    )?;
    *save_budget = save_budget.saturating_sub(started.elapsed());
    Ok(before)
}

#[cfg(test)]
pub(crate) fn run_selected_stock_fixture(
    reader: Arc<SelectedAdmission>,
    policy: ReaderPreferences,
    token: SelectionToken,
    receipt: BindingReceipt,
    engine: &mut impl LLMEngine,
    validate_handoff: &mut dyn FnMut() -> Result<()>,
    stage_reused: bool,
) -> Result<()> {
    let store = reader.writer_store().clone();
    let ledger = Ledger::new(store);
    let mut workflow = Workflow::selected_owned_reader_fixture(reader.clone());
    let source = receipt.source.clone();
    let preference = policy.config().personalization_snapshot()?;
    let provider = stock_memory(&reader, &policy)?;
    let (binding, reused_visit) = {
        use remarkable_open_sdk::{native_adapter::ReaderFacts, PageKey, Uuid as PageUuid};
        let page = |id: Uuid| PageUuid::parse(&id.to_string()).context("invalid fixture page ID");
        let document = page(source.document)?;
        let source_page = page(source.page)?;
        let target = page(receipt.observed_page)?;
        let unrelated = page(Uuid::new_v4())?;
        let order = ReaderFacts::new(
            PageKey {
                document,
                page: source_page,
            },
            vec![unrelated, source_page, target],
        )
        .map_err(|error| anyhow::anyhow!("fixture facts: {error:?}"))?;
        let (binding, fresh) = {
            let mut reads = policy.reads(ReaderPhase::Acquisition)?;
            let [catalog, preference] = policy.gates();
            SelectedAdmission::with_gates(&[reader.as_ref(), catalog, preference], |store| {
                let snapshot = policy.verify_snapshot_locked(store, &reader, &token, &mut reads)?;
                if let Some((candidate, _, _)) =
                    reader.stock_successor_locked(store, &token, &snapshot, &order, &mut reads)?
                {
                    ensure!(
                        candidate.receipt() == &receipt,
                        "fixture opened a different binding"
                    );
                    Ok((candidate, false))
                } else {
                    reader
                        .publish_stock_first_page_locked(
                            store,
                            snapshot,
                            receipt,
                            &[],
                            &mut reads,
                            &mut || Ok(()),
                        )
                        .map(|binding| (binding, true))
                }
            })
            .context("open stock fixture conversation")?
        };
        if fresh {
            let mut reads = policy.reads(ReaderPhase::Acquisition)?;
            let [catalog, preference] = policy.gates();
            SelectedAdmission::with_gates(&[reader.as_ref(), catalog, preference], |store| {
                let token = binding.selection();
                let snapshot = policy.verify_snapshot_locked(store, &reader, token, &mut reads)?;
                let (reused, history, _) = reader
                    .stock_successor_locked(store, token, &snapshot, &order, &mut reads)?
                    .context("same adjacent stock page ignored after unrelated order change")?;
                assert_eq!(reused.binding_revision(), binding.binding_revision());
                assert!(history.turns.is_empty());
                assert_eq!(reused.selection(), token);
                Ok(())
            })
            .context("reopen newly bound stock fixture page")?;
        }
        let reused = Selection {
            facts: ReaderFacts::new(
                PageKey {
                    document,
                    page: target,
                },
                order.order().to_vec(),
            )
            .map_err(|error| anyhow::anyhow!("fixture reused target: {error:?}"))?,
            session: "fixture-stock-reopened-session".into(),
            visit: "fixture-stock-reopened-visit".into(),
            template: "Blank".into(),
            pdf: None,
        };
        if fresh {
            let token = binding.selection();
            assert!(blank_on_current(&policy, &reader, token, &reused)?);
            let original = Selection {
                facts: order,
                ..reused.clone()
            };
            assert!(!blank_on_current(&policy, &reader, token, &original)?);
        }
        (binding, reused)
    };
    let scene = include_bytes!("../../../../tests/fixtures/notebook-ink/pens-small.rm");
    let blank = native_text::EMPTY_FIRST_SCENE;
    assert!(unchanged_blank(&digest(blank), Some(blank)));
    assert!(unchanged_blank(&revision(None), None));
    assert!(!unchanged_blank(&digest(blank), None));
    assert!(!unchanged_blank(&digest(scene), Some(scene)));
    ensure!(
        source.content_revision.as_deref() == Some(digest(scene).as_str()),
        "fixture stock scene revision differs"
    );
    let page = StockSourceImages::from_blank(scene)?;
    let handwriting = capture_stock_handwriting(&page, &policy, &reader, binding.selection())?;
    let StockSourceImages { png, views } = page;
    let images = views
        .into_iter()
        .map(|bytes| STANDARD.encode(bytes))
        .collect::<Vec<_>>();
    let routed = if policy.config().admits_writer(false) {
        let submission::Routed::Reader(reading) = writer::recognize(
            &mut workflow,
            &policy,
            &reader,
            || Ok(()),
            (binding.selection(), None),
            (|_: &mut Workflow| {}, engine),
            (&images, handwriting.as_ref()),
        )?
        else {
            anyhow::bail!("expected a routed Reader question");
        };
        Some(Ok(reading))
    } else {
        None
    };
    let mut attempt = prepare(
        &mut workflow,
        &ledger,
        &reader,
        (policy, handwriting),
        &binding,
        &source,
        (png, routed.is_some()),
    )
    .context("prepare stock fixture request")?;
    let (reading, intent) = match recognize(
        &ledger,
        engine,
        &mut attempt,
        &binding,
        (&images, None, routed),
        &mut || Ok(()),
        validate_handoff,
    )
    .context("recognize stock fixture question")?
    {
        StockRecognition::Read(BoundAnalysis::Answer { reading, .. }, intent) => (reading, intent),
        StockRecognition::Failed(failure) => {
            assert!(failure.locally_owned_binding);
            assert!(failure.question.is_none());
            return Ok(());
        }
        StockRecognition::Read(BoundAnalysis::MarkedOnly { question, .. }, _) => {
            let failure = attempt
                .selected_first_answer()?
                .retain_first_request_failure(&binding, AttemptReason::UnclearRequest)?;
            assert_eq!(failure.question.as_deref(), Some(question.as_str()));
            return Ok(());
        }
    };
    let notice = stock_question_notice(false, &reading.question);
    if stage_reused && notice.is_none() {
        use crate::workflow::resident_source::SelectedFirstOutputTarget;
        let display = SelectedFirstOutputTarget::for_reused_stock(
            &binding,
            &reused_visit,
            &digest(b"modeled old history"),
        )?;
        let (pin, token) = attempt
            .selected_first_answer()?
            .start_first_question(&binding, &display)
            .context("claim stock fixture question output")?;
        drop(pin);
        attempt
            .accept_selected_first_question(token)
            .context("admit staged stock fixture question")?;
    }
    let answer = compose_answer(
        &ledger,
        engine,
        &mut attempt,
        &binding,
        (&reading, intent),
        &images,
        (source.document, &preference, None),
        provider.as_deref(),
        |tail| stage_reused && notice.is_none() && tail.is_ascii(),
        &mut || Ok(()),
    )
    .context("generate stock fixture answer")?;
    if stage_reused {
        if let Some(text) = notice {
            assert!(matches!(
                answer,
                StockAnswer::Generated { notice: true, .. }
            ));
            assert_eq!(
                text,
                format!(
                    "A: {}\n",
                    crate::conversation_feedback::SAVED_ANSWER_UNDISPLAYABLE
                )
            );
        }
        if let StockAnswer::Generated { tail, notice: true } = &answer {
            assert_eq!(
                *tail,
                format_answer_after_question(
                    crate::conversation_feedback::SAVED_ANSWER_UNDISPLAYABLE
                )
            );
            let pin = attempt.selected_first_answer()?.pin_stock_answer_notice()?;
            drop(pin);
            return Ok(());
        }
        use crate::workflow::resident_source::SelectedFirstOutputTarget;
        let prewrite = SelectedFirstOutputTarget::for_reused_stock(
            &binding,
            &reused_visit,
            &digest(b"modeled staged question and old history"),
        )?;
        let (pin, pending) = attempt
            .selected_first_answer()?
            .start_first_output(&binding, &prewrite)
            .context("claim stock fixture answer output")?;
        drop(pin);
        let saved = SourceObservation {
            content_revision: Some(digest(b"modeled staged answer and old history")),
            evidence_procedure: crate::conversation::STOCK_SUBMITTED_READBACK.into(),
            ..prewrite.source().clone()
        };
        let stale_visit = SourceObservation {
            visit: "unrelated visit".into(),
            ..saved.clone()
        };
        assert!(pending.complete(stale_visit).is_err());
        pending.complete(saved)?;
    }
    Ok(())
}
