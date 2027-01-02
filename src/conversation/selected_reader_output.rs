//! Selected first-page keyboard output. Stored evidence cannot start a write.
use super::*;
use crate::storage::selection::{SelectedReadBudget, SelectionToken};
use crate::workflow::resident_source::SelectedFirstOutputTarget;

pub(crate) mod feedback;

pub(crate) fn first_reader_scene_operation(opening: &SelectedBindingCandidate) -> Uuid {
    crate::writer::stage(opening.receipt().operation, "resident-first-scene-output")
}

pub(crate) fn reader_scene_operation(
    opening: &SelectedBindingCandidate,
    user: &IntentRecordRef,
    target: &SelectedFirstOutputTarget,
) -> Uuid {
    match target.source().evidence_procedure.as_str() {
        settlement::STOCK_REUSED_PREWRITE => {
            crate::writer::stage(user.record_id, "stock-reused-reader-scene")
        }
        settlement::INSTALLED_REUSED_PREWRITE | settlement::INSTALLED_REOPENED_PREWRITE => {
            crate::writer::stage(user.record_id, "installed-reused-reader-scene")
        }
        _ => first_reader_scene_operation(opening),
    }
}

impl SelectedAdmission {
    /// Close the unwritten scene before the first keyboard input. The selected
    /// question remains Interpreted and this receipt grants no recovery permit.
    pub(crate) fn claim_first_reader_scene(
        &self,
        store: &Store,
        opening: &SelectedBindingCandidate,
        accepted: &SelectionToken,
        question: (&IntentRecordRef, &IntentRecordRef),
        target: &SelectedFirstOutputTarget,
        reads: &mut SelectedReadBudget,
    ) -> Result<SelectionToken> {
        let (root, user) = question;
        let binding = opening.receipt();
        let binding_id = Ledger::binding_id(binding.observed_document, binding.observed_page);
        let operation = reader_scene_operation(opening, user, target);
        let id = Ledger::receipt_id(operation);
        ensure!(self.uses_store_ref(store), "foreign Reader scene Store");
        let snapshot = store
            .selected_snapshot_with_budget(self.scope(), MAX_ITEMS, reads)?
            .context("selected Reader scene absent")?
            .snapshot;
        ensure!(snapshot.token == *accepted, "selected Reader scene changed");
        let projection = SelectedDomainProjection::from_snapshot(&snapshot)?;
        ensure!(
            target.conversation() == binding.conversation
                && settlement::matches_reader_output_source(binding, target.source())
                && (target.source() == &binding.source
                    || matches!(projection.head(Namespace::Conversation, binding_id),
                        Some((head, Some(Record::Binding(_)))) if head.actor_id == store.actor_id))
                && projection.head(Namespace::Conversation, id).is_none()
                && projection.current_reference(Namespace::Conversation, root.record_id)? == *root
                && projection.current_reference(Namespace::Conversation, user.record_id)? == *user
                && projection
                    .current_reference(Namespace::Conversation, binding_id)?
                    .revision_id
                    == opening.binding_revision()
                && matches!(projection.exact_reference(root)?, Record::Root(r)
                    if r.id == binding.conversation && r.binding == Some(binding_id))
                && matches!(projection.exact_reference(user)?, Record::Turn(t)
                    if t.conversation == binding.conversation && t.mode == Mode::Reader
                        && t.role == Role::User && t.outcome == Outcome::Interpreted),
            "selected Reader question or first scene changed"
        );
        reader_uncertainty::validate_document_with_reads(
            store,
            &snapshot,
            binding.observed_document,
            None,
            Some(reads),
        )?;
        let claim = pending::new_record(
            store.actor_id,
            id,
            BTreeSet::new(),
            Record::Receipt(Receipt {
                fingerprint: match target.source().evidence_procedure.as_str() {
                    settlement::STOCK_REUSED_PREWRITE => Ledger::fingerprint(&(
                        "selected-stock-reused-reader-scene-v1",
                        root,
                        user,
                        target.source(),
                    ))?,
                    settlement::INSTALLED_REUSED_PREWRITE
                    | settlement::INSTALLED_REOPENED_PREWRITE => Ledger::fingerprint(&(
                        "selected-installed-reused-reader-scene-v1",
                        root,
                        user,
                        target.source(),
                    ))?,
                    _ => Ledger::fingerprint(&("selected-first-reader-scene-v1", root, user))?,
                },
                acknowledgment: Acknowledgment {
                    operation,
                    conversation: binding.conversation,
                    records: vec![],
                    applied_root_revision: root.revision_id,
                    binding: Some(binding_id),
                },
                admitted_intent: None,
                marked_question: None,
            }),
            vec![],
        )?;
        let publication =
            store.commit_selected(accepted, operation, vec![claim], BTreeMap::new())?;
        ensure!(
            !publication.replayed,
            "selected Reader first scene already claimed"
        );
        Ok(publication.token)
    }
}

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
        let (binding, updated_ms) = self
            .check_installed_reader_output(store, &snapshot, generated, opening, target, reads)?;
        let conversation = generated.root.record_id;
        let turn = &generated.written;
        let request = PendingIntentRequest {
            operation,
            conversation,
            turn: turn.id,
            updated_ms,
            selection: IntentSelectionEvidence::from_token(accepted),
            source: target.source().clone(),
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

    // A saved-answer notice needs the same live destination and generation as
    // answer output, but must never publish a pending answer or settle it.
    pub(crate) fn check_installed_reader_output(
        &self,
        store: &Store,
        snapshot: &crate::storage::selection::SelectedSnapshot,
        generated: &SelectedReaderAcknowledgment,
        opening: &SelectedBindingCandidate,
        target: &SelectedFirstOutputTarget,
        reads: &mut SelectedReadBudget,
    ) -> Result<(IntentRecordRef, u64)> {
        let projection = SelectedDomainProjection::from_snapshot(snapshot)?;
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
        ensure!(
            settlement::matches_reader_output_source(receipt, target.source())
                && (target.source() == &receipt.source || binding_head.actor_id == store.actor_id),
            "selected output target differs from its binding"
        );
        super::reader_uncertainty::validate_document_with_reads(
            store,
            snapshot,
            receipt.observed_document,
            None,
            Some(reads),
        )?;
        Ok((
            pending::pin(binding_head)?,
            root.updated_ms.max(turn.updated_ms),
        ))
    }
}

enum EditorResult<'a> {
    Saved(&'a SourceObservation),
    RefusedBeforeEdit,
}

impl Pending {
    pub(crate) fn admission(&self) -> &SelectedAdmission {
        &self.admission
    }

    pub(crate) fn conversation(&self) -> Uuid {
        self.request.conversation
    }

    pub(crate) fn binding_revision(&self) -> Uuid {
        self.binding.revision_id
    }

    pub(crate) fn complete(&self, observation: SourceObservation) -> Result<()> {
        self.complete_with_root(observation).map(|_| ())
    }

    pub(crate) fn complete_with_root(
        &self,
        observation: SourceObservation,
    ) -> Result<(Uuid, SelectionToken)> {
        let (root, _, token) = self.settle(EditorResult::Saved(&observation))?;
        Ok((root, token))
    }

    /// Only an explicit rejection from the editor can release this write.
    /// Keep the answer in context, without claiming it appeared on the page.
    pub(crate) fn refused_before_edit(&self) -> Result<(Uuid, Uuid)> {
        let (root, turn, _) = self.settle(EditorResult::RefusedBeforeEdit)?;
        Ok((root, turn))
    }

    fn settle(&self, result: EditorResult<'_>) -> Result<(Uuid, Uuid, SelectionToken)> {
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
                    && fact.settlement.is_none(),
                "selected Reader saved text differs from its original output"
            );
            let operation = Uuid::new_v4();
            let mut turn = turn.clone();
            let (state, procedure) = match result {
                EditorResult::Saved(observation) => {
                    ensure!(
                        settlement::matches_installed_first_readback(
                            &binding.receipt,
                            &intent.source,
                            observation
                        ),
                        "selected Reader save differs from its write"
                    );
                    turn.completion = Some(CompletionEvidence {
                        native_operation: intent.operation,
                        exact_text: turn
                            .text
                            .clone()
                            .context("selected Reader answer missing")?,
                        procedure: observation.evidence_procedure.clone(),
                        observation: observation.clone(),
                    });
                    turn.outcome = Outcome::Completed;
                    (
                        IntentSettlementState::VerifiedSubmitted,
                        observation.evidence_procedure.clone(),
                    )
                }
                EditorResult::RefusedBeforeEdit => {
                    ensure!(
                        turn.completion.is_none()
                            && intent.source.evidence_procedure
                                == settlement::INSTALLED_REUSED_PREWRITE,
                        "expected an unacknowledged Reader insertion"
                    );
                    turn.outcome = Outcome::Generated;
                    (
                        IntentSettlementState::VerifiedNoEffect,
                        settlement::INSTALLED_READER_REFUSAL.to_owned(),
                    )
                }
            };
            let completed = pending::new_record(
                store.actor_id,
                turn.id,
                [turn_head.revision_id].into(),
                Record::Turn(turn),
                vec![],
            )?;
            let answer = pending::pin(&completed)?;
            let revision = answer.revision_id;
            let settled = settlement::fact(
                &original,
                &RetainedSettlementRequest {
                    operation,
                    original_operation: intent.operation,
                    state,
                    reason: AttemptReason::OutputPending,
                    procedure,
                    origin: binding.receipt.evidence_origin.clone(),
                    evidence: vec![self.binding.clone(), answer],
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
            let publication = store.commit_selected(
                &self.token,
                operation,
                vec![completed, fact],
                BTreeMap::new(),
            )?;
            ensure!(
                !publication.replayed,
                "selected Reader save already settled"
            );
            // Settlement advances the assistant and its outcome fact. The
            // checked conversation root remains current in that publication.
            Ok((root_head.revision_id, revision, publication.token))
        })
    }
}
