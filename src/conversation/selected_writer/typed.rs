//! Route the installed editor's already retained question to the selected Writer.
use super::*;
use crate::{
    conversation::selected_reviewed_save::{
        selected_target_use, target_pin, SelectedSubmittedReader,
    },
    retrieval::NormalizedDocument,
    storage::sync::selected::{ReaderPhase, ReaderPreferences},
    writer::{
        selected::{normalization_preparations, normalization_prerequisites},
        Request,
    },
};

struct TypedWriterCommit<'a> {
    token: &'a SelectionToken,
    root: &'a Root,
    root_ref: &'a IntentRecordRef,
    binding: &'a IntentRecordRef,
    user: &'a Turn,
    user_ref: &'a IntentRecordRef,
}

struct TypedWriterSource {
    source: IntentRecordRef,
    refined_draft: Option<IntentRecordRef>,
    records: Vec<Envelope>,
    media: BTreeMap<String, Vec<u8>>,
}

impl TypedWriterCommit<'_> {
    #[allow(clippy::too_many_arguments)]
    fn publish_locked(
        self,
        reader: &SelectedAdmission,
        store: &Store,
        input: TypedWriterSource,
        evidence: impl Serialize,
        reads: &mut SelectedReadBudget,
        progress: &mut dyn FnMut() -> Result<()>,
    ) -> Result<SelectedWriterPreparation> {
        let TypedWriterSource {
            source,
            refined_draft,
            records: source_records,
            media,
        } = input;
        let operation = typed_preparation_operation(self.user.exchange);
        let mut records = vec![record(
            operation,
            store.actor_id,
            BTreeSet::from([self.root_ref.revision_id]),
            Record::Root(self.root.clone()),
        )?];
        records.extend(source_records);
        let mut user = self.user.clone();
        user.mode = Mode::Writer;
        user.sources = vec![source.record_id];
        user.correction_of = refined_draft.as_ref().map(|draft| draft.record_id);
        Ledger::validate_turn(&user)?;
        let user = record(
            operation,
            store.actor_id,
            BTreeSet::from([self.user_ref.revision_id]),
            Record::Turn(user),
        )?;
        let prepared_user = pending::pin(&user)?;
        let prepared_root = pending::pin(&records[0])?;
        records.push(user);
        let fingerprint = Ledger::fingerprint(&(
            "selected-typed-writer-prepare-v1",
            IntentSelectionEvidence::from_token(self.token),
            self.root_ref,
            self.user_ref,
            self.binding,
            &source,
            &refined_draft,
            evidence,
        ))?;
        add_receipt(
            &mut records,
            operation,
            store.actor_id,
            &fingerprint,
            self.root.id,
            self.root.binding,
        )?;
        let publication = store.commit_selected_guarded(
            self.token,
            operation,
            records,
            media,
            reads,
            &[],
            progress,
        )?;
        ensure!(
            !publication.replayed,
            "Historical typed Writer preparation cannot submit"
        );
        let prepared = SelectedWriterPrepared {
            accepted: publication.token,
            root: prepared_root,
            user: prepared_user,
            source,
            refined_draft,
            preparation_fingerprint: fingerprint,
        };
        reader.writer_input_with_reads_locked(store, &prepared, Some(reads))?;
        let model = SelectedWriterModelPermit {
            owner: reader.clone(),
            fingerprint: prepared_identity(&prepared)?,
        };
        Ok(SelectedWriterPreparation::Fresh {
            prepared: Box::new(prepared),
            model,
        })
    }
}

impl SelectedSubmittedReader {
    fn conversation_source(
        &self,
        projection: &SelectedDomainProjection,
        binding: &BindingReceipt,
        snapshot: &SelectedSnapshot,
        document: &NormalizedDocument,
    ) -> Result<NormalizedTextSource> {
        let records = projection.inspect(self.user().conversation)?;
        let (_, association) =
            Ledger::selected_native_followup_page(&records, self.user(), binding)?;
        let frozen = Ledger::selected_bound_reader_context(
            self.user(),
            association,
            binding,
            records,
            &snapshot.transaction.selected.media,
            self.draft().map(|draft| &draft.written),
        )?;
        ensure!(
            *document
                == crate::writer::conversation_document(self.visit().document, frozen.history())?,
            "Typed Writer source differs from the submitted conversation"
        );
        NormalizedTextSource::new(
            self.user().conversation,
            self.user().id,
            document.clone(),
            TextScope::SuppliedNotebook,
            None,
        )
    }

    pub(crate) fn prepare_typed_writer(
        &self,
        reader: &SelectedAdmission,
        policy: &ReaderPreferences,
        binding: &SelectedBindingCandidate,
        claimed: &SelectionToken,
        request: &Request,
    ) -> Result<SelectedWriterPreparation> {
        ensure!(
            policy.config().admits_writer(false)
                && request.preflight().is_ok()
                && request.conversation() == self.user().conversation
                && request.operation() == self.user().exchange
                && claimed.scope() == self.token().scope(),
            "Typed Writer request or selection differs from the submitted question"
        );
        let _mode = reader
            .reader_mode_lease()?
            .context("Shared Writer mode absent")?;
        let [catalog, preference] = policy.gates();
        let mut reads = policy.reads(ReaderPhase::Result)?;
        SelectedAdmission::with_gates(&[reader, catalog, preference], |store| {
            ensure!(store.unavailable_commits()? == 0, "Writer store incomplete");
            let snapshot = policy.verify_snapshot_locked(store, reader, claimed, &mut reads)?;
            let projection = SelectedDomainProjection::from_snapshot(&snapshot)?;
            let root = self.typed_editor_root(store, &snapshot, &projection, binding)?;
            reader_uncertainty::validate_document_with_reads(
                store,
                &snapshot,
                self.visit().document,
                None,
                Some(&mut reads),
            )?;
            let operation = typed_preparation_operation(self.user().exchange);
            ensure!(
                projection
                    .head(Namespace::Conversation, Ledger::receipt_id(operation))
                    .is_none()
                    && store
                        .selected_receipt_with_budget(reader.scope(), operation, &mut reads)?
                        .is_none(),
                "Typed Writer request already prepared"
            );
            let mut records = Vec::new();
            let (source, refined_draft) = match request {
                Request::Generate {
                    request,
                    document,
                    selection,
                    guidance,
                    ..
                } => {
                    ensure!(
                        self.user().text.as_ref() == Some(request)
                            && *selection == TextScope::SuppliedNotebook
                            && guidance.is_none(),
                        "Typed Writer requires the exact conversation draft request"
                    );
                    let normalized = self.conversation_source(
                        &projection,
                        binding.receipt(),
                        &snapshot,
                        document,
                    )?;
                    ensure!(
                        projection.head(Namespace::Source, normalized.id).is_none(),
                        "Typed Writer source already exists"
                    );
                    let envelope = record(
                        operation,
                        store.actor_id,
                        BTreeSet::new(),
                        Record::NormalizedText(Box::new(normalized)),
                    )?;
                    let source = pending::pin(&envelope)?;
                    records.push(envelope);
                    (source, None)
                }
                Request::Refine { draft, request, .. } => {
                    let pinned = self.draft().context("No retained Writer draft to refine")?;
                    ensure!(
                        self.user().text.as_ref() == Some(request)
                            && pinned.can_refine
                            && *draft == pinned.written.id
                            && matches!(current(&projection, &pinned.turn)?, Record::Turn(t) if t == &pinned.written)
                            && matches!(
                                current(&projection, &pinned.source)?,
                                Record::NormalizedText(_) | Record::RegionSource(_)
                            ),
                        "Typed Writer refinement differs from the retained draft or source"
                    );
                    (pinned.source.clone(), Some(pinned.turn.clone()))
                }
                Request::PrepareExport { .. } => bail!("Typed Writer drafting cannot export"),
            };

            TypedWriterCommit {
                token: claimed,
                root,
                root_ref: self.root(),
                binding: self.binding(),
                user: self.user(),
                user_ref: self.user_ref(),
            }
            .publish_locked(
                reader,
                store,
                TypedWriterSource {
                    source,
                    refined_draft,
                    records,
                    media: BTreeMap::new(),
                },
                request,
                &mut reads,
                &mut || policy.require_result_time(),
            )
        })
    }
}

/// The current receipt-only handoff from the typed scene claim to regional OCR.
pub(crate) struct TypedRegionPreparation {
    owner: SelectedAdmission,
    token: SelectionToken,
    operation: Uuid,
    receipt: IntentRecordRef,
    root: IntentRecordRef,
    binding: IntentRecordRef,
    user: IntentRecordRef,
    target: target::RecordRef,
    derived: Media,
    document: Uuid,
}

impl TypedRegionPreparation {
    pub(crate) fn token(&self) -> &SelectionToken {
        &self.token
    }

    pub(crate) fn operation(&self) -> Uuid {
        self.operation
    }

    pub(crate) fn finish_locked(
        self,
        reader: &SelectedAdmission,
        store: &Store,
        req: &SelectedWriterPrepare,
        masked: &[u8],
        reads: &mut SelectedReadBudget,
        progress: &mut dyn FnMut() -> Result<()>,
    ) -> Result<SelectedWriterPreparation> {
        progress()?;
        ensure!(
            reader.uses_store_ref(store)
                && self.owner.same_store(reader)
                && self.token.scope() == reader.scope(),
            "Typed region preparation belongs to another selection"
        );
        let snapshot = reader.writer_snapshot(store, Some(reads))?;
        ensure!(
            snapshot.token == self.token
                && snapshot.transaction.operation == normalization_preparations(self.operation)[1]
                && snapshot
                    .transaction
                    .selected
                    .records
                    .contains(&self.receipt.object),
            "Typed region normalization selection changed"
        );
        let projection = SelectedDomainProjection::from_snapshot(&snapshot)?;
        let root = root(&projection, &self.root)?;
        let Record::Turn(user) = current(&projection, &self.user)? else {
            bail!("Typed region question disappeared");
        };
        ensure!(
            matches!(current(&projection, &self.binding)?, Record::Binding(_))
                && req.root == self.root
                && req.operation == user.exchange
                && self.operation == typed_preparation_operation(user.exchange)
                && user.text.as_ref() == Some(&req.request),
            "Typed region request or binding changed"
        );
        let SelectedWriterSource::GenerateRegion { regional } = &req.source else {
            bail!("Typed Writer requires a normalized region");
        };
        let region = &regional.region;
        region.validate()?;
        let Record::SourceTarget(target) = current(&projection, &target_pin(&self.target))? else {
            bail!("Typed region target disappeared");
        };
        ensure!(
            regional.fresh_user.is_none()
                && region.conversation == user.conversation
                && region.turn == user.id
                && region.target == self.target
                && region.original == target.source.original
                && region.derived == self.derived
                && region.dimensions == target.source.dimensions
                && region.about == target.candidate.about()?
                && region.normalized.document.document == self.document
                && region.normalized.guidance.is_none()
                && region.installed_region.is_none()
                && region.derived.sha256 == digest(masked)
                && region.derived.bytes == masked.len() as u64
                && projection.head(Namespace::Source, region.id).is_none(),
            "Normalized region differs from the selected typed source"
        );
        let source = record(
            self.operation,
            store.actor_id,
            BTreeSet::new(),
            Record::RegionSource(region.clone()),
        )?;
        let source_ref = pending::pin(&source)?;
        TypedWriterCommit {
            token: &self.token,
            root,
            root_ref: &self.root,
            binding: &self.binding,
            user,
            user_ref: &self.user,
        }
        .publish_locked(
            reader,
            store,
            TypedWriterSource {
                source: source_ref,
                refined_draft: None,
                records: vec![source],
                media: BTreeMap::from([(region.derived.sha256.clone(), masked.to_vec())]),
            },
            (req, &self.receipt),
            reads,
            progress,
        )
    }
}

impl SelectedSubmittedReader {
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn prepare_typed_region_locked(
        &self,
        reader: &SelectedAdmission,
        store: &Store,
        claimed: &SelectionToken,
        binding: &SelectedBindingCandidate,
        image: &RegionalImage,
        reads: &mut SelectedReadBudget,
        progress: &mut dyn FnMut() -> Result<()>,
    ) -> Result<TypedRegionPreparation> {
        progress()?;
        ensure!(
            reader.uses_store_ref(store)
                && reader.scope() == claimed.scope()
                && claimed.scope() == self.token().scope()
                && store.unavailable_commits()? == 0,
            "Typed region requires the current shared Writer store"
        );
        let snapshot = reader.writer_snapshot(store, Some(reads))?;
        ensure!(
            snapshot.token == *claimed,
            "Typed region scene claim changed"
        );
        let projection = SelectedDomainProjection::from_snapshot(&snapshot)?;
        let root = self.typed_editor_root(store, &snapshot, &projection, binding)?;
        let Record::SourceTarget(target) = current(&projection, &target_pin(image.reference()))?
        else {
            bail!("Typed region target absent");
        };
        let used = selected_target_use(&projection, root.id)?
            .context("Typed region target state absent")?;
        let retained = current(&projection, &target_pin(&target.source.record))?;
        let Record::ResidentCapture(capture) = retained else {
            bail!("Typed region requires the original resident capture");
        };
        let (source, _) = Ledger::selected_native_followup_page(
            &projection.inspect(root.id)?,
            self.user(),
            binding.receipt(),
        )?;
        ensure!(
            target.as_ref() == image.target()
                && target.conversation == root.id
                && used.target.as_ref() == Some(image.reference())
                && matches!(
                    target.candidate.understanding,
                    target::Understanding::Interpreted
                )
                && target.candidate.geometry.is_some()
                && source.resident_captures.first() == Some(capture.as_ref())
                && capture.before.document == image.document()
                && image.installed_region().is_none()
                && target.source.validate_record(retained, root.id)? == Some(image.document()),
            "Typed region is no longer the interpreted mark on the bound source"
        );
        let operation = typed_preparation_operation(self.user().exchange);
        let normalization = normalization_preparations(operation)[1];
        let fingerprint = Ledger::fingerprint(&(
            "selected-typed-region-normalization-v1",
            IntentSelectionEvidence::from_token(claimed),
            self.root(),
            self.binding(),
            self.user_ref(),
            image.reference(),
            image.derived(),
        ))?;
        let receipt = record(
            normalization,
            store.actor_id,
            BTreeSet::new(),
            Record::Receipt(Receipt {
                fingerprint,
                acknowledgment: Acknowledgment {
                    operation: normalization,
                    conversation: root.id,
                    records: Vec::new(),
                    applied_root_revision: self.root().revision_id,
                    binding: root.binding,
                },
                admitted_intent: None,
                marked_question: None,
            }),
        )?;
        let receipt_ref = pending::pin(&receipt)?;
        let publication = store.commit_selected_guarded(
            claimed,
            normalization,
            vec![receipt],
            BTreeMap::new(),
            reads,
            &normalization_prerequisites(operation),
            progress,
        )?;
        ensure!(
            !publication.replayed
                && publication.transaction.previous_sha256.as_deref()
                    == Some(claimed.selection_sha256())
                && publication
                    .transaction
                    .selected
                    .records
                    .contains(&receipt_ref.object),
            "Typed region normalization receipt differs"
        );
        Ok(TypedRegionPreparation {
            owner: reader.clone(),
            token: publication.token,
            operation,
            receipt: receipt_ref,
            root: self.root().clone(),
            binding: self.binding().clone(),
            user: self.user_ref().clone(),
            target: image.reference().clone(),
            derived: image.derived().clone(),
            document: image.document(),
        })
    }
}
