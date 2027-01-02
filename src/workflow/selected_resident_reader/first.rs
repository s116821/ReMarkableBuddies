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
    let owner = workflow
        .resident_source
        .as_ref()
        .context("selected source owner absent")?;
    let installed = owner
        .installed_output()?
        .context("selected output profile unavailable")?;
    let backend =
        NativeOutputBackend::selected(installed, corner.clone(), owner.shared_keyboard()?)?;
    if !backend.supports_selected_notebook_source(source)? {
        owner.require_no_stock_first_page_attempt(source)?;
        ensure!(
            owner.first_page_attempt(source, &[])?.is_none(),
            "selected source has historical insertion work"
        );
        return Ok(None);
    }
    open_using(workflow, policy, reader, token, capture, Box::new(backend)).map(Some)
}

pub(in crate::workflow) fn open_using(
    workflow: &mut Workflow,
    policy: &ReaderPreferences,
    reader: &SelectedAdmission,
    token: &SelectionToken,
    capture: &ResidentSourceCapture,
    mut backend: Box<dyn ResidentOutputBackend>,
) -> Result<bound::Opened> {
    policy.require_unfenced_document()?;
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
    let store_owner = reader.writer_store();
    let history = {
        let mut reads = policy.reads(ReaderPhase::Acquisition)?;
        SelectedAdmission::with_gates(&gates, |store| {
            let snapshot = policy.verify_snapshot_locked(store, reader, token, &mut reads)?;
            let (_, history) = reader.selected_first_page_locked(
                store,
                token,
                &snapshot,
                (capture.document(), capture.page()),
                None,
                &mut reads,
            )?;
            Ok(history)
        })?
    };
    let mut pin: Option<crate::storage::selection::SelectedEffectPin<'_>> = None;
    let identify = |conversation| {
        let operation = Uuid::new_v5(
            &conversation,
            format!("selected-first-page-v1:{}", token.selection_sha256()).as_bytes(),
        );
        remarkable_open_sdk::OperationId(
            remarkable_open_sdk::Uuid::parse(&operation.to_string()).expect("generated UUID"),
        )
    };
    let (target, receipt) = owner.open_selected_first_page(
        health,
        backend.as_mut(),
        capture,
        end,
        &history,
        identify,
        |operation, neighbor| {
            if pin.is_some() {
                return policy.require_acquisition_time();
            }
            let mut reads = policy.reads(ReaderPhase::Acquisition)?;
            pin = Some(SelectedAdmission::with_gates(&gates, |store| {
                let snapshot = policy.verify_snapshot_locked(store, reader, token, &mut reads)?;
                let (_, current_history) = reader.selected_first_page_locked(
                    store,
                    token,
                    &snapshot,
                    (capture.document(), capture.page()),
                    neighbor,
                    &mut reads,
                )?;
                ensure!(
                    current_history == history,
                    "selected source has unadmitted conversation history"
                );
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
    let mut reads = policy.reads(ReaderPhase::Acquisition)?;
    let binding = SelectedAdmission::with_gates(&gates, |store| {
        let snapshot = policy.verify_snapshot_locked(store, reader, token, &mut reads)?;
        reader.publish_first_page_locked(
            store,
            snapshot,
            receipt,
            &history,
            &mut reads,
            &mut || {
                policy.require_acquisition_time()?;
                owner.progress(health)
            },
        )
    })?;
    drop(pin);
    owner.unstarted_shared_heading = Some(binding.binding_revision());
    Ok(bound::Opened::first(binding, target, backend))
}
