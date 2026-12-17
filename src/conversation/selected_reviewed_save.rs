//! Commit typed Reader questions and reviewed Writer commands to the selected document.
use super::*;
use crate::storage::{
    selection::{SelectedReadBudget, SelectedSnapshot, SelectionToken},
    sync::selected::{NotebookPhase, ReaderPhase, ReaderPreferences},
};

pub(crate) struct ReviewedDraft {
    pub(crate) turn: IntentRecordRef,
    pub(crate) source: IntentRecordRef,
    pub(crate) written: Turn,
    pub(crate) request: Option<String>,
    pub(crate) about: Option<String>,
}

/// Only a fresh append can issue either proof. A Reader turn cannot authorize export.
pub(crate) type SelectedReviewedSave = SelectedSubmission<true>;
pub(crate) type SelectedSubmittedReader = SelectedSubmission<false>;

pub(crate) struct SelectedSubmission<const SAVE: bool> {
    token: SelectionToken,
    prior_root: IntentRecordRef,
    root: IntentRecordRef,
    binding: IntentRecordRef,
    user: Turn,
    user_ref: IntentRecordRef,
    visit: SourceObservation,
    draft: Option<ReviewedDraft>,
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
}

impl SelectedSubmission<true> {
    pub(crate) fn draft(&self) -> Option<&ReviewedDraft> {
        self.draft.as_ref()
    }
}

impl SelectedSubmission<false> {
    /// A data view only. The model and output paths still own their effect checks.
    pub(crate) fn context(
        &self,
        reader: &SelectedAdmission,
        policy: &ReaderPreferences,
        binding: &SelectedBindingCandidate,
    ) -> Result<receiving::FrozenRequestContext> {
        let [catalog, preference] = policy.gates();
        let mut reads = policy.reads(ReaderPhase::Submission)?;
        let (records, media) = SelectedAdmission::with_gates(
            &[reader, catalog, preference],
            |store| {
                let snapshot =
                    policy.verify_snapshot_locked(store, reader, &self.token, &mut reads)?;
                let projection = SelectedDomainProjection::from_snapshot(&snapshot)?;
                let receipt = binding.receipt();
                let page = Ledger::binding_id(receipt.observed_document, receipt.observed_page);
                ensure!(
                    receipt.conversation == self.user.conversation
                        && binding.root_revision() == self.prior_root.revision_id
                        && binding.binding_revision() == self.binding.revision_id
                        && projection.current_reference(Namespace::Conversation, page)?
                            == self.binding
                        && projection
                            .current_reference(Namespace::Conversation, self.user.conversation)?
                            == self.root
                        && projection.current_reference(Namespace::Conversation, self.user.id)?
                            == self.user_ref
                        && matches!(projection.exact_reference(&self.user_ref)?, Record::Turn(turn) if *turn == self.user),
                    "Selected Reader submission or conversation changed"
                );
                Ok((
                    projection.inspect(receipt.conversation)?,
                    snapshot.transaction.selected.media,
                ))
            },
        )?;
        drop(reads);
        Ledger::selected_stock_context(
            &self.user,
            receiving::RequestSource::NoDocument,
            binding.receipt(),
            records,
            &media,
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
    commit(reader, policy, binding, observation, user, text)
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
    commit(reader, policy, binding, observation, user, text)
}

fn commit<const SAVE: bool>(
    reader: &SelectedAdmission,
    policy: &ReaderPreferences,
    binding: &SelectedBindingCandidate,
    observation: &SourceObservation,
    mut user: Turn,
    text: &str,
) -> Result<SelectedSubmission<SAVE>> {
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
    ensure!(
        receipt.conversation == conversation
            && receipt.evidence_origin == STOCK_READER_ORIGIN
            && receipt.observed_document == observation.document
            && receipt.observed_page == observation.page
            && observation.capability_revision == STOCK_READER_ORIGIN
            && observation.evidence_procedure == STOCK_READER_ORIGIN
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
        let receipt_id = Ledger::receipt_id(operation);
        ensure!(
            p.head(Namespace::Conversation, user.id).is_none()
                && p.head(Namespace::Conversation, receipt_id).is_none()
                && store
                    .selected_receipt_with_budget(reader.scope(), operation, reads)?
                    .is_none(),
            "selected Submit was already retained"
        );
        let draft = if SAVE {
            let records = p.inspect(conversation)?;
            crate::writer::latest_draft(&records, Some(root.next_sequence))
                .map(|turn| reviewed_draft(&p, turn, observation.document))
                .transpose()?
                .flatten()
        } else {
            None
        };
        let fingerprint = Ledger::fingerprint(&(
            if SAVE {
                "selected-typed-save-v1"
            } else {
                "selected-typed-reader-v1"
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
            &mut || policy.require_result_time(),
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

fn reviewed_draft(
    p: &SelectedDomainProjection,
    turn: &Turn,
    document: Uuid,
) -> Result<Option<ReviewedDraft>> {
    let [source_id] = turn.sources.as_slice() else {
        return Ok(None);
    };
    let source = p.current_reference(Namespace::Source, *source_id)?;
    let (owner, source_document, about) = match p.exact_reference(&source)? {
        Record::NormalizedText(s) => (s.conversation, s.document.document, None),
        Record::RegionSource(s) => (
            s.conversation,
            s.normalized.document.document,
            Some(s.about.clone()),
        ),
        Record::ArchivedNormalizedSource(s) => (s.conversation, s.document, None),
        _ => return Ok(None),
    };
    if owner != turn.conversation || source_document != document {
        return Ok(None);
    }
    let request = match p.head(
        Namespace::Conversation,
        crate::writer::stage(turn.exchange, "user"),
    ) {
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
) -> Result<(crate::note_export::PreparedNote, IntentRecordRef)> {
    let plan_ref = p.current_reference(
        Namespace::Conversation,
        notebook::NotebookPlan::identity(draft.exchange),
    )?;
    let Record::NotebookPlan(plan) = p.exact_reference(&plan_ref)? else {
        bail!("saved notebook plan absent");
    };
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
    let correlation = match source.selection {
        TextScope::SuppliedNotebook => crate::writer::stage(source.document, "whole-notebook-note"),
        TextScope::Page { .. } => crate::writer::stage(source.id, "reviewed-draft-note"),
    };
    let note = writer_flow::archived_note_from_draft(draft, source, plan, correlation, effect)?;
    Ok((note, plan_ref))
}
