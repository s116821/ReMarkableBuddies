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
    pub(crate) fn selected_successor_locked(
        &self,
        store: &crate::storage::Store,
        token: &SelectionToken,
        source: &remarkable_open_sdk::native_adapter::ReaderFacts,
        reads: &mut crate::storage::selection::SelectedReadBudget,
    ) -> Result<Option<(SelectedBindingCandidate, Vec<super::Turn>)>> {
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
        let snapshot = store
            .selected_snapshot_with_budget(self.scope(), crate::storage::MAX_ITEMS, reads)?
            .ok_or_else(|| anyhow::anyhow!("selected document absent"))?
            .snapshot;
        ensure!(&snapshot.token == token, "selected document changed");
        let projection = SelectedDomainProjection::from_snapshot(&snapshot)?;
        let Some((_, Some(Record::Binding(binding)))) = projection.head(
            Namespace::Conversation,
            Ledger::binding_id(document, target),
        ) else {
            return Ok(None);
        };
        let SelectedBindingInspection::HistoricalCandidate(candidate) = inspect_projection(
            &snapshot,
            &projection,
            binding.conversation,
            document,
            target,
        )?
        else {
            anyhow::bail!("selected successor binding unresolved");
        };
        let receipt = candidate.receipt();
        if receipt.evidence_origin != "installed-native-guarded-v1"
            || receipt.source.document != document
            || receipt.source.page != Uuid::from_bytes(*source.page().page.as_bytes())
            || !receipt.matches_resident_placement(
                receipt.source.page,
                source
                    .order()
                    .iter()
                    .map(|page| Uuid::from_bytes(*page.as_bytes())),
            )
        {
            return Ok(None);
        }
        super::reader_uncertainty::validate_document_with_reads(
            store,
            &snapshot,
            document,
            None,
            Some(reads),
        )?;
        let records = projection.inspect(receipt.conversation)?;
        const HISTORY_BYTES: usize = 24 * 1024;
        let history = Ledger::recent_bound_reader_turns(
            &records,
            receipt,
            true,
            &super::ContextBudget {
                max_text_bytes: HISTORY_BYTES,
                max_turns: 6,
                provider_token_limit: Some(HISTORY_BYTES),
            },
            |turns| {
                Ok(turns
                    .iter()
                    .filter_map(|turn| turn.text.as_deref())
                    .map(str::len)
                    .sum())
            },
        )?;
        Ok(Some((*candidate, history)))
    }
}

fn inspect(
    snapshot: &SelectedSnapshot,
    conversation: Uuid,
    document: Uuid,
    page: Uuid,
) -> Result<SelectedBindingInspection> {
    let projection = SelectedDomainProjection::from_snapshot(snapshot)?;
    inspect_projection(snapshot, &projection, conversation, document, page)
}

fn inspect_projection(
    snapshot: &SelectedSnapshot,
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
        selection: snapshot.token.clone(),
        root_revision: root_envelope.revision_id,
        binding_revision: binding_envelope.revision_id,
        receipt: binding.receipt.clone(),
    })))
}
