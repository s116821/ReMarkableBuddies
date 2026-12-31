//! One terminal reply on an admitted selected Reader page.
use super::*;
use crate::conversation_feedback::ReaderFailure;

pub(crate) struct FailureReply {
    pub(crate) selection: SelectionToken,
    pub(crate) question: Option<String>,
    pub(crate) reason: AttemptReason,
    pub(crate) message: &'static str,
    pub(crate) locally_owned_binding: bool,
    /// Accepted root and reply revisions for a saved handwritten notice.
    pub(crate) recognition_notice: Option<(Uuid, Uuid)>,
}

pub(in crate::conversation) fn request_failure_records(
    actor: Uuid,
    root: &mut Root,
    user: &mut Turn,
    failure: &ReaderFailure,
) -> Result<[Envelope; 2]> {
    let reason = &failure.reason;
    let unread_selection = *reason == AttemptReason::NoSelection
        && user.outcome == Outcome::Prepared
        && user.text.is_none();
    ensure!(
        root.id == user.conversation
            && root.binding.is_some()
            && user.role == Role::User
            && user.mode == Mode::Reader
            && user.completion.is_none()
            && (matches!(
                reason,
                AttemptReason::UnclearRequest
                    | AttemptReason::Canceled
                    | AttemptReason::ProviderFailure
                    | AttemptReason::RequestFailed
            ) || unread_selection)
            && matches!(user.outcome, Outcome::Prepared | Outcome::Interpreted),
        "selected Reader failure no longer owns its request"
    );
    let clarification = *reason == AttemptReason::UnclearRequest;
    let outcome = if *reason == AttemptReason::Canceled {
        Outcome::Canceled
    } else {
        Outcome::Failed
    };
    if clarification {
        ensure!(
            user.outcome == Outcome::Interpreted,
            "clarification requires a retained question"
        );
    } else {
        user.outcome = outcome.clone();
    }
    let mut reply = crate::conversation_feedback::opened_reply(user, failure.message);
    reply.outcome = outcome.clone();
    reply.sequence = root.next_sequence;
    root.next_sequence = root
        .next_sequence
        .checked_add(1)
        .context("selected sequence exhausted")?;
    let fact = OutcomeFact {
        id: crate::writer::stage(user.exchange, "selected-reader-request-failure"),
        conversation: user.conversation,
        turn: if clarification { reply.id } else { user.id },
        outcome,
        reason: reason.clone(),
        settlement: None,
    };
    Ok([
        pending::new_record(
            actor,
            reply.id,
            BTreeSet::new(),
            Record::Turn(reply),
            vec![],
        )?,
        pending::new_record(
            actor,
            fact.id,
            BTreeSet::new(),
            Record::OutcomeFact(fact),
            vec![],
        )?,
    ])
}

impl SelectedAdmission {
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn retain_installed_reader_failure(
        &self,
        store: &Store,
        accepted: &SelectionToken,
        original_root: &IntentRecordRef,
        original_user: &IntentRecordRef,
        opening: &SelectedBindingCandidate,
        failure: impl Into<ReaderFailure>,
        reads: &mut SelectedReadBudget,
    ) -> Result<(FailureReply, Uuid)> {
        let failure = failure.into();
        let reason = &failure.reason;
        ensure!(
            self.uses_store_ref(store) && accepted.scope() == self.scope(),
            "foreign selected failure Store"
        );
        ensure!(
            *reason != AttemptReason::NoSelection,
            "no-selection notice requires first recognition"
        );
        let snapshot = store
            .selected_snapshot_with_budget(self.scope(), MAX_ITEMS, reads)?
            .context("selected failure document absent")?
            .snapshot;
        ensure!(
            snapshot.token == *accepted,
            "selected failure winner changed"
        );
        let projection = SelectedDomainProjection::from_snapshot(&snapshot)?;
        let receipt = opening.receipt();
        let binding = Ledger::binding_id(receipt.observed_document, receipt.observed_page);
        ensure!(
            original_root.record_id == receipt.conversation
                && projection
                    .current_reference(Namespace::Conversation, binding)?
                    .revision_id
                    == opening.binding_revision()
                && projection
                    .current_reference(Namespace::Conversation, original_root.record_id)?
                    == *original_root
                && projection
                    .current_reference(Namespace::Conversation, original_user.record_id)?
                    == *original_user,
            "selected failure binding or request changed"
        );
        let Record::Root(root) = projection.exact_reference(original_root)? else {
            bail!("selected failure root differs");
        };
        let Record::Turn(user) = projection.exact_reference(original_user)? else {
            bail!("selected failure request differs");
        };
        ensure!(
            root.binding == Some(binding)
                && (user.outcome == Outcome::Interpreted
                    || (receipt.evidence_origin == settlement::STOCK_READER_ORIGIN
                        && user.outcome == Outcome::Prepared
                        && user.text.is_none()
                        && *reason != AttemptReason::UnclearRequest)),
            "selected failure requires the original admitted request"
        );
        let (mut root, mut user) = (root.clone(), user.clone());
        let records = request_failure_records(store.actor_id, &mut root, &mut user, &failure)?;
        let locally_owned_binding = matches!(
            projection.head(Namespace::Conversation, binding),
            Some((head, Some(Record::Binding(_)))) if head.actor_id == store.actor_id
        );
        let handwritten = user.id != crate::writer::stage(user.exchange, "composer-user");
        let question = user.text.clone();
        let root = pending::new_record(
            store.actor_id,
            root.id,
            [original_root.revision_id].into(),
            Record::Root(root),
            vec![],
        )?;
        let user = pending::new_record(
            store.actor_id,
            user.id,
            [original_user.revision_id].into(),
            Record::Turn(user),
            vec![],
        )?;
        let operation = Uuid::new_v4();
        let acknowledgment = Acknowledgment {
            operation,
            conversation: original_root.record_id,
            records: [user.record_id, records[0].record_id, records[1].record_id].into(),
            applied_root_revision: root.revision_id,
            binding: Some(binding),
        };
        let receipt = pending::new_record(
            store.actor_id,
            Ledger::receipt_id(operation),
            BTreeSet::new(),
            Record::Receipt(Receipt {
                fingerprint: Ledger::fingerprint(&(
                    "selected-reader-request-failure-v1",
                    original_root,
                    original_user,
                    &root,
                    &user,
                    &records,
                ))?,
                acknowledgment,
                admitted_intent: None,
                marked_question: None,
            }),
            vec![],
        )?;
        let [assistant, fact] = records;
        let revision = assistant.revision_id;
        // A saved notice can accept a new question without completing the failed one.
        let recognition_notice = (handwritten
            && opening.receipt().evidence_origin == "installed-native-guarded-v1")
            .then_some((root.revision_id, revision));
        let publication = store.commit_selected(
            accepted,
            operation,
            vec![root, user, assistant, fact, receipt],
            BTreeMap::new(),
        )?;
        ensure!(
            !publication.replayed,
            "historical failure does not authorize a reply"
        );
        Ok((
            FailureReply {
                selection: publication.token,
                question,
                reason: failure.reason,
                message: failure.message,
                locally_owned_binding,
                recognition_notice,
            },
            revision,
        ))
    }
}
