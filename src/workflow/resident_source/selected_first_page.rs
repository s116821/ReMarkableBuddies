use super::*;
use crate::conversation::{BindingReceipt, Ledger};
use crate::storage::{Namespace, Uuid as StoredUuid};
use crate::workflow::{
    resident_client,
    resident_output::{exact, ResidentOutputBackend},
};
use remarkable_open_sdk::{native_adapter::InsertAfter, navigation::LogicalDirection, PageKey};

impl ResidentSourceOwner {
    pub(in crate::workflow) fn first_page_attempt(
        &self,
        source: &ReaderFacts,
    ) -> Result<Option<resident_client::HistoricalAttempt>> {
        let page = source.page();
        let mut attempts = resident_client::attempts(&self.store)?
            .into_iter()
            .filter(|attempt| {
                attempt.possible_insertion().is_some_and(|insertion| {
                    insertion.source.page().document == page.document
                        && (insertion.source.page() == page || insertion.target == page.page)
                })
            });
        let prior = attempts.next();
        ensure!(
            attempts.next().is_none(),
            "source has competing historical insertions"
        );
        Ok(prior)
    }

    pub(in crate::workflow) fn open_selected_first_page(
        &mut self,
        health: &mut ServiceHealth,
        backend: &mut dyn ResidentOutputBackend,
        capture: &ResidentSourceCapture,
        end: Instant,
        identify: impl Fn(StoredUuid) -> OperationId,
        mut before_effect: impl FnMut(StoredUuid, Option<StoredUuid>) -> Result<()>,
    ) -> Result<(ReaderFacts, BindingReceipt)> {
        let source = capture.notebook_source().0;
        ensure!(
            self.installed_output_selected() && self.captured_source.as_ref() == Some(source),
            "selected opening requires its current installed source"
        );
        let prior = self.first_page_attempt(source)?;
        self.selection.current(end)?;
        let end = end.min(self.check_source_delivery(health)?);
        self.reconnect_for_observation(health, end)?;
        let session = self
            .session
            .as_ref()
            .context("selected insertion session absent")?;
        ensure!(
            session.runtime().unresolved_operation().is_none(),
            "selected opening has unresolved native insertion work"
        );
        let runtime = session.identity();
        backend.admit(&runtime, None, end)?;
        ensure!(
            !backend.uses_stock_notebook_navigation()?,
            "selected opening requires the installed InsertAfter profile"
        );
        let document = capture.document();
        let stored = |uuid: Uuid| StoredUuid::from_bytes(*uuid.as_bytes());
        let ordinary_binding_absent = |store: &Store, page| -> Result<()> {
            ensure!(
                store
                    .heads(Namespace::Conversation, Ledger::binding_id(document, page))?
                    .is_empty(),
                "selected opening conflicts with an ordinary conversation binding"
            );
            Ok(())
        };
        ordinary_binding_absent(&self.store, capture.page())?;
        backend.admit_selected_first_source(source, capture.original_source_png())?;
        exact(&self.output_observe(health, end)?, source)?;
        let (target, attempt, recovered) = if let Some(attempt) = prior {
            let original = attempt.request.frame();
            let insertion = attempt
                .possible_insertion()
                .context("historical insertion absent")?;
            let scope = &original.scope.runtime;
            let expected = PageKey {
                document: source.page().document,
                page: insertion.target,
            };
            ensure!(
                identify(attempt.conversation) == original.operation
                    && insertion.source.page() == source.page()
                    && scope.profile_sha256 == runtime.profile_sha256
                    && scope.adapter_sha256 == runtime.adapter_sha256
                    && matches!(&attempt.reply, Some(Reply::InsertionObserved { target, after_order })
                        if *target == expected && after_order == source.order()),
                "historical insertion cannot confirm a selected opening"
            );
            let target = ReaderFacts::new(expected, source.order().to_vec())
                .map_err(|error| anyhow::anyhow!("recovered selected target: {error:?}"))?;
            ordinary_binding_absent(&self.store, stored(expected.page))?;
            let operation = stored(original.operation.0);
            let observed = self.output_navigate(
                health,
                backend,
                source,
                LogicalDirection::Next,
                end,
                &mut || before_effect(operation, Some(stored(expected.page))),
            )?;
            exact(&observed, &target)?;
            let pixels = self.output_capture(health, &target, end)?;
            (target, attempt, Some(pixels))
        } else {
            ensure!(
                source.order().len() <= 16,
                "selected insertion order exceeds installed bound"
            );
            let conversation = StoredUuid::new_v4();
            let effect = identify(conversation);
            let operation = stored(effect.0);
            let next = source
                .order()
                .windows(2)
                .find_map(|pair| (pair[0] == source.page().page).then_some(pair[1]));
            let check = &mut || before_effect(operation, next.map(stored));
            if let Some(next) = next {
                ordinary_binding_absent(&self.store, stored(next))?;
                let neighbor = ReaderFacts::new(
                    PageKey {
                        document: source.page().document,
                        page: next,
                    },
                    source.order().to_vec(),
                )
                .map_err(|error| anyhow::anyhow!("selected neighbor identity: {error:?}"))?;
                let observed = self.output_navigate(
                    health,
                    backend,
                    source,
                    LogicalDirection::Next,
                    end,
                    check,
                )?;
                exact(&observed, &neighbor)?;
                let pixels = self.output_capture(health, &neighbor, end)?;
                let ordinary = backend.selected_neighbor_is_ordinary(&neighbor, pixels.png());
                self.return_from_neighbor(health, backend, &neighbor, source, end, check)?;
                ensure!(
                    ordinary?,
                    "selected neighbor is not a verified ordinary page"
                );
            }
            let insertion = InsertAfter {
                source: source.clone(),
                target: super::operation().0,
            };
            let target = self
                .insert_and_open(health, backend, conversation, effect, insertion, end, check)?
                .context("selected page insertion refused")?;
            let attempt = self
                .first_page_attempt(source)?
                .context("selected insertion did not retain its operation")?;
            ensure!(
                attempt.conversation == conversation && attempt.request.frame().operation == effect,
                "selected insertion operation changed"
            );
            (target, attempt, None)
        };
        let receipt = backend.selected_first_page_receipt(
            &attempt,
            &target,
            recovered.as_ref().map(|capture| capture.png()),
        );
        if recovered.is_some()
            && receipt
                .as_ref()
                .is_err_and(|error| error.is::<crate::device::native_text::PageContainsContent>())
        {
            let operation = stored(attempt.request.frame().operation.0);
            self.return_from_neighbor(health, backend, &target, source, end, &mut || {
                before_effect(operation, Some(stored(target.page().page)))
            })?;
        }
        let receipt = receipt?;
        ensure!(
            receipt.operation == stored(attempt.request.frame().operation.0)
                && receipt.conversation == attempt.conversation
                && receipt.source.document == document
                && receipt.source.page == capture.page()
                && receipt.observed_page == stored(target.page().page),
            "selected first-page receipt differs from the opened conversation"
        );
        exact(&self.output_observe(health, end)?, &target)?;
        Ok((target, receipt))
    }
}
