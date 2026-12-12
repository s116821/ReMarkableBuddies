//! Selected publication for the existing configured note exporter.
use super::*;
use crate::{
    note_export::PreparedNote,
    storage::{
        selection::{SelectedEffectPin, SelectedWinnerEvent, SelectionScope, SelectionToken},
        sync::selected::{NotebookPhase, ReaderPreferences, RequestPreferences},
    },
};
use std::{sync::Mutex, time::Instant};
use tokio::sync::broadcast;

pub(crate) struct SelectedNoteExport<'a> {
    reader: &'a SelectedAdmission,
    policy: &'a RequestPreferences,
    deadline: Instant,
    dependencies: [SelectionScope; 2],
    note: PreparedNote,
    pins: [IntentRecordRef; 4],
    head: Mutex<(SelectionToken, bool)>,
    events: Mutex<Option<broadcast::Receiver<SelectedWinnerEvent>>>,
}

impl<'a> SelectedNoteExport<'a> {
    pub(crate) fn new(
        reader: &'a SelectedAdmission,
        policy: &'a ReaderPreferences,
        binding: &SelectedBindingCandidate,
        token: SelectionToken,
        acknowledgment: &SelectedWriterAcknowledgment,
        (correlation, effect): (Uuid, Uuid),
    ) -> Result<Self> {
        let events = reader.writer_store().selected_winner_events();
        let (note, binding_ref, source) = policy.writer_preferences().with_document_phase(
            reader,
            Some(&token),
            NotebookPhase::Publication,
            None,
            None,
            |store, reads| {
                policy.require_result_time()?;
                let selected = store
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
                let draft = &acknowledgment.written;
                ensure!(
                    binding_ref.revision_id == binding.binding_revision()
                        && p.current_reference(Namespace::Conversation, conversation)?
                            == acknowledgment.root
                        && p.current_reference(Namespace::Conversation, draft.id)?
                            == acknowledgment.turn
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
                let source = WriterSource::decode(
                    p.head(Namespace::Source, *source)
                        .and_then(|(_, record)| record)
                        .context("selected note source absent")?
                        .clone(),
                )?;
                ensure!(
                    source.conversation == conversation
                        && source.document.document == document
                        && matches!(source.selection, TextScope::Page { .. }),
                    "selected note source changed"
                );
                Ok((
                    crate::writer::note_from_draft(draft, &source, correlation, effect)?,
                    binding_ref,
                    source_ref,
                ))
            },
        )?;
        Ok(Self {
            reader,
            policy: policy.writer_preferences(),
            deadline: policy.result_deadline(),
            dependencies: policy.gates().map(|gate| gate.scope().clone()),
            note,
            pins: [
                acknowledgment.root.clone(),
                binding_ref,
                acknowledgment.turn.clone(),
                source,
            ],
            head: Mutex::new((token, false)),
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

    pub(crate) fn publish(
        &self,
        association: ExportAssociation,
        expected: Option<ExpectedHeads>,
    ) -> Result<bool> {
        let token = self
            .head
            .lock()
            .map_err(|_| anyhow::anyhow!("selected note head unavailable"))?
            .0
            .clone();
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
        let operation = association.operation;
        let publication = self.policy.with_document_phase(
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
                let fingerprint =
                    Ledger::fingerprint(&("selected-note-export-v1", &association, &self.pins))?;
                let id = association.id;
                let ledger = Ledger::new(self.reader.writer_store().clone());
                let export = ledger.envelope(
                    Namespace::ExportAssociation,
                    id,
                    parents,
                    Record::Export(association),
                    vec![],
                )?;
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
                            applied_root_revision: self.pins[0].revision_id,
                            binding: Some(self.pins[1].record_id),
                        },
                        admitted_intent: None,
                        marked_question: None,
                    }),
                    vec![],
                )?;
                store.commit_selected_guarded(
                    &token,
                    operation,
                    vec![export, receipt],
                    BTreeMap::new(),
                    reads,
                    &[],
                    &mut || self.require_time(),
                )
            },
        )?;
        ensure!(
            !publication.replayed,
            "historical selected export cannot publish again"
        );
        self.head
            .lock()
            .map_err(|_| anyhow::anyhow!("selected note head unavailable"))?
            .0 = publication.token;
        Ok(true)
    }

    pub(crate) async fn wait_for_winner(&self, deadline: Instant) -> Result<()> {
        let original = self
            .head
            .lock()
            .map_err(|_| anyhow::anyhow!("selected note head unavailable"))?
            .0
            .clone();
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
        *self
            .head
            .lock()
            .map_err(|_| anyhow::anyhow!("selected note head unavailable"))? =
            (winner.current, true);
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
            .0
            .clone())
    }

    fn ready_token(&self) -> Result<SelectionToken> {
        let head = self
            .head
            .lock()
            .map_err(|_| anyhow::anyhow!("selected note head unavailable"))?;
        ensure!(head.1, "selected note has no live winning acknowledgement");
        Ok(head.0.clone())
    }
}

impl crate::note_export::SelectedExportJournal for SelectedNoteExport<'_> {
    fn matches(&self, note: &PreparedNote) -> bool {
        std::ptr::eq(self.note(), note)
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
