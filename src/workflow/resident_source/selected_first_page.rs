use super::*;
use crate::conversation::{BindingReceipt, Ledger};
use crate::storage::{Namespace, Uuid as StoredUuid};
use crate::workflow::resident_output::{exact, ResidentOutputBackend};
use remarkable_open_sdk::native_adapter::InsertAfter;

impl ResidentSourceOwner {
    pub(in crate::workflow) fn open_selected_first_page(
        &mut self,
        health: &mut ServiceHealth,
        backend: &mut dyn ResidentOutputBackend,
        capture: &ResidentSourceCapture,
        end: Instant,
        mut before_effect: impl FnMut(StoredUuid) -> Result<()>,
    ) -> Result<(ReaderFacts, BindingReceipt)> {
        let source = capture.notebook_source().0;
        ensure!(
            self.installed_output_selected()
                && self.captured_source.as_ref() == Some(source)
                && source.order().last() == Some(&source.page().page)
                && source.order().len() <= 16,
            "selected opening requires its captured final notebook page"
        );
        self.selection.current(end)?;
        let end = end.min(self.check_source_delivery(health)?);
        self.reconnect_for_observation(health, end)?;
        let session = self
            .session
            .as_ref()
            .context("selected insertion session absent")?;
        ensure!(
            session.runtime().unresolved_operation().is_none(),
            "selected opening has unresolved native work"
        );
        backend.admit(&session.identity(), None, end)?;
        ensure!(
            !backend.uses_stock_notebook_navigation()?,
            "selected opening requires the installed InsertAfter profile"
        );
        let document = capture.document();
        ensure!(
            self.store
                .heads(
                    Namespace::Conversation,
                    Ledger::binding_id(document, capture.page())
                )?
                .is_empty(),
            "source has an ordinary conversation binding"
        );
        for attempt in crate::workflow::resident_client::attempts(&self.store)? {
            if let Some(prior) = attempt.possible_insertion() {
                ensure!(
                    prior.source.page().document != source.page().document
                        || (prior.source.page() != source.page()
                            && prior.target != source.page().page),
                    "selected opening would repeat historical insertion work"
                );
            }
        }
        backend.admit_selected_first_source(source, capture.original_source_png())?;
        exact(&self.output_observe(health, end)?, source)?;

        let effect = operation();
        let operation_id = StoredUuid::from_bytes(*effect.0.as_bytes());
        let conversation = StoredUuid::new_v4();
        let insertion = InsertAfter {
            source: source.clone(),
            target: operation().0,
        };
        let target = self
            .insert_and_open(
                health,
                backend,
                conversation,
                effect,
                insertion,
                end,
                &mut || before_effect(operation_id),
            )?
            .context("selected page insertion refused")?;
        let attempt = crate::workflow::resident_client::attempts(&self.store)?
            .into_iter()
            .find(|attempt| attempt.request.frame().operation == effect)
            .context("selected insertion did not retain its original operation")?;
        ensure!(
            attempt.conversation == conversation,
            "selected insertion conversation changed"
        );
        let receipt = backend.selected_first_page_receipt(&attempt, &target)?;
        ensure!(
            receipt.operation == operation_id
                && receipt.conversation == conversation
                && receipt.source.document == document
                && receipt.source.page == capture.page()
                && receipt.observed_page.as_bytes() == target.page().page.as_bytes(),
            "selected first-page receipt differs from the opened conversation"
        );
        exact(&self.output_observe(health, end)?, &target)?;
        Ok((target, receipt))
    }
}
