use super::*;
use crate::conversation::{BindingReceipt, Ledger};
use crate::storage::{Namespace, Uuid as StoredUuid};
use crate::workflow::{
    resident_client,
    resident_output::{exact, ResidentOutputBackend},
};
use remarkable_open_sdk::{native_adapter::InsertAfter, navigation::LogicalDirection, PageKey};

fn stock_predecessor(
    data: &std::path::Path,
    source: &ReaderFacts,
    backend: &dyn ResidentOutputBackend,
    history: &[BindingReceipt],
) -> Result<Option<StoredUuid>> {
    use crate::device::stock_notebook::retained_operation;

    let mut previous = None;
    let mut unmatched = history.iter().collect::<Vec<_>>();
    while let Some(claim) = retained_operation(data, source, previous)? {
        let operation = claim.context("historical stock append claim has no operation")?;
        let index = unmatched
            .iter()
            .position(|receipt| receipt.operation == operation)
            .context("shared Reader source already has stock append work without a matching selected binding")?;
        let receipt = unmatched.swap_remove(index);
        let target = receipt.observed_page;
        ensure!(
            receipt.evidence_origin == "installed-native-guarded-v1"
                && receipt.acquisition.is_inserted()
                && receipt.observed_document.as_bytes() == source.page().document.as_bytes()
                && receipt.expected_order.last() == Some(&receipt.source.page)
                && receipt
                    .observed_order
                    .strip_prefix(receipt.expected_order.as_slice())
                    == Some(&[target])
                && !source
                    .order()
                    .iter()
                    .any(|page| page.as_bytes() == target.as_bytes()),
            "historical stock append does not identify a missing Buddy page"
        );
        ensure!(
            backend.confirms_notebook_page_deleted(source, target)?,
            "deletion of the prior Buddy page could not be verified"
        );
        previous = Some(target);
    }
    ensure!(
        unmatched.is_empty(),
        "shared Reader source has selected bindings without matching stock claims"
    );
    Ok(previous)
}

impl ResidentSourceOwner {
    pub(in crate::workflow) fn first_page_attempt(
        &self,
        source: &ReaderFacts,
        history: &[BindingReceipt],
    ) -> Result<Option<resident_client::HistoricalAttempt>> {
        let page = source.page();
        let mut unmatched = history.iter().collect::<Vec<_>>();
        let mut prior = None;
        for attempt in resident_client::attempts(&self.store)? {
            let Some(insertion) = attempt.possible_insertion() else {
                continue;
            };
            if insertion.source.page().document != page.document
                || (insertion.source.page() != page && insertion.target != page.page)
            {
                continue;
            }
            // A selected binding describes a completed opening. Only a separate,
            // unpublished attempt may be recovered as the current opening.
            let operation = StoredUuid::from_bytes(*attempt.request.frame().operation.0.as_bytes());
            if let Some(index) = unmatched
                .iter()
                .position(|receipt| receipt.operation == operation)
            {
                let receipt = unmatched.swap_remove(index);
                ensure!(
                    receipt.evidence_origin == "installed-native-guarded-v1"
                        && receipt.acquisition.is_inserted()
                        && receipt.request_fingerprint
                            == crate::storage::digest(attempt.request.encoded())
                        && matches_native_binding(receipt, &attempt),
                    "prior shared page does not match its native insertion"
                );
                continue;
            }
            ensure!(
                prior.is_none(),
                "source has competing historical insertions"
            );
            prior = Some(attempt);
        }
        ensure!(
            unmatched.is_empty(),
            "shared Reader source has bindings without a matching native insertion"
        );
        Ok(prior)
    }

    pub(in crate::workflow) fn require_no_stock_first_page_attempt(
        &self,
        source: &ReaderFacts,
    ) -> Result<()> {
        ensure!(
            crate::device::stock_notebook::retained_operation(
                &self.store.paths.data,
                source,
                None,
            )?
            .is_none(),
            "shared Reader source already has stock append work"
        );
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    pub(in crate::workflow) fn open_selected_first_page(
        &mut self,
        health: &mut ServiceHealth,
        backend: &mut dyn ResidentOutputBackend,
        capture: &ResidentSourceCapture,
        end: Instant,
        history: &[BindingReceipt],
        identify: impl Fn(StoredUuid) -> OperationId,
        mut before_effect: impl FnMut(StoredUuid, Option<StoredUuid>) -> Result<()>,
    ) -> Result<(ReaderFacts, BindingReceipt)> {
        let source = capture.notebook_source().0;
        ensure!(
            self.installed_output_selected() && self.captured_source.as_ref() == Some(source),
            "selected opening requires its current installed source"
        );
        let stock = backend.requires_stock_append()?;
        if !stock {
            self.require_no_stock_first_page_attempt(source)?;
        }
        let native_history = if stock { &[][..] } else { history };
        let prior = self.first_page_attempt(source, native_history)?;
        self.check_output_selection(end)?;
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
        let editor_order = session.supports_editor_order();
        backend.admit(&runtime, None, end)?;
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
        let check_receipt = |receipt: &BindingReceipt,
                             target: &ReaderFacts,
                             operation: StoredUuid,
                             conversation: StoredUuid|
         -> Result<()> {
            ensure!(
                receipt.operation == operation
                    && receipt.conversation == conversation
                    && receipt.source.document == document
                    && receipt.source.page == capture.page()
                    && receipt.observed_page == stored(target.page().page),
                "selected first-page receipt differs from the opened conversation"
            );
            Ok(())
        };
        if stock {
            let data = self.store.paths.data.clone();
            ensure!(
                prior.is_none(),
                "shared Reader source has native insertion work"
            );
            let after_deleted = stock_predecessor(&data, source, backend, history)?;
            ensure!(
                source.order().len() <= LEGACY_INSERTION_PAGES
                    && source.order().last() == Some(&source.page().page),
                "shared stock append requires a verified final page within the installed bound"
            );
            let conversation = StoredUuid::new_v4();
            let operation = stored(identify(conversation).0);
            before_effect(operation, None)?;
            let (target, dispatched) = self.append_stock_page(
                health,
                backend,
                StockAppendSource {
                    facts: source,
                    after_deleted,
                    operation: Some(operation),
                },
                &data,
                &runtime,
                end,
            )?;
            ensure!(
                dispatched == operation,
                "shared stock append operation changed"
            );
            ordinary_binding_absent(&self.store, stored(target.page().page))?;
            let pixels = self.output_capture(health, &target, end)?;
            let receipt = backend.selected_stock_first_page_receipt(
                conversation,
                &target,
                pixels.png(),
                operation,
            )?;
            check_receipt(&receipt, &target, operation, conversation)?;
            exact(&self.output_observe(health, end)?, &target)?;
            return Ok((target, receipt));
        }
        let confirm_deleted = |backend: &dyn ResidentOutputBackend| -> Result<()> {
            for receipt in history {
                let page = receipt.observed_page;
                ensure!(
                    !source.order().iter().any(|id| stored(*id) == page)
                        && backend.confirms_notebook_page_deleted(source, page)?,
                    "deletion of the prior Buddy page could not be verified"
                );
            }
            Ok(())
        };
        confirm_deleted(backend)?;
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
                source.order().len() <= native_insertion_page_limit(editor_order),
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
                if backend.saved_neighbor_is_ordinary(&neighbor)? {
                    exact(&self.output_observe(health, end)?, source)?;
                } else {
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
                    confirm_deleted(backend)?;
                }
            }
            let insertion = InsertAfter {
                source: source.clone(),
                target: super::operation().0,
            };
            let target = self
                .insert_and_open(health, backend, conversation, effect, insertion, end, check)?
                .context("selected page insertion refused")?;
            let attempt = self
                .first_page_attempt(source, history)?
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
        check_receipt(
            &receipt,
            &target,
            stored(attempt.request.frame().operation.0),
            attempt.conversation,
        )?;
        exact(&self.output_observe(health, end)?, &target)?;
        Ok((target, receipt))
    }
}
