//! Current selected associations are historical evidence, never effect permits.
use super::{
    BindingReceipt, DocumentOwnership, Ledger, Record, SelectedAdmission, SelectedDomainProjection,
};
use crate::storage::selection::{SelectedSnapshot, SelectionToken};
use crate::storage::{Namespace, Uuid};
use anyhow::{ensure, Result};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SelectedBindingUnresolved {
    RootNotSelected,
    RootDeleted,
    BindingNotSelected,
    BindingDeleted,
    RootUnbound,
    RootBoundElsewhere,
    OtherConversation,
}

/// No public constructor or mutable access; a saved result never holds admission.
#[derive(Clone, Debug, PartialEq)]
pub struct SelectedBindingCandidate {
    selection: SelectionToken,
    root_revision: Uuid,
    binding_revision: Uuid,
    binding_actor: Uuid,
    #[cfg(all(target_os = "linux", feature = "installed-resident-output"))]
    no_turns: bool,
    receipt: BindingReceipt,
}
impl SelectedBindingCandidate {
    pub fn selection(&self) -> &SelectionToken {
        &self.selection
    }
    pub fn root_revision(&self) -> Uuid {
        self.root_revision
    }
    pub fn binding_revision(&self) -> Uuid {
        self.binding_revision
    }
    #[cfg(all(target_os = "linux", feature = "installed-resident-output"))]
    pub(crate) fn binding_actor(&self) -> Uuid {
        self.binding_actor
    }
    #[cfg(all(target_os = "linux", feature = "installed-resident-output"))]
    pub(crate) fn unused_page_revision(&self) -> Option<&str> {
        self.no_turns
            .then_some(self.receipt.persisted_revision.as_str())
    }
    pub fn receipt(&self) -> &BindingReceipt {
        &self.receipt
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum SelectedBindingInspection {
    HistoricalCandidate(Box<SelectedBindingCandidate>),
    Unresolved(SelectedBindingUnresolved),
}

impl SelectedAdmission {
    /// Project Buddy exclusions only from the verified selected document snapshot.
    /// This is historical evidence for reading originals, never page authority.
    #[cfg(all(target_os = "linux", feature = "installed-resident-output"))]
    pub(crate) fn selected_notebook_page_exclusions(
        snapshot: &SelectedSnapshot,
        document: Uuid,
        pages: &[Uuid],
    ) -> Result<Vec<Uuid>> {
        let projection = SelectedDomainProjection::from_snapshot(snapshot)?;
        let mut excluded = Vec::new();
        for &page in pages {
            let Some((_, record)) =
                projection.head(Namespace::Conversation, Ledger::binding_id(document, page))
            else {
                continue;
            };
            let Some(Record::Binding(binding)) = record else {
                anyhow::bail!("Selected notebook Buddy ownership is unresolved");
            };
            let SelectedBindingInspection::HistoricalCandidate(candidate) = inspect_projection(
                &snapshot.token,
                &projection,
                binding.conversation,
                document,
                page,
            )?
            else {
                anyhow::bail!("Selected notebook Buddy binding cannot be established");
            };
            ensure!(
                super::settlement::installed_reader_origin(&candidate.receipt().evidence_origin),
                "Selected notebook Buddy ownership lacks installed evidence"
            );
            excluded.push(page);
        }
        Ok(excluded)
    }

    /// Read only the accepted current selected closure. Missing heads are not
    /// record-key absence coverage, and never imply an unclaimed native page.
    pub fn inspect_buddy_binding(
        &self,
        accepted: &SelectionToken,
        conversation: Uuid,
        document: Uuid,
        page: Uuid,
    ) -> Result<SelectedBindingInspection> {
        ensure!(
            !conversation.is_nil() && !document.is_nil() && !page.is_nil(),
            "nil binding query identity"
        );
        self.with_current(accepted, |snapshot| {
            inspect(snapshot, conversation, document, page)
        })
    }

    #[cfg(all(target_os = "linux", feature = "installed-resident-output"))]
    pub(crate) fn reopened_native_answer(
        &self,
        live: &super::SourceObservation,
        order: &[Uuid],
    ) -> Result<Option<SelectedBindingCandidate>> {
        self.reopened_native_display(live, order, None)
    }

    #[cfg(all(target_os = "linux", feature = "installed-resident-output"))]
    pub(crate) fn reopened_native_display(
        &self,
        live: &super::SourceObservation,
        order: &[Uuid],
        display: Option<super::selected_reviewed_save::WriterDisplay>,
    ) -> Result<Option<SelectedBindingCandidate>> {
        use super::selected_reviewed_save::{
            matches_latest_native_answer, native_answer_visit, reviewed_draft, WriterDisplay,
            INSTALLED_SAVED_DRAFT,
        };

        Ledger::validate_observation(live)?;
        let reopened = WriterDisplay::reopened_procedure(display);
        if (live.evidence_procedure != reopened && live.evidence_procedure != INSTALLED_SAVED_DRAFT)
            || !live
                .content_revision
                .as_deref()
                .is_some_and(crate::storage::valid_digest)
            || crate::memory::catalog::document_key(live.document)? != self.scope().key_sha256
        {
            return Ok(None);
        }
        self.with_ready_gates(|store| {
            let Some(snapshot) =
                store.selected_snapshot(self.scope(), crate::storage::MAX_ITEMS)?
            else {
                return Ok(None);
            };
            let projection = SelectedDomainProjection::from_snapshot(&snapshot)?;
            let binding_id = Ledger::binding_id(live.document, live.page);
            let Some((_, Some(Record::Binding(binding)))) =
                projection.head(Namespace::Conversation, binding_id)
            else {
                return Ok(None);
            };
            let SelectedBindingInspection::HistoricalCandidate(candidate) = inspect_projection(
                &snapshot.token,
                &projection,
                binding.conversation,
                live.document,
                live.page,
            )?
            else {
                return Ok(None);
            };
            let receipt = candidate.receipt();
            if candidate.binding_actor() != store.actor_id
                || receipt.source.document != live.document
                || !native_answer_visit(receipt, live)
                || !receipt.matches_resident_placement(live.page, order.iter().copied())
            {
                return Ok(None);
            }
            let Some((_, Some(Record::Root(root)))) =
                projection.head(Namespace::Conversation, binding.conversation)
            else {
                return Ok(None);
            };
            let matches = match display {
                Some(WriterDisplay::Blank) => {
                    super::selected_reviewed_save::matches_empty_native_root(
                        &projection,
                        root,
                        live,
                        store.actor_id,
                    )?
                }
                Some(WriterDisplay::Draft(revision)) => {
                    let records = projection.inspect(root.id)?;
                    let Some(turn) =
                        crate::writer::latest_draft(&records, Some(root.next_sequence))
                    else {
                        return Ok(None);
                    };
                    let Some(last) = records.iter().rev().find_map(|record| match record {
                        Record::Turn(turn) => Some(turn),
                        _ => None,
                    }) else {
                        return Ok(None);
                    };
                    last.sequence.checked_add(1) == Some(root.next_sequence)
                        && [last.id, turn.id].into_iter().all(|id| {
                            projection
                                .head(Namespace::Conversation, id)
                                .is_some_and(|(head, _)| head.actor_id == store.actor_id)
                        })
                        && reviewed_draft(&projection, turn, live.document)?
                            .is_some_and(|draft| draft.matches_display(revision, last, live))
                }
                Some(WriterDisplay::Notice(revision)) => {
                    // A notice has no completed answer. Its verified input
                    // line belongs only to the exact latest local turn.
                    let records = projection.inspect(root.id)?;
                    let mut turns = records.iter().rev().filter_map(|record| match record {
                        Record::Turn(turn) => Some(turn),
                        _ => None,
                    });
                    let Some(last) = turns.next() else {
                        return Ok(None);
                    };
                    let previous = turns.next();
                    let typed = super::selected_reviewed_save::typed_reader_notice(last, previous);
                    last.sequence.checked_add(1) == Some(root.next_sequence)
                        && (super::selected_reviewed_save::writer_failure_notice(
                            &projection,
                            &records,
                            receipt,
                            store.actor_id,
                            last,
                            Some(revision),
                        )
                        .is_some()
                            || super::selected_reviewed_save::generated_writer_notice(
                                &projection,
                                receipt,
                                store.actor_id,
                                last,
                                revision,
                            )?
                            .is_some()
                            || (projection
                                .head(Namespace::Conversation, last.id)
                                .is_some_and(|(head, _)| {
                                    head.actor_id == store.actor_id && head.revision_id == revision
                                })
                                && (typed
                                    || super::selected_reviewed_save::saved_answer_source(
                                        &projection,
                                        receipt,
                                        store.actor_id,
                                        last,
                                        previous,
                                    )
                                    .is_some()
                                    || Ledger::handwritten_notice_before(
                                        &records,
                                        root.next_sequence,
                                    )
                                    .is_some_and(|(_, notice, _)| notice.id == last.id))))
                }
                None => matches_latest_native_answer(&projection, root, live, store.actor_id)?,
            };
            Ok(matches.then_some(*candidate))
        })
    }

    #[cfg(all(target_os = "linux", feature = "installed-resident-output"))]
    pub(crate) fn selected_successor_locked(
        &self,
        store: &crate::storage::Store,
        token: &SelectionToken,
        snapshot: &SelectedSnapshot,
        source: &remarkable_open_sdk::native_adapter::ReaderFacts,
        reads: &mut crate::storage::selection::SelectedReadBudget,
    ) -> Result<Option<(SelectedBindingCandidate, super::ContextView, bool)>> {
        self.successor_locked(
            store,
            token,
            snapshot,
            source,
            "installed-native-guarded-v1",
            reads,
        )
    }

    #[cfg(all(target_os = "linux", feature = "installed-resident-output"))]
    pub(crate) fn current_stock_conversation(
        &self,
        snapshot: &SelectedSnapshot,
        document: Uuid,
        page: Uuid,
    ) -> Result<bool> {
        self.current_conversation(
            snapshot,
            document,
            page,
            crate::device::stock_reader::PROCEDURE,
        )
    }

    #[cfg(all(target_os = "linux", feature = "installed-resident-output"))]
    pub(crate) fn current_native_conversation(
        &self,
        snapshot: &SelectedSnapshot,
        document: Uuid,
        page: Uuid,
    ) -> Result<bool> {
        self.current_conversation(snapshot, document, page, "installed-native-guarded-v1")
    }

    #[cfg(all(target_os = "linux", feature = "installed-resident-output"))]
    fn current_conversation(
        &self,
        snapshot: &SelectedSnapshot,
        document: Uuid,
        page: Uuid,
        origin: &str,
    ) -> Result<bool> {
        let route = if origin == crate::device::stock_reader::PROCEDURE {
            "stock"
        } else {
            "native"
        };
        ensure!(
            snapshot.token.scope() == self.scope()
                && crate::memory::catalog::document_key(document)? == self.scope().key_sha256,
            "foreign selected {route} document"
        );
        let projection = SelectedDomainProjection::from_snapshot(snapshot)?;
        let Some((_, record)) =
            projection.head(Namespace::Conversation, Ledger::binding_id(document, page))
        else {
            return Ok(false);
        };
        let Some(Record::Binding(binding)) = record else {
            anyhow::bail!("selected {route} page has an unresolved binding");
        };
        ensure!(
            binding.receipt.evidence_origin == origin
                && matches!(
                    inspect_projection(
                        &snapshot.token,
                        &projection,
                        binding.conversation,
                        document,
                        page
                    )?,
                    SelectedBindingInspection::HistoricalCandidate(_)
                ),
            "current page is not a compatible shared {route} conversation"
        );
        Ok(true)
    }

    #[cfg(all(target_os = "linux", feature = "installed-resident-output"))]
    pub(crate) fn stock_successor_locked(
        &self,
        store: &crate::storage::Store,
        token: &SelectionToken,
        snapshot: &SelectedSnapshot,
        source: &remarkable_open_sdk::native_adapter::ReaderFacts,
        reads: &mut crate::storage::selection::SelectedReadBudget,
    ) -> Result<Option<(SelectedBindingCandidate, super::ContextView, bool)>> {
        self.successor_locked(
            store,
            token,
            snapshot,
            source,
            crate::device::stock_reader::PROCEDURE,
            reads,
        )
    }

    #[cfg(all(target_os = "linux", feature = "installed-resident-output"))]
    // Reuse the complete document verified inside the same gate acquisition.
    // Navigation and later writes still require their own current selection.
    fn successor_locked(
        &self,
        store: &crate::storage::Store,
        token: &SelectionToken,
        snapshot: &SelectedSnapshot,
        source: &remarkable_open_sdk::native_adapter::ReaderFacts,
        origin: &str,
        reads: &mut crate::storage::selection::SelectedReadBudget,
    ) -> Result<Option<(SelectedBindingCandidate, super::ContextView, bool)>> {
        ensure!(
            self.uses_store_ref(store) && token.scope() == self.scope(),
            "foreign selection"
        );
        let document = Uuid::from_bytes(*source.page().document.as_bytes());
        ensure!(
            crate::memory::catalog::document_key(document)? == self.scope().key_sha256,
            "foreign selected source document"
        );
        let source_index = source
            .order()
            .iter()
            .position(|page| *page == source.page().page)
            .ok_or_else(|| anyhow::anyhow!("selected source missing from order"))?;
        let Some(target) = source.order().get(source_index + 1) else {
            return Ok(None);
        };
        let target = Uuid::from_bytes(*target.as_bytes());
        ensure!(&snapshot.token == token, "selected document changed");
        let projection = SelectedDomainProjection::from_snapshot(snapshot)?;
        if origin == crate::device::stock_reader::PROCEDURE {
            let page = Uuid::from_bytes(*source.page().page.as_bytes());
            ensure!(
                projection
                    .head(Namespace::Conversation, Ledger::binding_id(document, page))
                    .is_none(),
                "Selected stock Reader source is already a bound conversation page"
            );
        }
        let Some((_, Some(Record::Binding(binding)))) = projection.head(
            Namespace::Conversation,
            Ledger::binding_id(document, target),
        ) else {
            return Ok(None);
        };
        let SelectedBindingInspection::HistoricalCandidate(candidate) = inspect_projection(
            &snapshot.token,
            &projection,
            binding.conversation,
            document,
            target,
        )?
        else {
            anyhow::bail!("selected successor binding unresolved");
        };
        let receipt = candidate.receipt();
        if receipt.evidence_origin != origin
            || receipt.source.document != document
            || receipt.source.page != Uuid::from_bytes(*source.page().page.as_bytes())
            || (origin != crate::device::stock_reader::PROCEDURE
                && !receipt.matches_resident_placement(
                    receipt.source.page,
                    source
                        .order()
                        .iter()
                        .map(|page| Uuid::from_bytes(*page.as_bytes())),
                ))
        {
            return Ok(None);
        }
        let context_only =
            super::reader_uncertainty::bound_reader_context(store, snapshot, receipt, reads)?;
        let records = projection.inspect(receipt.conversation)?;
        let history = Ledger::source_page_history(&records, receipt)?;
        Ok(Some((*candidate, history, context_only)))
    }
}

#[cfg(all(target_os = "linux", feature = "installed-resident-output"))]
impl SelectedAdmission {
    /// The selected closure identifies historical source bindings. The
    /// resident owner must reconcile any such binding before permitting an effect.
    pub(crate) fn selected_first_page_locked(
        &self,
        store: &crate::storage::Store,
        token: &SelectionToken,
        snapshot: &SelectedSnapshot,
        source: (Uuid, Uuid),
        neighbor: Option<Uuid>,
        reads: &mut crate::storage::selection::SelectedReadBudget,
    ) -> Result<(SelectedDomainProjection, Vec<BindingReceipt>)> {
        let (document, page) = source;

        ensure!(
            self.uses_store_ref(store)
                && token.scope() == self.scope()
                && crate::memory::catalog::document_key(document)? == self.scope().key_sha256,
            "foreign selected first page"
        );
        ensure!(
            &snapshot.token == token,
            "selected first-page document changed"
        );
        let projection = SelectedDomainProjection::from_snapshot(snapshot)?;
        ensure!(
            projection
                .head(Namespace::Conversation, Ledger::binding_id(document, page))
                .is_none(),
            "selected first-page source has a binding head"
        );
        if let Some(neighbor) = neighbor {
            ensure!(
                projection
                    .head(
                        Namespace::Conversation,
                        Ledger::binding_id(document, neighbor)
                    )
                    .is_none(),
                "selected first-page neighbor has a binding head"
            );
        }
        let mut history = Vec::new();
        for envelope in snapshot.selected_records.iter().filter(|record| {
            record.namespace == Namespace::Conversation
                && record.kind == crate::storage::Kind::Value
                && record.payload["record_kind"] == "binding"
        }) {
            if let Record::Binding(binding) = Ledger::decode(envelope)? {
                if binding.receipt.source.document == document
                    && binding.receipt.source.page == page
                    && !history.contains(&binding.receipt)
                {
                    history.push(binding.receipt);
                }
            }
        }
        super::reader_uncertainty::validate_document_with_reads(
            store,
            snapshot,
            document,
            None,
            Some(reads),
        )?;
        Ok((projection, history))
    }

    pub(crate) fn publish_first_page_locked(
        &self,
        store: &crate::storage::Store,
        snapshot: SelectedSnapshot,
        receipt: BindingReceipt,
        admitted_history: &[BindingReceipt],
        reads: &mut crate::storage::selection::SelectedReadBudget,
        check: &mut dyn FnMut() -> Result<()>,
    ) -> Result<SelectedBindingCandidate> {
        ensure!(
            receipt.evidence_origin == "installed-native-guarded-v1",
            "selected first page lacks verified insertion evidence"
        );
        self.publish_inserted_page_locked(store, snapshot, receipt, admitted_history, reads, check)
    }

    pub(crate) fn publish_stock_first_page_locked(
        &self,
        store: &crate::storage::Store,
        snapshot: SelectedSnapshot,
        receipt: BindingReceipt,
        admitted_history: &[BindingReceipt],
        reads: &mut crate::storage::selection::SelectedReadBudget,
        check: &mut dyn FnMut() -> Result<()>,
    ) -> Result<SelectedBindingCandidate> {
        ensure!(
            receipt.evidence_origin == crate::device::stock_reader::PROCEDURE
                && receipt.source.evidence_procedure == receipt.evidence_origin,
            "selected stock first page lacks verified insertion evidence"
        );
        self.publish_inserted_page_locked(store, snapshot, receipt, admitted_history, reads, check)
    }

    fn publish_inserted_page_locked(
        &self,
        store: &crate::storage::Store,
        snapshot: SelectedSnapshot,
        receipt: BindingReceipt,
        admitted_history: &[BindingReceipt],
        reads: &mut crate::storage::selection::SelectedReadBudget,
        check: &mut dyn FnMut() -> Result<()>,
    ) -> Result<SelectedBindingCandidate> {
        use super::{pending, Acknowledgment, Binding, Receipt, Root, SCHEMA};
        use crate::storage::{Envelope, Kind, FORMAT};
        use std::collections::{BTreeMap, BTreeSet};

        Ledger::validate_binding_receipt(&receipt)?;
        ensure!(
            receipt.acquisition.is_inserted(),
            "selected first page lacks verified insertion evidence"
        );
        let neighbor = receipt
            .expected_order
            .windows(2)
            .find_map(|pair| (pair[0] == receipt.source.page).then_some(pair[1]));
        let token = &snapshot.token;
        let (projection, history) = self.selected_first_page_locked(
            store,
            token,
            &snapshot,
            (receipt.source.document, receipt.source.page),
            neighbor,
            reads,
        )?;
        ensure!(
            history == admitted_history,
            "selected source history changed"
        );
        let operation = receipt.operation;
        let conversation = receipt.conversation;
        let id = Ledger::binding_id(receipt.observed_document, receipt.observed_page);
        ensure!(
            [conversation, id, Ledger::receipt_id(operation)]
                .iter()
                .all(|id| projection.head(Namespace::Conversation, *id).is_none()),
            "selected first-page identity already exists"
        );
        let record = |record_id: Uuid, record: Record| -> Result<Envelope> {
            let envelope = Envelope {
                envelope_version: FORMAT,
                namespace: Namespace::Conversation,
                domain_schema_version: SCHEMA,
                record_id,
                revision_id: Uuid::new_v5(
                    &operation,
                    format!("first-page-revision:{record_id}").as_bytes(),
                ),
                operation_id: Uuid::new_v5(
                    &operation,
                    format!("first-page-record:{record_id}").as_bytes(),
                ),
                actor_id: store.actor_id,
                parents: BTreeSet::new(),
                kind: Kind::Value,
                payload: serde_json::to_value(record)?,
                media_descriptors: vec![],
            };
            Ledger::decode(&envelope)?;
            Ok(envelope)
        };
        let root = record(
            conversation,
            Record::Root(Root {
                id: conversation,
                next_sequence: 0,
                binding: Some(id),
                created_ms: receipt.observed_ms,
                updated_ms: receipt.observed_ms,
            }),
        )?;
        let binding = record(
            id,
            Record::Binding(Binding {
                id,
                conversation,
                receipt: receipt.clone(),
            }),
        )?;
        let root_revision = root.revision_id;
        let binding_revision = binding.revision_id;
        let original = record(
            Ledger::receipt_id(operation),
            Record::Receipt(Receipt {
                fingerprint: Ledger::fingerprint(&(
                    "selected-first-page-v1",
                    token.selection_sha256(),
                    &receipt,
                ))?,
                acknowledgment: Acknowledgment {
                    operation,
                    conversation,
                    records: vec![conversation, id],
                    applied_root_revision: root_revision,
                    binding: Some(id),
                },
                admitted_intent: None,
                marked_question: None,
            }),
        )?;
        let addition = vec![root, binding, original];
        let mut records = snapshot.selected_records;
        records.extend_from_slice(&addition);
        let mut references = snapshot.transaction.selected.records;
        let pins = addition
            .iter()
            .map(pending::pin)
            .collect::<Result<Vec<_>>>()?;
        references.extend(pins.iter().map(|pin| pin.object.clone()));
        SelectedDomainProjection::from_mixed_records(&records, &references, self.scope())?
            .inspect(conversation)?;
        let published = store.commit_selected_guarded(
            token,
            operation,
            addition,
            BTreeMap::new(),
            reads,
            &[],
            check,
        )?;
        ensure!(
            !published.replayed
                && pins.iter().all(|pin| published
                    .transaction
                    .selected
                    .records
                    .contains(&pin.object)),
            "selected first-page publication is not fresh"
        );
        Ok(SelectedBindingCandidate {
            selection: published.token,
            root_revision,
            binding_revision,
            binding_actor: store.actor_id,
            no_turns: true,
            receipt,
        })
    }
}

fn inspect(
    snapshot: &SelectedSnapshot,
    conversation: Uuid,
    document: Uuid,
    page: Uuid,
) -> Result<SelectedBindingInspection> {
    let projection = SelectedDomainProjection::from_snapshot(snapshot)?;
    inspect_projection(&snapshot.token, &projection, conversation, document, page)
}

pub(super) fn inspect_projection(
    selection: &SelectionToken,
    projection: &SelectedDomainProjection,
    conversation: Uuid,
    document: Uuid,
    page: Uuid,
) -> Result<SelectedBindingInspection> {
    use SelectedBindingInspection::*;
    use SelectedBindingUnresolved::*;
    let ownership = projection.document_ownership()?;
    let Some((root_envelope, root)) = projection.head(Namespace::Conversation, conversation) else {
        return Ok(Unresolved(RootNotSelected));
    };
    let Some(root) = root else {
        return Ok(Unresolved(RootDeleted));
    };
    let Record::Root(root) = root else {
        anyhow::bail!("selected binding query root variant mismatch");
    };
    // Preserve complete live chronology, even when matching page IDs exist.
    projection.inspect(conversation)?;
    let binding_id = Ledger::binding_id(document, page);
    let Some((binding_envelope, binding)) = projection.head(Namespace::Conversation, binding_id)
    else {
        return Ok(Unresolved(BindingNotSelected));
    };
    let Some(binding) = binding else {
        return Ok(Unresolved(BindingDeleted));
    };
    let Record::Binding(binding) = binding else {
        anyhow::bail!("selected binding query binding variant mismatch");
    };
    if binding.conversation != conversation {
        return Ok(Unresolved(OtherConversation));
    }
    match root.binding {
        None => return Ok(Unresolved(RootUnbound)),
        Some(id) if id != binding_id => return Ok(Unresolved(RootBoundElsewhere)),
        Some(_) => {}
    }
    ensure!(
        binding.receipt.conversation == conversation
            && binding.receipt.observed_document == document
            && binding.receipt.observed_page == page
            && binding.id == binding_id,
        "selected binding query identity mismatch"
    );
    Ledger::validate_binding_receipt(&binding.receipt)?;
    ensure!(
        ownership.get(&conversation) == Some(&DocumentOwnership::Document(document)),
        "selected binding document ownership unresolved"
    );
    Ok(HistoricalCandidate(Box::new(SelectedBindingCandidate {
        selection: selection.clone(),
        root_revision: root_envelope.revision_id,
        binding_revision: binding_envelope.revision_id,
        binding_actor: binding_envelope.actor_id,
        #[cfg(all(target_os = "linux", feature = "installed-resident-output"))]
        no_turns: root.next_sequence == 0,
        receipt: binding.receipt.clone(),
    })))
}
