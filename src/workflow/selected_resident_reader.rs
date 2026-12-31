//! Installed selected Reader. The resident Session retains native custody.
use super::*;
use crate::{
    config::{self, Environment, Overrides},
    conversation::{selected_reader_prepare::ResidentPrepared, Ledger, SelectedAdmission},
    device::{request_input::RequestInput, touch::TriggerCorner},
    storage::{
        selection::SelectionToken,
        sync::{
            selected::{ReaderPhase, ReaderPreferences},
            Worker,
        },
        Store, Uuid,
    },
    OpenAI,
};
use anyhow::{ensure, Context, Result};
use resident_supervisor::{health::ServiceHealth, recovery::activation::InstalledReaderSelection};
use std::{
    path::Path,
    sync::Arc,
    time::{SystemTime, UNIX_EPOCH},
};

#[cfg(feature = "installed-resident-output")]
pub(super) mod bound;
#[cfg(feature = "installed-resident-output")]
pub(super) mod feedback;
#[cfg(feature = "installed-resident-output")]
pub(super) mod first;
#[cfg(feature = "installed-resident-output")]
pub(super) mod writer;
#[cfg(feature = "installed-resident-output")]
use bound::BoundReading;
#[cfg(not(feature = "installed-resident-output"))]
type BoundReading = ();

pub(super) fn wait_for_release_using<T>(
    workflow: &mut Workflow,
    wait: impl FnOnce(&mut crate::device::request_input::ResidentProgress<'_>) -> Result<T>,
) -> Result<T> {
    // A replacement offered during generation owns the current editor peer.
    // Drain it before idle processing can start a new visit or gesture.
    #[cfg(feature = "installed-resident-output")]
    if workflow.has_editor_successor() {
        return Err(resident_source::editor::Submitted.into());
    }
    #[cfg(feature = "installed-resident-output")]
    let reader = workflow
        .selected
        .as_ref()
        .map(|selected| selected.admission());
    let owner = workflow
        .resident_source
        .as_mut()
        .context("selected source owner absent")?;
    let health = workflow
        .service_health
        .as_mut()
        .context("selected service health absent")?;
    wait(&mut |idle| {
        owner.progress_idle(health)?;
        #[cfg(feature = "installed-resident-output")]
        {
            owner.check_selected_editor(health, reader.as_deref(), idle)
        }
        #[cfg(not(feature = "installed-resident-output"))]
        {
            if let Some(input) = idle {
                input.wait_for_input(crate::device::request_input::INPUT_POLL_INTERVAL)?;
            }
            Ok(())
        }
    })
}

pub(super) fn finish_selected_request(workflow: &mut Workflow) -> Result<()> {
    let result = workflow.finish_request();
    if workflow.runtime_failed() {
        return result.and_then(|_| {
            Err(anyhow::anyhow!(
                "selected Reader runtime lost during finalization"
            ))
        });
    }
    match result {
        Err(error) if error.is::<resident_source::FinalizedCancellation>() => Ok(()),
        result => result.context("selected Reader request finalization failed"),
    }
}

pub(crate) fn verify_acquisition(
    policy: &ReaderPreferences,
    reader: &SelectedAdmission,
    token: &SelectionToken,
) -> Result<()> {
    verify_phase(policy, reader, token, ReaderPhase::Acquisition)
}

/// Blank Start on a conversation is a no-op. The editor checks the live
/// visit and saved input separately before it can accept any draft.
#[cfg(feature = "installed-resident-output")]
pub(in crate::workflow) fn blank_on_current(
    workflow: &mut Workflow,
    policy: &ReaderPreferences,
    reader: &SelectedAdmission,
    token: &SelectionToken,
    capture: &crate::conversation::ResidentSourceCapture,
) -> Result<bool> {
    let [catalog, preference] = policy.gates();
    let current = SelectedAdmission::with_gates(&[reader, catalog, preference], |store| {
        let mut reads = policy.reads(ReaderPhase::Acquisition)?;
        let snapshot = policy.verify_snapshot_locked(store, reader, token, &mut reads)?;
        policy.require_acquisition_time()?;
        reader.current_native_conversation(&snapshot, capture.document(), capture.page())
    })?;
    if current {
        let owner = workflow
            .resident_source
            .as_mut()
            .context("selected source owner absent")?;
        owner.revisit_shared_blank();
    }
    Ok(current)
}

pub(super) fn verify_prepared_handoff(
    workflow: &mut Workflow,
    policy: &ReaderPreferences,
    reader: &SelectedAdmission,
    token: &SelectionToken,
    interpreted: bool,
) -> Result<ReaderPhase> {
    let phase = if interpreted {
        ReaderPhase::Result
    } else {
        ReaderPhase::Acquisition
    };
    verify_phase(policy, reader, token, phase)?;
    #[cfg(feature = "installed-resident-output")]
    if interpreted {
        workflow.check_captured_selected_answer_progress()?;
        return Ok(phase);
    }
    workflow
        .resident_source
        .as_mut()
        .context("selected source owner absent")?
        .acquisition_current(
            workflow
                .service_health
                .as_mut()
                .context("selected service health absent")?,
        )?;
    Ok(phase)
}

fn verify_phase(
    policy: &ReaderPreferences,
    reader: &SelectedAdmission,
    token: &SelectionToken,
    phase: ReaderPhase,
) -> Result<()> {
    let mut reads = policy.reads(phase)?;
    let [catalog, preference] = policy.gates();
    SelectedAdmission::with_gates(&[reader, catalog, preference], |store| {
        policy.verify_locked(store, reader, token, &mut reads)?;
        policy.require_phase_time(phase)
    })
}

pub(crate) fn run(
    store: Arc<Store>,
    reader: Arc<SelectedAdmission>,
    config_path: &Path,
    installation: InstalledReaderSelection,
    health: ServiceHealth,
    startup: ReaderPreferences,
    startup_token: SelectionToken,
) -> Result<()> {
    let corner = TriggerCorner::from_string(
        startup
            .config()
            .trigger_corner
            .as_deref()
            .unwrap_or(config::DEFAULT_TRIGGER_CORNER),
    )
    .map_err(|_| anyhow::anyhow!("invalid selected Reader corner"))?;
    #[cfg(all(
        feature = "development-resident-bootstrap",
        feature = "development-input-diagnostics"
    ))]
    let preactivate = installation.has_installed_output();
    #[cfg(feature = "installed-resident-output")]
    let has_editor = installation.has_installed_editor();
    #[cfg(not(feature = "installed-resident-output"))]
    let has_editor = false;
    #[cfg(all(
        feature = "development-resident-bootstrap",
        feature = "development-input-diagnostics"
    ))]
    let reader_at_startup = startup.config().reader_enabled();
    let mut workflow = Workflow::selected_runtime(reader.clone(), false);
    let verify_startup = || verify_acquisition(&startup, &reader, &startup_token);
    verify_startup()?;
    workflow.enable_service_health(health)?;
    workflow.configure_resident_source(installation, store.clone())?;
    let _worker = Worker::google(store.clone(), startup.config().sync.clone())?;
    #[cfg(all(
        feature = "development-resident-bootstrap",
        feature = "development-input-diagnostics"
    ))]
    if preactivate {
        workflow
            .resident_source
            .as_mut()
            .unwrap()
            .activate_at_startup(
                corner.clone(),
                workflow.service_health.as_mut().unwrap(),
                Some(startup.acquisition_deadline()),
                verify_startup,
            )?;
    }
    let mode = startup.mode_token().clone();
    let researched_setting = startup.config().reader.researched_pdf.clone();
    drop(startup);

    loop {
        let release = match wait_for_release_using(&mut workflow, |progress| {
            // A save can arm history during the wait. Only the live editor
            // owner can consume the gesture, independently of Return.
            if has_editor {
                RequestInput::wait_released(corner.clone(), true, false, true, progress)
            } else {
                RequestInput::wait_released_reader(corner.clone(), false, false, progress)
            }
        }) {
            Ok(release) => release,
            #[cfg(feature = "installed-resident-output")]
            Err(error) if error.is::<resident_source::editor::Submitted>() => {
                ensure!(
                    store.sync_mode_snapshot()?.token == mode,
                    "Selected Reader service mode changed"
                );
                let result = workflow.deliver_selected_offer(config_path);
                ensure!(
                    !workflow.runtime_failed(),
                    "Selected Reader runtime lost during Submit"
                );
                ensure!(
                    store.sync_mode_snapshot()?.token == mode,
                    "Selected Reader service mode changed"
                );
                if result.is_err() {
                    log::info!("Selected Reader Submit ended without confirmed delivery");
                }
                continue;
            }
            Err(error) => return Err(error),
        };
        #[cfg(feature = "installed-resident-output")]
        if matches!(
            release.gesture,
            crate::device::request_input::ResidentGesture::Undo
                | crate::device::request_input::ResidentGesture::Redo
        ) {
            let owner = workflow
                .resident_source
                .as_mut()
                .context("Shared Reader absent")?;
            let health = workflow
                .service_health
                .as_mut()
                .context("Shared service health absent")?;
            owner.handle_exchange_history(
                health,
                release,
                Some(orchestrator::stock_reader::exchange::SharedGesture {
                    reader: &reader,
                    config: config_path,
                    mode: &mode,
                }),
            );
            ensure!(
                !workflow.runtime_failed(),
                "Shared Reader runtime lost during history"
            );
            ensure!(
                store.sync_mode_snapshot()?.token == mode,
                "Shared Reader mode changed"
            );
            continue;
        }
        let blank_start =
            release.gesture == crate::device::request_input::ResidentGesture::BlankStart;
        #[cfg(feature = "installed-resident-output")]
        if blank_start
            && workflow
                .resident_source
                .as_ref()
                .is_some_and(|owner| owner.shared_heading_pending())
        {
            // A repeat must not discard the save that arms the first draft.
            continue;
        }
        #[cfg(all(
            feature = "development-resident-bootstrap",
            feature = "development-input-diagnostics"
        ))]
        {
            let pending = workflow
                .resident_source
                .as_ref()
                .unwrap()
                .regional_writer_for_release(release.gesture);
            match pending {
                // Editor-only startup must not turn a queued Writer request
                // into permission to acquire a fresh handwritten page.
                Ok(Some(_)) if !reader_at_startup => continue,
                Ok(Some(pin)) => {
                    let result = receive_fresh_release(
                        &mut workflow,
                        &reader,
                        config_path,
                        &mode,
                        release,
                        &pin,
                    );
                    if store.sync_mode_snapshot()?.token != mode {
                        return Err(anyhow::anyhow!("selected Writer service mode changed"));
                    }
                    if workflow.runtime_failed() {
                        return result
                            .and_then(|_| Err(anyhow::anyhow!("selected Writer runtime lost")));
                    }
                    if result.is_err() {
                        log::info!("Selected regional Writer ended without further output");
                    }
                    continue;
                }
                Err(_) => {
                    log::info!("Selected release refused because Writer slot is unavailable");
                    continue;
                }
                Ok(None) => {}
            }
        }
        let policy = (|| {
            ensure!(
                store.sync_mode_snapshot()?.token == mode,
                "selected Reader service mode changed"
            );
            #[cfg(feature = "installed-resident-output")]
            let open = if blank_start {
                ReaderPreferences::open_editor
            } else {
                ReaderPreferences::open
            };
            #[cfg(not(feature = "installed-resident-output"))]
            let open = ReaderPreferences::open;
            let (policy, token) = open(
                store.clone(),
                config_path.to_owned(),
                &reader,
                release.released_at,
            )?;
            ensure!(
                *policy.mode_token() == mode,
                "selected Reader service mode changed"
            );
            ensure!(
                policy.config().reader.researched_pdf == researched_setting,
                "selected Reader research selection changed"
            );
            Ok((policy, token))
        })();
        let (policy, token) = match policy {
            Ok(policy) => policy,
            Err(error) => {
                if store.sync_mode_snapshot()?.token != mode {
                    return Err(error);
                }
                log::info!("Selected Reader release refused before acquisition");
                continue;
            }
        };

        let mut began = false;
        let result = (|| -> Result<_> {
            let check = |expected| verify_acquisition(&policy, &reader, expected);
            check(&token)?;
            let research_selection = policy
                .config()
                .reader
                .researched_pdf
                .as_ref()
                .filter(|_| !blank_start)
                .map(|setting| {
                    config::researched_reader::Selection::admit(
                        policy.config(),
                        setting.research_model.as_deref(),
                    )
                })
                .transpose()?;
            began = true;
            workflow
                .resident_source
                .as_mut()
                .unwrap()
                .begin_with_check(release, workflow.service_health.as_mut().unwrap(), || {
                    check(&token)
                })?;
            workflow.begin_iteration()?;
            let observe = |observed: Option<&remarkable_open_sdk::native_adapter::ReaderFacts>| {
                check(&token)?;
                if let Some(facts) = observed {
                    let document = Uuid::from_bytes(*facts.page().document.as_bytes());
                    ensure!(
                        crate::memory::catalog::document_key(document)?
                            == reader.scope().key_sha256,
                        "resident observation belongs to another selected document"
                    );
                }
                Ok(())
            };
            let (capture, mut pdf) = if research_selection.is_some() {
                let (capture, pdf) = workflow
                    .resident_source
                    .as_mut()
                    .unwrap()
                    .acquire_original_pdf_with_check(
                        workflow.service_health.as_mut().unwrap(),
                        policy.admitted_document()?,
                        policy.acquisition_deadline(),
                        policy.deadline(),
                        observe,
                        || policy.check_progress(&reader, &token),
                    )?;
                (capture, Some(pdf))
            } else {
                (
                    workflow
                        .resident_source
                        .as_mut()
                        .unwrap()
                        .acquire_with_check(workflow.service_health.as_mut().unwrap(), observe)?,
                    None,
                )
            };
            if let Some(source) = &mut pdf {
                source.pin.check(policy.acquisition_deadline())?;
            }
            #[cfg(feature = "installed-resident-output")]
            if blank_start && blank_on_current(&mut workflow, &policy, &reader, &token, &capture)? {
                return Ok(None);
            }
            #[cfg(feature = "installed-resident-output")]
            let opened = if pdf.is_none()
                && workflow
                    .resident_source
                    .as_ref()
                    .is_some_and(|owner| owner.installed_output_selected())
            {
                let bound =
                    bound::open(&mut workflow, &policy, &reader, &token, &capture, &corner)?;
                if bound.is_some() {
                    bound
                } else {
                    first::open(&mut workflow, &policy, &reader, &token, &capture, &corner)?
                }
            } else {
                None
            };
            #[cfg(not(feature = "installed-resident-output"))]
            let opened: Option<()> = None;
            if blank_start {
                #[cfg(feature = "installed-resident-output")]
                opened
                    .context("Blank Start requires a supported shared notebook")?
                    .start_blank(&mut workflow, &policy, &reader)?;
                return Ok(None);
            }
            let timestamp = SystemTime::now()
                .duration_since(UNIX_EPOCH)?
                .as_millis()
                .try_into()?;

            let (policy, token, acknowledgment, bound_reading): (_, _, _, Option<BoundReading>) =
                if let Some(opened) = opened {
                    #[cfg(feature = "installed-resident-output")]
                    {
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
                        let Some(reader_request) = opened.receive(
                            &mut workflow,
                            policy,
                            &reader,
                            &capture,
                            timestamp,
                            model,
                            &mut engine,
                        )?
                        else {
                            return Ok(None);
                        };
                        reader_request
                    }
                    #[cfg(not(feature = "installed-resident-output"))]
                    {
                        let () = opened;
                        unreachable!()
                    }
                } else {
                    policy.require_unfenced_document()?;
                    let prepared =
                        ResidentPrepared::new(&store, &token, &capture, Uuid::new_v4(), timestamp)?;
                    let mut reads = policy.reads(ReaderPhase::Acquisition)?;
                    let [catalog, preference] = policy.gates();
                    let (token, acknowledgment) = SelectedAdmission::with_gates(
                        &[reader.as_ref(), catalog, preference],
                        |store| {
                            policy.verify_locked(store, &reader, &token, &mut reads)?;
                            policy.require_acquisition_time()?;
                            workflow
                                .resident_source
                                .as_mut()
                                .unwrap()
                                .acquisition_current(workflow.service_health.as_mut().unwrap())?;
                            if let Some(source) = &mut pdf {
                                source.pin.check(policy.acquisition_deadline())?;
                            }
                            prepared.publish_locked(store, &token, &mut reads)
                        },
                    )?;
                    drop(reads);
                    (policy, token, acknowledgment, None)
                };
            let phase = verify_prepared_handoff(
                &mut workflow,
                &policy,
                &reader,
                &token,
                bound_reading.is_some(),
            )?;
            let config = policy.config();
            let memory = config
                .memory
                .enabled
                .then(|| crate::memory::configured(store.clone(), &config.memory))
                .transpose()?;
            if let Some(memory) = &memory {
                memory.require_selected_reader(&reader)?;
            }
            let personalization = config.personalization_snapshot()?;
            verify_phase(&policy, &reader, &token, phase)?;
            if let Some(source) = &mut pdf {
                source.pin.check(policy.acquisition_deadline())?;
            }
            let researched = if let Some(selection) = research_selection {
                let mut reads = policy.reads(ReaderPhase::Acquisition)?;
                let [catalog, preference] = policy.gates();
                Some(SelectedAdmission::with_gates(
                    &[reader.as_ref(), catalog, preference],
                    |store| {
                        policy.verify_locked(store, &reader, &token, &mut reads)?;
                        policy.require_acquisition_time()?;
                        workflow
                            .resident_source
                            .as_mut()
                            .unwrap()
                            .acquisition_current(workflow.service_health.as_mut().unwrap())?;
                        pdf.as_mut()
                            .context("researched Reader source absent")?
                            .pin
                            .check(policy.acquisition_deadline())?;
                        selection.resolve()
                    },
                )?)
            } else {
                None
            };
            let engine = if let Some(models) = &researched {
                models.answer_engine()
            } else {
                let effective =
                    config::resolve(config, Overrides::default(), Environment::current())?;
                OpenAI::new(
                    effective.model,
                    effective.key.into_string(),
                    effective.base_url,
                )
                .with_single_request()
            };
            Ok(Some((
                policy,
                token,
                acknowledgment,
                engine,
                memory,
                personalization,
                pdf,
                researched,
                bound_reading,
            )))
        })();

        let result = match result {
            Ok(Some((
                policy,
                token,
                acknowledgment,
                engine,
                memory,
                personalization,
                pdf,
                researched,
                bound_reading,
            ))) => {
                let mut receiver =
                    orchestrator::Orchestrator::new(workflow, engine, Ledger::new(store.clone()));
                if let Some(memory) = memory {
                    receiver.set_selected_subject_memory(memory);
                }
                receiver.set_personalization(personalization);
                let result = match (pdf, researched, bound_reading) {
                    (Some(pdf), Some(models), None) => receiver.receive_researched_resident(
                        token,
                        acknowledgment,
                        policy,
                        pdf,
                        models,
                    ),
                    (None, None, None) => {
                        receiver.receive_resident_prepared(token, acknowledgment, policy)
                    }
                    #[cfg(feature = "installed-resident-output")]
                    (None, None, Some(reading)) => {
                        receiver.receive_bound_prepared(token, acknowledgment, policy, reading)
                    }
                    _ => Err(anyhow::anyhow!(
                        "researched Reader request ownership unavailable"
                    )),
                };
                workflow = receiver.into_workflow();
                result
            }
            Ok(None) => Ok(()),
            Err(error) => Err(error),
        };
        if workflow.runtime_failed() {
            return result.and_then(|_| Err(anyhow::anyhow!("selected Reader runtime lost")));
        }
        if began {
            finish_selected_request(&mut workflow)?;
        }
        if result.is_err() {
            log::info!("Selected Reader request ended without further output");
        }
    }
}

#[cfg(all(
    feature = "development-resident-bootstrap",
    feature = "development-input-diagnostics"
))]
fn receive_fresh_release(
    workflow: &mut Workflow,
    writer: &SelectedAdmission,
    config_path: &Path,
    mode: &crate::storage::sync::mode::SyncModeToken,
    release: crate::device::request_input::ReleasedReaderInput,
    pin: &resident_supervisor::writer_request::RegionalPin,
) -> Result<()> {
    use crate::storage::sync::selected::RequestPreferences;
    ensure!(
        writer.writer_store().sync_mode_snapshot()?.token == *mode,
        "selected Writer service mode changed"
    );
    let preferences = RequestPreferences::open_writer_image_at(
        writer.writer_store().clone(),
        config_path.to_owned(),
        release.released_at,
    )?;
    let config = preferences.config();
    let memory = config
        .memory
        .enabled
        .then(|| crate::memory::configured(writer.writer_store().clone(), &config.memory))
        .transpose()?;
    let effective = config::resolve(config, Overrides::default(), Environment::current())?;
    let model = effective.model.clone();
    let mut engine = OpenAI::new(
        effective.model,
        effective.key.into_string(),
        effective.base_url,
    )
    .with_single_request();
    receive_fresh_request(
        workflow,
        writer,
        release,
        pin,
        preferences,
        &mut engine,
        memory.as_deref(),
        &model,
    )
}

#[cfg(all(
    feature = "development-resident-bootstrap",
    feature = "development-input-diagnostics"
))]
#[allow(clippy::too_many_arguments)]
pub(crate) fn receive_fresh_request<E: crate::LLMEngine>(
    workflow: &mut Workflow,
    writer: &SelectedAdmission,
    release: crate::device::request_input::ReleasedReaderInput,
    pin: &resident_supervisor::writer_request::RegionalPin,
    preferences: crate::storage::sync::selected::RequestPreferences,
    engine: &mut E,
    memory: Option<&dyn crate::memory::Provider>,
    model: &str,
) -> Result<()> {
    use crate::writer::selected::FreshOperation;
    let mut operation = FreshOperation::new(writer, preferences)?;
    let token = operation.initial(writer)?;
    let mut began = false;
    let result = (|| {
        operation.acquisition(writer, &token)?;
        began = true;
        workflow.resident_source.as_mut().unwrap().begin_until(
            release,
            workflow.service_health.as_mut().unwrap(),
            std::time::Duration::from_secs(60),
            || operation.acquisition(writer, &token),
        )?;
        workflow.begin_iteration()?;
        let capture = workflow
            .resident_source
            .as_mut()
            .unwrap()
            .acquire_with_check(workflow.service_health.as_mut().unwrap(), |observed| {
                operation.acquisition(writer, &token)?;
                if let Some(facts) = observed {
                    ensure!(
                        crate::memory::catalog::document_key(Uuid::from_bytes(
                            *facts.page().document.as_bytes()
                        ))? == writer.scope().key_sha256,
                        "regional capture belongs to another selected document"
                    );
                }
                Ok(())
            })?;
        let runtime = std::cell::RefCell::new(&mut *workflow);
        let progress = || {
            let mut runtime = runtime.borrow_mut();
            let Workflow {
                resident_source,
                service_health,
                ..
            } = &mut **runtime;
            resident_source
                .as_mut()
                .unwrap()
                .progress(service_health.as_mut().unwrap())
        };
        let mut canceled = || {
            runtime
                .borrow()
                .resident_source
                .as_ref()
                .unwrap()
                .canceled()
        };
        let report = operation.run(
            writer,
            &token,
            &capture,
            pin,
            engine,
            memory,
            &mut canceled,
            &progress,
            model,
        )?;
        ensure!(
            matches!(report.report.status, crate::writer::Status::Generated),
            "fresh Writer ended without a generated draft"
        );
        Ok(())
    })();
    // Operation (and its context/view/owner/policy) is deliberately still alive.
    if began {
        finish_selected_request(workflow)?;
    }
    result
}
