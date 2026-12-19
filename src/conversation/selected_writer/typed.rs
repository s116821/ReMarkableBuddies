//! Route the installed editor's already retained question to the selected Writer.
use super::*;
use crate::{
    conversation::selected_reviewed_save::SelectedSubmittedReader,
    retrieval::NormalizedDocument,
    storage::sync::selected::{ReaderPhase, ReaderPreferences},
    writer::Request,
};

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
            let root = self.typed_writer_root(store, &snapshot, &projection, binding)?;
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
            let mut records = vec![record(
                operation,
                store.actor_id,
                BTreeSet::from([self.root().revision_id]),
                Record::Root(root.clone()),
            )?];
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

            let mut user = self.user().clone();
            user.mode = Mode::Writer;
            user.sources = vec![source.record_id];
            user.correction_of = refined_draft.as_ref().map(|draft| draft.record_id);
            Ledger::validate_turn(&user)?;
            let user = record(
                operation,
                store.actor_id,
                BTreeSet::from([self.user_ref().revision_id]),
                Record::Turn(user),
            )?;
            let prepared_user = pending::pin(&user)?;
            let prepared_root = pending::pin(&records[0])?;
            records.push(user);
            let fingerprint = Ledger::fingerprint(&(
                "selected-typed-writer-prepare-v1",
                IntentSelectionEvidence::from_token(claimed),
                self.root(),
                self.user_ref(),
                self.binding(),
                &source,
                &refined_draft,
                request,
            ))?;
            add_receipt(
                &mut records,
                operation,
                store.actor_id,
                &fingerprint,
                root.id,
                root.binding,
            )?;
            let publication = store.commit_selected_guarded(
                claimed,
                operation,
                records,
                BTreeMap::new(),
                &mut reads,
                &[],
                &mut || policy.require_result_time(),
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
            reader.writer_input_with_reads_locked(store, &prepared, Some(&mut reads))?;
            let model = SelectedWriterModelPermit {
                owner: reader.clone(),
                fingerprint: prepared_identity(&prepared)?,
            };
            Ok(SelectedWriterPreparation::Fresh {
                prepared: Box::new(prepared),
                model,
            })
        })
    }
}
