//! Selected publication for the existing configured note exporter.
use super::*;
mod reviewed;
use super::selected_reviewed_save::{reviewed_archived_note, SelectedReviewedSave};
use crate::{
    note_export::{PreparedNote, SelectedExportView},
    storage::{
        selection::{
            SelectedEffectPin, SelectedReadBudget, SelectedWinnerEvent, SelectionScope,
            SelectionToken,
        },
        sync::selected::{NotebookPhase, ReaderPreferences, RequestPreferences},
    },
    writer::notebook::selected::AcquiredDraft,
};
pub(crate) use reviewed::ReviewedRegionUnclear;
use std::{sync::Mutex, time::Instant};
use target::InstalledRegion;
use tokio::sync::broadcast;

pub(crate) struct SelectedNoteExport<'a> {
    reader: &'a SelectedAdmission,
    policy: &'a RequestPreferences,
    deadline: Instant,
    dependencies: [SelectionScope; 2],
    note: PreparedNote,
    pins: Vec<IntentRecordRef>,
    head: Mutex<Head>,
    events: Mutex<Option<broadcast::Receiver<SelectedWinnerEvent>>>,
}

struct Head {
    token: SelectionToken,
    prepared: Option<IntentRecordRef>,
    winner: bool,
}

#[derive(Clone, Copy)]
pub(crate) enum SelectedNoteScope {
    Page(Uuid),
    Region { separate: bool },
}

fn selected_region_association(
    projection: &SelectedDomainProjection,
    conversation: Uuid,
    current: &InstalledRegion,
    reviewed_legacy_target: Option<Uuid>,
) -> Result<Option<Uuid>> {
    let (document, page) = (current.document, current.page);
    let installed = format!("normalized-document:{document}:installed-region:{page}:");
    let legacy = format!("normalized-document:{document}:target:");
    let mut matched = None;
    let records = || projection.current_records();
    for export in records().filter_map(|record| match record {
        Record::Export(export) => Some(export),
        _ => None,
    }) {
        if matches!(export.outcome, Outcome::Canceled | Outcome::Failed)
            && export.native_note.is_none()
            && export
                .attempt
                .as_ref()
                .is_some_and(|attempt| attempt.no_send)
        {
            continue;
        }
        if let Some(id) = export.source_scope.strip_prefix(&installed) {
            let id = Uuid::parse_str(id)?;
            let correlation = export
                .capacities
                .as_ref()
                .map_or(export.id, |a| a.correlation);
            if correlation != InstalledRegion::correlation(id) {
                continue;
            }
            let region = records()
                .find_map(|record| match record {
                    Record::RegionSource(source) if source.conversation == export.conversation => {
                        source
                            .installed_region
                            .as_ref()
                            .filter(|region| region.id == id)
                    }
                    _ => None,
                })
                .context("selected regional export provenance absent")?;
            if current.same_footprint(region) {
                ensure!(
                    reviewed_legacy_target.is_none()
                        && export.conversation == conversation
                        && matched.is_none_or(|prior| prior == id),
                    "selected footprint has another note owner"
                );
                matched = Some(id);
            } else {
                ensure!(
                    current.dimensions == region.dimensions
                        && !current.geometry.overlaps(&region.geometry)?,
                    "selected footprint overlaps another exported region"
                );
            }
        } else if let Some(target) = export.source_scope.strip_prefix(&legacy) {
            let target = Uuid::parse_str(target)?;
            if reviewed_legacy_target == Some(target) {
                let correlation = export
                    .capacities
                    .as_ref()
                    .map_or(export.id, |a| a.correlation);
                ensure!(
                    export.conversation == conversation
                        && correlation == InstalledRegion::correlation(current.id)
                        && matched.is_none_or(|prior| prior == current.id),
                    "historical reviewed target belongs to another saved note"
                );
                matched = Some(current.id);
                continue;
            }
            let source = records()
                .find_map(|record| match record {
                    Record::RegionSource(source)
                        if source.conversation == export.conversation
                            && source.target.record == target =>
                    {
                        Some(source)
                    }
                    _ => None,
                })
                .context("selected historical regional export provenance absent")?;
            let view = projection
                .target_views(&[source.export_target_use()])?
                .pop()
                .context("selected historical export target absent")?;
            let (prior_document, prior_page) = view
                .regional_original_page(source)
                .context("selected historical export page absent")?;
            ensure!(
                prior_document == document,
                "selected historical export document differs"
            );
            if prior_page == page {
                let geometry = view
                    .target
                    .candidate
                    .geometry
                    .context("selected historical export geometry absent")?;
                ensure!(
                    current.dimensions == source.dimensions
                        && !current.geometry.overlaps(&geometry)?,
                    "selected footprint may overlap a historical export"
                );
            }
        }
    }
    Ok(matched)
}

#[derive(Clone, Copy)]
enum ExportPurpose<'a> {
    Generated(&'a SelectedWriterAcknowledgment, SelectedNoteScope, Uuid),
    Notebook(&'a AcquiredDraft, Uuid),
    Reviewed(&'a SelectedReviewedSave),
}

impl<'a> SelectedNoteExport<'a> {
    pub(crate) fn new(
        reader: &'a SelectedAdmission,
        policy: &'a ReaderPreferences,
        binding: &SelectedBindingCandidate,
        token: SelectionToken,
        acknowledgment: &SelectedWriterAcknowledgment,
        (scope, effect): (SelectedNoteScope, Uuid),
    ) -> Result<Self> {
        Self::prepare(
            reader,
            policy,
            binding,
            token,
            ExportPurpose::Generated(acknowledgment, scope, effect),
        )
    }

    pub(crate) fn from_notebook(
        reader: &'a SelectedAdmission,
        policy: &'a ReaderPreferences,
        binding: &SelectedBindingCandidate,
        draft: &AcquiredDraft,
        correlation: Uuid,
    ) -> Result<Self> {
        Self::prepare(
            reader,
            policy,
            binding,
            draft.token.clone(),
            ExportPurpose::Notebook(draft, correlation),
        )
    }

    fn prepare(
        reader: &'a SelectedAdmission,
        policy: &'a ReaderPreferences,
        binding: &SelectedBindingCandidate,
        token: SelectionToken,
        purpose: ExportPurpose<'_>,
    ) -> Result<Self> {
        let (root, turn, draft) = match purpose {
            ExportPurpose::Generated(ack, _, _) => (&ack.root, &ack.turn, &ack.written),
            ExportPurpose::Notebook(saved, _) => (&saved.root, &saved.turn, &saved.written),
            ExportPurpose::Reviewed(submitted) => {
                let draft = submitted.draft().context("Shared note draft absent")?;
                (submitted.root(), &draft.turn, &draft.written)
            }
        };
        let events = reader.writer_store().selected_winner_events();
        let (note, pins) = policy.writer_preferences().with_document_phase(
            reader,
            Some(&token),
            NotebookPhase::Publication,
            None,
            None,
            |store, reads| {
                policy.require_result_time()?;
                let mut selected = store
                    .selected_snapshot_with_budget(token.scope(), MAX_ITEMS, reads)?
                    .context("selected note draft absent")?
                    .snapshot;
                ensure!(selected.token == token, "selected note draft changed");
                let p = SelectedDomainProjection::from_snapshot(&selected)?;
                let receipt = binding.receipt();
                let document = receipt.observed_document;
                let conversation = receipt.conversation;
                let binding_ref = p.current_reference(
                    Namespace::Conversation,
                    Ledger::binding_id(document, receipt.observed_page),
                )?;
                ensure!(
                    binding_ref.revision_id == binding.binding_revision()
                        && p.current_reference(Namespace::Conversation, conversation)?
                            == *root
                        && p.current_reference(Namespace::Conversation, draft.id)?
                            == *turn
                        && matches!(p.exact_reference(turn)?, Record::Turn(stored) if stored == draft)
                        && p.document_ownership()?.get(&conversation)
                            == Some(&DocumentOwnership::Document(document))
                        && draft.conversation == conversation
                        && draft.role == Role::Assistant
                        && draft.mode == Mode::Writer
                        && draft.outcome == Outcome::Generated,
                    "selected note ownership changed"
                );
                let [source] = draft.sources.as_slice() else {
                    bail!("selected note source cardinality differs");
                };
                let source_ref = p.current_reference(Namespace::Source, *source)?;
                let source_record = p.exact_reference(&source_ref)?;
                let mut pins = vec![root.clone(), binding_ref.clone(), turn.clone(), source_ref.clone()];
                let (scope, effect) = match purpose {
                    ExportPurpose::Generated(_, scope, effect) => (Some(scope), effect),
                    ExportPurpose::Notebook(_, correlation) => {
                        let Record::ArchivedNormalizedSource(archive) = source_record else {
                            bail!("selected notebook archive absent");
                        };
                        ensure!(
                            archive.document == document
                                && matches!(archive.selection, TextScope::SuppliedNotebook),
                            "selected whole-notebook source changed"
                        );
                        let effect = crate::writer::stage(draft.exchange, "save-note-effect");
                        let (note, plan) = reviewed_archived_note(
                            &p, &mut selected, reads, draft, archive, effect, Some(correlation),
                        )?;
                        pins.push(plan);
                        return Ok((note, pins));
                    }
                    ExportPurpose::Reviewed(submitted) => {
                        let reviewed = submitted.draft().context("Shared reviewed note absent")?;
                        let user = submitted.user();
                        ensure!(
                            submitted.binding() == &binding_ref
                                && binding.root_revision() == submitted.prior_root().revision_id
                                && reviewed.source == source_ref
                                && p.current_reference(Namespace::Conversation, user.id)? == *submitted.user_ref()
                                && matches!(p.exact_reference(submitted.user_ref())?, Record::Turn(value) if value == user)
                                && user.conversation == conversation
                                && user.sequence > draft.sequence,
                            "Shared typed Save or reviewed source changed"
                        );
                        pins.push(submitted.user_ref().clone());
                        let effect = crate::writer::stage(user.exchange, "save-note-effect");
                        if let Record::ArchivedNormalizedSource(archive) = source_record {
                            let (note, plan) = reviewed_archived_note(&p, &mut selected, reads, draft, archive, effect, None)?;
                            pins.push(plan);
                            return Ok((note, pins));
                        }
                        (None, effect)
                    }
                };
                let source = WriterSource::decode(source_record.clone())?;
                ensure!(
                    source.conversation == conversation
                        && source.document.document == document
                        && (matches!(source.selection, TextScope::Page { .. })
                            || matches!(purpose, ExportPurpose::Reviewed(_))),
                    "selected note source changed"
                );
                let scope = match scope {
                    Some(scope) => scope,
                    None => reviewed::scope(&p, &source, receipt)?,
                };
                let note = match scope {
                    SelectedNoteScope::Page(correlation) => {
                        ensure!(source.region.is_none(), "expected a whole-page draft");
                        crate::writer::note_from_draft(draft, &source, correlation, effect)?
                    }
                    SelectedNoteScope::Region { separate } => {
                        let region = source.region.as_ref().context("selected regional source absent")?;
                        let reconstructed;
                        let installed = match &region.installed_region {
                            Some(installed) => installed,
                            None if matches!(purpose, ExportPurpose::Reviewed(_)) => {
                                reconstructed = reviewed::historical_footprint(&p, &mut selected, reads, region, policy)
                                    .context(ReviewedRegionUnclear)?;
                                &reconstructed
                            }
                            None => bail!("selected stock region proof absent"),
                        };
                        ensure!(
                            installed.document == receipt.source.document
                                && installed.page == receipt.source.page,
                            "selected stock region belongs to another source page"
                        );
                        let (id, correlation) = if separate {
                            (
                                installed.id,
                                crate::writer::stage(draft.exchange, "separate-installed-region-note"),
                            )
                        } else {
                            let historical = region.installed_region.is_none().then_some(region.target.record);
                            let owner = selected_region_association(&p, conversation, installed, historical);
                            let id = match purpose {
                                ExportPurpose::Reviewed(_) => owner.context(ReviewedRegionUnclear)?,
                                _ => owner?,
                            }.unwrap_or(installed.id);
                            (id, InstalledRegion::correlation(id))
                        };
                        let mut note =
                            crate::writer::note_from_draft(draft, &source, correlation, effect)?;
                        if id != installed.id {
                            // The publication pins the new draft and masked bytes. The
                            // destination keeps its original scope when ink changes.
                            note.source_scope = InstalledRegion::scope_for(
                                installed.document,
                                installed.page,
                                id,
                            );
                        }
                        note
                    }
                };
                Ok((note, pins))
            },
        )?;
        Ok(Self {
            reader,
            policy: policy.writer_preferences(),
            deadline: policy.result_deadline(),
            dependencies: policy.gates().map(|gate| gate.scope().clone()),
            note,
            pins,
            head: Mutex::new(Head {
                token,
                prepared: None,
                winner: false,
            }),
            events: Mutex::new(Some(events)),
        })
    }

    pub(crate) fn note(&self) -> &PreparedNote {
        &self.note
    }

    pub(crate) fn deadline(&self) -> Instant {
        self.deadline
    }

    fn require_time(&self) -> Result<()> {
        ensure!(
            Instant::now() < self.deadline,
            "selected note request expired"
        );
        Ok(())
    }

    fn check_association(&self, association: &ExportAssociation) -> Result<()> {
        association.validate_attempt()?;
        ensure!(
            association.conversation == self.note.conversation
                && association.source_scope == self.note.source_scope
                && association.source_revision == self.note.source_revision
                && (association
                    .capacities
                    .as_ref()
                    .is_some_and(|a| a.correlation == self.note.correlation
                        && a.id == self.note.effect_operation)
                    || (association.id == self.note.correlation
                        && association
                            .attempt
                            .as_ref()
                            .is_some_and(|a| a.id == self.note.effect_operation))),
            "selected note attempt differs from admitted content"
        );
        Ok(())
    }

    fn view(&self, id: Uuid) -> Result<SelectedExportView> {
        let token = self.token()?;
        self.policy.with_document_phase(
            self.reader,
            Some(&token),
            NotebookPhase::Publication,
            None,
            None,
            |store, reads| {
                self.require_time()?;
                let snapshot = store
                    .selected_snapshot_with_budget(token.scope(), MAX_ITEMS, reads)?
                    .context("selected note conversation absent")?
                    .snapshot;
                ensure!(snapshot.token == token, "selected note changed");
                let projection = SelectedDomainProjection::from_snapshot(&snapshot)?;
                let root = projection
                    .current_reference(Namespace::Conversation, self.note.conversation)?;
                ensure!(root == self.pins[0], "selected note root changed");
                let prior = projection.head(Namespace::ExportAssociation, id);
                let heads = ExpectedHeads(prior.iter().map(|(e, _)| e.revision_id).collect());
                let current = match prior {
                    Some((_, Some(Record::Export(association))))
                        if association.conversation == self.note.conversation =>
                    {
                        Some(association.clone())
                    }
                    None => None,
                    _ => bail!("selected export deleted, foreign or changed kind"),
                };
                let revisions = snapshot
                    .selected_records
                    .iter()
                    .filter(|entry| {
                        export::export_revision_matches(entry, id, self.note.effect_operation)
                    })
                    .take(9)
                    .cloned()
                    .collect::<Vec<_>>();
                let historical =
                    Ledger::historical_export_head(&revisions, self.note.conversation, id)?;
                if let Some(association) = &historical {
                    let Some((_, Some(Record::Receipt(receipt)))) = projection.head(
                        Namespace::Conversation,
                        Ledger::receipt_id(association.operation),
                    ) else {
                        bail!("selected export receipt missing");
                    };
                    ensure!(
                        receipt.fingerprint == Ledger::export_fingerprint(association)?
                            && receipt.acknowledgment.operation == association.operation
                            && receipt.acknowledgment.conversation == association.conversation
                            && receipt.acknowledgment.records == vec![id],
                        "selected export receipt differs"
                    );
                }
                Ok(SelectedExportView {
                    root: ExpectedHeads(BTreeSet::from([root.revision_id])),
                    heads,
                    current,
                    historical,
                })
            },
        )
    }

    fn publish(
        &self,
        association: ExportAssociation,
        expected: Option<ExpectedHeads>,
    ) -> Result<bool> {
        let prepared = expected.is_some();
        let token = if prepared {
            self.token()?
        } else {
            self.ready_token()?
        };
        self.check_association(&association)?;
        let (next, reference) = self.policy.with_document_phase(
            self.reader,
            Some(&token),
            NotebookPhase::Publication,
            None,
            None,
            |store, reads| {
                self.require_time()?;
                let snapshot = store
                    .selected_snapshot_with_budget(token.scope(), MAX_ITEMS, reads)?
                    .context("selected note conversation absent")?
                    .snapshot;
                ensure!(snapshot.token == token, "selected note changed");
                let p = SelectedDomainProjection::from_snapshot(&snapshot)?;
                for reference in &self.pins {
                    ensure!(
                        p.current_reference(reference.namespace, reference.record_id)?
                            == *reference,
                        "selected note pinned record changed"
                    );
                }
                let prior = p.head(Namespace::ExportAssociation, association.id);
                let parents = ExpectedHeads(prior.iter().map(|(e, _)| e.revision_id).collect());
                if let Some(expected) = &expected {
                    ensure!(
                        *expected == parents && association.outcome == Outcome::Prepared,
                        "selected note admission changed"
                    );
                }
                match prior {
                    Some((_, Some(Record::Export(old)))) => {
                        ensure!(
                            old.conversation == association.conversation,
                            "selected note owner changed"
                        );
                        association.validate_successor(old)?;
                    }
                    None => ensure!(
                        expected.is_some()
                            && association.native_note.is_none()
                            && (association.capacities.as_ref().is_some_and(|a| a
                                .managed
                                .as_ref()
                                .is_none_or(|m| m.action == ExportAction::Create))
                                || association
                                    .attempt
                                    .as_ref()
                                    .is_some_and(|a| a.action == ExportAction::Create)),
                        "selected note needs a fresh prepared create"
                    ),
                    _ => bail!("selected export deleted or changed kind"),
                }
                self.commit(
                    (store, &token, reads),
                    association,
                    parents,
                    self.pins[0].revision_id,
                    &mut || self.require_time(),
                )
            },
        )?;
        let mut head = self
            .head
            .lock()
            .map_err(|_| anyhow::anyhow!("selected note head unavailable"))?;
        head.token = next;
        if prepared {
            head.prepared = Some(reference);
        }
        Ok(true)
    }

    // Record only a proven no-send over our exact, still-selected Prepared
    // revision. Newer document edits and a revoked send deadline cannot undo
    // that proof. This path grants no destination or page authority.
    fn settle_no_send(&self, association: ExportAssociation) -> Result<bool> {
        self.check_association(&association)?;
        let stage = match association.outcome {
            Outcome::Canceled => "canceled-no-send",
            Outcome::Failed => "failed-no-send",
            _ => bail!("selected export no-send outcome differs"),
        };
        ensure!(
            association
                .attempt
                .as_ref()
                .is_some_and(|a| a.no_send && a.stage_id(stage) == association.operation)
                || association
                    .capacities
                    .as_ref()
                    .is_some_and(
                        |a| CapacitiesAttempt::stage_id(a.id, stage) == association.operation
                    ),
            "selected export no-send operation differs"
        );
        let (original_token, prepared) = {
            let state = self
                .head
                .lock()
                .map_err(|_| anyhow::anyhow!("selected note head unavailable"))?;
            (
                state.token.clone(),
                state
                    .prepared
                    .clone()
                    .context("no live export preparation")?,
            )
        };
        let _mode = self
            .reader
            .reader_mode_lease()?
            .context("shared export mode absent")?;
        let mut reads = self.policy.selected_export_settlement_reads()?;
        let output_token = SelectedAdmission::with_gates(&[self.reader], |store| {
            let snapshot = store
                .selected_snapshot_with_budget(original_token.scope(), MAX_ITEMS, &mut reads)?
                .context("selected note disappeared")?
                .snapshot;
            ensure!(
                snapshot.token.store_generation() == original_token.store_generation(),
                "selected Store generation changed"
            );
            let projection = SelectedDomainProjection::from_snapshot(&snapshot)?;
            let prior =
                projection.current_reference(Namespace::ExportAssociation, association.id)?;
            ensure!(
                prior == prepared,
                "selected export preparation was replaced"
            );
            let Record::Export(old) = projection.exact_reference(&prior)? else {
                bail!("selected export preparation missing");
            };
            ensure!(
                old.outcome == Outcome::Prepared,
                "selected export is already settled"
            );
            association.validate_successor(old)?;
            let root =
                projection.current_reference(Namespace::Conversation, self.note.conversation)?;
            ensure!(
                projection.current_reference(Namespace::Conversation, self.pins[1].record_id)?
                    == self.pins[1],
                "selected note page binding changed"
            );
            let (settled, _) = self.commit(
                (store, &snapshot.token, &mut reads),
                association,
                ExpectedHeads(BTreeSet::from([prior.revision_id])),
                root.revision_id,
                &mut || Ok(()),
            )?;
            Ok((snapshot.token == original_token).then_some(settled))
        })?;
        let mut head = self
            .head
            .lock()
            .map_err(|_| anyhow::anyhow!("selected note head unavailable"))?;
        if let Some(token) = output_token {
            head.token = token;
        }
        head.winner = false;
        Ok(true)
    }

    fn commit(
        &self,
        (store, token, reads): (&Store, &SelectionToken, &mut SelectedReadBudget),
        association: ExportAssociation,
        parents: ExpectedHeads,
        root: Uuid,
        check: &mut dyn FnMut() -> Result<()>,
    ) -> Result<(SelectionToken, IntentRecordRef)> {
        let id = association.id;
        let operation = association.operation;
        let fingerprint = Ledger::export_fingerprint(&association)?;
        let ledger = Ledger::new(self.reader.writer_store().clone());
        let export = ledger.envelope(
            Namespace::ExportAssociation,
            id,
            parents,
            Record::Export(association),
            vec![],
        )?;
        let reference = pending::pin(&export)?;
        let receipt = ledger.envelope(
            Namespace::Conversation,
            Ledger::receipt_id(operation),
            ExpectedHeads::default(),
            Record::Receipt(Receipt {
                fingerprint,
                acknowledgment: Acknowledgment {
                    operation,
                    conversation: self.note.conversation,
                    records: vec![id],
                    applied_root_revision: root,
                    binding: Some(self.pins[1].record_id),
                },
                admitted_intent: None,
                marked_question: None,
            }),
            vec![],
        )?;
        let publication = store.commit_selected_guarded(
            token,
            operation,
            vec![export, receipt],
            BTreeMap::new(),
            reads,
            &[],
            check,
        )?;
        ensure!(
            !publication.replayed,
            "historical selected export cannot publish again"
        );
        Ok((publication.token, reference))
    }

    pub(crate) async fn wait_for_winner(&self, deadline: Instant) -> Result<()> {
        let original = self.token()?;
        let mut events = self
            .events
            .lock()
            .map_err(|_| anyhow::anyhow!("selected note acknowledgement unavailable"))?
            .take()
            .context("selected note acknowledgement already consumed")?;
        let winner = tokio::time::timeout_at(deadline.into(), async {
            loop {
                let event = events.recv().await?;
                if event.previous.scope() == original.scope() {
                    return Ok::<_, broadcast::error::RecvError>(event);
                }
            }
        })
        .await??;
        ensure!(
            winner.previous == original && winner.original_won,
            "selected note was superseded"
        );
        let mut head = self
            .head
            .lock()
            .map_err(|_| anyhow::anyhow!("selected note head unavailable"))?;
        head.token = winner.current;
        head.winner = true;
        Ok(())
    }

    pub(crate) fn pin_write(&self) -> Result<SelectedEffectPin<'_>> {
        let token = self.ready_token()?;
        self.policy.with_document_phase(
            self.reader,
            Some(&token),
            NotebookPhase::Handoff,
            None,
            None,
            |_, reads| {
                self.require_time()?;
                self.reader.writer_store().pin_selected_effect(
                    &token,
                    crate::writer::stage(self.note.effect_operation, "selected-note-send"),
                    &[&self.dependencies[0], &self.dependencies[1]],
                    reads,
                )
            },
        )
    }

    pub(crate) fn current(&self) -> Result<()> {
        let token = self.ready_token()?;
        self.policy.with_document_phase(
            self.reader,
            Some(&token),
            NotebookPhase::Handoff,
            None,
            None,
            |_, _| self.require_time(),
        )
    }

    pub(crate) fn token(&self) -> Result<SelectionToken> {
        Ok(self
            .head
            .lock()
            .map_err(|_| anyhow::anyhow!("selected note head unavailable"))?
            .token
            .clone())
    }

    fn ready_token(&self) -> Result<SelectionToken> {
        let head = self
            .head
            .lock()
            .map_err(|_| anyhow::anyhow!("selected note head unavailable"))?;
        ensure!(
            head.winner,
            "selected note has no live winning acknowledgement"
        );
        Ok(head.token.clone())
    }
}

impl crate::note_export::SelectedExportJournal for SelectedNoteExport<'_> {
    fn matches(&self, note: &PreparedNote) -> bool {
        std::ptr::eq(self.note(), note)
    }

    fn view(&self, id: Uuid) -> crate::note_export::Result<SelectedExportView> {
        SelectedNoteExport::view(self, id).map_err(|_| crate::note_export::Failure::Storage)
    }

    fn settle_no_send(&self, association: ExportAssociation) -> crate::note_export::Result<bool> {
        SelectedNoteExport::settle_no_send(self, association)
            .inspect_err(|error| {
                log::debug!("Could not record an unsent selected export: {error:#}")
            })
            .map_err(|_| crate::note_export::Failure::Storage)
    }

    fn publish(
        &self,
        association: ExportAssociation,
        expected: Option<ExpectedHeads>,
    ) -> crate::note_export::Result<bool> {
        SelectedNoteExport::publish(self, association, expected)
            .map_err(|_| crate::note_export::Failure::Storage)
    }

    fn wait_for_winner(&self, deadline: Instant) -> crate::note_export::WinnerWait<'_> {
        Box::pin(async move {
            SelectedNoteExport::wait_for_winner(self, deadline)
                .await
                .map_err(|_| crate::note_export::Failure::Conflict)
        })
    }

    fn current(&self) -> bool {
        SelectedNoteExport::current(self).is_ok()
    }

    fn pin_write(&self) -> crate::note_export::Result<Box<dyn Send + '_>> {
        SelectedNoteExport::pin_write(self)
            .map(|pin| Box::new(pin) as Box<dyn Send + '_>)
            .map_err(|_| crate::note_export::Failure::Conflict)
    }
}
