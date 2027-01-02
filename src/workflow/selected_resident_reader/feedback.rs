//! Present only a newly failed exchange on its still-owned first page.
use super::*;
use crate::conversation::{selected_reader_output::feedback::FailureReply, AttemptReason};
use crate::workflow::orchestrator::stock_reader::revisit::SharedReturn;

#[derive(Clone, Debug)]
pub(in crate::workflow) struct RequestFailure(pub AttemptReason);

impl RequestFailure {
    pub(in crate::workflow) fn after_handoff(error: &anyhow::Error) -> Self {
        // Handoff starts the local worker. Only the adapter's confirmed
        // refusal can establish that the provider responded with a refusal.
        let reason = match super::orchestrator::request_failure_reason(error) {
            AttemptReason::ProviderFailure => AttemptReason::ProviderFailure,
            _ => AttemptReason::RequestFailed,
        };
        Self(reason)
    }
}

impl std::fmt::Display for RequestFailure {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("admitted Reader request did not return a reply")
    }
}

impl std::error::Error for RequestFailure {}

pub(in crate::workflow) fn present(
    workflow: &mut Workflow,
    policy: &ReaderPreferences,
    reader: &SelectedAdmission,
    page: bound::FirstAnswerPage,
    failed: FailureReply,
) -> Result<()> {
    use crate::workflow::resident_output::{
        format_answer_after_question, format_exchange, ResidentOutputText,
    };

    let message = crate::conversation_feedback::describe_reason(&failed.reason, false).2;
    let text = if let Some(question) = page
        .prefix
        .as_ref()
        .and_then(|shown| shown.question.as_deref())
    {
        ensure!(
            failed.question.as_deref() == Some(question),
            "selected failure belongs to another staged question"
        );
        format_answer_after_question(message)
    } else {
        failed.question.as_deref().map_or_else(
            || format!("A: {message}\n"),
            |question| format_exchange(question, message),
        )
    };
    let receipt = page.binding.receipt().clone();
    let owner = workflow
        .resident_source
        .as_mut()
        .context("selected source owner absent")?;
    let health = workflow
        .service_health
        .as_mut()
        .context("selected service health absent")?;
    let [catalog, preference] = policy.gates();
    let store_owner = reader.writer_store();
    let notice = failed
        .recognition_notice
        .filter(|_| page.binding.binding_actor() == store_owner.actor_id);
    let saved = page
        .prefix
        .as_ref()
        .and_then(|prefix| prefix.saved_question())
        .filter(|_| notice.is_some())
        .map(|question| (page.binding.clone(), question.clone()));
    let mut pin = None;
    let rendered = if owner.selected_foreground_interrupted() {
        Ok(())
    } else {
        owner.render_selected_first_answer(
            health,
            page,
            ResidentOutputText::Plain(&text),
            policy.deadline(),
            &mut |target| {
                ensure!(
                    receipt.conversation == target.conversation()
                        && (&receipt.source == target.source()
                            || (target.source().evidence_procedure
                                == crate::conversation::INSTALLED_REUSED_PREWRITE
                                && crate::conversation::matches_reader_output_source(
                                    &receipt,
                                    target.source()
                                ))),
                    "selected failure target differs from the opened request"
                );
                let mut reads = policy.reads(ReaderPhase::Result)?;
                pin = Some(SelectedAdmission::with_gates(
                    &[reader, catalog, preference],
                    |store| {
                        policy.verify_locked(store, reader, &failed.selection, &mut reads)?;
                        store_owner.pin_selected_effect(
                            &failed.selection,
                            Uuid::new_v4(),
                            &[catalog.scope(), preference.scope()],
                            &mut reads,
                        )
                    },
                )?);
                Ok(notice.map(|(root, revision)| {
                    crate::workflow::resident_source::SelectedSave::Notice {
                        reader: reader.clone(),
                        conversation: receipt.conversation,
                        document: receipt.observed_document,
                        page: receipt.observed_page,
                        root,
                        revision,
                    }
                }))
            },
        )
    };
    // Rendering can discover a page change on its final observation. A pin
    // means an edit may have begun, so that case must never be offered again.
    if pin.is_none() && !health.failed() && owner.selected_foreground_interrupted() {
        if let Some(notice) = saved.and_then(|(binding, question)| {
            SharedReturn::failure_notice(policy, binding, question, failed, None)
        }) {
            workflow.defer_shared_answer(notice);
            return Ok(());
        }
    }
    rendered
}
