//! Commit typed Reader exchanges and reviewed Writer commands to the selected document.
use super::*;
use crate::storage::{
    selection::{SelectedReadBudget, SelectedSnapshot, SelectionToken, SelectionTransaction},
    sync::selected::{NotebookPhase, ReaderPhase, ReaderPreferences},
};

#[derive(Clone)]
pub(crate) struct ReviewedDraft {
    pub(crate) turn: IntentRecordRef,
    pub(crate) source: IntentRecordRef,
    pub(crate) written: Turn,
    pub(crate) request: Option<String>,
    pub(crate) about: Option<String>,
    pub(crate) notebook: bool,
}

impl ReviewedDraft {
    // A confirmed Save notice leaves its command last. An unrelated turn
    // cannot borrow the draft's input line on the same visit or on return.
    pub(super) fn matches_display(
        &self,
        revision: Uuid,
        last: &Turn,
        observation: &SourceObservation,
    ) -> bool {
        let after_save = last.role == Role::User
            && last.id == crate::writer::stage(last.exchange, "composer-user")
            && last
                .text
                .as_deref()
                .is_some_and(crate::writer::is_reviewed_save_command)
            && matches!(
                observation.evidence_procedure.as_str(),
                INSTALLED_SAVED_DRAFT | REOPENED_WRITER_DRAFT
            );
        self.turn.revision_id == revision
            && self.request.is_some()
            && (last == &self.written || after_save)
    }
}

/// Only a fresh append can issue either proof. A Reader turn cannot authorize export.
pub(crate) type SelectedReviewedSave = SelectedSubmission<true>;
pub(crate) type SelectedSubmittedReader = SelectedSubmission<false>;

// Only an interrupted question or a saved failure overrides the normal
// target choice. A matching selection on that question can still be used.
#[derive(Clone, Copy)]
pub(super) enum FollowupSource {
    Conversation,
    Notice(Uuid),
    Question(Uuid),
    NotebookNotice,
}

pub(crate) struct SelectedSubmission<const SAVE: bool> {
    token: SelectionToken,
    prior_root: IntentRecordRef,
    root: IntentRecordRef,
    binding: IntentRecordRef,
    user: Turn,
    user_ref: IntentRecordRef,
    visit: SourceObservation,
    draft: Option<ReviewedDraft>,
    native: bool,
    followup_source: FollowupSource,
}

impl<const SAVE: bool> SelectedSubmission<SAVE> {
    pub(crate) fn token(&self) -> &SelectionToken {
        &self.token
    }
    pub(crate) fn prior_root(&self) -> &IntentRecordRef {
        &self.prior_root
    }
    pub(crate) fn root(&self) -> &IntentRecordRef {
        &self.root
    }
    pub(crate) fn binding(&self) -> &IntentRecordRef {
        &self.binding
    }
    pub(crate) fn user(&self) -> &Turn {
        &self.user
    }
    pub(crate) fn user_ref(&self) -> &IntentRecordRef {
        &self.user_ref
    }
    pub(crate) fn visit(&self) -> &SourceObservation {
        &self.visit
    }
    pub(crate) fn draft(&self) -> Option<&ReviewedDraft> {
        self.draft.as_ref()
    }
}

pub(crate) struct SelectedReaderRequest {
    pub(crate) context: receiving::FrozenRequestContext,
    pub(crate) source: ContextView,
    pub(crate) images: receiving::images::Images,
}

fn selected_target_use(
    projection: &SelectedDomainProjection,
    conversation: Uuid,
) -> Result<Option<&target::TargetUse>> {
    let Some((_, Some(Record::TargetState(state)))) = projection.head(
        Namespace::Conversation,
        target::TargetState::id(conversation),
    ) else {
        return Ok(None);
    };
    // A response may revise the use's presentation, while the state still
    // pins the immutable use that selected or corrected the mark.
    let Record::TargetUse(used) = projection.exact_reference(&target_pin(&state.use_reference))?
    else {
        bail!("Selected target state does not name a target use");
    };
    ensure!(
        state.conversation == conversation && used.conversation == conversation,
        "Selected target state belongs to another conversation"
    );
    Ok(Some(used))
}

pub(super) fn target_pin(reference: &target::RecordRef) -> IntentRecordRef {
    IntentRecordRef {
        namespace: reference.namespace,
        record_id: reference.record,
        revision_id: reference.revision,
        object: reference.object.clone(),
    }
}

/// Keep an explicit confirmation attached to the same open Reader until save.
pub(crate) struct ConfirmedHandwriting<'a> {
    reader: &'a SelectedAdmission,
    policy: &'a ReaderPreferences,
    claimed: &'a SelectionToken,
    input: crate::handwriting::ValidatedInput,
}

impl ConfirmedHandwriting<'_> {
    #[cfg(test)]
    pub(crate) fn input(&self) -> &crate::handwriting::ValidatedInput {
        &self.input
    }

    #[allow(dead_code)]
    pub(crate) fn save(
        self,
        transport: impl FnOnce(&Store) -> Result<crate::storage::drive::GoogleDrive>,
    ) -> Result<crate::handwriting::Report> {
        self.policy
            .save_handwriting(self.reader, self.claimed, self.input, transport)
    }
}

impl SelectedSubmission<false> {
    pub(super) fn typed_editor_root<'a>(
        &self,
        store: &Store,
        snapshot: &SelectedSnapshot,
        projection: &'a SelectedDomainProjection,
        binding: &SelectedBindingCandidate,
    ) -> Result<&'a Root> {
        let root = self.require_current(projection, binding)?;
        ensure!(
            self.native
                && binding.binding_actor() == store.actor_id
                && self.user.sequence.checked_add(1) == Some(root.next_sequence)
                && projection
                    .head(Namespace::Conversation, self.user.id)
                    .is_some_and(|(head, _)| head.actor_id == store.actor_id),
            "Typed reply requires the current local editor question"
        );
        self.require_scene_claim(store, snapshot, projection, root)?;
        Ok(root)
    }

    /// The source comes from the same pinned selection as the request, even
    /// when newer typed exchanges have filled the recent text window.
    pub(crate) fn context(
        &self,
        reader: &SelectedAdmission,
        policy: &ReaderPreferences,
        binding: &SelectedBindingCandidate,
    ) -> Result<SelectedReaderRequest> {
        self.context_at(reader, policy, binding, None)
    }

    pub(crate) fn context_at(
        &self,
        reader: &SelectedAdmission,
        policy: &ReaderPreferences,
        binding: &SelectedBindingCandidate,
        claim: Option<&SelectionToken>,
    ) -> Result<SelectedReaderRequest> {
        let [catalog, preference] = policy.gates();
        let mut reads = policy.reads(ReaderPhase::Submission)?;
        let (records, mut snapshot, source, association) =
            SelectedAdmission::with_gates(&[reader, catalog, preference], |store| {
                let snapshot = policy.verify_snapshot_locked(
                    store,
                    reader,
                    claim.unwrap_or(&self.token),
                    &mut reads,
                )?;
                let projection = SelectedDomainProjection::from_snapshot(&snapshot)?;
                if claim.is_some() {
                    // Only the editor's own write immediately after Submit can supply context.
                    self.typed_editor_root(store, &snapshot, &projection, binding)?;
                } else {
                    self.require_current(&projection, binding)?;
                }
                let records = projection.inspect(self.user.conversation)?;
                let (mut source, association) = if self.native {
                    self.native_followup_page(&projection, &records, binding.receipt())?
                } else {
                    (
                        Ledger::stock_followup_page(
                            &records,
                            &self.user,
                            binding.receipt(),
                            ContextView::default(),
                            super::resolution::NoticeHistory::SharedStock,
                        )?,
                        receiving::RequestSource::NoDocument,
                    )
                };
                if !self.native {
                    if let Some((_, Some(Record::TargetUse(used)))) = source
                        .sources
                        .first()
                        .map(|image| image.turn)
                        .or_else(|| source.resident_captures.first().map(|capture| capture.turn))
                        .and_then(|turn| {
                            projection.head(Namespace::Conversation, target::TargetUse::id(turn))
                        })
                    {
                        source.targets =
                            projection.target_views(std::slice::from_ref(used.as_ref()))?;
                        source.target_uses.push((**used).clone());
                    }
                }
                Ok((records, snapshot, source, association))
            })?;
        let context = Ledger::selected_bound_reader_context(
            &self.user,
            association,
            binding.receipt(),
            records,
            &snapshot.transaction.selected.media,
            self.draft.as_ref().map(|draft| &draft.written),
        )?;
        let images = receiving::images::resolve_with(&source, |reference| {
            notebook::selected::read_selected_media(&mut snapshot, reference, &mut reads)
        })?;
        Ok(SelectedReaderRequest {
            context,
            source,
            images,
        })
    }

    /// Prepare a first example for an explicitly confirmed correction. Ordinary
    /// Submit never enrolls handwriting or changes the conversation history.
    #[allow(dead_code)]
    pub(crate) fn confirmed_handwriting<'a>(
        &self,
        reader: &'a SelectedAdmission,
        policy: &'a ReaderPreferences,
        binding: &SelectedBindingCandidate,
        claimed: &'a SelectionToken,
        original: Uuid,
        (misread, intended): (&str, &str),
    ) -> Result<ConfirmedHandwriting<'a>> {
        use crate::handwriting::{self, ConfirmInput, Request};
        let settings = &policy.config().handwriting;
        ensure!(settings.enabled, "Handwriting unavailable");
        let profile = settings.profile.context("Handwriting profile absent")?;
        let [catalog, preference] = policy.gates();
        let mut reads = policy.reads(ReaderPhase::Result)?;
        let (mut snapshot, capture, transcription, corrected, operation) =
            SelectedAdmission::with_gates(&[reader, catalog, preference], |store| {
                let snapshot = policy.verify_snapshot_locked(store, reader, claimed, &mut reads)?;
                let projection = SelectedDomainProjection::from_snapshot(&snapshot)?;
                self.typed_editor_root(store, &snapshot, &projection, binding)?;
                let Some((_, Some(Record::Turn(question)))) =
                    projection.head(Namespace::Conversation, original)
                else {
                    bail!("Original question absent");
                };
                let capture =
                    receiving::original_handwriting(question, projection.current_records())?;
                ensure!(
                    capture.before.document == self.visit.document
                        && capture.before.page == binding.receipt().source.page
                        && capture.original_png.bytes <= handwriting::MAX_SAMPLE as u64,
                    "Original handwriting unavailable on this page"
                );
                let corrected =
                    receiving::corrected_request(question, &self.user, misread, intended)?;
                let operation = receiving::correction_stage(&question.mode);
                Ok((
                    snapshot,
                    capture.clone(),
                    question.text.clone(),
                    corrected,
                    operation,
                ))
            })?;
        let media = &capture.original_png;
        let png = notebook::selected::read_selected_media(
            &mut snapshot,
            &crate::storage::ObjectRef {
                sha256: media.sha256.clone(),
                bytes: media.bytes,
            },
            &mut reads,
        )?;
        drop(reads);
        let [width, height] = capture.original_dimensions;
        Ledger::validate_image_bytes(media, &png, width, height)?;
        let input = ConfirmInput::from_runtime(
            profile,
            crate::writer::stage(self.user.exchange, operation),
            [self.user.conversation, original, capture.id],
            transcription,
            corrected,
            &png,
            self.user.created_ms,
        );
        let input = handwriting::validate_request(Request::Confirm(input))
            .map_err(|_| anyhow::anyhow!("Confirmed handwriting sample refused"))?;
        Ok(ConfirmedHandwriting {
            reader,
            policy,
            claimed,
            input,
        })
    }

    pub(super) fn native_followup_page(
        &self,
        projection: &SelectedDomainProjection,
        records: &[Record],
        binding: &BindingReceipt,
    ) -> Result<(ContextView, receiving::RequestSource)> {
        let (target, source_turn) = match self.followup_source {
            FollowupSource::Conversation | FollowupSource::NotebookNotice => {
                (self.native_followup_target(projection)?, None)
            }
            FollowupSource::Notice(id) => (None, Some(id)),
            FollowupSource::Question(id) => (self.native_followup_target(projection)?, Some(id)),
        };
        let preferred_capture = target
            .as_ref()
            .map(|(_, view)| view.target.source.record.record);
        // A typed first question and a failed notebook request can start a
        // chat without a page image. Later messages keep that scope.
        let chat_only = matches!(self.followup_source, FollowupSource::NotebookNotice)
            || records.iter().any(|record| {
                let Record::Turn(first) = record else {
                    return false;
                };
                if first.sequence != 0
                    || first.conversation != self.user.conversation
                    || first.role != Role::User
                {
                    return false;
                }
                let Some((head, _)) = projection.head(Namespace::Conversation, self.user.id) else {
                    return false;
                };
                if first.mode == Mode::Writer {
                    return writer_failure_notice(
                        projection,
                        records,
                        binding,
                        head.actor_id,
                        first,
                        None,
                    )
                    .is_some()
                        || notebook_chat_origin(projection, binding, head.actor_id, first);
                }
                first.mode == Mode::Reader
                    && matches!(
                        first.outcome,
                        Outcome::Interpreted | Outcome::Failed | Outcome::Canceled
                    )
                    && first.sources.is_empty()
                    && first.id == crate::writer::stage(first.exchange, "composer-user")
                    && projection
                        .head(Namespace::Conversation, first.id)
                        .is_some_and(|(first, _)| first.actor_id == head.actor_id)
            });
        let (mut source, association) = Ledger::selected_native_followup_page(
            records,
            &self.user,
            binding,
            preferred_capture,
            source_turn,
            chat_only,
        )?;
        if let Some((used, view)) = target {
            if matches!(&view.source, Record::ResidentCapture(capture)
                if source.resident_captures.first() == Some(capture.as_ref()))
            {
                source.targets.push(view);
                source.target_uses.push(used.clone());
            }
        }
        Ok((source, association))
    }

    fn native_followup_target<'a>(
        &self,
        projection: &'a SelectedDomainProjection,
    ) -> Result<Option<(&'a target::TargetUse, target::TargetView)>> {
        let Some(used) = selected_target_use(projection, self.user.conversation)? else {
            return Ok(None);
        };
        let Some(target) = &used.target else {
            return Ok(None);
        };
        if !projection
            .current_reference(Namespace::Source, target.record)
            .is_ok_and(|reference| reference == target_pin(target))
        {
            return Ok(None);
        }
        let view = projection
            .target_views(std::slice::from_ref(used))?
            .into_iter()
            .next()
            .context("Selected target use did not resolve to a mark")?;
        let original = &view.target.source.record;
        Ok((matches!(&view.source, Record::ResidentCapture(_))
            && projection
                .current_reference(Namespace::Source, original.record)
                .is_ok_and(|reference| reference == target_pin(original)))
        .then_some((used, view)))
    }

    fn require_current<'a>(
        &self,
        projection: &'a SelectedDomainProjection,
        binding: &SelectedBindingCandidate,
    ) -> Result<&'a Root> {
        let receipt = binding.receipt();
        let page = Ledger::binding_id(receipt.observed_document, receipt.observed_page);
        ensure!(
            receipt.conversation == self.user.conversation
                && binding.selection().scope() == self.token.scope()
                && receipt.observed_document == self.visit.document
                && receipt.observed_page == self.visit.page
                && binding.root_revision() == self.prior_root.revision_id
                && binding.binding_revision() == self.binding.revision_id
                && projection.current_reference(Namespace::Conversation, page)? == self.binding
                && matches!(projection.exact_reference(&self.binding)?, Record::Binding(stored) if stored.receipt == *receipt)
                && projection.current_reference(Namespace::Conversation, self.user.conversation)?
                    == self.root
                && projection.current_reference(Namespace::Conversation, self.user.id)?
                    == self.user_ref
                && matches!(projection.exact_reference(&self.user_ref)?, Record::Turn(turn) if *turn == self.user),
            "Selected Reader submission or conversation changed"
        );
        match projection.exact_reference(&self.root)? {
            Record::Root(root) if root.binding == Some(page) => Ok(root),
            _ => bail!("Selected Reader conversation binding changed"),
        }
    }

    fn require_scene_claim(
        &self,
        store: &Store,
        snapshot: &SelectedSnapshot,
        projection: &SelectedDomainProjection,
        root: &Root,
    ) -> Result<()> {
        let operation = crate::writer::stage(
            self.user.id,
            if self.native {
                "installed-reused-reader-scene"
            } else {
                "stock-reused-reader-scene"
            },
        );
        require_current_scene_claim(
            store,
            &snapshot.transaction,
            projection,
            (operation, None),
            &self.token,
            &self.root,
            root,
        )
    }

    /// A failed reply consumes the displayed question, just like a successful one.
    pub(crate) fn retain_typed_failure(
        &self,
        reader: &SelectedAdmission,
        policy: &ReaderPreferences,
        binding: &SelectedBindingCandidate,
        accepted: &SelectionToken,
        failure: crate::conversation_feedback::ReaderFailure,
        memory: Option<&crate::memory::QueryResult>,
    ) -> Result<(selected_reader_output::feedback::FailureReply, Uuid)> {
        let _mode = reader
            .reader_mode_lease()?
            .context("shared composer mode absent")?;
        let [catalog, preference] = policy.gates();
        let mut reads = policy.reads(ReaderPhase::Result)?;
        crate::memory::selected::with_reader_result(
            memory,
            &[reader, catalog, preference],
            |store| {
                let snapshot =
                    policy.verify_snapshot_locked(store, reader, accepted, &mut reads)?;
                let projection = SelectedDomainProjection::from_snapshot(&snapshot)?;
                self.typed_editor_root(store, &snapshot, &projection, binding)?;
                policy.require_result_time()?;
                reader.retain_installed_reader_failure(
                    store,
                    accepted,
                    &self.root,
                    &self.user_ref,
                    binding,
                    failure,
                    &mut reads,
                )
            },
        )
    }

    /// Publish a text-only draft from the original submission. The page owner
    /// must independently qualify and confirm any native output.
    pub(crate) fn retain_answer(
        &self,
        reader: &SelectedAdmission,
        policy: &ReaderPreferences,
        binding: &SelectedBindingCandidate,
        accepted: &SelectionToken,
        text: &str,
        memory: Option<&crate::memory::QueryResult>,
    ) -> Result<(SelectionToken, SelectedReaderAcknowledgment)> {
        ensure!(
            policy.config().reader_enabled()
                && accepted.scope() == self.token.scope()
                && !text.trim().is_empty()
                && text.len() <= crate::storage::MAX_RECORD,
            "Invalid selected typed Reader answer"
        );
        let _mode = reader
            .reader_mode_lease()?
            .context("shared composer mode absent")?;
        let [catalog, preference] = policy.gates();
        let mut reads = policy.reads(ReaderPhase::Result)?;
        let ledger = Ledger::new(reader.writer_store().clone());
        crate::memory::selected::with_reader_result(
            memory,
            &[reader, catalog, preference],
            |store| {
                let snapshot =
                    policy.verify_snapshot_locked(store, reader, accepted, &mut reads)?;
                let projection = SelectedDomainProjection::from_snapshot(&snapshot)?;
                let root = self.require_current(&projection, binding)?;
                if accepted != &self.token {
                    self.require_scene_claim(store, &snapshot, &projection, root)?;
                }
                reader_uncertainty::bound_reader_context(
                    store,
                    &snapshot,
                    binding.receipt(),
                    &mut reads,
                )?;
                let id = crate::writer::stage(self.user.exchange, "reader-draft");
                let operation =
                    crate::writer::stage(self.user_ref.revision_id, "selected-typed-reader-answer");
                let receipt_id = Ledger::receipt_id(operation);
                ensure!(
                    projection.head(Namespace::Conversation, id).is_none()
                        && projection
                            .head(Namespace::Conversation, receipt_id)
                            .is_none()
                        && store
                            .selected_receipt_with_budget(reader.scope(), operation, &mut reads)?
                            .is_none(),
                    "Selected typed Reader answer already retained"
                );
                let now_ms: u64 = std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)?
                    .as_millis()
                    .try_into()?;
                let updated_ms = now_ms.max(root.updated_ms).max(self.user.updated_ms);
                let mut written = Turn {
                    id,
                    conversation: self.user.conversation,
                    exchange: self.user.exchange,
                    sequence: 0,
                    role: Role::Assistant,
                    mode: Mode::Reader,
                    outcome: Outcome::Generated,
                    text: Some(text.to_owned()),
                    sources: vec![],
                    correction_of: None,
                    created_ms: updated_ms,
                    updated_ms,
                    completion: None,
                };
                Ledger::validate_append_input(&written, &[])?;
                let batch = ledger.prepare_append(
                    ExpectedHeads([self.root.revision_id].into()),
                    written.clone(),
                    vec![],
                    root.clone(),
                )?;
                written.sequence = batch.sequence;
                let root = pending::pin(&batch.root)?;
                let [answer] = batch.records.as_slice() else {
                    bail!("Unexpected selected typed Reader records")
                };
                let turn = pending::pin(answer)?;
                let receipt = Receipt {
                    fingerprint: Ledger::fingerprint(&(
                        "selected-typed-reader-answer-v1",
                        IntentSelectionEvidence::from_token(accepted),
                        &self.root,
                        &self.user_ref,
                        &self.binding,
                        &written,
                    ))?,
                    acknowledgment: Acknowledgment {
                        operation,
                        conversation: self.user.conversation,
                        records: vec![id, root.record_id],
                        applied_root_revision: root.revision_id,
                        binding: batch.binding,
                    },
                    admitted_intent: None,
                    marked_question: None,
                };
                let saved = ledger.envelope(
                    Namespace::Conversation,
                    receipt_id,
                    ExpectedHeads::default(),
                    Record::Receipt(receipt.clone()),
                    vec![],
                )?;
                let publication = store.commit_selected_guarded(
                    accepted,
                    operation,
                    vec![batch.root, answer.clone(), saved],
                    BTreeMap::new(),
                    &mut reads,
                    &[],
                    &mut || {
                        ensure!(
                            std::time::Instant::now() < policy.deadline(),
                            "Reader request expired"
                        );
                        policy.require_result_time()
                    },
                )?;
                ensure!(
                    !publication.replayed,
                    "Historical answer cannot authorize output"
                );
                Ok((
                    publication.token,
                    SelectedReaderAcknowledgment {
                        receipt,
                        root,
                        turn,
                        user: self.user.clone(),
                        written,
                    },
                ))
            },
        )
    }
}

/// The input owner supplies the current editor visit and its exact submitted
/// text. An intervening turn or a page revisit does not change the draft.
pub(crate) fn submit(
    reader: &SelectedAdmission,
    policy: &ReaderPreferences,
    binding: &SelectedBindingCandidate,
    observation: &SourceObservation,
    user: Turn,
    text: &str,
) -> Result<SelectedReviewedSave> {
    ensure!(
        crate::writer::is_reviewed_save_command(text),
        "selected composer did not submit a complete Save command"
    );
    commit(
        reader,
        policy,
        binding,
        observation,
        user,
        text,
        Submission::Stock,
    )
}

/// Retain a deliberate Reader submission before the editor clears its input.
pub(crate) fn submit_reader(
    reader: &SelectedAdmission,
    policy: &ReaderPreferences,
    binding: &SelectedBindingCandidate,
    observation: &SourceObservation,
    user: Turn,
    text: &str,
) -> Result<SelectedSubmittedReader> {
    ensure!(
        policy.config().reader_enabled() && !crate::writer::is_reviewed_save_command(text),
        "selected Reader submission requires an enabled Reader and non-Save text"
    );
    commit(
        reader,
        policy,
        binding,
        observation,
        user,
        text,
        Submission::Stock,
    )
}

/// Retain the exact text of a live installed editor Submit on a verified visit.
pub(crate) fn submit_native_reader(
    reader: &SelectedAdmission,
    policy: &ReaderPreferences,
    binding: &SelectedBindingCandidate,
    observation: &SourceObservation,
    user: Turn,
    text: &str,
) -> Result<SelectedSubmittedReader> {
    ensure!(
        policy.admits_editor() && !crate::writer::is_reviewed_save_command(text),
        "selected native submission requires shared editor admission and non-Save text"
    );
    commit(
        reader,
        policy,
        binding,
        observation,
        user,
        text,
        Submission::Native,
    )
}

/// The installed editor armed this exact Writer revision after its full
/// presentation. Keep a Save out of Reader, including during generation.
pub(crate) fn submit_native_save(
    reader: &SelectedAdmission,
    policy: &ReaderPreferences,
    binding: &SelectedBindingCandidate,
    observation: &SourceObservation,
    user: Turn,
    text: &str,
    draft_revision: Uuid,
) -> Result<SelectedReviewedSave> {
    ensure!(
        crate::writer::is_reviewed_save_command(text),
        "Expected a complete reviewed Save command"
    );
    commit(
        reader,
        policy,
        binding,
        observation,
        user,
        text,
        Submission::DisplayedWriter(WriterDisplay::Draft(draft_revision)),
    )
}

/// A notice can continue the visit but never supplies a draft to Save.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum WriterDisplay {
    Draft(Uuid),
    Notice(Uuid),
    Blank,
}

impl WriterDisplay {
    pub(crate) fn saved_writer_notice(generated_revision: Uuid) -> Self {
        Self::Notice(crate::writer::stage(
            generated_revision,
            "saved-writer-notice",
        ))
    }

    pub(crate) fn reopened_procedure(display: Option<Self>) -> &'static str {
        match display {
            Some(Self::Draft(_)) => REOPENED_WRITER_DRAFT,
            _ => REOPENED_READER_DRAFT,
        }
    }

    pub(crate) fn draft(self) -> Option<Uuid> {
        match self {
            Self::Draft(revision) => Some(revision),
            Self::Notice(_) | Self::Blank => None,
        }
    }
}

/// A Save without a reviewed draft can only ask for clarification. It issues
/// no export permission and must not be routed to a model.
pub(crate) fn submit_native_save_clarification(
    reader: &SelectedAdmission,
    policy: &ReaderPreferences,
    binding: &SelectedBindingCandidate,
    observation: &SourceObservation,
    user: Turn,
    text: &str,
    display: Option<WriterDisplay>,
) -> Result<SelectedSubmittedReader> {
    ensure!(
        policy.admits_editor()
            && crate::writer::is_reviewed_save_command(text)
            && display.and_then(WriterDisplay::draft).is_none(),
        "Save clarification requires a command without a reviewed draft"
    );
    commit(
        reader,
        policy,
        binding,
        observation,
        user,
        text,
        display.map_or(Submission::Native, Submission::after_display),
    )
}

/// Continue from a verified draft or feedback on the same editor visit.
pub(crate) fn submit_native_after_writer(
    reader: &SelectedAdmission,
    policy: &ReaderPreferences,
    binding: &SelectedBindingCandidate,
    observation: &SourceObservation,
    user: Turn,
    text: &str,
    display: WriterDisplay,
) -> Result<SelectedSubmittedReader> {
    ensure!(
        policy.admits_editor() && !crate::writer::is_reviewed_save_command(text),
        "selected submission after Writer requires shared editor admission and non-Save text"
    );
    commit(
        reader,
        policy,
        binding,
        observation,
        user,
        text,
        Submission::after_display(display),
    )
}

/// Only the live question listener can supply this handoff. The answer may
/// have been published while the editor was sending the next Submit.
#[derive(Clone, Copy)]
pub(crate) struct LiveReaderQuestion<'a> {
    pub request: &'a SelectedSubmittedReader,
    pub claim: &'a SelectionToken,
    pub answer: Option<&'a (SelectionToken, SelectedReaderAcknowledgment)>,
}

#[derive(Clone, Copy)]
pub(crate) struct LiveHandwrittenQuestion<'a> {
    pub deadline: std::time::Instant,
    pub root: &'a IntentRecordRef,
    pub user: &'a IntentRecordRef,
    pub interpreted: &'a SelectionToken,
    pub claim: &'a SelectionToken,
    pub answer: Option<(&'a SelectionToken, &'a SelectedReaderAcknowledgment)>,
    pub opening: &'a SelectedBindingCandidate,
    pub reused: bool,
    pub saved: &'a SourceObservation,
}

impl LiveHandwrittenQuestion<'_> {
    fn require_current(
        self,
        store: &Store,
        current: &SelectedSnapshot,
        projection: &SelectedDomainProjection,
        prior_root: &IntentRecordRef,
        root: &Root,
        reads: &mut SelectedReadBudget,
    ) -> Result<()> {
        let Some((head, Some(Record::Turn(question)))) =
            projection.head(Namespace::Conversation, self.user.record_id)
        else {
            bail!("Selected handwritten Reader question absent")
        };
        ensure!(
            head.actor_id == store.actor_id
                && projection.current_reference(Namespace::Conversation, question.id)?
                    == *self.user
                && question.conversation == root.id
                && question.role == Role::User
                && question.mode == Mode::Reader
                && question.outcome == Outcome::Interpreted
                && question.id != crate::writer::stage(question.exchange, "composer-user"),
            "Selected handwritten Reader question changed"
        );
        // A queued Return can cross exactly the generation commit. The editor
        // still shows the question and the original claim must still precede it.
        let predecessor;
        let tx = &current.transaction;
        let scene = if let Some((_, answer)) = self.answer {
            let written = &answer.written;
            ensure!(
                tx.mutation == crate::storage::selection::SelectionMutation::Commit
                    && tx.previous_sha256.as_deref() == Some(self.claim.selection_sha256())
                    && tx.operation == answer.receipt.acknowledgment.operation
                    && *prior_root == answer.root
                    && question == &answer.user
                    && written.sequence.checked_add(1) == Some(root.next_sequence)
                    && matches!(
                        saved_answer_source(
                            projection,
                            self.opening.receipt(),
                            store.actor_id,
                            written,
                            Some(question)
                        ),
                        Some(FollowupSource::Question(_))
                    )
                    && projection.current_reference(Namespace::Conversation, written.id)?
                        == answer.turn
                    && matches!(projection.head(Namespace::Conversation, written.id),
                        Some((head, Some(Record::Turn(turn)))) if head.actor_id == store.actor_id
                            && turn == written)
                    && matches!(projection.head(Namespace::Conversation, root.id),
                        Some((head, _)) if head.actor_id == store.actor_id
                            && head.parents.len() == 1 && head.parents.contains(&self.root.revision_id))
                    && matches!(projection.head(Namespace::Conversation, Ledger::receipt_id(tx.operation)),
                        Some((head, Some(Record::Receipt(receipt)))) if head.actor_id == store.actor_id
                            && receipt == &answer.receipt),
                "Shared Reader answer no longer follows the handwritten question"
            );
            predecessor = store
                .selected_predecessor_with_budget(self.claim.scope(), tx.operation, reads)?
                .context("Selected handwritten Reader scene claim absent")?;
            &predecessor
        } else {
            ensure!(
                *prior_root == *self.root
                    && question.sequence.checked_add(1) == Some(root.next_sequence),
                "Selected handwritten Reader question changed"
            );
            tx
        };
        let operation = if self.reused {
            crate::writer::stage(self.user.record_id, "installed-reused-reader-scene")
        } else {
            selected_reader_output::first_reader_scene_operation(self.opening)
        };
        let fingerprint = (!self.reused)
            .then(|| Ledger::fingerprint(&("selected-first-reader-scene-v1", self.root, self.user)))
            .transpose()?;
        require_current_scene_claim(
            store,
            scene,
            projection,
            (operation, fingerprint.as_deref()),
            self.interpreted,
            self.root,
            root,
        )
    }
}

fn require_current_scene_claim(
    store: &Store,
    transaction: &SelectionTransaction,
    projection: &SelectedDomainProjection,
    (operation, fingerprint): (Uuid, Option<&str>),
    predecessor: &SelectionToken,
    reference: &IntentRecordRef,
    root: &Root,
) -> Result<()> {
    ensure!(
        transaction.mutation == crate::storage::selection::SelectionMutation::Commit
            && transaction.operation == operation
            && transaction.previous_sha256.as_deref() == Some(predecessor.selection_sha256())
            && matches!(
                projection.head(Namespace::Conversation, Ledger::receipt_id(operation)),
                Some((head, Some(Record::Receipt(claim))))
                    if head.actor_id == store.actor_id
                        && claim.acknowledgment.operation == operation
                        && claim.acknowledgment.conversation == root.id
                        && claim.acknowledgment.applied_root_revision == reference.revision_id
                        && claim.acknowledgment.binding == root.binding
                        && claim.acknowledgment.records.is_empty()
                        && fingerprint.is_none_or(|expected| claim.fingerprint == expected)
                        && claim.admitted_intent.is_none()
                        && claim.marked_question.is_none()
            ),
        "Selected Reader scene claim differs from the submitted question"
    );
    Ok(())
}

/// Retain a new Submit on a live, claimed question in the same installed editor visit.
/// The editor owner must verify that the saved observation is the displayed question.
pub(crate) fn submit_native_successor(
    reader: &SelectedAdmission,
    policy: &ReaderPreferences,
    binding: &SelectedBindingCandidate,
    observation: &SourceObservation,
    user: Turn,
    text: &str,
    active: LiveReaderQuestion<'_>,
) -> Result<SelectedSubmittedReader> {
    let pending = active.request;
    let selected = active.answer.map_or(active.claim, |(token, _)| token);
    let opened = pending.visit();
    ensure!(
        policy.admits_editor() && !crate::writer::is_reviewed_save_command(text),
        "selected native succession requires shared editor admission and non-Save text"
    );
    ensure!(
        pending.native
            && selected == binding.selection()
            && active.claim.scope() == pending.token.scope()
            && observation.evidence_procedure == INSTALLED_SAVED_DRAFT
            && observation.document == opened.document
            && observation.page == opened.page
            && observation.session == opened.session
            && observation.visit == opened.visit
            && observation.capability_revision == opened.capability_revision,
        "selected native Reader successor differs from the active editor visit or selection"
    );
    commit(
        reader,
        policy,
        binding,
        observation,
        user,
        text,
        Submission::NativeSuccessor(active),
    )
}

/// Accept an editor Submit against the still-current handwritten question.
/// The caller verifies the live editor and exact saved prefix before offering it.
pub(crate) fn submit_handwritten_successor(
    reader: &SelectedAdmission,
    policy: &ReaderPreferences,
    binding: &SelectedBindingCandidate,
    observation: &SourceObservation,
    user: Turn,
    text: &str,
    active: LiveHandwrittenQuestion<'_>,
) -> Result<SelectedSubmittedReader> {
    let mut saved = active.saved.clone();
    ensure!(
        policy.admits_editor()
            && !crate::writer::is_reviewed_save_command(text)
            && matches!(
                saved.evidence_procedure.as_str(),
                "installed-quiet-fresh-scene-exact-readback-v1"
                    | "installed-quiet-reused-scene-exact-readback-v1"
            )
            // Each publication gets a new aggregate generation. The scene claim
            // must name the interpretation as its exact predecessor in commit().
            && active.answer.map_or(active.claim, |(token, _)| token) == binding.selection()
            && active.claim.scope() == binding.selection().scope()
            && active.interpreted.scope() == active.claim.scope()
            && active.interpreted.store_generation() == active.claim.store_generation()
            && active.opening.selection().scope() == active.claim.scope()
            && active.opening.selection().store_generation() == active.claim.store_generation()
            && active.opening.binding_revision() == binding.binding_revision()
            && active.opening.binding_actor() == binding.binding_actor()
            && active.opening.receipt() == binding.receipt(),
        "Selected handwritten successor requires its live editor claim"
    );
    saved.evidence_procedure = INSTALLED_SAVED_DRAFT.into();
    saved.order_revision = None;
    ensure!(
        *observation == saved,
        "Selected handwritten successor differs from the saved editor visit"
    );
    commit(
        reader,
        policy,
        binding,
        observation,
        user,
        text,
        Submission::HandwrittenSuccessor(active),
    )
}

enum Submission<'a> {
    Stock,
    Native,
    NativeSuccessor(LiveReaderQuestion<'a>),
    HandwrittenSuccessor(LiveHandwrittenQuestion<'a>),
    DisplayedWriter(WriterDisplay),
    NativeBlank,
}

impl Submission<'_> {
    fn after_display(display: WriterDisplay) -> Self {
        match display {
            WriterDisplay::Blank => Self::NativeBlank,
            display => Self::DisplayedWriter(display),
        }
    }
}

fn commit<const SAVE: bool>(
    reader: &SelectedAdmission,
    policy: &ReaderPreferences,
    binding: &SelectedBindingCandidate,
    observation: &SourceObservation,
    mut user: Turn,
    text: &str,
    submission: Submission<'_>,
) -> Result<SelectedSubmission<SAVE>> {
    let native = !matches!(submission, Submission::Stock);
    let token = binding.selection();
    let receipt = binding.receipt();
    let operation = user.exchange;
    let conversation = user.conversation;
    SubmittedUser::require_reader(&user)?;
    Ledger::validate_append_input(&user, &[])?;
    Ledger::validate_observation(observation)?;
    ensure!(
        user.id == crate::writer::stage(operation, "composer-user")
            && user.text.as_deref() == Some(text),
        "selected composer submission identity or text differs"
    );
    let matching_procedure = if native {
        // Only a verified full note can reopen Writer. A Reader answer or
        // notice cannot supply a reviewed draft, even with the right revision.
        let matches_display = match observation.evidence_procedure.as_str() {
            REOPENED_WRITER_DRAFT => matches!(
                submission,
                Submission::DisplayedWriter(WriterDisplay::Draft(_))
            ),
            REOPENED_READER_DRAFT => {
                !SAVE
                    && matches!(
                        submission,
                        Submission::Native
                            | Submission::NativeBlank
                            | Submission::DisplayedWriter(WriterDisplay::Notice(_))
                    )
            }
            _ => true,
        };
        let continuing = matches!(submission, Submission::NativeSuccessor(_))
            || (!SAVE
                && matches!(submission, Submission::Native)
                && observation.evidence_procedure == settlement::INSTALLED_REUSED_READBACK);
        matches_display
            && (native_answer_visit(receipt, observation)
                || (continuing
                    && receipt.evidence_origin == "installed-native-guarded-v1"
                    && receipt.acquisition.is_inserted()
                    && observation.capability_revision == receipt.source.capability_revision
                    && settlement::installed_editor_session(&observation.session)))
    } else {
        receipt.evidence_origin == STOCK_READER_ORIGIN
            && observation.capability_revision == STOCK_READER_ORIGIN
            && observation.evidence_procedure == STOCK_READER_ORIGIN
    };
    ensure!(
        receipt.conversation == conversation
            && receipt.observed_document == observation.document
            && receipt.observed_page == observation.page
            && matching_procedure
            && observation
                .content_revision
                .as_deref()
                .is_some_and(crate::storage::valid_digest)
            && token.scope() == reader.scope()
            && crate::memory::catalog::document_key(observation.document)?
                == reader.scope().key_sha256,
        "selected composer visit does not match its bound document and page"
    );
    let _mode = reader
        .reader_mode_lease()?
        .context("shared composer mode absent")?;
    let ledger = Ledger::new(reader.writer_store().clone());
    let publish = |store: &Store, current: SelectedSnapshot, reads: &mut SelectedReadBudget| {
        ensure!(
            current.token == *token,
            "selected composer document changed"
        );
        let p = SelectedDomainProjection::from_snapshot(&current)?;
        let prior_root = p.current_reference(Namespace::Conversation, conversation)?;
        let binding_id = Ledger::binding_id(observation.document, observation.page);
        let bound = p.current_reference(Namespace::Conversation, binding_id)?;
        let Record::Root(root) = p.exact_reference(&prior_root)? else {
            bail!("selected composer has no conversation")
        };
        ensure!(
            prior_root.revision_id == binding.root_revision()
                && root.binding == Some(binding_id)
                && bound.revision_id == binding.binding_revision()
                && matches!(p.exact_reference(&bound)?, Record::Binding(stored) if stored.receipt == *receipt),
            "selected composer binding or root changed"
        );
        if native {
            ensure!(
                binding.binding_actor() == store.actor_id,
                "selected native Reader binding belongs to a different actor"
            );
            if let Submission::NativeSuccessor(live) = submission {
                let active = live.request;
                ensure!(
                    bound == active.binding
                        && active.user.conversation == conversation
                        && matches!(p.head(Namespace::Conversation, active.user.id),
                            Some((head, Some(Record::Turn(turn))))
                                if head.actor_id == store.actor_id && turn == &active.user)
                        && p.current_reference(Namespace::Conversation, active.user.id)?
                            == active.user_ref,
                    "selected native Reader active question changed"
                );
                if let Some((_, answer)) = live.answer {
                    // Exactly one publication may separate the listener from
                    // this Submit. An output claim or sync invalidates it.
                    let tx = &current.transaction;
                    ensure!(
                        live.claim != active.token()
                            && tx.mutation == crate::storage::selection::SelectionMutation::Commit
                            && tx.previous_sha256.as_deref() == Some(live.claim.selection_sha256())
                            && tx.operation
                                == crate::writer::stage(
                                    active.user_ref.revision_id,
                                    "selected-typed-reader-answer"
                                )
                            && prior_root == answer.root
                            && answer.user == active.user
                            && answer.written.exchange == active.user.exchange
                            && answer.written.role == Role::Assistant
                            && answer.written.mode == Mode::Reader
                            && answer.written.outcome == Outcome::Generated
                            && active.user.sequence.checked_add(1) == Some(answer.written.sequence)
                            && answer.written.sequence.checked_add(1) == Some(root.next_sequence)
                            && p.current_reference(Namespace::Conversation, answer.written.id)?
                                == answer.turn
                            && matches!(p.head(Namespace::Conversation, answer.written.id),
                                Some((head, Some(Record::Turn(turn))))
                                    if head.actor_id == store.actor_id && turn == &answer.written),
                        "Shared Reader answer no longer follows the displayed question"
                    );
                } else {
                    ensure!(
                        prior_root == active.root
                            && active.user.sequence.checked_add(1) == Some(root.next_sequence),
                        "selected native Reader active question changed"
                    );
                    active.require_scene_claim(store, &current, &p, root)?;
                }
            } else if let Submission::HandwrittenSuccessor(active) = submission {
                active.require_current(store, &current, &p, &prior_root, root, reads)?;
            } else if matches!(submission, Submission::Native) {
                ensure!(
                    matches_latest_native_answer(&p, root, observation, store.actor_id)?,
                    "selected native Submit does not match the latest saved Reader answer"
                );
            } else if matches!(submission, Submission::NativeBlank) {
                ensure!(
                    !SAVE && matches_empty_native_root(&p, root, observation, store.actor_id)?,
                    "Shared blank heading no longer belongs to an empty conversation"
                );
            }
        }
        let receipt_id = Ledger::receipt_id(operation);
        ensure!(
            p.head(Namespace::Conversation, user.id).is_none()
                && p.head(Namespace::Conversation, receipt_id).is_none()
                && store
                    .selected_receipt_with_budget(reader.scope(), operation, reads)?
                    .is_none(),
            "selected Submit was already retained"
        );
        let mut followup_source = match &submission {
            Submission::HandwrittenSuccessor(active) => {
                FollowupSource::Question(active.user.record_id)
            }
            _ => FollowupSource::Conversation,
        };
        let retain_draft = !SAVE
            && matches!(
                submission,
                Submission::Native
                    | Submission::HandwrittenSuccessor(_)
                    | Submission::DisplayedWriter(WriterDisplay::Notice(_))
            );
        let draft = if SAVE || retain_draft || matches!(submission, Submission::DisplayedWriter(_))
        {
            let records = p.inspect(conversation)?;
            let mut draft = crate::writer::latest_draft(&records, Some(root.next_sequence))
                .filter(|turn| {
                    !retain_draft
                        || turn.sources.iter().all(|source| {
                            matches!(p.head(Namespace::Source, *source), Some((_, Some(_))))
                        })
                })
                .map(|turn| reviewed_draft(&p, turn, observation.document))
                .transpose()?
                .flatten();
            let local = |id| {
                p.head(Namespace::Conversation, id)
                    .is_some_and(|(head, _)| head.actor_id == store.actor_id)
            };
            let handwritten_notice = if matches!(
                submission,
                Submission::Native | Submission::DisplayedWriter(WriterDisplay::Notice(_))
            ) {
                Ledger::handwritten_notice_before(&records, root.next_sequence)
            } else {
                None
            };
            if let Some((question, notice, fact)) = handwritten_notice {
                let [source] = question.sources.as_slice() else {
                    bail!("Reader notice has no single original capture");
                };
                ensure!(
                    fact.id
                        == crate::writer::stage(
                            question.exchange,
                            "selected-reader-request-failure"
                        )
                        && local(question.id)
                        && local(fact.id)
                        && local(notice.id)
                        && matches!(
                            p.head(Namespace::Source, *source),
                            Some((head, Some(Record::ResidentCapture(capture))))
                                if head.actor_id == store.actor_id
                                    && capture.turn == question.id
                                    && capture.conversation == conversation
                                    && capture.before.document == receipt.source.document
                                    && capture.before.page == receipt.source.page
                        ),
                    "Reader notice does not match its local bound capture"
                );
                followup_source = FollowupSource::Notice(question.id);
            }
            let mut saved_writer = None;
            if let Submission::DisplayedWriter(display) = submission {
                let mut turns = records.iter().rev().filter_map(|record| match record {
                    Record::Turn(turn) => Some(turn),
                    _ => None,
                });
                let last = turns.next().context("Displayed Writer turn absent")?;
                ensure!(
                    local(last.id) && last.sequence.checked_add(1) == Some(root.next_sequence),
                    "Feedback no longer belongs to the current turn"
                );
                match display {
                    WriterDisplay::Notice(revision) => {
                        let previous = turns.next();
                        ensure!(
                            !SAVE
                                && matches!(
                                    observation.evidence_procedure.as_str(),
                                    INSTALLED_SAVED_DRAFT | REOPENED_READER_DRAFT
                                ),
                            "Notice requires a confirmed input boundary"
                        );
                        saved_writer =
                            generated_writer_notice(&p, receipt, store.actor_id, last, revision)?;
                        let writer_source = writer_failure_notice(
                            &p,
                            &records,
                            receipt,
                            store.actor_id,
                            last,
                            Some(revision),
                        );
                        let saved_source =
                            saved_answer_source(&p, receipt, store.actor_id, last, previous);
                        if writer_source.is_none() && saved_writer.is_none() {
                            let selection_notice = handwritten_notice
                                .is_some_and(|(_, notice, _)| notice.id == last.id);
                            let typed_writer = last.mode == Mode::Writer
                                && p.head(
                                    Namespace::Conversation,
                                    crate::writer::stage(last.exchange, "user"),
                                )
                                .is_none();
                            let failed = last.role == Role::Assistant
                                && last.outcome == Outcome::Failed
                                && (selection_notice || typed_writer);
                            ensure!(
                                p.current_reference(Namespace::Conversation, last.id)?
                                    .revision_id
                                    == revision
                                    && (typed_notice(last, previous)
                                        || failed
                                        || saved_source.is_some()),
                                "Notice does not match its original turn"
                            );
                        }
                        // Typed replies inherit the existing source, including
                        // a capture that needed a typed clarification.
                        if let Some(saved) = &saved_writer {
                            followup_source = match p.exact_reference(&saved.source)? {
                                Record::ArchivedNormalizedSource(_) => {
                                    FollowupSource::NotebookNotice
                                }
                                _ => writer_request_capture(
                                    &p,
                                    receipt,
                                    store.actor_id,
                                    last.exchange,
                                )
                                .map_or(FollowupSource::Conversation, FollowupSource::Question),
                            };
                        } else if let Some(source) = writer_source {
                            // Only a failed notebook revision has a proven prior.
                            // writer_failure_notice checked its plan, draft and
                            // archive. Keep that exact draft for a new message.
                            draft = draft.filter(|saved| {
                                matches!(source, FollowupSource::NotebookNotice)
                                    && last.id
                                        == crate::writer::stage(last.exchange, "composer-user")
                                    && saved.notebook
                                    && last.correction_of == Some(saved.written.id)
                            });
                            followup_source = source;
                        } else if let Some(source @ FollowupSource::Question(_)) = saved_source {
                            followup_source = source;
                        }
                    }
                    WriterDisplay::Draft(revision) => {
                        let saved = draft.as_ref().context("Displayed Writer draft absent")?;
                        ensure!(
                            local(saved.written.id)
                                && saved.matches_display(revision, last, observation),
                            "Displayed Writer draft or last turn changed"
                        );
                    }
                    WriterDisplay::Blank => bail!("Expected a displayed Writer turn"),
                }
            }
            if let Some(saved) = saved_writer {
                (!crate::writer::is_reviewed_save_command(text)).then_some(saved)
            } else if retain_draft {
                // A Reader answer or revision notice can sit above the draft.
                draft.filter(|saved| saved.request.is_some() && local(saved.written.id))
            } else {
                draft
            }
        } else if let Submission::NativeSuccessor(active) = submission {
            // A replacement keeps the same source and draft in Reader context.
            followup_source = active.request.followup_source;
            active.request.draft.clone()
        } else {
            None
        };
        let fingerprint = Ledger::fingerprint(&(
            if SAVE {
                if native {
                    "selected-native-save-v1"
                } else {
                    "selected-typed-save-v1"
                }
            } else {
                match submission {
                    Submission::Stock => "selected-typed-reader-v1",
                    Submission::Native => "selected-native-typed-reader-v1",
                    Submission::NativeBlank => "selected-native-typed-reader-blank-v1",
                    Submission::DisplayedWriter(WriterDisplay::Draft(_)) => {
                        "selected-native-reader-after-writer-v1"
                    }
                    Submission::DisplayedWriter(WriterDisplay::Notice(_)) => {
                        "selected-native-reader-after-notice-v1"
                    }
                    Submission::DisplayedWriter(WriterDisplay::Blank) => {
                        bail!("Expected a displayed Writer turn")
                    }
                    Submission::NativeSuccessor(_) | Submission::HandwrittenSuccessor(_) => {
                        "selected-native-typed-reader-successor-v1"
                    }
                }
            },
            IntentSelectionEvidence::from_token(token),
            &prior_root,
            &bound,
            observation,
            &user,
            draft.as_ref().map(|saved| (&saved.turn, &saved.source)),
        ))?;
        // This text-only append has no ordinary source or correction lookup.
        let batch = ledger.prepare_append(
            ExpectedHeads([prior_root.revision_id].into()),
            user.clone(),
            Vec::new(),
            root.clone(),
        )?;
        user.sequence = batch.sequence;
        let root = pending::pin(&batch.root)?;
        let [submitted] = batch.records.as_slice() else {
            bail!("unexpected selected composer records")
        };
        let user_ref = pending::pin(submitted)?;
        let acknowledgment = Acknowledgment {
            operation,
            conversation,
            records: vec![user.id],
            applied_root_revision: root.revision_id,
            binding: Some(binding_id),
        };
        let saved = ledger.envelope(
            Namespace::Conversation,
            receipt_id,
            ExpectedHeads::default(),
            Record::Receipt(Receipt {
                fingerprint,
                acknowledgment,
                admitted_intent: None,
                marked_question: None,
            }),
            vec![],
        )?;
        let publication = store.commit_selected_guarded(
            token,
            operation,
            vec![batch.root, submitted.clone(), saved],
            BTreeMap::new(),
            reads,
            &[],
            &mut || {
                if let Submission::HandwrittenSuccessor(active) = &submission {
                    ensure!(
                        std::time::Instant::now() < active.deadline,
                        "Reader request expired"
                    );
                }
                policy.require_result_time()
            },
        )?;
        ensure!(
            !publication.replayed,
            "historical selected Submit cannot issue a new submission"
        );
        Ok(SelectedSubmission {
            token: publication.token,
            prior_root,
            root,
            binding: bound,
            user,
            user_ref,
            visit: observation.clone(),
            draft,
            native,
            followup_source,
        })
    };
    if SAVE {
        policy.writer_preferences().with_document_phase(
            reader,
            Some(token),
            NotebookPhase::Admission,
            None,
            None,
            |store, reads| {
                let current = store
                    .selected_snapshot_with_budget(reader.scope(), MAX_ITEMS, reads)?
                    .context("selected composer document missing")?
                    .snapshot;
                publish(store, current, reads)
            },
        )
    } else {
        let mut reads = policy.reads(ReaderPhase::Acquisition)?;
        let [catalog, preference] = policy.gates();
        SelectedAdmission::with_gates(&[reader, catalog, preference], |store| {
            let current = policy.verify_snapshot_locked(store, reader, token, &mut reads)?;
            // An answer still awaiting its page receipt is usable only in its own conversation.
            reader_uncertainty::bound_reader_context(store, &current, receipt, &mut reads)?;
            publish(store, current, &mut reads)
        })
    }
}

pub(crate) const INSTALLED_SAVED_DRAFT: &str = "installed-saved-draft-v1";

// Transient only. The editor may carry this observation out of the cache
// lookup only after it verifies the original transcript and local revisions.
pub(crate) const REOPENED_READER_DRAFT: &str = "installed-reopened-reader-draft-v1";
pub(crate) const REOPENED_WRITER_DRAFT: &str = "installed-reopened-writer-draft-v1";

pub(crate) fn native_answer_visit(
    binding: &BindingReceipt,
    observation: &SourceObservation,
) -> bool {
    binding.evidence_origin == "installed-native-guarded-v1"
        && observation.capability_revision == binding.source.capability_revision
        && (observation.session == binding.source.session
            || (matches!(
                observation.evidence_procedure.as_str(),
                REOPENED_READER_DRAFT | REOPENED_WRITER_DRAFT
            ) && settlement::installed_editor_session(&observation.session)))
        && (matches!(
            observation.evidence_procedure.as_str(),
            settlement::INSTALLED_FIRST_READER_READBACK
                | settlement::INSTALLED_FIRST_COMPOSER_READBACK
                | settlement::INSTALLED_REUSED_READBACK
        ) || (matches!(
            observation.evidence_procedure.as_str(),
            INSTALLED_SAVED_DRAFT | REOPENED_READER_DRAFT | REOPENED_WRITER_DRAFT
        ) && binding.acquisition.is_inserted()
            && observation.order_revision.is_none()))
}

// The saved notice references the generated answer. A typed question
// inherits the conversation source, while handwriting owns its capture.
pub(super) fn saved_answer_source(
    projection: &SelectedDomainProjection,
    binding: &BindingReceipt,
    actor: Uuid,
    answer: &Turn,
    previous: Option<&Turn>,
) -> Option<FollowupSource> {
    let question = previous?;
    let matches_exchange = answer.role == Role::Assistant
        && answer.mode == Mode::Reader
        && answer.outcome == Outcome::Generated
        && answer.completion.is_none()
        && answer.conversation == binding.conversation
        && question.role == Role::User
        && question.mode == Mode::Reader
        && question.outcome == Outcome::Interpreted
        && question.conversation == answer.conversation
        && question.exchange == answer.exchange
        && question.sequence.checked_add(1) == Some(answer.sequence)
        && projection
            .head(Namespace::Conversation, question.id)
            .is_some_and(|(head, _)| head.actor_id == actor);
    if !matches_exchange {
        return None;
    }
    if question.id == crate::writer::stage(question.exchange, "composer-user") {
        return (question.sources.is_empty()
            && answer.id == crate::writer::stage(question.exchange, "reader-draft")
            && answer.sources.is_empty())
        .then_some(FollowupSource::Conversation);
    }
    let [source] = question.sources.as_slice() else {
        return None;
    };
    matches!(projection.head(Namespace::Source, *source),
            Some((head, Some(Record::ResidentCapture(capture))))
                if head.actor_id == actor
                    && capture.turn == question.id
                    && capture.conversation == answer.conversation
                    && capture.before.document == binding.source.document
                    && capture.before.page == binding.source.page)
    .then_some(FollowupSource::Question(question.id))
}

/// A short saved-history notice points to one exact local draft. It can carry
/// a refinement source to a new Submit without claiming the draft was read.
pub(super) fn generated_writer_notice(
    projection: &SelectedDomainProjection,
    binding: &BindingReceipt,
    actor: Uuid,
    latest: &Turn,
    revision: Uuid,
) -> Result<Option<ReviewedDraft>> {
    if latest.role != Role::Assistant
        || latest.mode != Mode::Writer
        || latest.outcome != Outcome::Generated
        || latest.conversation != binding.conversation
        || latest.completion.is_some()
        || latest.text.as_deref().is_none_or(str::is_empty)
        || latest.id != crate::writer::stage(latest.exchange, "draft")
        || !projection
            .head(Namespace::Conversation, latest.id)
            .is_some_and(|(head, _)| {
                head.actor_id == actor
                    && WriterDisplay::saved_writer_notice(head.revision_id)
                        == WriterDisplay::Notice(revision)
            })
    {
        return Ok(None);
    }
    Ok(
        reviewed_draft(projection, latest, binding.observed_document)?
            .filter(|draft| draft.request.is_some()),
    )
}

fn writer_request_capture(
    projection: &SelectedDomainProjection,
    binding: &BindingReceipt,
    actor: Uuid,
    exchange: Uuid,
) -> Option<Uuid> {
    let (head, Some(Record::Turn(user))) = projection.head(
        Namespace::Conversation,
        crate::writer::stage(exchange, "user"),
    )?
    else {
        return None;
    };
    if head.actor_id != actor
        || user.role != Role::User
        || user.mode != Mode::Writer
        || user.outcome != Outcome::Interpreted
        || user.conversation != binding.conversation
        || user.exchange != exchange
    {
        return None;
    }
    let mut captures = user.sources.iter().filter(|id| {
        matches!(projection.head(Namespace::Source, **id),
            Some((head, Some(Record::ResidentCapture(capture))))
                if head.actor_id == actor && capture.turn == user.id
                    && capture.conversation == user.conversation
                    && capture.before.document == binding.source.document
                    && capture.before.page == binding.source.page)
    });
    captures.next()?;
    captures.next().is_none().then_some(user.id)
}

fn notebook_chat_origin(
    projection: &SelectedDomainProjection,
    binding: &BindingReceipt,
    actor: Uuid,
    first: &Turn,
) -> bool {
    let [source] = first.sources.as_slice() else {
        return false;
    };
    first.id == crate::writer::stage(first.exchange, "user")
        && first.outcome == Outcome::Interpreted
        && projection
            .head(Namespace::Conversation, first.id)
            .is_some_and(|(head, _)| head.actor_id == actor)
        && matches!(
            projection.head(Namespace::Source, *source),
            Some((head, Some(Record::ArchivedNormalizedSource(archive))))
                if head.actor_id == actor && archive.turn == first.id
                    && archive.conversation == first.conversation
                    && archive.document == binding.source.document
                    && archive.selection == TextScope::SuppliedNotebook
        )
}

/// A failed Writer request can delimit a Reader composer, but
/// cannot supply a reviewed draft or confer authority to repeat the request.
pub(super) fn writer_failure_notice(
    projection: &SelectedDomainProjection,
    records: &[Record],
    binding: &BindingReceipt,
    actor: Uuid,
    latest: &Turn,
    revision: Option<Uuid>,
) -> Option<FollowupSource> {
    use notebook::{NotebookFailure, NotebookPlan, NotebookStageOutcome};

    if latest.conversation != binding.conversation || latest.mode != Mode::Writer {
        return None;
    }
    let current = |id| {
        projection
            .head(Namespace::Conversation, id)
            .is_some_and(|(head, _)| {
                head.actor_id == actor
                    && revision.is_none_or(|revision| head.revision_id == revision)
            })
    };
    // The normalization turn can sit between the request and failed draft.
    let refinement = latest.role == Role::User
        && latest.id == crate::writer::stage(latest.exchange, "composer-user");
    let author = if refinement {
        latest.id
    } else {
        crate::writer::stage(latest.exchange, "user")
    };
    let (head, Some(Record::Turn(user))) = projection.head(Namespace::Conversation, author)? else {
        return None;
    };
    if head.actor_id != actor
        || user.role != Role::User
        || user.mode != Mode::Writer
        || user.outcome != Outcome::Interpreted
        || user.exchange != latest.exchange
        || user.conversation != binding.conversation
        || user.text.as_deref().is_none_or(str::is_empty)
    {
        return None;
    }

    if latest.role == Role::Assistant {
        if latest.outcome != Outcome::Failed
            || latest.text.is_some()
            || latest.completion.is_some()
            || user.sequence >= latest.sequence
            || latest.id != crate::writer::stage(latest.exchange, "draft")
            || !current(latest.id)
        {
            return None;
        }
        return writer_request_capture(projection, binding, actor, user.exchange)
            .map(FollowupSource::Question);
    }

    // The selected projection already checked the stage → plan → archive
    // revisions. Only a failure of this local request can back the notice.
    let [archive_id] = user.sources.as_slice() else {
        return None;
    };
    let (archive_head, Some(Record::ArchivedNormalizedSource(archive))) =
        projection.head(Namespace::Source, *archive_id)?
    else {
        return None;
    };
    let plan_id = NotebookPlan::identity(user.exchange);
    let (plan_head, Some(Record::NotebookPlan(plan))) =
        projection.head(Namespace::Conversation, plan_id)?
    else {
        return None;
    };
    if latest != user
        || archive_head.actor_id != actor
        || archive.document != binding.source.document
        || archive.selection != TextScope::SuppliedNotebook
        || plan_head.actor_id != actor
        || plan.archive_id != *archive_id
        || plan.operation != user.exchange
        || user.text.as_deref() != Some(plan.request.as_str())
    {
        return None;
    }
    if refinement {
        // Preparation converted the one composer turn. The archive still
        // belongs to the original request, not this revision.
        let (prior, prior_revision, text) = plan.prior.as_ref()?;
        let operation = selected_writer::typed_preparation_operation(user.exchange);
        let (proof, Some(Record::Receipt(receipt))) =
            projection.head(Namespace::Conversation, Ledger::receipt_id(operation))?
        else {
            return None;
        };
        let ack = &receipt.acknowledgment;
        let draft = projection
            .current_reference(Namespace::Conversation, *prior)
            .ok()?;
        if proof.actor_id != actor
            || ack.operation != operation
            || ack.conversation != binding.conversation
            || !ack.records.contains(&user.id)
            || !ack.records.contains(&plan_id)
            || user.correction_of != Some(*prior)
            || draft.object.sha256 != *prior_revision
            || !matches!(projection.exact_reference(&draft).ok()?, Record::Turn(turn)
                if turn.conversation == binding.conversation && turn.mode == Mode::Writer
                    && turn.role == Role::Assistant && turn.outcome == Outcome::Generated
                    && turn.sources == [*archive_id]
                    && turn.text.as_ref().is_some_and(|body| digest(body.as_bytes()) == *text))
        {
            return None;
        }
    } else if archive.turn != user.id || plan.prior.is_some() {
        return None;
    }
    let mut terminal = records.iter().filter_map(|record| match record {
        Record::NotebookStage(stage)
            if stage.operation == user.exchange
                && stage.outcome != Some(NotebookStageOutcome::Generated) =>
        {
            Some(stage)
        }
        _ => None,
    });
    let stage = terminal.next()?;
    (terminal.next().is_none()
        && stage.plan_id == plan_id
        && stage.archive_id == *archive_id
        && stage.outcome == Some(NotebookStageOutcome::Failed)
        && stage.invoked == Some(true)
        && matches!(
            stage.failure,
            Some(NotebookFailure::Provider | NotebookFailure::InvalidOutput)
        )
        && current(stage.id))
    .then_some(FollowupSource::NotebookNotice)
}

// A clarification leaves the submitted message last. Both live input and
// reopening require its exact local revision, never an older draft's.
pub(super) fn typed_notice(turn: &Turn, previous: Option<&Turn>) -> bool {
    if turn.role == Role::User {
        return turn.id == crate::writer::stage(turn.exchange, "composer-user")
            && turn.outcome == Outcome::Interpreted;
    }
    turn.mode == Mode::Reader
        && turn.completion.is_none()
        && crate::conversation_feedback::is_opened_reply(turn)
        && match turn.outcome {
            Outcome::Canceled => true, // is_opened_reply checked the exact cancellation text.
            Outcome::Failed => [AttemptReason::ProviderFailure, AttemptReason::RequestFailed]
                .iter()
                .any(|reason| crate::conversation_feedback::matches_saved_reason(turn, reason)),
            _ => false,
        }
        && previous.is_some_and(|request| {
            request.id == crate::writer::stage(turn.exchange, "composer-user")
                && request.exchange == turn.exchange
                && request.conversation == turn.conversation
                && request.role == Role::User
                && request.mode == Mode::Reader
                && request.outcome == turn.outcome
                && request.sequence.checked_add(1) == Some(turn.sequence)
        })
}

pub(super) fn matches_empty_native_root(
    projection: &SelectedDomainProjection,
    root: &Root,
    observation: &SourceObservation,
    actor: Uuid,
) -> Result<bool> {
    Ok(matches!(
        observation.evidence_procedure.as_str(),
        INSTALLED_SAVED_DRAFT | REOPENED_READER_DRAFT
    ) && root.next_sequence == 0
        && projection
            .head(Namespace::Conversation, root.id)
            .is_some_and(|(head, _)| head.actor_id == actor)
        && !projection
            .inspect(root.id)?
            .iter()
            .any(|record| matches!(record, Record::Turn(_))))
}

pub(super) fn matches_latest_native_answer(
    projection: &SelectedDomainProjection,
    root: &Root,
    observation: &SourceObservation,
    actor: Uuid,
) -> Result<bool> {
    let records = projection.inspect(root.id)?;
    let prior = records.iter().rev().find_map(|record| match record {
        Record::Turn(turn) => Some(turn),
        _ => None,
    });
    Ok(prior.is_some_and(|turn| {
        turn.conversation == root.id
            && turn.sequence.checked_add(1) == Some(root.next_sequence)
            && turn.role == Role::Assistant
            && turn.mode == Mode::Reader
            && turn.outcome == Outcome::Completed
            && turn.completion.as_ref().is_some_and(|completed| {
                let saved = &completed.observation;
                completed.procedure == saved.evidence_procedure
                    && turn.text.as_deref() == Some(completed.exact_text.as_str())
                    && if matches!(
                        observation.evidence_procedure.as_str(),
                        INSTALLED_SAVED_DRAFT | REOPENED_READER_DRAFT
                    ) {
                        matches!(
                            saved.evidence_procedure.as_str(),
                            settlement::INSTALLED_FIRST_READER_READBACK
                                | settlement::INSTALLED_FIRST_COMPOSER_READBACK
                                | settlement::INSTALLED_REUSED_READBACK
                        ) && saved.document == observation.document
                            && saved.page == observation.page
                            && (saved.session == observation.session
                                || observation.evidence_procedure == REOPENED_READER_DRAFT)
                            && saved.capability_revision == observation.capability_revision
                            && saved.content_revision == observation.content_revision
                    } else {
                        saved == observation
                    }
            })
            && projection
                .head(Namespace::Conversation, turn.id)
                .is_some_and(|(head, _)| head.actor_id == actor)
    }))
}

pub(super) fn reviewed_draft(
    p: &SelectedDomainProjection,
    turn: &Turn,
    document: Uuid,
) -> Result<Option<ReviewedDraft>> {
    let [source_id] = turn.sources.as_slice() else {
        return Ok(None);
    };
    let source = p.current_reference(Namespace::Source, *source_id)?;
    let (owner, source_document, about, notebook) = match p.exact_reference(&source)? {
        Record::NormalizedText(s) => (s.conversation, s.document.document, None, false),
        Record::RegionSource(s) => (
            s.conversation,
            s.normalized.document.document,
            Some(s.about.clone()),
            false,
        ),
        Record::ArchivedNormalizedSource(s) => (s.conversation, s.document, None, true),
        _ => return Ok(None),
    };
    if owner != turn.conversation || source_document != document {
        return Ok(None);
    }
    let composer = crate::writer::stage(turn.exchange, "composer-user");
    let preparation = selected_writer::typed_preparation_operation(turn.exchange);
    let author = match p.head(Namespace::Conversation, Ledger::receipt_id(preparation)) {
        Some((_, Some(Record::Receipt(receipt))))
            if receipt.acknowledgment.operation == preparation
                && receipt.acknowledgment.conversation == owner
                && receipt.acknowledgment.records.contains(&composer) =>
        {
            composer
        }
        _ => crate::writer::stage(turn.exchange, "user"),
    };
    let request = match p.head(Namespace::Conversation, author) {
        Some((_, Some(Record::Turn(user))))
            if user.conversation == owner
                && user.exchange == turn.exchange
                && user.role == Role::User
                && user.mode == Mode::Writer
                && user.outcome == Outcome::Interpreted
                && user.sequence < turn.sequence
                && user.sources.contains(source_id) =>
        {
            user.text.clone()
        }
        _ => None,
    };
    Ok(Some(ReviewedDraft {
        turn: p.current_reference(Namespace::Conversation, turn.id)?,
        source,
        written: turn.clone(),
        request,
        about,
        notebook,
    }))
}

/// Prepare the saved draft against its current selected archive and plan.
/// Its archive is the only media read, charged to the caller's existing phase.
pub(crate) fn reviewed_archived_note(
    p: &SelectedDomainProjection,
    snapshot: &mut SelectedSnapshot,
    reads: &mut SelectedReadBudget,
    draft: &Turn,
    source: &ArchivedNormalizedSource,
    effect: Uuid,
    notebook_correlation: Option<Uuid>,
) -> Result<(crate::note_export::PreparedNote, IntentRecordRef)> {
    let plan_ref = p.current_reference(
        Namespace::Conversation,
        notebook::NotebookPlan::identity(draft.exchange),
    )?;
    let Record::NotebookPlan(plan) = p.exact_reference(&plan_ref)? else {
        bail!("saved notebook plan absent");
    };
    if notebook_correlation.is_some() {
        ensure!(
            plan.source_revision
                == p.current_reference(Namespace::Source, source.id)?
                    .object
                    .sha256,
            "selected notebook plan references another archive revision"
        );
    }
    ensure!(
        snapshot.token.scope().key_sha256 == crate::memory::catalog::document_key(source.document)?
            && matches!(p.head(Namespace::Conversation, draft.id), Some((_, Some(Record::Turn(saved)))) if saved == draft)
            && matches!(p.head(Namespace::Source, source.id), Some((_, Some(Record::ArchivedNormalizedSource(saved)))) if saved.as_ref() == source),
        "saved notebook draft or archive changed"
    );
    writer_flow::validate_archived_draft(draft, source, plan)?;
    let reference = ObjectRef {
        sha256: source.media.sha256.clone(),
        bytes: source.media.bytes,
    };
    let bytes = notebook::selected::read_selected_media(snapshot, &reference, reads)?;
    plan.validate_source(source, &source.validate_bytes(&bytes)?)?;
    let correlation = notebook_correlation.unwrap_or_else(|| match source.selection {
        TextScope::SuppliedNotebook => crate::writer::stage(source.document, "whole-notebook-note"),
        TextScope::Page { .. } => crate::writer::stage(source.id, "reviewed-draft-note"),
    });
    let note = writer_flow::archived_note_from_draft(draft, source, plan, correlation, effect)?;
    Ok((note, plan_ref))
}
