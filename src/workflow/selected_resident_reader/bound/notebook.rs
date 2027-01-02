//! Whole-notebook requests use the original page and the order after opening Buddy.
use super::*;
use crate::{
    retrieval::notebook::Progress,
    workflow::{
        orchestrator::whole_notebook_writer::acquire_shared,
        saved_notebook::recheck_shared_originals,
    },
    writer::{
        notebook::{command, selected, ValidatedNotebook},
        ModelStage,
    },
};
use std::collections::BTreeSet;

pub(super) struct Request {
    pub request: String,
    pub export: Option<NoteExport>,
    pub guidance: Option<String>,
    pub handwriting: Option<ConfirmedContext>,
}

fn check_page(workflow: &mut Workflow, target: &ReaderFacts, deadline: Instant) -> Result<()> {
    let owner = workflow
        .resident_source
        .as_mut()
        .context("Shared source owner absent")?;
    let health = workflow
        .service_health
        .as_mut()
        .context("Shared service health absent")?;
    owner.resume_after_recognition(health, deadline)?;
    owner.confirm_selected_neighbor(health, target, deadline)
}

impl Request {
    #[allow(clippy::too_many_arguments)]
    pub(super) fn draft(
        self,
        page: FirstAnswerPage,
        workflow: &mut Workflow,
        reader: &SelectedAdmission,
        policy: &ReaderPreferences,
        capture: &ResidentSourceCapture,
        operation: Uuid,
        model: &str,
        engine: &mut impl LLMEngine,
    ) -> Result<()> {
        let binding = &page.binding;
        let token = binding.selection();
        let receipt = binding.receipt();
        let source = capture.notebook_source().0.page();
        let facts = ReaderFacts::new(source, page.target.order().to_vec())
            .map_err(|error| anyhow::anyhow!("Shared notebook order: {error:?}"))?;
        let order: Vec<_> = facts
            .order()
            .iter()
            .map(|id| Uuid::from_bytes(*id.as_bytes()))
            .collect();
        ensure!(
            Uuid::from_bytes(*source.document.as_bytes()) == receipt.source.document
                && Uuid::from_bytes(*source.page.as_bytes()) == receipt.source.page
                && page.target.page().document == source.document
                && Uuid::from_bytes(*page.target.page().page.as_bytes()) == receipt.observed_page
                && order
                    .windows(2)
                    .any(|pair| pair == [receipt.source.page, receipt.observed_page]),
            "Shared notebook source and conversation are no longer adjacent"
        );
        let command = command::Request::GenerateAcquiredNotebook {
            conversation: receipt.conversation,
            operation,
            request: self.request.clone(),
            guidance: self.guidance.clone(),
        };
        command.preflight()?;
        let deadline = policy.deadline();
        check_page(workflow, &page.target, deadline)?;
        let verify_context = |context: Option<&ConfirmedContext>| {
            let mut reads = policy.reads(ReaderPhase::Submission)?;
            super::super::writer::with_ink_context(
                reader,
                policy,
                token,
                context,
                &mut reads,
                |_, _| Ok(()),
            )
        };
        verify_context(self.handwriting.as_ref())?;
        let inputs = acquire_shared(reader, policy, token, &facts, &mut || {
            workflow.check_request_progress()
        });
        let (saved, raster) = match inputs {
            Ok(inputs) => inputs,
            Err(error) => {
                let selection = token.clone();
                if let Err(failure) = show_writer_failure(
                    workflow,
                    policy,
                    reader,
                    page,
                    selection,
                    operation,
                    (
                        &self.request,
                        "I couldn't read the entire notebook. No note was made.",
                        None,
                    ),
                ) {
                    log::debug!("Cannot show notebook notice: {failure:#}");
                }
                return Err(error);
            }
        };
        let excluded: BTreeSet<_> = facts
            .order()
            .iter()
            .filter(|id| !saved.original_pages().contains(id))
            .map(|id| Uuid::from_bytes(*id.as_bytes()))
            .collect();
        let mut progress = |boundary: bool| -> Result<()> {
            workflow.check_request_progress()?;
            if boundary {
                recheck_shared_originals(&facts, &saved, deadline, &mut || {
                    workflow.check_request_progress()
                })?;
                check_page(workflow, &page.target, deadline)?;
            }
            Ok(())
        };
        let frozen = raster.images(receipt.source.document, &order, &excluded, |images| {
            let originals = images.admit_originals(receipt.source.page, &images.image_digest()?)?;
            // Exclude all original images from handwriting examples, including
            // the pages that weren't visible when Buddy recognized the request.
            let handwriting =
                policy.capture_handwriting(reader, token, &originals.target_hashes)?;
            let context = handwriting.as_ref().map(|capture| &capture.context);
            let mut waiting = false;
            let normalized = originals.normalize(
                model,
                self.guidance.as_deref(),
                context,
                &mut ModelStage::for_notebook(engine, deadline),
                &mut |phase| {
                    if phase == Progress::AfterResponse {
                        policy.finish_model_wait();
                        waiting = false;
                    }
                    let boundary =
                        matches!(phase, Progress::BeforeDispatch | Progress::AfterResponse);
                    progress(boundary)?;
                    if boundary {
                        verify_context(context)?;
                    }
                    if phase == Progress::BeforeDispatch {
                        policy.start_model_wait()?;
                        waiting = true;
                    }
                    Ok(())
                },
            );
            // A refused or interrupted model call has no AfterResponse event.
            if waiting {
                policy.finish_model_wait();
            }
            let bytes = serde_json::to_vec(&normalized?)?;
            ValidatedNotebook::from_bytes(&bytes, &crate::storage::digest(&bytes))
        })?;
        drop(raster);
        let draft = match selected::run_acquired(
            reader,
            policy,
            token,
            binding,
            &command,
            frozen,
            engine,
            &mut progress,
        )? {
            selected::AcquiredOutcome::Draft(draft) => *draft,
            selected::AcquiredOutcome::Failed(stage) => {
                return show_writer_failure(
                    workflow,
                    policy,
                    reader,
                    page,
                    stage.token,
                    operation,
                    (
                        &self.request,
                        crate::conversation_feedback::draft_failure_message(),
                        Some(WriterBoundary {
                            root: stage.root,
                            display: WriterDisplay::Notice(stage.revision),
                        }),
                    ),
                );
            }
        };
        ensure!(
            draft.written.exchange == operation
                && draft.written.conversation == receipt.conversation,
            "Shared notebook draft differs from this request"
        );
        let (output_token, message) = if let Some(choice) = self.export {
            progress(true)?;
            let (token, message) =
                selected_save::resident_notebook(reader, policy, binding, &draft, choice, &|| {
                    recheck_shared_originals(&facts, &saved, deadline, &mut || Ok(()))
                });
            (token, Some(message))
        } else {
            (draft.token, None)
        };
        present_writer(
            workflow,
            policy,
            reader,
            page,
            output_token,
            (&self.request, None, message),
            DisplayDraft {
                written: &draft.written,
                root: draft.root.revision_id,
                revision: draft.turn.revision_id,
            },
        )
    }
}
