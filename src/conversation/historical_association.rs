//! Atomic historical association facts, never current native effect permission.
use super::{
    BindingAcquisition, BindingReceipt, ConversationSnapshot, IncompleteStore, Ledger, Record,
};
use crate::storage::{Kind, Namespace, Uuid, MAX_ITEMS};
#[cfg(all(target_os = "linux", feature = "installed-resident-output"))]
use anyhow::Context;
use anyhow::{ensure, Result};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HistoricalPageAssociationUnresolved {
    RootMissing,
    RootConflicted,
    RootTombstoned,
    BindingMissing,
    BindingConflicted,
    BindingTombstoned,
    RootUnbound,
    RootBoundElsewhere,
    OtherConversation,
}

/// A cloned historical receipt and the two heads seen in one Store snapshot.
/// No public constructor, mutable receipt, Store admission or effect permit.
#[derive(Clone, Debug, PartialEq)]
pub struct HistoricalPageAssociation {
    root_revision: Uuid,
    binding_revision: Uuid,
    authored_here: bool,
    #[cfg(all(target_os = "linux", feature = "installed-resident-output"))]
    opening_only: bool,
    receipt: BindingReceipt,
}

impl BindingReceipt {
    pub(crate) fn matches_resident_producer(&self, adapter: &str, profile: &str) -> bool {
        self.adapter_fingerprint == adapter && self.source.capability_revision == profile
    }

    /// An installed source and its answer can stay adjacent across visits even
    /// when other pages change. The caller still verifies the live visit and order.
    pub(crate) fn matches_resident_placement(
        &self,
        request_page: Uuid,
        mut order: impl Iterator<Item = Uuid>,
    ) -> bool {
        if self.evidence_origin == "installed-native-guarded-v1"
            && self.acquisition != BindingAcquisition::ExistingCurrent
            && (request_page == self.source.page || request_page == self.observed_page)
        {
            return order.any(|page| page == self.source.page)
                && order.next() == Some(self.observed_page);
        }
        self.observed_order.iter().copied().eq(order)
    }
}

#[cfg(test)]
#[test]
fn installed_adjacent_binding_follows_its_source_and_answer_across_visits() {
    let mut receipt: BindingReceipt =
        serde_json::from_str(include_str!("../../tests/fixtures/binding-v1.json")).unwrap();
    let source = receipt.source.page;
    let answer = receipt.observed_page;
    let other = Uuid::new_v4();
    let order = [other, source, answer];
    assert!(!receipt.matches_resident_placement(source, order.into_iter()));
    receipt.evidence_origin = "installed-native-guarded-v1".into();
    for page in [source, answer] {
        assert!(receipt.matches_resident_placement(page, order.into_iter()));
        assert!(!receipt.matches_resident_placement(page, [source, other, answer].into_iter()));
        assert!(!receipt.matches_resident_placement(page, [answer, source].into_iter()));
        assert!(!receipt.matches_resident_placement(page, [source, other].into_iter()));
    }
    assert!(!receipt.matches_resident_placement(other, order.into_iter()));
}

impl HistoricalPageAssociation {
    pub fn root_revision(&self) -> Uuid {
        self.root_revision
    }
    pub fn binding_revision(&self) -> Uuid {
        self.binding_revision
    }
    pub fn receipt(&self) -> &BindingReceipt {
        &self.receipt
    }

    #[cfg(all(target_os = "linux", feature = "installed-resident-output"))]
    pub(crate) fn opening_only(&self) -> bool {
        self.opening_only
    }

    pub(crate) fn locally_installed(&self) -> bool {
        self.authored_here && self.uses_installed_reader_source()
    }

    pub(crate) fn uses_installed_reader_source(&self) -> bool {
        cfg!(all(
            target_os = "linux",
            feature = "installed-resident-output"
        )) && self.receipt.evidence_origin == "installed-native-guarded-v1"
    }

    pub(crate) fn uses_bound_followup_source(&self) -> bool {
        cfg!(all(
            target_os = "linux",
            feature = "installed-resident-output"
        )) && super::settlement::installed_reader_origin(&self.receipt.evidence_origin)
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum HistoricalPageAssociationInspection {
    HistoricalCandidate(Box<HistoricalPageAssociation>),
    Unresolved(HistoricalPageAssociationUnresolved),
}

#[cfg(all(target_os = "linux", feature = "installed-resident-output"))]
pub(crate) struct RetainedInstalledBinding {
    pub(crate) receipt: BindingReceipt,
    pub(crate) replacement_restored: bool,
}

impl Ledger {
    /// Acknowledged binding history survives logical history removal.
    /// This read supplies no current page association or conversation context.
    #[cfg(all(target_os = "linux", feature = "installed-resident-output"))]
    pub(crate) fn retained_installed_binding(
        &self,
        conversation: Uuid,
    ) -> Result<Option<RetainedInstalledBinding>> {
        self.retained_binding_from(conversation, "installed-native-guarded-v1")
    }

    /// Resolve a local stock append journal to the exact acknowledged binding,
    /// including after the user explicitly removed the old conversation.
    #[cfg(all(target_os = "linux", feature = "installed-resident-output"))]
    pub(crate) fn retained_stock_append(&self, operation: Uuid) -> Result<BindingReceipt> {
        let record = self
            .store
            .value(Namespace::Conversation, Self::receipt_id(operation))?
            .context("stock append has no binding acknowledgment")?;
        let Record::Receipt(applied) = Self::decode(&record)? else {
            anyhow::bail!("stock append acknowledgment is invalid");
        };
        ensure!(
            record.actor_id == self.store.actor_id && applied.acknowledgment.operation == operation,
            "stock append acknowledgment belongs to a different operation or actor"
        );
        let retained = self
            .retained_binding_from(
                applied.acknowledgment.conversation,
                crate::device::stock_reader::PROCEDURE,
            )?
            .context("stock append binding is missing")?;
        ensure!(
            !retained.replacement_restored && retained.receipt.operation == operation,
            "retained page binding does not match the local stock append"
        );
        Ok(retained.receipt)
    }

    #[cfg(all(target_os = "linux", feature = "installed-resident-output"))]
    fn retained_binding_from(
        &self,
        conversation: Uuid,
        origin: &str,
    ) -> Result<Option<RetainedInstalledBinding>> {
        self.complete_store()?;
        let identity = conversation.to_string();
        let retained =
            self.store
                .snapshot_revisions_matching(&[Namespace::Conversation], 2, |record| {
                    record.payload["record_kind"] == "binding"
                        && record.payload["record"]["conversation"] == identity
                })?;
        let original = match retained.as_slice() {
            [] => return Ok(None),
            [original] => original,
            _ => anyhow::bail!("multiple retained conversation bindings"),
        };
        let Record::Binding(binding) = Self::decode(original)? else {
            anyhow::bail!("retained binding variant mismatch");
        };
        let receipt = binding.receipt;
        Self::validate_binding_receipt(&receipt)?;
        let replacement_restored = original.actor_id != self.store.actor_id;
        ensure!(
            (!replacement_restored
                || self
                    .store
                    .is_replacement_restored_revision(original.revision_id)?)
                && receipt.evidence_origin == origin
                && receipt.conversation == conversation
                && binding.id == Self::binding_id(receipt.observed_document, receipt.observed_page)
                && original.record_id == binding.id,
            "retained binding lacks exact local or replacement-restored installed evidence"
        );
        let applied = self
            .replay(receipt.operation, &Self::fingerprint(&("bind", &receipt))?)?
            .context("retained binding has no original acknowledgment")?;
        ensure!(
            applied.historical.conversation == conversation
                && applied.historical.binding == Some(binding.id)
                && applied.historical.records.contains(&binding.id),
            "retained binding acknowledgment belongs to another page"
        );
        match (
            applied.current_root.as_slice(),
            applied.current_binding.as_slice(),
        ) {
            ([root], [head])
                if root.kind == Kind::Tombstone
                    && head.kind == Kind::Tombstone
                    && head.parents == [original.revision_id].into_iter().collect() => {}
            ([root], [head])
                if root.kind == Kind::Value && head.revision_id == original.revision_id =>
            {
                ensure!(
                    matches!(Self::decode(root)?, Record::Root(root)
                        if root.id == conversation && root.binding == Some(binding.id)),
                    "retained binding root changed"
                );
            }
            _ => anyhow::bail!("retained binding heads are unresolved"),
        }
        Ok(Some(RetainedInstalledBinding {
            receipt,
            replacement_restored,
        }))
    }

    #[cfg(all(target_os = "linux", feature = "installed-resident-output"))]
    pub(crate) fn notebook_page_associations(
        &self,
        document: Uuid,
        pages: &[Uuid],
        mut progress: impl FnMut() -> Result<()>,
    ) -> Result<Vec<HistoricalPageAssociation>> {
        use std::collections::{BTreeMap, BTreeSet};
        let ids: BTreeMap<_, _> = pages
            .iter()
            .map(|&page| (Self::binding_id(document, page), page))
            .collect();
        let (unavailable_commits, heads) = self.store.snapshot_heads_matching_with_status(
            &[Namespace::Conversation],
            MAX_ITEMS,
            |head| ids.contains_key(&head.record_id),
        )?;
        if unavailable_commits != 0 {
            return Err(IncompleteStore {
                unavailable_commits,
            }
            .into());
        }
        let mut seen = BTreeSet::new();
        let mut associations = Vec::new();
        for head in heads {
            progress()?;
            ensure!(
                seen.insert(head.record_id) && head.kind != Kind::Tombstone,
                "Notebook Buddy ownership is unresolved"
            );
            let Record::Binding(binding) = Self::decode(&head)? else {
                anyhow::bail!("Notebook ownership key does not contain a binding");
            };
            ensure!(
                super::settlement::installed_reader_origin(&binding.receipt.evidence_origin),
                "Notebook Buddy ownership lacks installed evidence"
            );
            let Some(&page) = ids.get(&head.record_id) else {
                anyhow::bail!("Notebook ownership key is outside the observed order");
            };
            let HistoricalPageAssociationInspection::HistoricalCandidate(association) =
                self.inspect_page_association(binding.conversation, document, page)?
            else {
                anyhow::bail!("Notebook Buddy binding cannot be established");
            };
            ensure!(
                association.binding_revision() == head.revision_id,
                "Notebook Buddy ownership changed"
            );
            associations.push(*association);
        }
        Ok(associations)
    }

    /// Read current stored heads once; matching IDs do not establish live state.
    pub fn inspect_page_association(
        &self,
        conversation: Uuid,
        document: Uuid,
        page: Uuid,
    ) -> Result<HistoricalPageAssociationInspection> {
        use HistoricalPageAssociationInspection::*;
        use HistoricalPageAssociationUnresolved::*;
        ensure!(
            !conversation.is_nil() && !document.is_nil() && !page.is_nil(),
            "nil association query identity"
        );
        let binding_id = Self::binding_id(document, page);
        ensure!(
            conversation != binding_id,
            "association query key collision"
        );
        let identity = conversation.to_string();
        let (unavailable_commits, snapshot) = self.store.snapshot_linked_heads(
            &[
                (Namespace::Conversation, conversation),
                (Namespace::Conversation, binding_id),
            ],
            &[
                Namespace::Conversation,
                Namespace::Source,
                Namespace::ExportAssociation,
            ],
            MAX_ITEMS,
            |e| {
                let record = &e.payload["record"];
                record["conversation"].as_str() == Some(&identity)
                    || record["acknowledgment"]["conversation"].as_str() == Some(&identity)
            },
        )?;
        if unavailable_commits != 0 {
            return Err(IncompleteStore {
                unavailable_commits,
            }
            .into());
        }
        let snapshot = ConversationSnapshot::new(snapshot.iter());
        let root_head = match snapshot.head(conversation) {
            None => return Ok(Unresolved(RootMissing)),
            Some(None) => return Ok(Unresolved(RootConflicted)),
            Some(Some(head)) if head.kind == Kind::Tombstone => {
                return Ok(Unresolved(RootTombstoned))
            }
            Some(Some(head)) => head,
        };
        let Record::Root(root) = Self::decode(root_head)? else {
            anyhow::bail!("association query root variant mismatch");
        };
        let binding_head = match snapshot.head(binding_id) {
            None => return Ok(Unresolved(BindingMissing)),
            Some(None) => return Ok(Unresolved(BindingConflicted)),
            Some(Some(head)) if head.kind == Kind::Tombstone => {
                return Ok(Unresolved(BindingTombstoned))
            }
            Some(Some(head)) => head,
        };
        let Record::Binding(binding) = Self::decode(binding_head)? else {
            anyhow::bail!("association query binding variant mismatch");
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
            binding.id == binding_id
                && binding.receipt.conversation == conversation
                && binding.receipt.observed_document == document
                && binding.receipt.observed_page == page,
            "historical association identity mismatch"
        );
        Self::validate_binding_receipt(&binding.receipt)?;
        // Preserve the delivered ledger's full chronology/record validation,
        // using only this same snapshot (including any queried foreign head).
        let records = snapshot.inspect(conversation, false)?;
        self.validate_snapshot_evidence(&records, &snapshot)?;
        Ok(HistoricalCandidate(Box::new(HistoricalPageAssociation {
            root_revision: root_head.revision_id,
            binding_revision: binding_head.revision_id,
            authored_here: binding_head.actor_id == self.store.actor_id,
            // A store index watch cannot detect changes to external evidence.
            // Only the initial create and bind records can use it alone.
            #[cfg(all(target_os = "linux", feature = "installed-resident-output"))]
            opening_only: root.next_sequence == 0
                && records.iter().all(|record| match record {
                    Record::Root(_) | Record::Binding(_) => true,
                    Record::Receipt(receipt) => {
                        receipt.marked_question.is_none() && receipt.admitted_intent.is_none()
                    }
                    _ => false,
                }),
            receipt: binding.receipt,
        })))
    }
}
