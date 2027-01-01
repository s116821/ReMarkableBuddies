//! An explicit Save on a full, confirmed shared Writer draft.
use super::*;
use crate::{
    conversation::selected_reviewed_save::submit_native_save,
    workflow::resident_source::SelectedFirstOutputTarget,
};

impl SharedEditor<'_> {
    pub(super) fn save(
        &self,
        workflow: &mut Workflow,
        input: &mut RequestInput,
        keyboard: ReplyKeyboard,
        armed: &StockTypedBaseline,
        draft: OperationId,
        text: &str,
    ) -> Result<EditorReply> {
        let revision = armed
            .writer_display
            .and_then(|display| display.draft())
            .context("No displayed Writer draft")?;
        let expected = armed.observation();
        let (reader, policy, token) = workflow.shared_composer(self.config_path, true)?;
        let binding = bound_page(&reader, &token, self.conversation, expected)?;
        let Some((opened, current)) = self.checked_edit(&binding, input, armed, text)? else {
            return Ok(keep_input(armed));
        };
        let submitted = submit_native_save(
            &reader,
            &policy,
            &binding,
            expected,
            self.user(draft, text)?,
            text,
            revision,
        )?;
        let (cleared, scene) = workflow.confirm_native_clear(
            self.notebook,
            &opened,
            self.identity,
            input,
            &current,
            &armed.page,
            text,
            Some(policy.deadline()),
            |workflow, input| workflow.clear_editor_draft(input, self.conversation, draft),
        )?;
        // The clear must leave precisely the history that was armed, on
        // the same conversation page immediately after the original source.
        confirm_stock(self.notebook, &opened, input)?;
        SelectedFirstOutputTarget::for_editor_submit(
            &binding,
            &opened,
            &digest(&scene),
            &cleared,
            &submitted,
        )?;
        let target = StockOutputTarget {
            notebook: self.notebook,
            opened: &opened,
            baseline: Some(&scene),
            inserted: false,
        };
        let mut output = StockWrite::watch_keyboard(self.notebook.scene_path(&opened)?, keyboard)?;
        output.cursor = StockCursor::AfterHeading(history_heading_steps(&armed.page)?);
        let (token, message) = if self.notebook.is_saved_notebook(cleared.document)? {
            let ledger = Ledger::new(reader.writer_store().clone());
            save::reviewed(&ledger, (&reader, &policy), &binding, &submitted)
        } else {
            (
                submitted.token().clone(),
                "Draft saved. Shared export from PDF pages is unavailable.",
            )
        };

        // A lost page update must never cause the export to run again.
        let mut present = || -> Result<StockTypedBaseline> {
            let feedback = format_exchange(text, message);
            let pin = pin_stock_feedback(&policy, &reader, &token)?;
            output.write(
                workflow,
                &target,
                input,
                &feedback,
                cleared.content_revision.as_deref(),
            )?;
            let (saved_revision, page) = output.wait_for_submitted_text(
                &target,
                Some(&armed.page),
                &feedback,
                policy.deadline().min(Instant::now() + SAVE_BUDGET),
                &mut || {
                    workflow.check_request_progress()?;
                    input.poll()?;
                    self.notebook.check_session(&opened.session)
                },
            )?;
            drop(pin);
            ensure!(
                self.notebook.select_in(&opened.session)? == opened,
                "Writer destination changed while saving the result"
            );
            let saved = page::native_observation(self.identity, &target, &saved_revision)?;
            let next = bound_page(&reader, &token, self.conversation, &saved)?;
            ensure!(
                next.binding_revision() == binding.binding_revision(),
                "Writer binding changed during export"
            );
            StockTypedBaseline::remember_shared_writer(
                &reader,
                saved,
                &next,
                next.root_revision(),
                page,
                revision,
            )
        };
        Ok(match present() {
            Ok(next) => EditorReply {
                delivery: Ok(TypedReplyDelivery::Confirmed),
                next: Some(next),
            },
            Err(error) => {
                log::info!("Shared Writer Save finished without confirmed feedback: {error:#}");
                EditorReply {
                    delivery: Ok(TypedReplyDelivery::AwaitingPage),
                    next: None,
                }
            }
        })
    }
}
