//! First opening of a shared notebook conversation, before model dispatch.
use super::*;
use crate::{
    conversation::ResidentSourceCapture,
    workflow::resident_output::{development::NativeOutputBackend, ResidentOutputBackend},
};

pub(super) fn open(
    workflow: &mut Workflow,
    policy: &ReaderPreferences,
    reader: &SelectedAdmission,
    token: &SelectionToken,
    capture: &ResidentSourceCapture,
    corner: &TriggerCorner,
) -> Result<Option<bound::Opened>> {
    let source = capture.notebook_source().0;
    let installed = workflow
        .resident_source
        .as_ref()
        .context("selected source owner absent")?
        .installed_output()?
        .context("selected output profile unavailable")?;
    let mut backend = NativeOutputBackend::installed(installed, corner.clone())?;
    if !backend.supports_selected_notebook_source(source)? {
        return Ok(None);
    }
    open_using(workflow, policy, reader, token, capture, &mut backend).map(Some)
}

pub(in crate::workflow) fn open_using(
    workflow: &mut Workflow,
    policy: &ReaderPreferences,
    reader: &SelectedAdmission,
    token: &SelectionToken,
    capture: &ResidentSourceCapture,
    backend: &mut dyn ResidentOutputBackend,
) -> Result<bound::Opened> {
    let owner = workflow
        .resident_source
        .as_mut()
        .context("selected source owner absent")?;
    let health = workflow
        .service_health
        .as_mut()
        .context("selected service health absent")?;
    let end = policy.acquisition_deadline();
    let [catalog, preference] = policy.gates();
    let gates = [reader, catalog, preference];
    let (target, receipt) =
        owner.open_selected_first_page(health, backend, capture, end, |operation| {
            let mut reads = policy.reads(ReaderPhase::Acquisition)?;
            SelectedAdmission::with_gates(&gates, |store| {
                policy.verify_locked(store, reader, token, &mut reads)?;
                reader.selected_first_page_locked(
                    store,
                    token,
                    capture.document(),
                    capture.page(),
                    &mut reads,
                )?;
                store.with_selected_operation_absent(
                    token,
                    operation,
                    &mut reads,
                    || policy.require_acquisition_time(),
                    || Ok(()),
                )
            })
        })?;
    let mut reads = policy.reads(ReaderPhase::Acquisition)?;
    let binding = SelectedAdmission::with_gates(&gates, |store| {
        policy.verify_locked(store, reader, token, &mut reads)?;
        reader.publish_first_page_locked(store, token, receipt, &mut reads, &mut || {
            policy.require_acquisition_time()?;
            owner.progress(health)
        })
    })?;
    Ok(bound::Opened::first(binding, target))
}
