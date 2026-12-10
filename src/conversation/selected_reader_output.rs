//! Selected first-page keyboard output. Stored evidence cannot start a write.
use super::*;
use crate::storage::selection::{SelectedReadBudget, SelectionToken};
use crate::workflow::resident_source::SelectedFirstOutputTarget;

pub(crate) mod feedback;

pub(crate) struct Pending {
    admission: std::sync::Arc<SelectedAdmission>,
    token: SelectionToken,
    request: PendingIntentRequest,
    receipt: IntentRecordRef,
    binding: IntentRecordRef,
}

impl pending::sealed::Sealed for SelectedFirstOutputTarget {}
impl SourceAdmission for SelectedFirstOutputTarget {
    fn verify_current(&self, request: &PendingIntentRequest) -> Result<()> {
        ensure!(
            self.conversation() == request.conversation && self.source() == &request.source,
            "selected output request differs from the admitted render target"
        );
        Ok(())
    }
}

impl SelectedAdmission {
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn start_installed_reader_output(
        self: &std::sync::Arc<Self>,
        store: &Store,
        accepted: &SelectionToken,
        generated: &SelectedReaderAcknowledgment,
        opening: &SelectedBindingCandidate,
        operation: Uuid,
        target: &SelectedFirstOutputTarget,
        reads: &mut SelectedReadBudget,
    ) -> Result<Pending> {
        ensure!(self.uses_store_ref(store), "foreign selected output Store");
        let snapshot = store
            .selected_snapshot_with_budget(self.scope(), MAX_ITEMS, reads)?
            .context("selected output document absent")?
            .snapshot;
        ensure!(
            snapshot.token == *accepted,
            "selected output winner changed"
        );
        let projection = SelectedDomainProjection::from_snapshot(&snapshot)?;
        let conversation = generated.root.record_id;
        let receipt = opening.receipt();
        let id = Ledger::binding_id(receipt.observed_document, receipt.observed_page);
        let (binding_head, Some(Record::Binding(binding))) = projection
            .head(Namespace::Conversation, id)
            .context("selected output page binding absent")?
        else {
            bail!("selected output page binding deleted");
        };
        let (root_head, Some(Record::Root(root))) = projection
            .head(Namespace::Conversation, conversation)
            .context("selected output root absent")?
        else {
            bail!("selected output root deleted");
        };
        let (turn_head, Some(Record::Turn(turn))) = projection
            .head(Namespace::Conversation, generated.turn.record_id)
            .context("selected output answer absent")?
        else {
            bail!("selected output answer deleted");
        };
        ensure!(
            binding_head.revision_id == opening.binding_revision()
                && binding.receipt == *receipt
                && receipt.conversation == conversation
                && root_head.revision_id == generated.root.revision_id
                && root.binding == Some(id)
                && turn_head.revision_id == generated.turn.revision_id
                && turn == &generated.written
                && turn.mode == Mode::Reader
                && turn.outcome == Outcome::Generated
                && turn_head.actor_id == store.actor_id,
            "selected output opening or generated answer changed"
        );
        super::reader_uncertainty::validate_document_with_reads(
            store,
            &snapshot,
            receipt.observed_document,
            None,
            Some(reads),
        )?;
        let binding = pending::pin(binding_head)?;
        let request = PendingIntentRequest {
            operation,
            conversation,
            turn: turn.id,
            updated_ms: root.updated_ms.max(turn.updated_ms),
            selection: IntentSelectionEvidence::from_token(accepted),
            source: receipt.source.clone(),
            evidence: vec![binding.clone()],
            media: vec![],
        };
        let PendingIntentPublication::Published {
            publication,
            reference,
            ..
        } = pending::publish_in_store(
            store,
            self.scope(),
            Some(accepted),
            request.clone(),
            Some(target),
        )?
        else {
            bail!("historical output cannot authorize keyboard input");
        };
        ensure!(
            !publication.replayed,
            "selected output publication replayed"
        );
        Ok(Pending {
            admission: self.clone(),
            token: publication.token,
            request,
            receipt: reference,
            binding,
        })
    }
}

impl Pending {
    pub(crate) fn complete(&self, observation: SourceObservation) -> Result<()> {
        self.admission.mutate(|store| {
            let snapshot = store
                .selected_snapshot(self.admission.scope(), MAX_ITEMS)?
                .context("selected Reader save scope absent")?;
            ensure!(
                snapshot.token == self.token,
                "selected Reader save winner changed"
            );
            let original =
                admission::recover_original(store, self.admission.scope(), self.request.operation)?
                    .context("original selected Reader output absent")?;
            ensure!(
                original.receipt_reference == self.receipt
                    && original.transaction.operation == self.request.operation,
                "original selected Reader output differs"
            );
            let intent = original
                .receipt
                .admitted_intent
                .as_ref()
                .context("selected Reader output intent absent")?;
            let projection = SelectedDomainProjection::from_snapshot(&snapshot)?;
            let (root_head, Some(Record::Root(root))) = projection
                .head(Namespace::Conversation, intent.conversation)
                .context("selected Reader save root absent")?
            else {
                bail!("selected Reader save root deleted");
            };
            let (turn_head, Some(Record::Turn(turn))) = projection
                .head(Namespace::Conversation, intent.turn)
                .context("selected Reader save turn absent")?
            else {
                bail!("selected Reader save turn deleted");
            };
            let (binding_head, Some(Record::Binding(binding))) = projection
                .head(Namespace::Conversation, self.binding.record_id)
                .context("selected Reader save binding absent")?
            else {
                bail!("selected Reader save binding deleted");
            };
            let fact_id = pending::pending_id(intent.operation);
            let (fact_head, Some(Record::OutcomeFact(fact))) = projection
                .head(Namespace::Conversation, fact_id)
                .context("selected Reader save fact absent")?
            else {
                bail!("selected Reader save fact deleted");
            };
            ensure!(
                pending::pin(root_head)? == intent.root_revision
                    && pending::pin(turn_head)? == intent.turn_revision
                    && pending::pin(binding_head)? == self.binding
                    && root.binding == Some(self.binding.record_id)
                    && turn.outcome == Outcome::ReconcileRequired
                    && turn.mode == Mode::Reader
                    && turn_head.actor_id == store.actor_id
                    && fact_head.actor_id == store.actor_id
                    && fact.turn == turn.id
                    && fact.reason == AttemptReason::OutputPending
                    && fact.settlement.is_none()
                    && settlement::matches_installed_first_readback(&binding.receipt, &observation),
                "selected Reader saved text differs from its original output"
            );
            let operation = Uuid::new_v4();
            let mut turn = turn.clone();
            turn.completion = Some(CompletionEvidence {
                native_operation: intent.operation,
                exact_text: turn
                    .text
                    .clone()
                    .context("selected Reader answer missing")?,
                procedure: observation.evidence_procedure.clone(),
                observation,
            });
            turn.outcome = Outcome::Completed;
            let completed = pending::new_record(
                store.actor_id,
                turn.id,
                [turn_head.revision_id].into(),
                Record::Turn(turn),
                vec![],
            )?;
            let settled = settlement::fact(
                &original,
                &RetainedSettlementRequest {
                    operation,
                    original_operation: intent.operation,
                    state: IntentSettlementState::VerifiedSubmitted,
                    reason: AttemptReason::OutputPending,
                    procedure: settlement::INSTALLED_FIRST_READER_READBACK.into(),
                    origin: binding.receipt.evidence_origin.clone(),
                    evidence: vec![self.binding.clone(), pending::pin(&completed)?],
                    media: vec![],
                },
            )?;
            let mut fact = pending::new_record(
                store.actor_id,
                fact_id,
                [fact_head.revision_id].into(),
                Record::OutcomeFact(settled),
                vec![],
            )?;
            fact.operation_id = operation;
            store.commit_selected(
                &self.token,
                operation,
                vec![completed, fact],
                BTreeMap::new(),
            )?;
            Ok(())
        })
    }
}
