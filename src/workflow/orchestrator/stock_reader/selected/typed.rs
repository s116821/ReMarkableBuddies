//! Deliver a newly submitted shared-notebook Save on its existing Buddy page.
use super::*;
use crate::{
    conversation::{
        selected_reviewed_save::{submit, SelectedReviewedSave},
        SelectedBindingInspection, Turn,
    },
    conversation_layout::{stock_draft_matches, writer_draft_text},
    workflow::conversation_dispatch::{TypedReplyDelivery, CHOOSE_DRAFT},
};

/// The selected Store has durably accepted this editor submission. Only the
/// original commit supplies the second half of the stock Save handoff.
pub struct SharedStockSave {
    reader: Arc<SelectedAdmission>,
    policy: ReaderPreferences,
    binding: SelectedBindingCandidate,
    submitted: SelectedReviewedSave,
}

impl SharedStockSave {
    pub fn user(&self) -> &Turn {
        self.submitted.user()
    }

    pub fn user_revision(&self) -> Uuid {
        self.submitted.user_ref().revision_id
    }
}

impl Workflow {
    /// Retain a deliberate editor Save before the editor clears its input.
    pub fn submit_shared_stock_save(
        &self,
        config_path: &Path,
        observation: &SourceObservation,
        user: Turn,
        text: &str,
    ) -> Result<SharedStockSave> {
        let reader = self
            .selected
            .as_ref()
            .context("Shared service absent")?
            .admission();
        let (policy, token) = ReaderPreferences::open(
            reader.writer_store().clone(),
            config_path.to_owned(),
            &reader,
            Instant::now(),
        )?;
        let SelectedBindingInspection::HistoricalCandidate(binding) = reader
            .inspect_buddy_binding(
                &token,
                user.conversation,
                observation.document,
                observation.page,
            )?
        else {
            anyhow::bail!("Shared typed Save requires a bound conversation page")
        };
        let submitted = submit(&reader, &policy, &binding, observation, user, text)?;
        Ok(SharedStockSave {
            reader,
            policy,
            binding: *binding,
            submitted,
        })
    }

    /// Export the submitted draft after the editor has verified its post-clear
    /// scene. A later page change only affects where the status can be shown.
    pub fn finish_shared_stock_save(
        &mut self,
        submission: SharedStockSave,
        cleared: SourceObservation,
        cleared_scene: &[u8],
        mut input: RequestInput,
    ) -> Result<TypedReplyDelivery> {
        let SharedStockSave {
            reader,
            policy,
            binding,
            submitted,
        } = submission;
        let current = self
            .selected
            .as_ref()
            .context("Shared service absent")?
            .admission();
        ensure!(
            Arc::ptr_eq(&reader, &current),
            "Shared service changed after submission"
        );
        let ledger = Ledger::new(reader.writer_store().clone());
        let origin = submitted.visit();
        ensure!(
            cleared.document == origin.document
                && cleared.page == origin.page
                && cleared.visit == origin.visit
                && cleared.session == origin.session
                && cleared.capability_revision == PROCEDURE
                && cleared.evidence_procedure == PROCEDURE
                && cleared.content_revision.as_deref() == Some(digest(cleared_scene).as_str())
                && binding.binding_revision() == submitted.binding().revision_id
                && binding.receipt().conversation == submitted.user().conversation,
            "Submitted shared stock visit, owner or post-clear scene differs"
        );
        let previous = native_text::read(cleared_scene)?;
        history_heading_steps(&previous)?;
        let text = previous.text();
        let (_, history) = text
            .split_once("\n\n")
            .context("Cleared stock heading absent")?;
        let reviewed = if let Some(draft) = submitted.draft() {
            if let Some(question) = &draft.request {
                let markdown = draft
                    .written
                    .text
                    .as_deref()
                    .context("Reviewed shared draft text missing")?;
                let rendered = writer_draft_text(markdown, draft.about.as_deref())?;
                let plain = writer_draft_text(markdown, None)?;
                stock_draft_matches(history, question, &rendered, &plain)
            } else {
                true
            }
        } else {
            false
        };

        let notebook = Notebook::installed()?.for_typed_reply();
        let (token, message) = if !reviewed {
            (submitted.token().clone(), CHOOSE_DRAFT)
        } else if !notebook.is_saved_notebook(cleared.document)? {
            (
                submitted.token().clone(),
                "Draft saved. Shared export from PDF pages is unavailable.",
            )
        } else {
            save::reviewed(&ledger, (&reader, &policy), &binding, &submitted)
        };
        let user = submitted.user();
        let request = user
            .text
            .as_deref()
            .context("Missing shared typed request")?;
        let result = (|| {
            let page = notebook.select_in(&cleared.session)?;
            ensure!(
                page.document() == cleared.document
                    && page.page() == cleared.page
                    && page.visit == cleared.visit,
                "Shared conversation page changed after submission"
            );
            let target = StockOutputTarget {
                notebook: &notebook,
                opened: &page,
                baseline: Some(cleared_scene),
                inserted: false,
            };
            writer::present(
                self,
                &reader,
                &policy,
                &binding,
                &target,
                (&mut input, None),
                (token, user.exchange),
                (request, message, message),
            )
        })();
        Ok(match result {
            Ok(()) => TypedReplyDelivery::Confirmed,
            Err(error) => {
                log::info!(
                    "Shared typed Save finished without a confirmed page receipt: {error:#}"
                );
                TypedReplyDelivery::AwaitingPage
            }
        })
    }
}
