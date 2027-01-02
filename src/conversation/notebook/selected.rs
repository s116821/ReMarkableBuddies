//! Local selected notebook transitions. Only freshly observed commits carry a cursor.
use super::{
    persistence::{encoded_revision, finished_stage, prepared_stage},
    *,
};
use crate::conversation::{
    pending, DocumentOwnership, IntentRecordRef, IntentSelectionEvidence, SelectedAdmission,
    SelectedDomainProjection,
};
use crate::storage::selection::{
    SelectedReadBudget, SelectedSnapshot, SelectionPublication, SelectionToken,
};

#[derive(Clone, Copy)]
pub(crate) enum NotebookHead<'a> {
    Command {
        expected: &'a IntentSelectionEvidence,
        raw_head_sha256: &'a str,
        root: &'a IntentRecordRef,
    },
    #[cfg(all(target_os = "linux", feature = "installed-resident-output"))]
    Opened(&'a crate::conversation::SelectedBindingCandidate),
    #[cfg(all(target_os = "linux", feature = "installed-resident-output"))]
    Submitted {
        binding: &'a crate::conversation::SelectedBindingCandidate,
        submitted: &'a crate::conversation::selected_reviewed_save::SelectedSubmittedReader,
        claimed: &'a SelectionToken,
        context: &'a crate::conversation::selected_reviewed_save::SelectedReaderRequest,
    },
}

pub(crate) struct NotebookSelection<'a> {
    pub head: NotebookHead<'a>,
    pub prior: Option<(IntentRecordRef, IntentRecordRef)>,
}

pub(crate) struct NotebookStart {
    pub plan: NotebookPlan,
    pub archive: ArchivedNormalizedSource,
    pub canonical: Vec<u8>,
}

/// The original phase allowance and a pure late cancellation/time check.
/// Consuming a cursor never creates a replacement budget or renews its deadline.
pub(crate) struct NotebookPublication<'a> {
    pub reads: &'a mut SelectedReadBudget,
    pub check: &'a mut dyn FnMut() -> Result<()>,
    pub unobserved: &'a mut bool,
}

impl NotebookPublication<'_> {
    fn commit(
        &mut self,
        store: &Store,
        expected: &SelectionToken,
        operation: Uuid,
        records: Vec<Envelope>,
        media: BTreeMap<String, Vec<u8>>,
    ) -> Result<SelectionPublication> {
        *self.unobserved = true;
        let publication = store.commit_selected_guarded(
            expected,
            operation,
            records,
            media,
            self.reads,
            &[],
            self.check,
        )?;
        *self.unobserved = publication.replayed;
        Ok(publication)
    }
}

pub(crate) struct SelectedNotebookCursor {
    token: SelectionToken,
    root: Envelope,
    plan: NotebookPlan,
    plan_revision: String,
    results: Vec<Envelope>,
}

pub(crate) struct SelectedNotebookStage {
    cursor: SelectedNotebookCursor,
    envelope: Envelope,
}

/// Exact result of a fresh final publication. The command reports only its id.
#[cfg_attr(
    not(all(target_os = "linux", feature = "installed-resident-output")),
    allow(dead_code)
)]
pub(crate) struct AcquiredDraft {
    pub token: SelectionToken,
    pub root: IntentRecordRef,
    pub turn: IntentRecordRef,
    pub written: Turn,
}

/// Notebook failures end at a stage. There is no generated turn to pin.
#[cfg_attr(
    not(all(target_os = "linux", feature = "installed-resident-output")),
    allow(dead_code)
)]
pub(crate) struct FailedStage {
    pub token: SelectionToken,
    pub root: Uuid,
    pub revision: Uuid,
}

pub(crate) fn initial_snapshot(
    admission: &SelectedAdmission,
    store: &Store,
    selection: &NotebookSelection<'_>,
    reads: &mut SelectedReadBudget,
) -> Result<(SelectedSnapshot, SelectedDomainProjection, IntentRecordRef)> {
    ensure!(
        !store.ordinary_reader_family()?,
        "selected notebook requires format 5"
    );
    let read = store
        .selected_snapshot_with_budget(admission.scope(), MAX_ITEMS, reads)?
        .context("notebook selected scope absent")?;
    let projection = SelectedDomainProjection::from_snapshot(&read.snapshot)?;
    let root = match selection.head {
        NotebookHead::Command {
            expected,
            raw_head_sha256,
            root,
        } => {
            ensure!(
                IntentSelectionEvidence::from_token(&read.snapshot.token) == *expected
                    && read
                        .accepted_history
                        .first()
                        .is_some_and(|head| head.sha256 == raw_head_sha256),
                "notebook selected admission changed"
            );
            ensure!(
                projection.current_reference(Namespace::Conversation, root.record_id)? == *root,
                "notebook selected root changed"
            );
            root.clone()
        }
        #[cfg(all(target_os = "linux", feature = "installed-resident-output"))]
        NotebookHead::Opened(binding) => {
            let receipt = binding.receipt();
            let root =
                projection.current_reference(Namespace::Conversation, receipt.conversation)?;
            let page = Ledger::binding_id(receipt.observed_document, receipt.observed_page);
            ensure!(
                &read.snapshot.token == binding.selection()
                    && root.revision_id == binding.root_revision()
                    && projection
                        .current_reference(Namespace::Conversation, page)?
                        .revision_id
                        == binding.binding_revision(),
                "opened notebook selection or binding changed"
            );
            root
        }
        #[cfg(all(target_os = "linux", feature = "installed-resident-output"))]
        NotebookHead::Submitted {
            binding,
            submitted,
            claimed,
            context,
        } => {
            ensure!(
                &read.snapshot.token == claimed && context.context.request() == submitted.user(),
                "submitted notebook question or selected claim changed"
            );
            submitted.typed_editor_root(store, &read.snapshot, &projection, binding)?;
            let operation = selected_writer::typed_preparation_operation(submitted.user().exchange);
            ensure!(
                projection
                    .head(Namespace::Conversation, Ledger::receipt_id(operation))
                    .is_none()
                    && !read
                        .accepted_history
                        .iter()
                        .any(|head| head.transaction.operation == operation),
                "typed notebook refinement already prepared"
            );
            let draft = submitted
                .draft()
                .filter(|draft| draft.notebook)
                .context("submitted notebook draft absent")?;
            let Record::ArchivedNormalizedSource(archive) =
                projection.exact_reference(&draft.source)?
            else {
                bail!("submitted notebook archive absent");
            };
            let Some((_, Some(Record::NotebookPlan(plan)))) = projection.head(
                Namespace::Conversation,
                NotebookPlan::identity(draft.written.exchange),
            ) else {
                bail!("submitted notebook plan absent");
            };
            ensure!(
                selection.prior.as_ref().is_some_and(|(source, prior)| {
                    source == &draft.source && prior == &draft.turn
                }) && matches!(projection.exact_reference(&draft.turn)?, Record::Turn(turn) if turn == &draft.written)
                    && archive.selection == TextScope::SuppliedNotebook
                    && archive.document == binding.receipt().observed_document
                    && plan.source_revision == draft.source.object.sha256,
                "submitted notebook draft or archive changed"
            );
            crate::conversation::writer_flow::validate_archived_draft(
                &draft.written,
                archive,
                plan,
            )?;
            submitted.root().clone()
        }
    };
    ensure!(
        matches!(projection.exact_reference(&root)?, Record::Root(_)),
        "notebook selected root changed"
    );
    Ok((read.snapshot, projection, root))
}

pub(crate) fn context_and_images(
    snapshot: &mut SelectedSnapshot,
    projection: &SelectedDomainProjection,
    conversation: Uuid,
    range: Option<TurnRange>,
    reads: &mut SelectedReadBudget,
) -> Result<(
    crate::conversation::ContextView,
    crate::conversation::receiving::images::Images,
)> {
    let context = Ledger::context_from_records(
        projection.inspect(conversation)?,
        range,
        &ContextBudget {
            max_text_bytes: 16 * 1024,
            max_turns: 256,
            provider_token_limit: Some(16 * 1024),
        },
        |turns| {
            Ok(turns
                .iter()
                .map(|turn| turn.text.as_ref().map_or(0, String::len))
                .sum())
        },
        |media| {
            snapshot
                .transaction
                .selected
                .media
                .iter()
                .any(|object| object.sha256 == media.sha256 && object.bytes == media.bytes)
        },
    )?;
    let images = crate::conversation::receiving::images::resolve_with(&context, |reference| {
        read_selected_media(snapshot, reference, reads)
    })?;
    Ok((context, images))
}

pub(crate) fn read_selected_media(
    snapshot: &mut SelectedSnapshot,
    reference: &ObjectRef,
    reads: &mut SelectedReadBudget,
) -> Result<Vec<u8>> {
    ensure!(
        snapshot.transaction.selected.media.contains(reference),
        "notebook selected media omitted or missing"
    );
    let source = snapshot
        .media
        .get_mut(&reference.sha256)
        .context("notebook selected media handle absent")?;
    reads.charge(0, 1, 0, reference.bytes)?;
    let bytes = source.chunk(0, reference.bytes.try_into()?)?;
    ensure!(
        digest(&bytes) == reference.sha256,
        "notebook selected media integrity mismatch"
    );
    Ok(bytes)
}

impl SelectedNotebookCursor {
    pub(crate) fn begin(
        admission: &SelectedAdmission,
        store: &Store,
        selection: &NotebookSelection<'_>,
        start: NotebookStart,
        mut publication: NotebookPublication<'_>,
    ) -> Result<Option<Self>> {
        let NotebookStart {
            mut plan,
            archive,
            canonical,
        } = start;
        let (snapshot, projection, current) =
            initial_snapshot(admission, store, selection, publication.reads)?;
        let source = archive.validate_bytes(&canonical)?;
        plan.validate_source(&archive, &source)?;
        let mut media = BTreeMap::new();
        ensure!(
            plan.conversation == current.record_id
                && crate::memory::catalog::document_key(archive.document)?
                    == admission.scope().key_sha256,
            "selected notebook document ownership mismatch"
        );
        let ownership = projection.document_ownership()?;
        ensure!(
            matches!(
                ownership.get(&plan.conversation),
                Some(DocumentOwnership::DeferredMissing)
            ) || ownership.get(&plan.conversation)
                == Some(&DocumentOwnership::Document(archive.document)),
            "notebook conversation has another document owner"
        );
        let (_, Some(Record::Root(root))) = projection
            .head(Namespace::Conversation, plan.conversation)
            .context("selected notebook root absent")?
        else {
            bail!("invalid selected notebook root");
        };
        let ledger = Ledger::new(admission.writer_store().clone());
        let user_id = crate::writer::stage(plan.operation, "user");
        let mut records = Vec::new();
        plan.source_revision = match (&selection.prior, &plan.prior) {
            (None, None) => {
                ensure!(
                    archive.turn == user_id,
                    "selected notebook archive origin changed"
                );
                let envelope = ledger.envelope(
                    Namespace::Source,
                    archive.id,
                    ExpectedHeads::default(),
                    Record::ArchivedNormalizedSource(Box::new(archive.clone())),
                    vec![archive.media.clone()],
                )?;
                let revision = encoded_revision(&envelope)?;
                records.push(envelope);
                media.insert(archive.media.sha256.clone(), canonical);
                revision
            }
            (Some((source, draft)), Some((id, revision, text))) => {
                ensure!(
                    source.namespace == Namespace::Source
                        && draft.namespace == Namespace::Conversation
                        && source.record_id == archive.id
                        && draft.record_id == *id
                        && draft.object.sha256 == *revision
                        && projection.current_reference(source.namespace, source.record_id)?
                            == *source
                        && projection.current_reference(draft.namespace, draft.record_id)?
                            == *draft
                        && matches!(projection.exact_reference(source)?, Record::ArchivedNormalizedSource(value) if **value == archive)
                        && matches!(projection.exact_reference(draft)?, Record::Turn(value)
                            if value.conversation == plan.conversation
                                && value.mode == Mode::Writer && value.role == Role::Assistant
                                && value.outcome == Outcome::Generated
                                && value.sources == [archive.id]
                                && value.text.as_ref().is_some_and(|body| digest(body.as_bytes()) == *text)),
                    "selected notebook refinement lineage changed"
                );
                source.object.sha256.clone()
            }
            _ => bail!("selected notebook refinement input mismatch"),
        };
        let plan_envelope = ledger.envelope(
            Namespace::Conversation,
            plan.id,
            ExpectedHeads::default(),
            Record::NotebookPlan(Box::new(plan.clone())),
            vec![],
        )?;
        let plan_revision = encoded_revision(&plan_envelope)?;
        records.push(plan_envelope);
        let (root, operation) = match selection.head {
            #[cfg(all(target_os = "linux", feature = "installed-resident-output"))]
            NotebookHead::Submitted { submitted, .. } => {
                let operation = selected_writer::typed_preparation_operation(plan.operation);
                let (prepared, fingerprint) = prepare_submitted(
                    &ledger,
                    submitted,
                    &snapshot.token,
                    root,
                    &plan,
                    &mut records,
                )?;
                selected_writer::add_receipt(
                    &mut records,
                    operation,
                    store.actor_id,
                    &fingerprint,
                    root.id,
                    root.binding,
                )?;
                (prepared, operation)
            }
            _ => {
                let (root, user) = append_turn(
                    &ledger,
                    current.revision_id,
                    root.clone(),
                    &plan,
                    Role::User,
                    user_id,
                    plan.request.clone(),
                )?;
                records.extend([root.clone(), user]);
                (root, plan.operation)
            }
        };
        let publication = publication.commit(store, &snapshot.token, operation, records, media)?;
        Ok((!publication.replayed).then_some(Self {
            token: publication.token,
            root,
            plan,
            plan_revision,
            results: Vec::new(),
        }))
    }

    pub(crate) fn prepare(
        mut self,
        admission: &SelectedAdmission,
        store: &Store,
        kind: NotebookStageKind,
        ordinal: usize,
        input_digest: String,
        mut publication: NotebookPublication<'_>,
    ) -> Result<Option<SelectedNotebookStage>> {
        let stage = prepared_stage(
            &self.plan,
            &self.plan_revision,
            &self.results,
            kind,
            ordinal,
            input_digest,
        )?;
        let operation = stage.transition(false);
        let ledger = Ledger::new(admission.writer_store().clone());
        let envelope = ledger.envelope(
            Namespace::Conversation,
            stage.id,
            ExpectedHeads::default(),
            Record::NotebookStage(Box::new(stage)),
            vec![],
        )?;
        let publication = publication.commit(
            store,
            &self.token,
            operation,
            vec![envelope.clone()],
            BTreeMap::new(),
        )?;
        self.token = publication.token;
        Ok((!publication.replayed).then_some(SelectedNotebookStage {
            cursor: self,
            envelope,
        }))
    }

    pub(crate) fn map_outputs(&self) -> Result<Vec<crate::writer::notebook::NotebookMapOutput>> {
        super::persistence::map_outputs(&self.plan, &self.results)
    }

    pub(crate) fn token(&self) -> &SelectionToken {
        &self.token
    }

    pub(crate) fn into_failed_stage(self) -> Result<FailedStage> {
        Ok(FailedStage {
            token: self.token,
            root: self.root.revision_id,
            revision: self
                .results
                .last()
                .context("missing failed notebook stage")?
                .revision_id,
        })
    }

    pub(crate) fn finalize(
        self,
        admission: &SelectedAdmission,
        store: &Store,
        mut publication: NotebookPublication<'_>,
    ) -> Result<Option<AcquiredDraft>> {
        let reducer = self
            .results
            .last()
            .context("selected notebook reducer absent")?;
        let Record::NotebookStage(reducer) = Ledger::decode(reducer)? else {
            bail!("selected notebook reducer absent");
        };
        ensure!(
            self.results.len() == self.plan.chunks.len() + 1
                && reducer.kind == NotebookStageKind::Reduce
                && reducer.outcome == Some(NotebookStageOutcome::Generated),
            "selected notebook plan incomplete"
        );
        let text = reducer
            .output
            .context("selected notebook final text absent")?;
        crate::writer::parse_draft(&text)?;
        let Record::Root(root) = Ledger::decode(&self.root)? else {
            bail!("selected notebook root absent");
        };
        let ledger = Ledger::new(admission.writer_store().clone());
        let id = crate::writer::stage(self.plan.operation, "draft");
        let (root, draft) = append_turn(
            &ledger,
            self.root.revision_id,
            root,
            &self.plan,
            Role::Assistant,
            id,
            text,
        )?;
        let operation = NotebookPlan::finalization(self.plan.id);
        let root_ref = pending::pin(&root)?;
        let turn_ref = pending::pin(&draft)?;
        let Record::Turn(written) = Ledger::decode(&draft)? else {
            bail!("selected notebook draft absent");
        };
        let publication = publication.commit(
            store,
            &self.token,
            operation,
            vec![root, draft],
            BTreeMap::new(),
        )?;
        Ok((!publication.replayed).then_some(AcquiredDraft {
            token: publication.token,
            root: root_ref,
            turn: turn_ref,
            written,
        }))
    }
}

impl SelectedNotebookStage {
    pub(crate) fn token(&self) -> &SelectionToken {
        self.cursor.token()
    }

    pub(crate) fn finish(
        self,
        admission: &SelectedAdmission,
        store: &Store,
        result: NotebookResult,
        mut publication: NotebookPublication<'_>,
    ) -> Result<Option<(SelectedNotebookCursor, bool)>> {
        let Self {
            mut cursor,
            envelope: prepared,
        } = self;
        let stage = finished_stage(&prepared, result)?;
        let operation = stage.transition(true);
        let generated = stage.outcome == Some(NotebookStageOutcome::Generated);
        let ledger = Ledger::new(admission.writer_store().clone());
        let envelope = ledger.envelope(
            Namespace::Conversation,
            stage.id,
            ExpectedHeads(BTreeSet::from([prepared.revision_id])),
            Record::NotebookStage(stage),
            vec![],
        )?;
        let publication = publication.commit(
            store,
            &cursor.token,
            operation,
            vec![envelope.clone()],
            BTreeMap::new(),
        )?;
        cursor.token = publication.token;
        cursor.results.push(envelope);
        Ok((!publication.replayed).then_some((cursor, generated)))
    }
}

/// The editor has already appended the message and claimed its scene. Change
/// the mode of that same input in place, without consuming another sequence.
#[cfg(all(target_os = "linux", feature = "installed-resident-output"))]
fn prepare_submitted(
    ledger: &Ledger,
    submitted: &crate::conversation::selected_reviewed_save::SelectedSubmittedReader,
    claimed: &SelectionToken,
    root: &Root,
    plan: &NotebookPlan,
    records: &mut Vec<Envelope>,
) -> Result<(Envelope, String)> {
    let mut user = submitted.user().clone();
    SubmittedUser::require_reader(&user)?;
    let draft = submitted
        .draft()
        .context("submitted notebook draft absent")?;
    ensure!(
        user.exchange == plan.operation
            && user.id == crate::writer::stage(plan.operation, "composer-user")
            && user.text.as_deref() == Some(plan.request.as_str()),
        "notebook revision differs from submitted question"
    );
    user.mode = Mode::Writer;
    user.sources = vec![plan.archive_id];
    user.correction_of = Some(draft.turn.record_id);
    Ledger::validate_turn(&user)?;
    let root = ledger.envelope(
        Namespace::Conversation,
        root.id,
        ExpectedHeads(BTreeSet::from([submitted.root().revision_id])),
        Record::Root(root.clone()),
        vec![],
    )?;
    records.insert(0, root.clone());
    records.push(ledger.envelope(
        Namespace::Conversation,
        user.id,
        ExpectedHeads(BTreeSet::from([submitted.user_ref().revision_id])),
        Record::Turn(user),
        vec![],
    )?);
    let fingerprint = Ledger::fingerprint(&(
        "selected-typed-notebook-prepare-v1",
        IntentSelectionEvidence::from_token(claimed),
        submitted.root(),
        submitted.user_ref(),
        submitted.binding(),
        &draft.source,
        &draft.turn,
        plan,
    ))?;
    Ok((root, fingerprint))
}

fn append_turn(
    ledger: &Ledger,
    root_revision: Uuid,
    mut root: Root,
    plan: &NotebookPlan,
    role: Role,
    id: Uuid,
    text: String,
) -> Result<(Envelope, Envelope)> {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)?
        .as_millis()
        .try_into()?;
    let user = role == Role::User;
    let turn = Turn {
        id,
        conversation: root.id,
        exchange: plan.operation,
        sequence: root.next_sequence,
        role,
        mode: Mode::Writer,
        outcome: if user {
            Outcome::Interpreted
        } else {
            Outcome::Generated
        },
        text: Some(text),
        sources: vec![plan.archive_id],
        correction_of: if user {
            plan.prior.as_ref().map(|prior| prior.0)
        } else {
            None
        },
        created_ms: now,
        updated_ms: now,
        completion: None,
    };
    Ledger::validate_turn(&turn)?;
    root.next_sequence = root
        .next_sequence
        .checked_add(1)
        .context("notebook chronology exhausted")?;
    root.updated_ms = now;
    let root = ledger.envelope(
        Namespace::Conversation,
        root.id,
        ExpectedHeads(BTreeSet::from([root_revision])),
        Record::Root(root),
        vec![],
    )?;
    let turn = ledger.envelope(
        Namespace::Conversation,
        id,
        ExpectedHeads::default(),
        Record::Turn(turn),
        vec![],
    )?;
    Ok((root, turn))
}

#[cfg(test)]
pub(crate) fn fixture_resident(
    document: Uuid,
    conversation: Uuid,
    turn: Uuid,
    evidence: Uuid,
) -> Result<crate::conversation::resident_capture::PreparedResidentCapture> {
    crate::conversation::resident_capture::tests::capture_with_pixels(
        document,
        image::RgbaImage::from_fn(12, 20, |x, y| {
            image::Rgba([x as u8 * 10, y as u8 * 10, 41, 255])
        }),
    )
    .prepare_history(conversation, turn, evidence)
}
