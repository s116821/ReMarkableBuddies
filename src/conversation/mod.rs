//! Local-first conversation ledger. Stored facts are not native effect permissions.
mod admission;
mod submission;
pub use submission::SubmittedUser;
mod binding_projection;
pub mod capture_facts;
pub(crate) mod cleanup;
pub mod development;
pub mod resident_capture;
pub use resident_capture::{
    PreparedResidentCapture, ResidentCaptureHistory, ResidentSourceCapture,
};
mod intent;
mod legacy;
pub mod notebook;
pub use development::{DevelopmentCaptureHistory, PreparedDevelopmentCapture};
pub mod evidence;
mod export;
pub mod feedback;
mod historical_association;
pub(crate) mod marked_question;
mod pending;
#[cfg(all(target_os = "linux", feature = "installed-resident-output"))]
pub(crate) mod selected_reader_output;
#[cfg(test)]
pub(crate) use pending::tests::{fixture_defer_pending_for_worker, fixture_pending_for_worker};
#[cfg(all(target_os = "linux", feature = "installed-resident-output"))]
mod reader_deferred;
#[cfg(all(target_os = "linux", feature = "installed-resident-output"))]
pub(crate) use reader_deferred::{PendingReaderQuestion, ReaderReadback, ReaderReturnRefused};
#[cfg(test)]
mod reader_dispatch;
pub(crate) mod reader_plan;
pub(crate) mod reader_uncertainty;
pub mod receiving;
pub mod resolution;
mod selected;
#[cfg(all(target_os = "linux", feature = "installed-resident-output"))]
pub(crate) mod selected_note_export;
#[cfg(any(target_os = "linux", test))]
pub(crate) mod selected_reader_prepare;
mod selected_reader_write;
#[cfg(all(target_os = "linux", feature = "installed-resident-output"))]
pub(crate) mod selected_reviewed_save;
mod selected_writer;
#[cfg(all(target_os = "linux", feature = "installed-resident-output"))]
pub(crate) use selected_writer::selected_stock_page_number;

pub(crate) mod shared;
pub use selected_reader_write::{
    SelectedReaderAcknowledgment, SelectedReaderPublication, SelectedReaderText,
    SelectedReaderWrite, StockMarkedOverview,
};
pub use selected_writer::*;
#[cfg(test)]
mod selected_context_tests;
mod settlement;
pub mod target;
pub mod target_command;
pub(crate) mod target_source;
pub use target_source::TargetChange;
mod types;
mod writer;
pub(crate) use writer::WriterUser;
mod writer_flow;
use crate::storage::{
    digest, Conflict, Envelope, Kind, Media, Namespace, ObjectRef, Store, Uuid, FORMAT, MAX_ITEMS,
};
pub use admission::{HistoricalIntent, SelectedAdmission};
use anyhow::{bail, ensure, Context, Result};
pub use binding_projection::{
    SelectedBindingCandidate, SelectedBindingInspection, SelectedBindingUnresolved,
};
pub use export::*;
pub use historical_association::{
    HistoricalPageAssociation, HistoricalPageAssociationInspection,
    HistoricalPageAssociationUnresolved,
};
pub use intent::*;
pub use marked_question::MarkedQuestion;
pub use notebook::ArchivedNormalizedSource;
pub use pending::{
    PendingIntentPublication, PendingIntentRequest, PendingRequestConflict, SourceAdmission,
};
#[cfg(test)]
pub(crate) use pending::{ReaderContext, ReaderPreparation};
pub use reader_plan::{ReaderEraseRectangle, ReaderHandoff, ReaderPlan, SmartEraseInput};
pub use selected::*;
use serde::{Deserialize, Serialize};
pub use settlement::*;
use std::{
    collections::{BTreeMap, BTreeSet},
    io::Read,
    sync::Arc,
};
pub use types::*;
pub use writer::*;
pub(crate) use writer_flow::{
    WriterExportGuard, WriterExportInput, WriterFlowAdmission, WriterSelection,
};

type TurnCounter<'a> = dyn Fn(&[Turn]) -> Result<usize> + 'a;
pub(crate) const MAX_REQUEST_BYTES: usize = 4096;
const TEXT_SOURCE_SCHEMA: u32 = 2;
const STOCK_PAGE_ORDER_SCHEMA: u32 = 2;

struct AppendBatch {
    root: Envelope,
    records: Vec<Envelope>,
    binding: Option<Uuid>,
    sequence: u64,
    turn_revision: Uuid,
}

pub struct Ledger {
    store: Arc<Store>,
    decoded_overviews: std::sync::Mutex<std::collections::VecDeque<Media>>,
}

#[cfg(target_os = "linux")]
#[derive(Clone)]
pub(crate) struct PendingResidentReaderOutput {
    pub(crate) acknowledgment: Acknowledgment,
    #[cfg(feature = "installed-resident-output")]
    revisions: Option<(Uuid, Uuid)>,
}

#[cfg(all(target_os = "linux", feature = "installed-resident-output"))]
impl PendingResidentReaderOutput {
    pub(crate) fn has_readback_pins(&self) -> bool {
        self.revisions.is_some()
    }
}

enum AdvanceReason {
    #[cfg(all(target_os = "linux", feature = "installed-resident-output"))]
    OpenedReaderFailure(AttemptReason),
    Ordinary(AttemptReason),
    ReaderFollowupPreparationFailed(&'static str),
    #[cfg(target_os = "linux")]
    RestoredPageOutputUnavailable,
    #[cfg(all(target_os = "linux", feature = "installed-resident-output"))]
    SavedResidentReaderOutput,
    #[cfg(all(target_os = "linux", feature = "installed-resident-output"))]
    NoTypedAnswerKeyAttempted,
    #[cfg(all(target_os = "linux", feature = "installed-resident-output"))]
    ConfirmLateReaderQuestion,
}
impl Ledger {
    pub(crate) fn has_deleted_root(store: &Store, conversation: Uuid) -> Result<bool> {
        let Some(parent) =
            store.sole_value_parent(Namespace::Conversation, conversation, Kind::Tombstone)?
        else {
            return Ok(false);
        };
        Ok(matches!(Self::decode(&parent), Ok(Record::Root(root)) if root.id == conversation))
    }

    pub(crate) fn retained_source_conversation(store: &Store, id: Uuid) -> Result<Option<Uuid>> {
        let heads = store.heads(Namespace::Source, id)?;
        let [head] = heads.as_slice() else {
            return Ok(None);
        };
        if head.kind != Kind::Value {
            return Ok(None);
        }
        // Decoding verifies the source record ID, namespace and typed payload.
        Ok(Self::decode(head)
            .ok()
            .as_ref()
            .map(selected::conversation_id))
    }

    pub(crate) fn complete_store(&self) -> Result<()> {
        let unavailable_commits = self.store.unavailable_commits()?;
        if unavailable_commits != 0 {
            return Err(IncompleteStore {
                unavailable_commits,
            }
            .into());
        }
        Ok(())
    }
    pub fn new(store: Arc<Store>) -> Self {
        Self {
            store,
            decoded_overviews: Default::default(),
        }
    }
    pub fn store(&self) -> &Arc<Store> {
        &self.store
    }
    pub fn binding_id(document: Uuid, page: Uuid) -> Uuid {
        Uuid::new_v5(
            &Uuid::NAMESPACE_URL,
            format!("urn:remarkable-buddies:binding:v1:{document}:{page}").as_bytes(),
        )
    }
    pub(crate) fn receipt_id(operation: Uuid) -> Uuid {
        Uuid::new_v5(
            &Uuid::NAMESPACE_URL,
            format!("urn:remarkable-buddies:operation:v1:{operation}").as_bytes(),
        )
    }
    pub fn expected(&self, namespace: Namespace, id: Uuid) -> Result<ExpectedHeads> {
        Ok(ExpectedHeads(
            self.store
                .heads(namespace, id)?
                .iter()
                .map(|e| e.revision_id)
                .collect(),
        ))
    }
    fn envelope(
        &self,
        namespace: Namespace,
        id: Uuid,
        parents: ExpectedHeads,
        record: Record,
        media: Vec<Media>,
    ) -> Result<Envelope> {
        let envelope = Envelope {
            envelope_version: FORMAT,
            namespace,
            domain_schema_version: match &record {
                Record::SourceTarget(_)
                | Record::RegionSource(_)
                | Record::TargetUse(_)
                | Record::TargetState(_) => target::SCHEMA,
                Record::Receipt(receipt) if receipt.marked_question.is_some() => {
                    marked_question::SCHEMA
                }
                Record::Receipt(receipt) if receipt.admitted_intent.is_some() => INTENT_SCHEMA,
                Record::OutcomeFact(fact) if fact.settlement.is_some() => INTENT_SCHEMA,
                Record::Export(export)
                    if export.attempt.is_some() || export.capacities.is_some() =>
                {
                    EXPORT_SCHEMA
                }
                Record::Binding(binding) if !binding.receipt.acquisition.is_inserted() => {
                    EXISTING_BINDING_SCHEMA
                }
                Record::NormalizedText(_) => TEXT_SOURCE_SCHEMA,
                Record::ResidentCapture(_) => TEXT_SOURCE_SCHEMA,
                Record::Source(source) if source.stock_page_order.is_some() => {
                    STOCK_PAGE_ORDER_SCHEMA
                }
                Record::ArchivedNormalizedSource(_) => notebook::NOTEBOOK_SOURCE_SCHEMA,
                Record::NotebookPlan(_) | Record::NotebookStage(_) => {
                    notebook::NOTEBOOK_PROCESSING_SCHEMA
                }
                _ => SCHEMA,
            },
            record_id: id,
            revision_id: Uuid::new_v4(),
            parents: parents.0,
            operation_id: Uuid::new_v4(),
            actor_id: self.store.actor_id,
            kind: Kind::Value,
            payload: serde_json::to_value(record)?,
            media_descriptors: media,
        };
        envelope.validate()?;
        Ok(envelope)
    }
    pub(crate) fn decode(envelope: &Envelope) -> Result<Record> {
        envelope.validate()?;
        ensure!(
            matches!(
                envelope.domain_schema_version,
                SCHEMA
                    | INTENT_SCHEMA
                    | notebook::NOTEBOOK_SOURCE_SCHEMA
                    | target::SCHEMA
                    | marked_question::SCHEMA
            ),
            "unsupported conversation schema"
        );
        ensure!(envelope.kind == Kind::Value, "deleted conversation record");
        let record = Record::deserialize(&envelope.payload)?;
        let target_record = matches!(
            &record,
            Record::SourceTarget(_)
                | Record::RegionSource(_)
                | Record::TargetUse(_)
                | Record::TargetState(_)
        );
        ensure!(
            (envelope.domain_schema_version == target::SCHEMA) == target_record,
            "target schema/shape mismatch"
        );
        if envelope.domain_schema_version == notebook::NOTEBOOK_SOURCE_SCHEMA {
            ensure!(
                matches!(
                    (&record, envelope.namespace),
                    (Record::ArchivedNormalizedSource(_), Namespace::Source)
                        | (
                            Record::NotebookPlan(_) | Record::NotebookStage(_),
                            Namespace::Conversation
                        )
                ),
                "unsupported notebook record kind"
            );
        }
        if matches!(&record, Record::ArchivedNormalizedSource(_)) {
            ensure!(
                envelope.namespace == Namespace::Source
                    && envelope.domain_schema_version == notebook::NOTEBOOK_SOURCE_SCHEMA,
                "notebook archive schema mismatch"
            );
        } else if matches!(&record, Record::NotebookPlan(_) | Record::NotebookStage(_)) {
            ensure!(
                envelope.namespace == Namespace::Conversation
                    && envelope.domain_schema_version == notebook::NOTEBOOK_PROCESSING_SCHEMA,
                "notebook processing schema mismatch"
            );
        } else if let Record::Binding(binding) = &record {
            ensure!(
                (envelope.domain_schema_version == EXISTING_BINDING_SCHEMA)
                    == !binding.receipt.acquisition.is_inserted(),
                "binding schema/acquisition mismatch"
            );
            if envelope.domain_schema_version == EXISTING_BINDING_SCHEMA {
                // Selected projection also decodes here. New shapes cannot bypass
                // full receipt semantics by avoiding the explicit binding query.
                Self::validate_binding_receipt(&binding.receipt)?;
            }
        } else if matches!(&record, Record::ResidentCapture(_)) {
            ensure!(
                envelope.namespace == Namespace::Source && envelope.domain_schema_version == 2,
                "resident evidence schema/namespace mismatch"
            );
        } else if matches!(&record, Record::NormalizedText(_)) {
            ensure!(
                envelope.namespace == Namespace::Source
                    && envelope.domain_schema_version == TEXT_SOURCE_SCHEMA,
                "text source schema/shape mismatch"
            );
        } else if let Record::Source(source) = &record {
            let schema = if source.stock_page_order.is_some() {
                STOCK_PAGE_ORDER_SCHEMA
            } else {
                SCHEMA
            };
            ensure!(
                envelope.domain_schema_version == schema,
                "stock source order schema mismatch"
            );
        } else if let Record::Export(export) = &record {
            let schema = if export.attempt.is_some() || export.capacities.is_some() {
                EXPORT_SCHEMA
            } else {
                SCHEMA
            };
            ensure!(
                envelope.domain_schema_version == schema,
                "export schema/shape mismatch"
            );
        } else if envelope.domain_schema_version == INTENT_SCHEMA {
            ensure!(
                envelope.namespace == Namespace::Conversation
                    && matches!(&record, Record::Receipt(_) | Record::OutcomeFact(_)),
                "schema 2 is restricted to intent/settlement records"
            );
        }
        let (id, namespace, conversation) = match &record {
            Record::Root(root) => (root.id, Namespace::Conversation, root.id),
            Record::SourceTarget(value) => {
                value.validate()?;
                (value.id, Namespace::Source, value.conversation)
            }
            Record::RegionSource(value) => {
                value.validate()?;
                (value.id, Namespace::Source, value.conversation)
            }
            Record::TargetUse(value) => {
                value.validate()?;
                (value.id, Namespace::Conversation, value.conversation)
            }
            Record::TargetState(value) => {
                value.validate()?;
                (value.id, Namespace::Conversation, value.conversation)
            }
            Record::RequestEvidence(fact) => {
                fact.validate_shape()?;
                (fact.id, Namespace::Conversation, fact.conversation)
            }
            Record::Turn(turn) => {
                Self::validate_turn(turn)?;
                (turn.id, Namespace::Conversation, turn.conversation)
            }
            Record::Source(source) => {
                Self::validate_source_facts(source)?;
                (source.id, Namespace::Source, source.conversation)
            }
            Record::Capture(capture) => {
                capture.facts.validate()?;
                ensure!(
                    capture.id == capture.facts.operation.value() && !capture.turn.is_nil(),
                    "invalid historical capture identity"
                );
                (capture.id, Namespace::Source, capture.conversation)
            }
            Record::NormalizedText(source) => {
                source.validate()?;
                (source.id, Namespace::Source, source.conversation)
            }
            Record::ArchivedNormalizedSource(source) => {
                source.validate()?;
                (source.id, Namespace::Source, source.conversation)
            }
            Record::NotebookPlan(plan) => {
                plan.validate()?;
                (plan.id, Namespace::Conversation, plan.conversation)
            }
            Record::NotebookStage(stage) => {
                stage.validate()?;
                (stage.id, Namespace::Conversation, stage.conversation)
            }
            Record::DevelopmentCapture(capture) => {
                capture.validate()?;
                (capture.id, Namespace::Source, capture.conversation)
            }
            Record::ResidentCapture(capture) => {
                capture.validate()?;
                (capture.id, Namespace::Source, capture.conversation)
            }
            Record::LegacyCapture(capture) => {
                capture.validate()?;
                (capture.id, Namespace::Source, capture.conversation)
            }
            Record::OutcomeFact(fact) => {
                intent::validate_settlement_schema(envelope.domain_schema_version, fact)?;
                ensure!(
                    !fact.id.is_nil()
                        && !fact.turn.is_nil()
                        && (matches!(
                            fact.outcome,
                            Outcome::Failed | Outcome::Canceled | Outcome::ReconcileRequired
                        ) || (fact.outcome == Outcome::Completed
                            && envelope.domain_schema_version == 2
                            && fact.settlement.as_ref().is_some_and(|settlement| {
                                settlement.state == IntentSettlementState::VerifiedSubmitted
                            }))),
                    "invalid attempt outcome fact"
                );
                (fact.id, Namespace::Conversation, fact.conversation)
            }
            Record::Binding(binding) => {
                Self::validate_observation(&binding.receipt.source)?;
                ensure!(
                    binding.id
                        == Self::binding_id(
                            binding.receipt.observed_document,
                            binding.receipt.observed_page
                        )
                        && binding.conversation == binding.receipt.conversation,
                    "binding payload identity mismatch"
                );
                (binding.id, Namespace::Conversation, binding.conversation)
            }
            Record::Export(export) => {
                export.validate_attempt()?;
                (export.id, Namespace::ExportAssociation, export.conversation)
            }
            Record::Receipt(receipt) => {
                marked_question::validate_receipt_shape(envelope, receipt)?;
                ensure!(
                    crate::storage::valid_digest(&receipt.fingerprint)
                        && !receipt.acknowledgment.applied_root_revision.is_nil()
                        && !receipt.acknowledgment.operation.is_nil(),
                    "invalid operation acknowledgment"
                );
                (
                    Self::receipt_id(receipt.acknowledgment.operation),
                    Namespace::Conversation,
                    receipt.acknowledgment.conversation,
                )
            }
        };
        ensure!(
            id == envelope.record_id && namespace == envelope.namespace && !conversation.is_nil(),
            "domain envelope identity mismatch"
        );
        let mut media = match &record {
            Record::SourceTarget(value) => value.media(),
            Record::RegionSource(value) => value.media(),
            Record::ArchivedNormalizedSource(source) => vec![source.media.clone()],
            Record::Source(source) => vec![source.image.clone()],
            Record::Capture(capture) => capture.facts.media()?,
            Record::LegacyCapture(capture) => capture.media()?,
            Record::DevelopmentCapture(capture) => capture.media()?,
            Record::ResidentCapture(capture) => capture.media()?,
            Record::Receipt(receipt) => receipt
                .admitted_intent
                .as_ref()
                .map(|i| i.media.clone())
                .unwrap_or_else(|| {
                    marked_question::receipt_overview_media(
                        receipt,
                        !envelope.media_descriptors.is_empty(),
                    )
                    .cloned()
                    .into_iter()
                    .collect()
                }),
            Record::OutcomeFact(fact) => fact
                .settlement
                .as_ref()
                .map(|s| s.media.clone())
                .unwrap_or_default(),
            _ => vec![],
        };
        if let Record::Source(source) = &record {
            if let Some(parent) = &source.parent {
                if parent.sha256 != source.image.sha256 {
                    media.push(parent.clone());
                }
            }
        }
        media.sort_by(|a, b| a.sha256.cmp(&b.sha256));
        let mut declared = envelope.media_descriptors.clone();
        declared.sort_by(|a, b| a.sha256.cmp(&b.sha256));
        ensure!(declared == media, "domain media descriptors mismatch");
        Ok(record)
    }
    fn live_root(
        &self,
        conversation: Uuid,
        expected: Option<&ExpectedHeads>,
    ) -> Result<(Envelope, Root)> {
        self.complete_store()?;
        let heads = self.store.heads(Namespace::Conversation, conversation)?;
        if expected.is_some_and(|expected| {
            heads.iter().map(|e| e.revision_id).collect::<BTreeSet<_>>() != expected.0
        }) {
            return Err(anyhow::Error::new(crate::storage::conditional::Refused))
                .context("stale conversation heads");
        }
        if heads.len() > 1 {
            return Err(Conflict {
                heads: heads.iter().map(|e| e.revision_id).collect(),
            }
            .into());
        }
        let envelope = heads.into_iter().next().context("conversation absent")?;
        match Self::decode(&envelope)? {
            Record::Root(root) if root.id == conversation => Ok((envelope, root)),
            _ => bail!("invalid conversation root"),
        }
    }
    fn fingerprint(value: &impl Serialize) -> Result<String> {
        Ok(digest(&serde_json::to_vec(value)?))
    }
    fn replay(&self, operation: Uuid, fingerprint: &str) -> Result<Option<WriteResult>> {
        self.complete_store()?;
        ensure!(!operation.is_nil(), "nil domain operation identity");
        ensure!(!operation.is_nil(), "nil operation identity");
        let Some(e) = self
            .store
            .value(Namespace::Conversation, Self::receipt_id(operation))?
        else {
            return Ok(None);
        };
        let Record::Receipt(receipt) = Self::decode(&e)? else {
            bail!("invalid operation receipt");
        };
        ensure!(
            receipt.fingerprint == fingerprint,
            "operation fingerprint conflict"
        );
        ensure!(
            receipt.acknowledgment.operation == operation,
            "operation receipt identity mismatch"
        );
        let current_binding = match receipt.acknowledgment.binding {
            Some(id) => self.store.heads(Namespace::Conversation, id)?,
            None => vec![],
        };
        Ok(Some(WriteResult {
            current_root: self
                .store
                .heads(Namespace::Conversation, receipt.acknowledgment.conversation)?,
            current_binding,
            historical: receipt.acknowledgment,
        }))
    }
    fn publish(
        &self,
        operation: Uuid,
        fingerprint: String,
        root: Envelope,
        records: Vec<Envelope>,
        binding: Option<Uuid>,
    ) -> Result<WriteResult> {
        self.publish_observed(operation, fingerprint, root, records, binding)
            .map(|(result, _)| result)
    }
    fn publish_observed(
        &self,
        operation: Uuid,
        fingerprint: String,
        root: Envelope,
        records: Vec<Envelope>,
        binding: Option<Uuid>,
    ) -> Result<(WriteResult, bool)> {
        self.publish_with_capture(
            operation,
            fingerprint,
            root,
            records,
            binding,
            None,
            None,
            None,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn publish_with_capture(
        &self,
        operation: Uuid,
        fingerprint: String,
        root: Envelope,
        mut records: Vec<Envelope>,
        binding: Option<Uuid>,
        captured: Option<&crate::storage::captured::Captured>,
        published: Option<&mut Vec<Envelope>>,
        marked_question: Option<marked_question::MarkPublication>,
    ) -> Result<(WriteResult, bool)> {
        if self.store.source_target_generation()?.is_some() {
            let users = records
                .iter()
                .filter_map(|e| match Self::decode(e) {
                    Ok(Record::Turn(user))
                        if e.parents.is_empty()
                            && user.role == Role::User
                            && matches!(user.outcome, Outcome::Prepared | Outcome::Interpreted) =>
                    {
                        Some(user)
                    }
                    _ => None,
                })
                .collect::<Vec<_>>();
            for user in users {
                if records
                    .iter()
                    .any(|e| e.record_id == target::TargetUse::id(user.id))
                {
                    continue;
                }
                if user.mode == Mode::Reader
                    && user.outcome == Outcome::Prepared
                    && !user.sources.is_empty()
                {
                    records.extend(self.target_pending_records(&user)?);
                } else {
                    records.extend(self.target_inherited_records(&user)?);
                }
            }
        }
        let ack = Acknowledgment {
            operation,
            conversation: root.record_id,
            records: records.iter().map(|e| e.record_id).collect(),
            applied_root_revision: root.revision_id,
            binding,
        };
        let root_revision = root.revision_id;
        let fingerprint = if let Some(marked) = &marked_question {
            marked.evidence.fingerprint(&ack)?
        } else {
            fingerprint
        };
        let (mark, overview) = marked_question.map_or((None, None), |marked| {
            (Some(Box::new(marked.evidence)), marked.owned_overview)
        });
        let receipt = self.envelope(
            Namespace::Conversation,
            Self::receipt_id(operation),
            ExpectedHeads::default(),
            Record::Receipt(Receipt {
                fingerprint: fingerprint.clone(),
                acknowledgment: ack,
                admitted_intent: None,
                marked_question: mark,
            }),
            overview.into_iter().collect(),
        )?;
        records.push(root);
        records.push(receipt);
        if let Some(captured) = captured {
            let (_, fresh) = self
                .store
                .commit_captured(captured, records.clone(), true)?;
            ensure!(fresh, "Reader follow-up publication is historical");
            let result = self
                .replay(operation, &fingerprint)?
                .context("publication receipt unavailable")?;
            ensure!(
                result.historical.applied_root_revision == root_revision,
                "Reader follow-up publication receipt changed"
            );
            if let Some(published) = published {
                *published = records;
            }
            return Ok((result, true));
        }
        let observed = published.map(|output| (output, records.clone()));
        let result = self.store.commit_with_disposition(records, BTreeMap::new());
        // A committed-but-lost acknowledgment, or a concurrent identical winner,
        // is recognized before propagating stale-head/injected-error outcomes.
        if let Some(prior) = self.replay(operation, &fingerprint)? {
            // Ledger envelopes have fresh random revision/operation IDs above.
            // Only this call's successful commit is Fresh; an error after a
            // durable commit or a concurrent winner remains historical.
            let fresh = result.is_ok_and(|(_, changed)| changed)
                && prior.historical.applied_root_revision == root_revision;
            if let Some((output, records)) = observed.filter(|_| fresh) {
                *output = records;
            }
            return Ok((prior, fresh));
        }
        result?;
        bail!("committed operation receipt unavailable")
    }
    pub fn create(
        &self,
        conversation: Uuid,
        operation: Uuid,
        created_ms: u64,
    ) -> Result<WriteResult> {
        ensure!(!conversation.is_nil(), "nil conversation identity");
        let fingerprint = Self::fingerprint(&("create", conversation, created_ms))?;
        if let Some(prior) = self.replay(operation, &fingerprint)? {
            return Ok(prior);
        }
        let root = self.envelope(
            Namespace::Conversation,
            conversation,
            ExpectedHeads::default(),
            Record::Root(Root {
                id: conversation,
                next_sequence: 0,
                binding: None,
                created_ms,
                updated_ms: created_ms,
            }),
            vec![],
        )?;
        self.publish(operation, fingerprint, root, vec![], None)
    }
    /// Stage exact bytes before an atomic source-use commit; staging is not visibility.
    pub fn stage_image(&self, media: &Media, reader: impl Read) -> Result<()> {
        media.validate()?;
        self.store.stage_blob(
            &ObjectRef {
                sha256: media.sha256.clone(),
                bytes: media.bytes,
            },
            reader,
        )
    }
    pub fn append(
        &self,
        operation: Uuid,
        expected: ExpectedHeads,
        turn: Turn,
        sources: Vec<ImageUse>,
    ) -> Result<WriteResult> {
        let fingerprint = Self::fingerprint(&("append", &turn, &sources))?;
        if let Some(prior) = self.replay(operation, &fingerprint)? {
            return Ok(prior);
        }
        self.append_unreplayed(operation, expected, turn, sources, fingerprint)
    }
    fn append_unreplayed(
        &self,
        operation: Uuid,
        expected: ExpectedHeads,
        turn: Turn,
        sources: Vec<ImageUse>,
        fingerprint: String,
    ) -> Result<WriteResult> {
        self.append_unreplayed_target(operation, expected, turn, sources, fingerprint, None)
    }
    fn append_unreplayed_target(
        &self,
        operation: Uuid,
        expected: ExpectedHeads,
        turn: Turn,
        sources: Vec<ImageUse>,
        fingerprint: String,
        about_user: Option<Uuid>,
    ) -> Result<WriteResult> {
        self.append_with_capture(
            operation,
            expected,
            turn,
            sources,
            fingerprint,
            about_user,
            None,
            false,
        )
    }

    pub(super) fn append_followup(
        &self,
        operation: Uuid,
        expected: ExpectedHeads,
        turn: Turn,
        captured: Option<&mut crate::storage::captured::Captured>,
        about_user: Option<Uuid>,
    ) -> Result<WriteResult> {
        ensure!(
            self.expected(Namespace::Conversation, Self::receipt_id(operation))?
                .0
                .is_empty(),
            "Reader follow-up append is historical"
        );
        let sources: Vec<ImageUse> = vec![];
        let fingerprint = if let Some(user) = about_user {
            Self::fingerprint(&("append-target-answer-v1", &turn, user))?
        } else {
            Self::fingerprint(&("append", &turn, &sources))?
        };
        self.append_with_capture(
            operation,
            expected,
            turn,
            sources,
            fingerprint,
            about_user,
            captured,
            true,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn append_with_capture(
        &self,
        operation: Uuid,
        expected: ExpectedHeads,
        turn: Turn,
        sources: Vec<ImageUse>,
        fingerprint: String,
        about_user: Option<Uuid>,
        captured: Option<&mut crate::storage::captured::Captured>,
        fresh_only: bool,
    ) -> Result<WriteResult> {
        Self::validate_append_input(&turn, &sources)?;
        let turn_text = turn.text.clone();
        let (_, root) = match self.live_root(turn.conversation, Some(&expected)) {
            Ok(root) => root,
            Err(error) => {
                // An identical winner can commit after the initial receipt read
                // but before this root read. Recover only its exact receipt;
                // changed operations and unrelated stale heads still refuse.
                if let Some(prior) = self.replay(operation, &fingerprint)? {
                    ensure!(!fresh_only, "Reader follow-up append is historical");
                    return Ok(prior);
                }
                return Err(error);
            }
        };
        let batch = self.prepare_append(expected, turn, sources, root)?;
        let mut records = batch.records;
        if let Some(user) = about_user {
            records.extend(self.target_presentation_records(
                user,
                turn_text.as_deref().context("target answer text absent")?,
            )?);
        }
        let mut published = Vec::new();
        let (result, fresh) = self.publish_with_capture(
            operation,
            fingerprint,
            batch.root,
            records,
            batch.binding,
            captured.as_deref(),
            Some(&mut published),
            None,
        )?;
        ensure!(
            !fresh_only || fresh,
            "Reader follow-up append is historical or uncertain"
        );
        if let Some(capture) = captured {
            capture.advance(published)?;
        }
        Ok(result)
    }

    fn validate_append_input(turn: &Turn, sources: &[ImageUse]) -> Result<()> {
        ensure!(
            !turn.id.is_nil() && !turn.exchange.is_nil(),
            "nil turn identity"
        );
        ensure!(sources.len() <= MAX_ITEMS, "too many source uses");
        ensure!(turn.sequence == 0, "caller must not allocate chronology");
        Self::validate_turn(turn)
    }

    /// Prepare the records once so a submitter can retain the revisions from its own commit.
    fn prepare_append(
        &self,
        expected: ExpectedHeads,
        mut turn: Turn,
        sources: Vec<ImageUse>,
        mut root: Root,
    ) -> Result<AppendBatch> {
        turn.sequence = root.next_sequence;
        root.next_sequence = root
            .next_sequence
            .checked_add(1)
            .context("sequence exhausted")?;
        root.updated_ms = turn.updated_ms;
        let source_ids = sources.iter().map(|s| s.id).collect::<BTreeSet<_>>();
        ensure!(
            source_ids.len() == sources.len(),
            "duplicate source use identity"
        );
        ensure!(
            sources
                .iter()
                .map(|source| source.ordinal)
                .collect::<BTreeSet<_>>()
                .len()
                == sources.len(),
            "duplicate image order"
        );
        let links = turn.sources.iter().copied().collect::<BTreeSet<_>>();
        ensure!(
            links.len() == turn.sources.len() && source_ids.is_subset(&links),
            "source links mismatch"
        );
        for linked in links.difference(&source_ids) {
            let e = self
                .store
                .value(Namespace::Source, *linked)?
                .context("existing source reference absent")?;
            let conversation = match Self::decode(&e)? {
                Record::Source(source) => source.conversation,
                Record::Capture(capture) => capture.conversation,
                Record::NormalizedText(source) => source.conversation,
                Record::RegionSource(source) => source.conversation,
                Record::ArchivedNormalizedSource(source) => source.conversation,
                Record::LegacyCapture(capture) => capture.conversation,
                Record::DevelopmentCapture(capture) => capture.conversation,
                Record::ResidentCapture(capture) => capture.conversation,
                _ => bail!("invalid existing source reference"),
            };
            ensure!(
                conversation == turn.conversation,
                "source outside conversation"
            );
        }
        self.validate_correction_target(&turn)?;
        let mut records = Vec::new();
        for source in sources {
            Self::validate_source(&source, &turn)?;
            let mut media = vec![source.image.clone()];
            if let Some(parent) = &source.parent {
                if parent.sha256 != source.image.sha256 {
                    media.push(parent.clone());
                }
            }
            records.push(self.envelope(
                Namespace::Source,
                source.id,
                ExpectedHeads::default(),
                Record::Source(source),
                media,
            )?);
        }
        let sequence = turn.sequence;
        let turn = self.envelope(
            Namespace::Conversation,
            turn.id,
            ExpectedHeads::default(),
            Record::Turn(turn),
            vec![],
        )?;
        let turn_revision = turn.revision_id;
        records.push(turn);
        let binding = root.binding;
        let envelope = self.envelope(
            Namespace::Conversation,
            root.id,
            expected,
            Record::Root(root),
            vec![],
        )?;
        Ok(AppendBatch {
            root: envelope,
            records,
            binding,
            sequence,
            turn_revision,
        })
    }
    /// Prepare explicitly synthetic SDK fixture evidence; never grants native authority.
    pub fn prepare_sdk_fixture(
        &self,
        operation: Uuid,
        expected_root: ExpectedHeads,
        mut turn: Turn,
        batch: &remarkable_open_sdk::capture::CapturedBatch,
    ) -> Result<PreparedSdkCapture> {
        ensure!(
            turn.role == Role::User
                && turn.outcome == Outcome::Prepared
                && turn.sequence == 0
                && turn.sources.is_empty(),
            "invalid SDK fixture request"
        );
        Self::validate_turn(&turn)?;
        let facts = capture_facts::HistoricalCapture::from_batch(batch)?;
        let capture = CaptureEvidence {
            id: facts.operation.value(),
            conversation: turn.conversation,
            turn: turn.id,
            facts,
        };
        turn.sources = vec![capture.id];
        let fingerprint = Self::fingerprint(&("prepare-sdk-fixture", &turn, &capture))?;
        if self.replay(operation, &fingerprint)?.is_some() {
            return self.stored_sdk_images(capture.id);
        }
        let (_, mut root) = self.live_root(turn.conversation, Some(&expected_root))?;
        self.validate_correction_target(&turn)?;
        let media = capture.facts.media()?;
        // Original SDK bytes are staged unchanged; no recreated image encoding.
        for image in std::iter::once(batch.native_parent()).chain(batch.images()) {
            let descriptor = Media {
                sha256: image
                    .sha256()
                    .iter()
                    .map(|byte| format!("{byte:02x}"))
                    .collect(),
                bytes: image.bytes().len() as u64,
                media_type: image.mime().into(),
            };
            let [width, height] = image.dimensions();
            Self::validate_image_bytes(&descriptor, image.bytes(), width, height)?;
        }
        for image in std::iter::once(batch.native_parent()).chain(batch.images()) {
            let descriptor = Media {
                sha256: image
                    .sha256()
                    .iter()
                    .map(|byte| format!("{byte:02x}"))
                    .collect(),
                bytes: image.bytes().len() as u64,
                media_type: image.mime().into(),
            };
            self.stage_image(&descriptor, image.bytes())?;
        }
        turn.sequence = root.next_sequence;
        root.next_sequence = root
            .next_sequence
            .checked_add(1)
            .context("sequence exhausted")?;
        root.updated_ms = turn.updated_ms;
        let binding = root.binding;
        let turn_id = turn.id;
        let capture_id = capture.id;
        let records = vec![
            self.envelope(
                Namespace::Conversation,
                turn_id,
                ExpectedHeads::default(),
                Record::Turn(turn),
                vec![],
            )?,
            self.envelope(
                Namespace::Source,
                capture_id,
                ExpectedHeads::default(),
                Record::Capture(Box::new(capture)),
                media,
            )?,
        ];
        let root = self.envelope(
            Namespace::Conversation,
            root.id,
            expected_root,
            Record::Root(root),
            vec![],
        )?;
        self.publish(operation, fingerprint, root, records, binding)?;
        self.stored_sdk_images(capture_id)
    }
    /// Original facts and bytes only; restored records cannot become an SDK guard.
    pub fn stored_sdk_images(&self, capture_id: Uuid) -> Result<PreparedSdkCapture> {
        self.complete_store()?;
        let envelope = self
            .store
            .value(Namespace::Source, capture_id)?
            .context("historical capture absent")?;
        let Record::Capture(capture) = Self::decode(&envelope)? else {
            bail!("not an SDK capture record");
        };
        self.live_root(capture.conversation, None)?;
        let turn = self
            .store
            .value(Namespace::Conversation, capture.turn)?
            .context("capture turn absent")?;
        let Record::Turn(turn) = Self::decode(&turn)? else {
            bail!("invalid capture turn");
        };
        ensure!(
            turn.conversation == capture.conversation
                && turn.sources.contains(&capture.id)
                && turn.role == Role::User
                && matches!(turn.outcome, Outcome::Prepared | Outcome::Interpreted),
            "capture request is unavailable or terminal"
        );
        Self::sdk_images_from_evidence(*capture, |media| {
            self.store.read_object(&ObjectRef {
                sha256: media.sha256.clone(),
                bytes: media.bytes,
            })
        })
    }
    pub(super) fn sdk_images_from_evidence(
        capture: CaptureEvidence,
        mut load: impl FnMut(&Media) -> Result<Vec<u8>>,
    ) -> Result<PreparedSdkCapture> {
        let mut image_bytes = |image: &capture_facts::HistoricalImage,
                               ordinal|
         -> Result<PreparedSdkImage> {
            let media = image.media();
            let bytes = load(&media)?;
            Self::validate_image_bytes(&media, &bytes, image.dimensions[0], image.dimensions[1])?;
            Ok(PreparedSdkImage {
                ordinal,
                media,
                bytes,
            })
        };
        let native_parent = image_bytes(&capture.facts.native_parent, None)?;
        let images = capture
            .facts
            .images
            .iter()
            .enumerate()
            .map(|(ordinal, image)| image_bytes(image, Some(ordinal as u32)))
            .collect::<Result<Vec<_>>>()?;
        Ok(PreparedSdkCapture {
            turn: capture.turn,
            capture: capture.id,
            native_parent,
            images,
        })
    }
    /// Freeze the full inference batch before the caller may dispatch a provider.
    /// Retries use receipt/source records; no recapture or effect is performed.
    pub fn prepare_request(
        &self,
        operation: Uuid,
        expected: ExpectedHeads,
        turn: Turn,
        images: Vec<ImageInput>,
    ) -> Result<PreparedImages> {
        ensure!(
            turn.role == Role::User && turn.outcome == Outcome::Prepared,
            "preparation requires an unverified request"
        );
        ensure!(
            !images.is_empty() && images.len() <= MAX_ITEMS,
            "invalid inference batch bound"
        );
        let sources = images
            .iter()
            .map(|input| input.source.clone())
            .collect::<Vec<_>>();
        let fingerprint = Self::fingerprint(&("append", &turn, &sources))?;
        if self.replay(operation, &fingerprint)?.is_none() {
            self.live_root(turn.conversation, Some(&expected))?;
            for input in &images {
                Self::validate_source(&input.source, &turn)?;
                Self::validate_image_bytes(
                    &input.source.image,
                    &input.bytes,
                    input.source.width,
                    input.source.height,
                )?;
                match (
                    &input.source.parent,
                    input.source.parent_dimensions,
                    &input.parent_bytes,
                ) {
                    (Some(media), Some([width, height]), Some(bytes)) => {
                        Self::validate_image_bytes(media, bytes, width, height)?
                    }
                    (None, None, None) => {}
                    _ => bail!("complete parent bytes required for preparation"),
                }
            }
            for input in &images {
                self.stage_image(&input.source.image, &input.bytes[..])?;
                if let (Some(media), Some(bytes)) = (&input.source.parent, &input.parent_bytes) {
                    self.stage_image(media, &bytes[..])?;
                }
            }
            self.append(operation, expected, turn.clone(), sources)?;
        }
        self.prepared_images(turn.id)
    }
    fn validate_image_bytes(media: &Media, bytes: &[u8], width: u32, height: u32) -> Result<()> {
        media.validate()?;
        ensure!(
            media.bytes == bytes.len() as u64 && media.sha256 == digest(bytes),
            "image content identity mismatch"
        );
        let format = match media.media_type.as_str() {
            "image/png" => image::ImageFormat::Png,
            "image/jpeg" => image::ImageFormat::Jpeg,
            _ => bail!("unsupported inference image MIME"),
        };
        let dimensions = image::ImageReader::with_format(std::io::Cursor::new(bytes), format)
            .into_dimensions()?;
        ensure!(dimensions == (width, height), "image dimensions mismatch");
        const MAX_DECODED_BYTES: u64 = 32 * 1024 * 1024;
        ensure!(
            width <= 8192
                && height <= 8192
                && u64::from(width)
                    .checked_mul(u64::from(height))
                    .and_then(|n| n.checked_mul(4))
                    .is_some_and(|n| n <= MAX_DECODED_BYTES),
            "inference image exceeds decoded bound"
        );
        let mut limits = image::Limits::default();
        limits.max_image_width = Some(8192);
        limits.max_image_height = Some(8192);
        limits.max_alloc = Some(MAX_DECODED_BYTES);
        let mut reader = image::ImageReader::with_format(std::io::Cursor::new(bytes), format);
        reader.limits(limits);
        let decoded = reader
            .decode()
            .context("inference image pixels unavailable")?;
        ensure!(
            (decoded.width(), decoded.height()) == dimensions,
            "decoded image dimensions changed"
        );
        Ok(())
    }
    pub fn prepared_images(&self, turn: Uuid) -> Result<PreparedImages> {
        self.complete_store()?;
        let e = self
            .store
            .value(Namespace::Conversation, turn)?
            .context("prepared request absent")?;
        let Record::Turn(turn) = Self::decode(&e)? else {
            bail!("invalid request record");
        };
        self.live_root(turn.conversation, None)?;
        ensure!(
            turn.role == Role::User
                && matches!(turn.outcome, Outcome::Prepared | Outcome::Interpreted),
            "request batch is terminal"
        );
        let mut ordered = Vec::new();
        let mut ordinals = BTreeSet::new();
        for id in &turn.sources {
            let e = self
                .store
                .value(Namespace::Source, *id)?
                .context("request source absent")?;
            let Record::Source(source) = Self::decode(&e)? else {
                bail!("invalid source record");
            };
            ensure!(
                source.conversation == turn.conversation
                    && source.turn == turn.id
                    && ordinals.insert(source.ordinal),
                "ambiguous request batch"
            );
            let bytes = self.image(*id)?;
            Self::validate_image_bytes(&source.image, &bytes, source.width, source.height)?;
            ordered.push((source.ordinal, *id, bytes));
        }
        ordered.sort_by_key(|(ordinal, _, _)| *ordinal);
        ensure!(!ordered.is_empty(), "empty prepared batch");
        Ok(PreparedImages {
            turn: turn.id,
            images: ordered
                .into_iter()
                .map(|(_, id, bytes)| (id, bytes))
                .collect(),
        })
    }
    fn validate_correction_target(&self, turn: &Turn) -> Result<()> {
        if let Some(corrected) = turn.correction_of {
            let envelope = self
                .store
                .value(Namespace::Conversation, corrected)?
                .context("correction target absent")?;
            let Record::Turn(original) = Self::decode(&envelope)? else {
                bail!("invalid correction target");
            };
            ensure!(
                original.conversation == turn.conversation && turn.role == Role::User,
                "correction outside conversation"
            );
        }
        Ok(())
    }
    fn validate_turn(turn: &Turn) -> Result<()> {
        ensure!(
            !turn.id.is_nil() && !turn.conversation.is_nil() && !turn.exchange.is_nil(),
            "nil turn identity"
        );
        ensure!(
            turn.sources.len() <= MAX_ITEMS
                && turn.sources.iter().all(|id| !id.is_nil())
                && turn.sources.iter().copied().collect::<BTreeSet<_>>().len()
                    == turn.sources.len(),
            "invalid source links"
        );
        ensure!(
            turn.correction_of
                .is_none_or(|id| !id.is_nil() && id != turn.id),
            "invalid correction identity"
        );
        ensure!(
            turn.text.as_ref().is_none_or(|s| !s.is_empty()),
            "empty recorded text"
        );
        match turn.outcome {
            Outcome::Prepared => ensure!(turn.text.is_none(), "prepared text is unverified"),
            Outcome::Interpreted => ensure!(
                turn.role == Role::User && turn.text.is_some(),
                "invalid interpreted request"
            ),
            Outcome::Generated => ensure!(
                turn.role == Role::Assistant && turn.text.is_some(),
                "invalid generated draft"
            ),
            Outcome::AwaitingPage {
                document,
                page,
                ref prewrite,
            } => ensure!(
                turn.role == Role::Assistant
                    && turn.mode == Mode::Reader
                    && turn.text.is_some()
                    && !document.is_nil()
                    && !page.is_nil()
                    && prewrite.as_ref().is_none_or(|proof| {
                        !proof.binding_revision.is_nil()
                            && !proof.question.is_nil()
                            && proof.question != turn.id
                            && !proof.question_revision.is_nil()
                            && crate::storage::valid_digest(&proof.scene_sha256)
                    }),
                "invalid undelivered Reader answer"
            ),
            Outcome::Clarification => ensure!(
                turn.role == Role::Assistant
                    && turn.mode == Mode::Writer
                    && turn.text.is_some()
                    && turn.sources.is_empty()
                    && turn.correction_of.is_none(),
                "invalid Writer clarification"
            ),
            Outcome::Completed => {
                let evidence = turn
                    .completion
                    .as_ref()
                    .context("completed turn lacks verification evidence")?;
                ensure!(
                    turn.role == Role::Assistant
                        && turn.text.as_deref() == Some(evidence.exact_text.as_str())
                        && !evidence.exact_text.is_empty(),
                    "completion text mismatch"
                );
                ensure!(
                    !evidence.native_operation.is_nil() && !evidence.procedure.is_empty(),
                    "incomplete completion evidence"
                );
                Self::validate_observation(&evidence.observation)?;
            }
            _ => {}
        }
        ensure!(
            turn.outcome == Outcome::Completed || turn.completion.is_none(),
            "verification on noncompleted turn"
        );
        Ok(())
    }
    fn validate_source(source: &ImageUse, turn: &Turn) -> Result<()> {
        ensure!(
            !source.id.is_nil()
                && source.conversation == turn.conversation
                && source.turn == turn.id,
            "source identity mismatch"
        );
        Self::validate_source_facts(source)
    }
    fn validate_source_facts(source: &ImageUse) -> Result<()> {
        ensure!(
            !source.id.is_nil() && !source.conversation.is_nil() && !source.turn.is_nil(),
            "nil source use identity"
        );
        Self::validate_observation(&source.observation)?;
        if let Some(order) = &source.stock_page_order {
            let revision = digest(&serde_json::to_vec(order)?);
            ensure!(
                source.purpose == "writer-saved-source"
                    && source.observation.evidence_procedure == settlement::STOCK_READER_ORIGIN
                    && source.observation.capability_revision == settlement::STOCK_READER_ORIGIN
                    && order.len() <= remarkable_open_sdk::native_adapter::MAX_PAGES
                    && order.contains(&source.observation.page)
                    && order.iter().all(|page| !page.is_nil())
                    && order.iter().collect::<BTreeSet<_>>().len() == order.len()
                    && source.observation.order_revision.as_deref() == Some(revision.as_str()),
                "stock Writer source page order differs"
            );
        }
        ensure!(
            source.width > 0 && source.height > 0 && !source.purpose.is_empty(),
            "invalid source image geometry"
        );
        ensure!(
            source.transform.iter().all(|v| v.is_finite()),
            "invalid viewport transform"
        );
        let [a, b, c, d, _, _] = source.transform;
        let determinant = a * d - b * c;
        ensure!(
            determinant.is_finite() && determinant != 0.0,
            "singular viewport transform"
        );
        if let Some(target) = source.target {
            ensure!(
                target
                    .iter()
                    .all(|v| v.is_finite() && (0.0..=1.0).contains(v)),
                "invalid normalized target"
            );
        }
        ensure!(
            source.crop.is_some() == source.parent.is_some()
                && source.parent_dimensions.is_some() == source.parent.is_some(),
            "crop requires parent provenance"
        );
        if let (Some([x, y, width, height]), Some([parent_width, parent_height])) =
            (source.crop, source.parent_dimensions)
        {
            ensure!(
                width > 0
                    && height > 0
                    && x.checked_add(width)
                        .is_some_and(|right| right <= parent_width)
                    && y.checked_add(height)
                        .is_some_and(|bottom| bottom <= parent_height),
                "crop outside parent"
            );
        }
        source.image.validate()?;
        if let Some(parent) = &source.parent {
            parent.validate()?;
            if parent.sha256 == source.image.sha256 {
                ensure!(
                    parent == &source.image,
                    "inconsistent parent content identity"
                );
            }
        }
        Ok(())
    }
    fn validate_observation(o: &SourceObservation) -> Result<()> {
        ensure!(
            !o.document.is_nil()
                && !o.page.is_nil()
                && !o.session.is_empty()
                && !o.visit.is_empty(),
            "incomplete source identity"
        );
        ensure!(
            !o.capability_revision.is_empty() && !o.evidence_procedure.is_empty(),
            "missing capability provenance"
        );
        Ok(())
    }
    /// Advance a recorded attempt; this records facts and never invokes an effect.
    pub fn advance(
        &self,
        operation: Uuid,
        expected_root: ExpectedHeads,
        expected_turn: ExpectedHeads,
        turn: Turn,
    ) -> Result<WriteResult> {
        self.advance_fact(operation, expected_root, expected_turn, turn, None, None)
    }

    pub(crate) fn interpret_installed_reader(
        &self,
        operation: Uuid,
        expected_root: ExpectedHeads,
        expected_turn: ExpectedHeads,
        turn: Turn,
        capture: Uuid,
        target: &crate::analysis::ReaderSelection,
    ) -> Result<WriteResult> {
        self.advance_fact(
            operation,
            expected_root,
            expected_turn,
            turn,
            None,
            Some((capture, target)),
        )
    }
    #[cfg(all(target_os = "linux", feature = "installed-resident-output"))]
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn interpret_captured_pdf(
        &self,
        root: ExpectedHeads,
        user: ExpectedHeads,
        turn: Turn,
        capture: Uuid,
        selection: Option<&crate::analysis::ReaderSelection>,
        prepared: &crate::storage::captured::Captured,
        marked: Option<marked_question::PreparedMark>,
    ) -> Result<(WriteResult, Vec<Envelope>)> {
        let mut published = Vec::new();
        let (result, _) = self.advance_with_capture(
            Uuid::new_v4(),
            root,
            user,
            turn,
            None,
            None,
            selection.map(|selection| (capture, selection)),
            Some(prepared),
            marked,
            Some(&mut published),
        )?;
        Ok((result, published))
    }
    /// Fact-only outcome recording. Never renders, navigates or replays effects.
    pub fn record_attempt_outcome(
        &self,
        operation: Uuid,
        expected_root: ExpectedHeads,
        expected_turn: ExpectedHeads,
        turn: Turn,
        reason: AttemptReason,
    ) -> Result<WriteResult> {
        ensure!(
            matches!(
                turn.outcome,
                Outcome::Failed | Outcome::Canceled | Outcome::ReconcileRequired
            ),
            "attempt outcome must remain unverified"
        );
        self.advance_fact(
            operation,
            expected_root,
            expected_turn,
            turn,
            Some(reason),
            None,
        )
    }

    pub(crate) fn fail_reader_follow_up_preparation(
        &self,
        expected_root: ExpectedHeads,
        expected_turn: ExpectedHeads,
        mut request: Turn,
        failure: &crate::conversation_feedback::ReaderFailure,
    ) -> Result<WriteResult> {
        ensure!(
            SubmittedUser::matches_reader(&request)
                && failure.reason == AttemptReason::RequestFailed,
            "unexpected Reader follow-up"
        );
        request.outcome = Outcome::Failed;
        self.advance_with_capture(
            crate::writer::stage(request.exchange, "reader-failure"),
            expected_root,
            expected_turn,
            request,
            Some(AdvanceReason::ReaderFollowupPreparationFailed(
                failure.message,
            )),
            None,
            None,
            None,
            None,
            None,
        )
        .map(|(result, _)| result)
    }

    #[cfg(target_os = "linux")]
    /// Settle only the pending root from this live request after a confirmed
    /// return to the source and a text refusal before insertion or typing.
    pub(crate) fn record_restored_page_output_unavailable(
        &self,
        operation: Uuid,
        pending_root: ExpectedHeads,
        expected_turn: ExpectedHeads,
        turn: Turn,
    ) -> Result<()> {
        self.advance_with_capture(
            operation,
            pending_root,
            expected_turn,
            turn,
            Some(AdvanceReason::RestoredPageOutputUnavailable),
            None,
            None,
            None,
            None,
            None,
        )?;
        Ok(())
    }
    fn advance_fact(
        &self,
        operation: Uuid,
        expected_root: ExpectedHeads,
        expected_turn: ExpectedHeads,
        turn: Turn,
        reason: Option<AttemptReason>,
        resident_target: Option<(Uuid, &crate::analysis::ReaderSelection)>,
    ) -> Result<WriteResult> {
        self.advance_with_capture(
            operation,
            expected_root,
            expected_turn,
            turn,
            reason.map(AdvanceReason::Ordinary),
            None,
            resident_target,
            None,
            None,
            None,
        )
        .map(|(result, _)| result)
    }

    pub(super) fn complete_followup(
        &self,
        operation: Uuid,
        root: ExpectedHeads,
        draft: ExpectedHeads,
        turn: Turn,
        captured: &crate::storage::captured::Captured,
    ) -> Result<WriteResult> {
        self.advance_with_capture(
            operation,
            root,
            draft,
            turn,
            None,
            None,
            None,
            Some(captured),
            None,
            None,
        )
        .map(|(result, _)| result)
    }

    fn attempt_outcome_id(operation: Uuid) -> Uuid {
        Uuid::new_v5(
            &Uuid::NAMESPACE_URL,
            format!("urn:remarkable-buddies:outcome:v1:{operation}").as_bytes(),
        )
    }

    #[cfg(target_os = "linux")]
    pub(crate) fn record_resident_output_pending(
        &self,
        operation: Uuid,
        root: ExpectedHeads,
        expected_turn: ExpectedHeads,
        turn: Turn,
    ) -> Result<PendingResidentReaderOutput> {
        self.publish_reader_output_pending(operation, root, expected_turn, turn, None)
            .map(|(pending, _)| pending)
    }

    #[cfg(target_os = "linux")]
    fn publish_reader_output_pending(
        &self,
        operation: Uuid,
        root: ExpectedHeads,
        expected_turn: ExpectedHeads,
        turn: Turn,
        captured: Option<&crate::storage::captured::Captured>,
    ) -> Result<(PendingResidentReaderOutput, Vec<Envelope>)> {
        ensure!(
            turn.role == Role::Assistant
                && turn.mode == Mode::Reader
                && turn.outcome == Outcome::ReconcileRequired,
            "invalid pending resident Reader turn"
        );
        #[cfg(feature = "installed-resident-output")]
        let turn_id = turn.id;
        let mut published = Vec::new();
        let (write, _) = self.advance_with_capture(
            operation,
            root,
            expected_turn,
            turn,
            Some(AdvanceReason::Ordinary(AttemptReason::OutputPending)),
            None,
            None,
            captured,
            None,
            cfg!(feature = "installed-resident-output").then_some(&mut published),
        )?;
        #[cfg(feature = "installed-resident-output")]
        let revisions = {
            // The acknowledgment names record IDs. The original commit
            // supplies their revisions independently of the outer operation.
            let revision = |id| {
                published
                    .iter()
                    .find(|head| head.namespace == Namespace::Conversation && head.record_id == id)
                    .map(|head| head.revision_id)
            };
            revision(turn_id).zip(revision(Self::attempt_outcome_id(operation)))
        };
        Ok((
            PendingResidentReaderOutput {
                acknowledgment: write.historical,
                #[cfg(feature = "installed-resident-output")]
                revisions,
            },
            published,
        ))
    }

    #[cfg(all(target_os = "linux", feature = "installed-resident-output"))]
    pub(crate) fn complete_saved_reader_output(
        &self,
        original: &PendingResidentReaderOutput,
        binding_revision: Uuid,
        render_session: &str,
        render_profile: &str,
        observation: SourceObservation,
        answer: &str,
    ) -> Result<Uuid> {
        // The page binding survives a restart. Each new answer belongs to the
        // session that rendered it and must be observed in that same session.
        ensure!(
            observation.session == render_session
                && observation.capability_revision == render_profile,
            "Reader save came from a different render session or profile"
        );
        let pending = &original.acknowledgment;
        let (draft_revision, fact_revision) = original
            .revisions
            .context("Reader save original revisions absent")?;
        let captured = self
            .store
            .capture(pending.conversation, evidence::matches)?;
        let head = |id| {
            captured
                .records
                .iter()
                .map(|(head, _)| head)
                .find(|head| head.namespace == Namespace::Conversation && head.record_id == id)
        };
        let receipt =
            head(Self::receipt_id(pending.operation)).context("Reader save receipt absent")?;
        ensure!(
            matches!(Self::decode(receipt)?, Record::Receipt(receipt)
                if &receipt.acknowledgment == pending && receipt.admitted_intent.is_none())
                && receipt.actor_id == self.store.actor_id,
            "Reader save did not originate from this Store actor"
        );
        let origin = if render_profile == crate::device::stock_reader::PROCEDURE {
            ensure!(
                matches!(
                    observation.evidence_procedure.as_str(),
                    STOCK_READER_READBACK | STOCK_SUBMITTED_READBACK
                ),
                "Stock Reader save procedure differs"
            );
            render_profile
        } else {
            "installed-native-guarded-v1"
        };
        let binding = Self::binding_id(observation.document, observation.page);
        let binding_head = head(binding).context("Reader save binding absent")?;
        ensure!(
            pending.binding == Some(binding)
                && binding_head.revision_id == binding_revision
                && matches!(Self::decode(binding_head)?, Record::Binding(saved)
                    if saved.conversation == pending.conversation
                        && saved.receipt.acquisition.is_inserted()
                        && saved.receipt.evidence_origin == origin
                        && saved.receipt.observed_document == observation.document
                        && saved.receipt.observed_page == observation.page
                        && observation.content_revision.as_ref().is_some_and(|revision| revision != &saved.receipt.persisted_revision)),
            "Reader save binding changed"
        );
        let fact_id = Self::attempt_outcome_id(pending.operation);
        let fact = head(fact_id).context("Reader save pending fact absent")?;
        let Record::OutcomeFact(fact_record) = Self::decode(fact)? else {
            bail!("Reader save pending fact type differs");
        };
        ensure!(
            fact.revision_id == fact_revision
                && fact.actor_id == self.store.actor_id
                && fact_record.conversation == pending.conversation
                && fact_record.reason == AttemptReason::OutputPending
                && fact_record.outcome == Outcome::ReconcileRequired
                && fact_record.settlement.is_none()
                && pending.records.contains(&fact_id)
                && pending.records.contains(&fact_record.turn),
            "Reader save pending fact differs"
        );
        let draft = head(fact_record.turn).context("Reader save pending draft absent")?;
        let Record::Turn(mut turn) = Self::decode(draft)? else {
            bail!("Reader save pending draft type differs");
        };
        ensure!(
            draft.revision_id == draft_revision
                && draft.actor_id == self.store.actor_id
                && turn.conversation == pending.conversation
                && turn.text.as_deref() == Some(answer),
            "Reader save pending assistant changed"
        );
        turn.outcome = Outcome::Completed;
        let now: u64 = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)?
            .as_millis()
            .try_into()?;
        turn.updated_ms = turn.updated_ms.max(now);
        turn.completion = Some(CompletionEvidence {
            native_operation: pending.operation,
            exact_text: answer.into(),
            procedure: observation.evidence_procedure.clone(),
            observation,
        });
        let (commit, _) = self.advance_with_capture(
            Uuid::new_v4(),
            ExpectedHeads([pending.applied_root_revision].into()),
            ExpectedHeads([draft.revision_id].into()),
            turn,
            Some(AdvanceReason::SavedResidentReaderOutput),
            None,
            None,
            Some(&captured),
            None,
            None,
        )?;
        Ok(commit.historical.applied_root_revision)
    }

    /// Retain the failed request, its reason and the displayed reply in one commit.
    #[cfg(all(target_os = "linux", feature = "installed-resident-output"))]
    pub(crate) fn record_opened_reader_failure(
        &self,
        operation: Uuid,
        root: ExpectedHeads,
        expected_turn: ExpectedHeads,
        mut request: Turn,
        reason: AttemptReason,
    ) -> Result<WriteResult> {
        request.outcome = Outcome::Failed;
        self.advance_with_capture(
            operation,
            root,
            expected_turn,
            request,
            Some(AdvanceReason::OpenedReaderFailure(reason)),
            None,
            None,
            None,
            None,
            None,
        )
        .map(|(write, _)| write)
    }

    #[allow(clippy::too_many_arguments)]
    fn advance_with_capture(
        &self,
        operation: Uuid,
        expected_root: ExpectedHeads,
        expected_turn: ExpectedHeads,
        turn: Turn,
        reason: Option<AdvanceReason>,
        target: Option<(&target_source::SourceFrame, &target::Candidate)>,
        resident_target: Option<(Uuid, &crate::analysis::ReaderSelection)>,
        captured: Option<&crate::storage::captured::Captured>,
        marked: Option<marked_question::PreparedMark>,
        published: Option<&mut Vec<Envelope>>,
    ) -> Result<(WriteResult, Option<marked_question::FreshMarkedQuestion>)> {
        #[cfg(target_os = "linux")]
        let restored = matches!(&reason, Some(AdvanceReason::RestoredPageOutputUnavailable));
        #[cfg(not(target_os = "linux"))]
        let restored = false;
        #[cfg(all(target_os = "linux", feature = "installed-resident-output"))]
        let saved = matches!(&reason, Some(AdvanceReason::SavedResidentReaderOutput));
        #[cfg(not(all(target_os = "linux", feature = "installed-resident-output")))]
        let saved = false;
        #[cfg(all(target_os = "linux", feature = "installed-resident-output"))]
        let unwritten = matches!(&reason, Some(AdvanceReason::NoTypedAnswerKeyAttempted));
        #[cfg(not(all(target_os = "linux", feature = "installed-resident-output")))]
        let unwritten = false;
        #[cfg(all(target_os = "linux", feature = "installed-resident-output"))]
        let late_question = matches!(&reason, Some(AdvanceReason::ConfirmLateReaderQuestion));
        #[cfg(not(all(target_os = "linux", feature = "installed-resident-output")))]
        let late_question = false;
        let preparation = match &reason {
            Some(AdvanceReason::ReaderFollowupPreparationFailed(message)) => Some(*message),
            _ => None,
        };
        let local_reader_failure = preparation.is_some();
        #[cfg(all(target_os = "linux", feature = "installed-resident-output"))]
        let opened_reader_failure = matches!(&reason, Some(AdvanceReason::OpenedReaderFailure(_)));
        #[cfg(not(all(target_os = "linux", feature = "installed-resident-output")))]
        let opened_reader_failure = false;
        let reason = reason.and_then(|reason| match reason {
            #[cfg(all(target_os = "linux", feature = "installed-resident-output"))]
            AdvanceReason::OpenedReaderFailure(reason) => Some(reason),
            AdvanceReason::Ordinary(reason) => Some(reason),
            AdvanceReason::ReaderFollowupPreparationFailed(_) => Some(AttemptReason::RequestFailed),
            #[cfg(target_os = "linux")]
            AdvanceReason::RestoredPageOutputUnavailable => {
                Some(AttemptReason::NativeOutputUnavailable)
            }
            #[cfg(all(target_os = "linux", feature = "installed-resident-output"))]
            AdvanceReason::SavedResidentReaderOutput
            | AdvanceReason::NoTypedAnswerKeyAttempted
            | AdvanceReason::ConfirmLateReaderQuestion => None,
        });
        let fingerprint = if let Some((frame, candidate)) = target {
            frame.check(self)?;
            if let Some((capture, selection)) = resident_target {
                let resident = (capture, selection.center.normalized());
                Self::fingerprint(&(
                    "interpret-installed-source-target-v1",
                    &turn,
                    frame.source(),
                    candidate,
                    resident,
                ))?
            } else {
                Self::fingerprint(&(
                    "interpret-source-target-v1",
                    &turn,
                    frame.source(),
                    candidate,
                ))?
            }
        } else if let Some((capture, selection)) = resident_target {
            let target = (capture, selection.center.normalized());
            match selection.recognized_subject() {
                Some(subject) => Self::fingerprint(&(
                    "interpret-installed-reader-subject",
                    &turn,
                    target,
                    subject,
                ))?,
                None => Self::fingerprint(&("interpret-installed-reader", &turn, target))?,
            }
        } else if let Some(reason) = &reason {
            let operation_kind = if opened_reader_failure {
                "stock-reader-request-failure"
            } else if preparation == Some(crate::conversation_feedback::HISTORY_LIMIT) {
                "reader-follow-up-history-limit"
            } else if local_reader_failure {
                "reader-follow-up-preparation-failure"
            } else {
                "attempt-outcome"
            };
            Self::fingerprint(&(operation_kind, &turn, reason))?
        } else if unwritten {
            Self::fingerprint(&("no-typed-answer-key-attempted", &turn))?
        } else if late_question {
            Self::fingerprint(&("reader-late-question-save", &turn))?
        } else {
            Self::fingerprint(&("advance", &turn))?
        };
        if marked.is_some() {
            ensure!(
                self.store
                    .value(Namespace::Conversation, Self::receipt_id(operation))?
                    .is_none(),
                "marked question interpretation is historical"
            );
        } else if let Some(prior) = self.replay(operation, &fingerprint)? {
            ensure!(
                captured.is_none(),
                "Reader follow-up completion is historical"
            );
            return Ok((prior, None));
        }
        Self::validate_turn(&turn)?;
        let (_, mut root) = self.live_root(turn.conversation, Some(&expected_root))?;
        let envelope = self
            .store
            .value(Namespace::Conversation, turn.id)?
            .context("turn absent")?;
        ensure!(
            expected_turn.0 == BTreeSet::from([envelope.revision_id]),
            "stale turn heads"
        );
        let Record::Turn(original) = Self::decode(&envelope)? else {
            bail!("invalid turn record");
        };
        ensure!(
            original.id == turn.id
                && original.conversation == turn.conversation
                && original.exchange == turn.exchange
                && original.sequence == turn.sequence
                && original.role == turn.role
                && original.mode == turn.mode
                && original.sources == turn.sources
                && original.correction_of == turn.correction_of
                && original.created_ms == turn.created_ms,
            "immutable turn facts changed"
        );
        let permitted = matches!(
            (&original.outcome, &turn.outcome),
            (
                Outcome::Prepared,
                Outcome::Interpreted
                    | Outcome::Failed
                    | Outcome::Canceled
                    | Outcome::ReconcileRequired,
            ) | (
                Outcome::Generated,
                Outcome::AwaitingPage { .. }
                    | Outcome::Completed
                    | Outcome::Failed
                    | Outcome::Canceled
                    | Outcome::ReconcileRequired,
            )
        );
        let interpreted_reader_terminal = original.role == Role::User
            && original.mode == Mode::Reader
            && original.outcome == Outcome::Interpreted
            && original.text.is_some()
            && original.text == turn.text
            && original.completion.is_none()
            && turn.completion.is_none()
            && (original.id == crate::writer::stage(original.exchange, "composer-user")
                && operation == crate::writer::stage(original.id, "composer-page-outcome")
                && matches!(
                    (&turn.outcome, &reason),
                    (
                        Outcome::Failed,
                        Some(AttemptReason::NativeOutputUnavailable)
                    ) | (
                        Outcome::ReconcileRequired,
                        Some(AttemptReason::DeviceUncertain)
                    )
                )
                || local_reader_failure && turn.outcome == Outcome::Failed
                || matches!(
                    (&turn.outcome, &reason),
                    (Outcome::Failed, Some(AttemptReason::ProviderFailure))
                        | (Outcome::Canceled, Some(AttemptReason::Canceled))
                ));
        let explicit_reconciliation = original.outcome == Outcome::ReconcileRequired
            && matches!(
                (&turn.outcome, &reason),
                (
                    Outcome::Failed,
                    Some(AttemptReason::NoSuccessor | AttemptReason::InvalidSuccessor),
                ) | (
                    Outcome::ReconcileRequired,
                    Some(AttemptReason::SubmittedUnverified | AttemptReason::DeviceUncertain),
                )
            );
        let restored_page_refusal = restored
            && original.role == Role::Assistant
            && original.mode == Mode::Reader
            && original.outcome == Outcome::ReconcileRequired
            && turn.outcome == Outcome::Failed;
        let saved_reader_completion = saved
            && captured.is_some()
            && original.role == Role::Assistant
            && original.mode == Mode::Reader
            && original.outcome == Outcome::ReconcileRequired
            && turn.outcome == Outcome::Completed;
        ensure!(
            if restored {
                restored_page_refusal
            } else if saved {
                saved_reader_completion
            } else if late_question {
                captured.is_some()
                    && original.role == Role::Assistant
                    && original.mode == Mode::Reader
                    && matches!(
                        (&original.outcome, &turn.outcome),
                        (
                            Outcome::AwaitingPage { document, page, prewrite: None },
                            Outcome::AwaitingPage {
                                document: confirmed_document,
                                page: confirmed_page,
                                prewrite: Some(_),
                            }
                        ) if document == confirmed_document
                            && page == confirmed_page
                            && root.binding == Some(Self::binding_id(*document, *page))
                    )
                    && original.text == turn.text
                    && original.completion == turn.completion
                    && original.updated_ms == turn.updated_ms
            } else if unwritten {
                captured.is_some()
                    && original.role == Role::Assistant
                    && original.mode == Mode::Reader
                    && original.outcome == Outcome::ReconcileRequired
                    && original.text == turn.text
                    // A rejected first key preserves the question proof. A sent
                    // notice consumes it without claiming delivery of the answer.
                    && matches!(turn.outcome, Outcome::AwaitingPage { document, page, .. }
                        if root.binding == Some(Self::binding_id(document, page)))
            } else if opened_reader_failure {
                root.binding.is_some()
                    && original.role == Role::User
                    && original.mode == Mode::Reader
                    && original.text == turn.text
                    && matches!(original.outcome, Outcome::Prepared | Outcome::Interpreted)
                    && turn.outcome == Outcome::Failed
                    && match reason {
                        Some(AttemptReason::ReaderDisabled) => {
                            original.outcome == Outcome::Interpreted
                                && original
                                    .text
                                    .as_deref()
                                    .is_some_and(|text| !text.trim().is_empty())
                        }
                        Some(
                            AttemptReason::UnclearRequest
                            | AttemptReason::RequestFailed
                            | AttemptReason::ProviderFailure,
                        ) => true,
                        _ => false,
                    }
            } else if local_reader_failure {
                interpreted_reader_terminal
            } else {
                permitted
                    || explicit_reconciliation
                    || interpreted_reader_terminal
                    || (captured.is_some()
                        && matches!(
                            original.outcome,
                            Outcome::AwaitingPage {
                                prewrite: Some(_),
                                ..
                            }
                        )
                        && original.text == turn.text
                        && turn.outcome == Outcome::ReconcileRequired
                        && reason == Some(AttemptReason::OutputPending))
            },
            "invalid outcome transition; reconciliation is explicit"
        );
        if matches!(
            original.outcome,
            Outcome::Generated | Outcome::ReconcileRequired
        ) {
            ensure!(original.text == turn.text, "generated draft text changed");
        }
        let capture = resident_target
            .map(|(id, target)| self.interpreted_resident_capture(&turn, id, target))
            .transpose()?;
        let target_records = target
            .map(|(frame, candidate)| {
                self.target_interpretation_records(&turn, frame, candidate, capture.as_ref())
            })
            .transpose()?;
        let outcome = turn.outcome.clone();
        let turn_id = turn.id;
        let feedback = if opened_reader_failure {
            Some(crate::conversation_feedback::opened_failure_reply(
                &turn,
                reason
                    .as_ref()
                    .context("Opened Reader failure reason missing")?,
            ))
        } else {
            crate::conversation_feedback::composer_failure_reply(
                operation,
                &original.outcome,
                &turn,
                reason.as_ref(),
                preparation,
            )
        };
        root.updated_ms = turn.updated_ms;
        let binding = root.binding;
        let updated = self.envelope(
            Namespace::Conversation,
            turn.id,
            expected_turn,
            Record::Turn(turn),
            vec![],
        )?;
        let marked_question = marked.map(|mark| mark.bind(&updated)).transpose()?;
        let (root, mut records) = if let Some(reply) = feedback {
            let appended = self.prepare_append(expected_root, reply, vec![], root)?;
            (appended.root, appended.records)
        } else {
            let root = self.envelope(
                Namespace::Conversation,
                root.id,
                expected_root,
                Record::Root(root),
                vec![],
            )?;
            (root, Vec::new())
        };
        records.push(updated);
        if let Some(target_records) = target_records {
            records.extend(target_records);
        }
        records.extend(capture);
        if let Some(reason) = reason {
            let id = Self::attempt_outcome_id(operation);
            records.push(self.envelope(
                Namespace::Conversation,
                id,
                ExpectedHeads::default(),
                Record::OutcomeFact(OutcomeFact {
                    id,
                    conversation: root.record_id,
                    turn: turn_id,
                    outcome,
                    reason,
                    settlement: None,
                }),
                vec![],
            )?);
        }
        if let Some((marked_question, erase_lease)) = marked_question {
            let mut marked_records = Vec::new();
            let (result, fresh) = self.publish_with_capture(
                operation,
                fingerprint,
                root,
                records,
                binding,
                captured,
                Some(&mut marked_records),
                Some(marked_question),
            )?;
            ensure!(fresh, "marked question interpretation is historical");
            let mut current = captured
                .context("marked question lost captured ownership")?
                .clone();
            if let Some(published) = published {
                published.extend(marked_records.iter().cloned());
            }
            current.advance(marked_records)?;
            let receipt = current
                .records
                .iter()
                .find(|(envelope, _)| {
                    envelope.namespace == Namespace::Conversation
                        && envelope.record_id == Self::receipt_id(operation)
                })
                .context("marked question receipt absent")?;
            let mark = self.validate_marked_question(
                &receipt.0,
                result.historical.conversation,
                &mut crate::storage::captured::ReadBudget::default(),
            )?;
            current.with_current(&self.store, || Ok(()))?;
            let fresh = erase_lease.map(|ordinary| marked_question::FreshMarkedQuestion {
                current,
                operation,
                root_revision: result.historical.applied_root_revision,
                mark,
                ordinary,
            });
            Ok((result, fresh))
        } else if target.is_some() {
            let (result, fresh) = self.publish_with_capture(
                operation,
                fingerprint,
                root,
                records,
                binding,
                captured,
                published,
                None,
            )?;
            ensure!(
                fresh,
                "target interpretation is historical; no continuation admitted"
            );
            Ok((result, None))
        } else {
            self.publish_with_capture(
                operation,
                fingerprint,
                root,
                records,
                binding,
                captured,
                published,
                None,
            )
            .map(|(result, _)| (result, None))
        }
    }
    /// Historical receipt semantics shared by writes and selected inspection.
    /// Successful validation never reconstructs native qualification.
    pub(crate) fn validate_binding_receipt(receipt: &BindingReceipt) -> Result<()> {
        ensure!(
            !receipt.operation.is_nil() && !receipt.conversation.is_nil(),
            "nil binding identity"
        );
        Self::validate_observation(&receipt.source)?;
        ensure!(
            receipt.intended_target == Some(receipt.observed_page),
            "target mismatch requires reconciliation"
        );
        ensure!(
            !receipt.observed_document.is_nil()
                && !receipt.observed_page.is_nil()
                && receipt.observed_document == receipt.source.document,
            "invalid target identity"
        );
        ensure!(
            !receipt.request_fingerprint.is_empty()
                && !receipt.adapter_fingerprint.is_empty()
                && !receipt.persisted_revision.is_empty()
                && !receipt.evidence_origin.is_empty(),
            "incomplete binding evidence"
        );
        let unique = receipt
            .expected_order
            .iter()
            .copied()
            .collect::<BTreeSet<_>>();
        ensure!(
            !unique.is_empty()
                && unique.len() == receipt.expected_order.len()
                && unique.contains(&receipt.source.page)
                && !unique.contains(&Uuid::nil()),
            "ambiguous source order"
        );
        let mut permitted = receipt.expected_order.clone();
        let position = permitted
            .iter()
            .position(|id| *id == receipt.source.page)
            .context("source outside order")?;
        match receipt.acquisition {
            BindingAcquisition::Inserted => {
                ensure!(
                    !unique.contains(&receipt.observed_page),
                    "insertion target already exists"
                );
                permitted.insert(position + 1, receipt.observed_page);
            }
            BindingAcquisition::ExistingCurrent => {
                ensure!(
                    receipt.observed_page == receipt.source.page,
                    "existing current target mismatch"
                );
            }
            BindingAcquisition::ExistingAdjacent => {
                ensure!(
                    permitted.get(position + 1) == Some(&receipt.observed_page),
                    "existing adjacent target mismatch"
                );
            }
        }
        ensure!(
            permitted == receipt.observed_order,
            "acquisition receipt order mismatch"
        );
        Ok(())
    }
    /// Store a REM-25 association receipt. SDK qualification remains a caller gate;
    /// no imported or synthetic record authorizes native reuse.
    pub fn bind(
        &self,
        operation: Uuid,
        expected_root: ExpectedHeads,
        expected_binding: ExpectedHeads,
        receipt: BindingReceipt,
    ) -> Result<WriteResult> {
        self.bind_page(operation, Some(expected_root), expected_binding, receipt)
    }

    /// Publish a newly opened conversation and its page binding in one store commit.
    #[cfg(all(target_os = "linux", feature = "installed-resident-output"))]
    pub(crate) fn create_bound_conversation(&self, receipt: BindingReceipt) -> Result<WriteResult> {
        self.bind_page(receipt.operation, None, ExpectedHeads::default(), receipt)
    }

    fn bind_page(
        &self,
        operation: Uuid,
        existing_root: Option<ExpectedHeads>,
        expected_binding: ExpectedHeads,
        receipt: BindingReceipt,
    ) -> Result<WriteResult> {
        let fingerprint = Self::fingerprint(&("bind", &receipt))?;
        if let Some(prior) = self.replay(operation, &fingerprint)? {
            return Ok(prior);
        }
        ensure!(receipt.operation == operation, "receipt operation mismatch");
        Self::validate_binding_receipt(&receipt)?;
        let id = Self::binding_id(receipt.observed_document, receipt.observed_page);
        let (mut root, expected_root) = match existing_root {
            Some(heads) => (self.live_root(receipt.conversation, Some(&heads))?.1, heads),
            None => (
                Root {
                    id: receipt.conversation,
                    next_sequence: 0,
                    binding: None,
                    created_ms: receipt.observed_ms,
                    updated_ms: receipt.observed_ms,
                },
                ExpectedHeads::default(),
            ),
        };
        ensure!(
            root.binding.is_none_or(|prior| prior == id),
            "conversation already claims another page"
        );
        let requested = Binding {
            id,
            conversation: receipt.conversation,
            receipt,
        };
        let heads = self.store.heads(Namespace::Conversation, id)?;
        ensure!(
            heads.iter().map(|e| e.revision_id).collect::<BTreeSet<_>>() == expected_binding.0,
            "stale binding heads"
        );
        ensure!(heads.len() <= 1, "conflicted binding");
        if let Some(prior) = heads.first() {
            ensure!(
                Self::decode(prior)? == Record::Binding(requested.clone()),
                "page already claimed or deleted"
            );
        }
        root.binding = Some(id);
        root.updated_ms = requested.receipt.observed_ms;
        let binding = self.envelope(
            Namespace::Conversation,
            id,
            expected_binding,
            Record::Binding(requested),
            vec![],
        )?;
        let root = self.envelope(
            Namespace::Conversation,
            root.id,
            expected_root,
            Record::Root(root),
            vec![],
        )?;
        self.publish(operation, fingerprint, root, vec![binding], Some(id))
    }
    fn tombstone(
        &self,
        namespace: Namespace,
        id: Uuid,
        parents: ExpectedHeads,
    ) -> Result<Envelope> {
        let e = Envelope {
            envelope_version: FORMAT,
            namespace,
            domain_schema_version: SCHEMA,
            record_id: id,
            revision_id: Uuid::new_v4(),
            parents: parents.0,
            operation_id: Uuid::new_v4(),
            actor_id: self.store.actor_id,
            kind: Kind::Tombstone,
            payload: serde_json::Value::Null,
            media_descriptors: vec![],
        };
        e.validate()?;
        Ok(e)
    }
    pub fn delete(
        &self,
        conversation: Uuid,
        operation: Uuid,
        expected_root: ExpectedHeads,
        expected_binding: Option<ExpectedHeads>,
    ) -> Result<WriteResult> {
        let fingerprint = Self::fingerprint(&("delete", conversation))?;
        if let Some(prior) = self.replay(operation, &fingerprint)? {
            return Ok(prior);
        }
        let (_, root) = self.live_root(conversation, Some(&expected_root))?;
        let mut records = vec![];
        match (root.binding, expected_binding) {
            (Some(id), Some(expected)) => {
                let heads = self.store.heads(Namespace::Conversation, id)?;
                ensure!(
                    heads.len() == 1
                        && heads.iter().map(|e| e.revision_id).collect::<BTreeSet<_>>()
                            == expected.0,
                    "stale or conflicted binding"
                );
                ensure!(
                    matches!(Self::decode(&heads[0])?,Record::Binding(b) if b.conversation==conversation),
                    "foreign binding"
                );
                records.push(self.tombstone(Namespace::Conversation, id, expected)?);
            }
            (None, None) => {}
            _ => bail!("complete binding heads required"),
        }
        let deleted = self.tombstone(Namespace::Conversation, conversation, expected_root)?;
        self.publish(operation, fingerprint, deleted, records, root.binding)
    }
    pub fn associate_export(
        &self,
        operation: Uuid,
        expected_root: ExpectedHeads,
        expected_export: ExpectedHeads,
        association: ExportAssociation,
    ) -> Result<WriteResult> {
        self.associate_export_observed(operation, expected_root, expected_export, association)
            .map(|(result, _)| result)
    }
    pub(crate) fn associate_export_observed(
        &self,
        operation: Uuid,
        expected_root: ExpectedHeads,
        expected_export: ExpectedHeads,
        association: ExportAssociation,
    ) -> Result<(WriteResult, bool)> {
        self.associate_export_inner(operation, expected_root, expected_export, association, None)
            .map(|(result, fresh, _)| (result, fresh))
    }
    pub(crate) fn associate_writer_export_observed(
        &self,
        operation: Uuid,
        expected_export: ExpectedHeads,
        association: ExportAssociation,
        input: WriterExportInput,
    ) -> Result<(WriteResult, bool, Option<WriterExportGuard>)> {
        let root = input.selection.root.clone();
        self.associate_export_inner(operation, root, expected_export, association, Some(input))
    }
    fn associate_export_inner(
        &self,
        operation: Uuid,
        expected_root: ExpectedHeads,
        expected_export: ExpectedHeads,
        association: ExportAssociation,
        selection: Option<WriterExportInput>,
    ) -> Result<(WriteResult, bool, Option<WriterExportGuard>)> {
        association.validate_attempt()?;
        let fingerprint = match &selection {
            Some(input) => input.fingerprint(self, &association)?,
            None => Self::export_fingerprint(&association)?,
        };
        if let Some(prior) = self.replay(operation, &fingerprint)? {
            return Ok((prior, false, None));
        }
        ensure!(
            association.operation == operation
                && !association.id.is_nil()
                && !association.backend.is_empty()
                && !association.source_scope.is_empty()
                && !association.source_revision.is_empty(),
            "incomplete export association"
        );
        ensure!(
            matches!(
                association.outcome,
                Outcome::Prepared
                    | Outcome::Completed
                    | Outcome::Failed
                    | Outcome::Canceled
                    | Outcome::ReconcileRequired
            ),
            "invalid export outcome"
        );
        if association.outcome == Outcome::Completed {
            ensure!(
                association
                    .native_note
                    .as_ref()
                    .is_some_and(|s| !s.is_empty()),
                "completed export lacks note identity"
            );
        }
        let (_, root) = self.live_root(association.conversation, Some(&expected_root))?;
        let prior = self
            .store
            .value(Namespace::ExportAssociation, association.id)?;
        ensure!(
            prior.iter().map(|e| e.revision_id).collect::<BTreeSet<_>>() == expected_export.0,
            "stale export heads"
        );
        if let Some(prior) = prior {
            let Record::Export(old) = Self::decode(&prior)? else {
                bail!("invalid export record");
            };
            association.validate_successor(&old)?;
        } else if association.attempt.is_some() || association.capacities.is_some() {
            ensure!(
                association.outcome == Outcome::Prepared
                    && association.native_note.is_none()
                    && (association.capacities.as_ref().is_some_and(|a| a
                        .managed
                        .as_ref()
                        .is_none_or(|m| m.action == ExportAction::Create))
                        || association
                            .attempt
                            .as_ref()
                            .is_some_and(|a| a.action == ExportAction::Create)),
                "new export requires fresh prepared create"
            );
        }
        let binding = root.binding;
        let exported = self.envelope(
            Namespace::ExportAssociation,
            association.id,
            expected_export,
            Record::Export(association),
            vec![],
        )?;
        let root = self.envelope(
            Namespace::Conversation,
            root.id,
            expected_root,
            Record::Root(root),
            vec![],
        )?;
        let mut records = match &selection {
            Some(input) => input.guard_records(self)?,
            None => vec![],
        };
        records.push(exported);
        let post = selection
            .as_ref()
            .map(|_| WriterExportGuard::published(&root, &records, self.store.clone()))
            .transpose()?;
        let (result, fresh) =
            self.publish_observed(operation, fingerprint, root, records, binding)?;
        Ok((result, fresh, if fresh { post } else { None }))
    }
    pub fn image(&self, source: Uuid) -> Result<Vec<u8>> {
        self.complete_store()?;
        let e = self
            .store
            .value(Namespace::Source, source)?
            .context("source use absent")?;
        let Record::Source(source) = Self::decode(&e)? else {
            bail!("invalid source record");
        };
        self.read_retained_image(
            source.conversation,
            &source.image,
            source.width,
            source.height,
        )
    }

    pub(crate) fn read_retained_image(
        &self,
        conversation: Uuid,
        media: &Media,
        width: u32,
        height: u32,
    ) -> Result<Vec<u8>> {
        self.live_root(conversation, None)?;
        let bytes = self.store.read_object(&ObjectRef {
            sha256: media.sha256.clone(),
            bytes: media.bytes,
        })?;
        Self::validate_image_bytes(media, &bytes, width, height)?;
        Ok(bytes)
    }
    /// Exact chronological facts. Drafts and machine instructions are not visible turns.
    pub fn inspect(&self, conversation: Uuid, retained: bool) -> Result<Vec<Record>> {
        self.complete_store()?;
        let identity = conversation.to_string();
        let snapshot = self.store.snapshot_heads_matching(
            &[
                Namespace::Conversation,
                Namespace::Source,
                Namespace::ExportAssociation,
            ],
            MAX_ITEMS,
            |e| {
                let payload = &e.payload["record"];
                payload["conversation"].as_str() == Some(&identity)
                    || payload["acknowledgment"]["conversation"].as_str() == Some(&identity)
                    || (e.namespace == Namespace::Conversation && e.record_id == conversation)
            },
        )?;
        let records = Self::inspect_snapshot(conversation, retained, &snapshot)?;
        self.validate_evidence_records(&records)?;
        Ok(records)
    }
    /// Validate a single already-cloned snapshot without another Store read.
    fn inspect_snapshot(
        conversation: Uuid,
        retained: bool,
        snapshot: &[Envelope],
    ) -> Result<Vec<Record>> {
        ConversationSnapshot::new(snapshot.iter()).inspect(conversation, retained)
    }
}

// Keep the index tied to its borrowed snapshot. Cloning a slice iterator (or
// its projection over captured records) never copies the stored payloads.
struct ConversationSnapshot<'a, I> {
    envelopes: I,
    heads: BTreeMap<(Namespace, Uuid), Option<&'a Envelope>>,
}

impl<'a, I: Iterator<Item = &'a Envelope> + Clone> ConversationSnapshot<'a, I> {
    fn new(envelopes: I) -> Self {
        // Include tombstones and heads that no longer name this conversation.
        // Either can conflict with a visible record.
        let mut heads = BTreeMap::new();
        for envelope in envelopes.clone() {
            heads
                .entry((envelope.namespace, envelope.record_id))
                .and_modify(|head| *head = None)
                .or_insert(Some(envelope));
        }
        Self { envelopes, heads }
    }

    // A missing key is distinct from a key with conflicting heads.
    fn head(&self, id: Uuid) -> Option<Option<&'a Envelope>> {
        self.heads.get(&(Namespace::Conversation, id)).copied()
    }

    fn inspect(&self, conversation: Uuid, retained: bool) -> Result<Vec<Record>> {
        let identity = conversation.to_string();
        let root = self
            .head(conversation)
            .flatten()
            .context("absent or conflicted conversation root")?;
        if !retained {
            ensure!(
                matches!(Ledger::decode(root)?,Record::Root(r) if r.id==conversation),
                "invalid root"
            );
        }
        let mut records = Vec::new();
        for e in self.envelopes.clone() {
            if e.kind == Kind::Tombstone {
                continue;
            }
            let payload = &e.payload["record"];
            let belongs = payload["conversation"].as_str() == Some(&identity)
                || payload["acknowledgment"]["conversation"].as_str() == Some(&identity)
                || (e.record_id == conversation && e.namespace == Namespace::Conversation);
            if !belongs {
                continue;
            }
            ensure!(
                self.heads[&(e.namespace, e.record_id)].is_some(),
                "conflicted conversation descendant"
            );
            records.push(Ledger::decode(e)?);
        }
        let next_sequence = records.iter().find_map(|record| match record {
            Record::Root(root) => Some(root.next_sequence),
            _ => None,
        });
        let mut sequences = BTreeSet::new();
        for record in &records {
            if let Record::Turn(turn) = record {
                ensure!(
                    sequences.insert(turn.sequence),
                    "duplicate conversation chronology"
                );
                if let Some(next) = next_sequence {
                    ensure!(turn.sequence < next, "turn exceeds allocated chronology");
                }
            }
        }
        if let Some(next) = next_sequence {
            ensure!(
                sequences.len() as u64 == next,
                "allocated conversation chronology is incomplete"
            );
        }
        records.sort_by_key(|r| match r {
            Record::Turn(t) => (0, t.sequence),
            _ => (1, 0),
        });
        Ok(records)
    }
}

impl Ledger {
    pub fn context(
        &self,
        conversation: Uuid,
        budget: &ContextBudget,
        token_count: impl Fn(&[Turn]) -> Result<usize>,
    ) -> Result<ContextView> {
        self.context_range(conversation, None, budget, token_count)
    }
    /// The caller may choose an explicit sequence range; history is never rewritten.
    pub fn context_range(
        &self,
        conversation: Uuid,
        selection: Option<TurnRange>,
        budget: &ContextBudget,
        token_count: impl Fn(&[Turn]) -> Result<usize>,
    ) -> Result<ContextView> {
        Self::context_token_limit(selection, budget)?;
        self.context_with_sources(
            self.inspect(conversation, false)?,
            selection,
            budget,
            token_count,
            ContextPurpose::Model,
        )
    }

    /// Admit the most recent eligible turns as one explicit chronological range.
    /// If that range exceeds the byte or provider budget, refuse the range intact.
    #[cfg(all(target_os = "linux", feature = "installed-resident-output"))]
    pub(crate) fn recent_model_turns(
        &self,
        binding: &HistoricalPageAssociation,
        include_unconfirmed: bool,
        budget: &ContextBudget,
        token_count: impl Fn(&[Turn]) -> Result<usize>,
    ) -> Result<Vec<Turn>> {
        let records = self.inspect(binding.receipt().conversation, false)?;
        Self::recent_bound_reader_turns(
            &records,
            binding.receipt(),
            include_unconfirmed,
            budget,
            token_count,
        )
    }

    #[cfg(all(target_os = "linux", feature = "installed-resident-output"))]
    pub(crate) fn recent_bound_reader_turns(
        records: &[Record],
        binding: &BindingReceipt,
        include_unconfirmed: bool,
        budget: &ContextBudget,
        token_count: impl Fn(&[Turn]) -> Result<usize>,
    ) -> Result<Vec<Turn>> {
        let unconfirmed = include_unconfirmed.then(|| unconfirmed_reader_turns(records, binding));
        let purpose = ContextPurpose::BoundReader(binding, unconfirmed.as_ref(), None);
        Self::recent_context_turns(records, purpose, budget, token_count)
    }

    #[cfg(all(target_os = "linux", feature = "installed-resident-output"))]
    pub(crate) fn source_page_history(
        records: &[Record],
        binding: &BindingReceipt,
    ) -> Result<ContextView> {
        const HISTORY_BYTES: usize = 24 * 1024;
        let turns = Self::recent_bound_reader_turns(
            records,
            binding,
            true,
            &ContextBudget {
                max_text_bytes: HISTORY_BYTES,
                max_turns: 6,
                provider_token_limit: Some(HISTORY_BYTES),
            },
            |turns| {
                Ok(turns
                    .iter()
                    .filter_map(|turn| turn.text.as_deref())
                    .map(str::len)
                    .sum())
            },
        )?;
        Ok(ContextView {
            handwritten: receiving::handwritten_inputs(&turns, records),
            turns,
            ..Default::default()
        })
    }

    #[cfg(all(target_os = "linux", feature = "installed-resident-output"))]
    fn recent_context_turns(
        records: &[Record],
        purpose: ContextPurpose<'_>,
        budget: &ContextBudget,
        token_count: impl Fn(&[Turn]) -> Result<usize>,
    ) -> Result<Vec<Turn>> {
        ensure!(budget.max_turns > 0, "empty recent context budget");
        let selection = {
            let mut recent = records.iter().rev().filter_map(|record| match record {
                Record::Turn(turn) if purpose.admits(turn) => Some(turn.sequence),
                _ => None,
            });
            if let Some(newest) = recent.next() {
                Some(TurnRange {
                    start: recent.take(budget.max_turns - 1).last().unwrap_or(newest),
                    end_exclusive: newest
                        .checked_add(1)
                        .context("recent turn range overflow")?,
                })
            } else {
                None
            }
        };
        Self::context_turns(records, selection, budget, Some(&token_count), purpose)
            .map(|(turns, _)| turns)
    }

    /// Build history as it stood before the submitted turn. A bound Reader
    /// obtains its eligible page source separately.
    pub(crate) fn reader_prior_context(
        &self,
        mut records: Vec<Record>,
        selection: Option<TurnRange>,
        before: Option<u64>,
        binding: Option<&HistoricalPageAssociation>,
        budget: &ContextBudget,
        token_count: impl Fn(&[Turn]) -> Result<usize>,
    ) -> Result<ContextView> {
        Self::context_token_limit(selection, budget)?;
        if let Some(before) = before {
            records
                .retain(|record| !matches!(record, Record::Turn(turn) if turn.sequence >= before));
            if let Some(page) = binding.filter(|page| page.locally_installed()) {
                include_saved_reader_answers(self.store(), &mut records, page.receipt())?;
            }
        }
        let unconfirmed_outputs = binding
            .map(|binding| unconfirmed_reader_turns(&records, binding.receipt()))
            .unwrap_or_default();
        let purpose = binding.map_or(ContextPurpose::Model, |page| {
            ContextPurpose::BoundReader(page.receipt(), Some(&unconfirmed_outputs), None)
        });
        if !binding.is_some_and(HistoricalPageAssociation::uses_bound_followup_source) {
            return self.context_with_sources(records, selection, budget, token_count, purpose);
        }
        let (turns, _) =
            Self::context_turns(&records, selection, budget, Some(&token_count), purpose)?;
        // Keep the history passed to Writer text-only. The bound page
        // independently selects which image accompanies this request.
        Ok(ContextView {
            handwritten: receiving::handwritten_inputs(&turns, &records),
            turns,
            ..Default::default()
        })
    }

    fn context_with_sources(
        &self,
        records: Vec<Record>,
        selection: Option<TurnRange>,
        budget: &ContextBudget,
        token_count: impl Fn(&[Turn]) -> Result<usize>,
        purpose: ContextPurpose<'_>,
    ) -> Result<ContextView> {
        let mut context = Self::context_records_for(
            records,
            selection,
            budget,
            Some(&token_count),
            |media| {
                self.store
                    .open_object(&ObjectRef {
                        sha256: media.sha256.clone(),
                        bytes: media.bytes,
                    })
                    .is_ok()
            },
            purpose,
        )?;
        self.complete_target_view(&mut context)?;
        Ok(context)
    }
    /// Read-only history includes Generated Writer bodies; model context keeps
    /// its existing Completed/Interpreted filter and cannot select this recipe.
    pub(crate) fn presentation_context(
        &self,
        conversation: Uuid,
        budget: &ContextBudget,
        token_count: impl Fn(&[Turn]) -> Result<usize>,
    ) -> Result<ContextView> {
        self.presentation_context_for(
            conversation,
            budget,
            token_count,
            ContextPurpose::Presentation,
        )
    }

    fn presentation_context_for(
        &self,
        conversation: Uuid,
        budget: &ContextBudget,
        token_count: impl Fn(&[Turn]) -> Result<usize>,
        purpose: ContextPurpose<'_>,
    ) -> Result<ContextView> {
        self.context_with_sources(
            self.inspect(conversation, false)?,
            None,
            budget,
            token_count,
            purpose,
        )
    }

    pub(super) fn context_token_limit(
        selection: Option<TurnRange>,
        budget: &ContextBudget,
    ) -> Result<usize> {
        if let Some(range) = selection {
            ensure!(
                range.start < range.end_exclusive,
                "invalid explicit turn range"
            );
        }
        let token_limit = budget
            .provider_token_limit
            .ok_or(ContextRefusal::UnknownProviderBudget)?;
        Ok(token_limit)
    }
    pub(super) fn context_from_records(
        records: Vec<Record>,
        selection: Option<TurnRange>,
        budget: &ContextBudget,
        token_count: impl Fn(&[Turn]) -> Result<usize>,
        media_available: impl Fn(&Media) -> bool,
    ) -> Result<ContextView> {
        Self::context_records(
            records,
            selection,
            budget,
            Some(&token_count),
            media_available,
        )
    }
    pub(super) fn context_records(
        records: Vec<Record>,
        selection: Option<TurnRange>,
        budget: &ContextBudget,
        token_count: Option<&TurnCounter<'_>>,
        media_available: impl Fn(&Media) -> bool,
    ) -> Result<ContextView> {
        Self::context_records_for(
            records,
            selection,
            budget,
            token_count,
            media_available,
            ContextPurpose::Model,
        )
    }

    fn context_turns(
        records: &[Record],
        selection: Option<TurnRange>,
        budget: &ContextBudget,
        token_count: Option<&TurnCounter<'_>>,
        purpose: ContextPurpose<'_>,
    ) -> Result<(Vec<Turn>, usize)> {
        let token_limit = Self::context_token_limit(selection, budget)?;
        let opened_feedback: BTreeSet<_> = if matches!(purpose, ContextPurpose::Presentation) {
            records
                .iter()
                .filter_map(|record| match record {
                    Record::Turn(turn)
                        if crate::conversation_feedback::is_presented_reply(turn) =>
                    {
                        Some(turn.exchange)
                    }
                    _ => None,
                })
                .collect()
        } else {
            BTreeSet::new()
        };

        let turns: Vec<Turn> = records
            .iter()
            .filter_map(|r| match r {
                Record::Turn(t)
                    if (purpose.admits(t)
                        || (opened_feedback.contains(&t.exchange)
                            && (t.role == Role::User
                                || crate::conversation_feedback::is_presented_reply(t))))
                        && selection.is_none_or(|range| {
                            t.sequence >= range.start && t.sequence < range.end_exclusive
                        }) =>
                {
                    Some(t.clone())
                }
                _ => None,
            })
            .collect();
        let bytes = turns.iter().try_fold(0usize, |s, t| {
            s.checked_add(t.text.as_ref().map_or(0, String::len))
                .context("context byte overflow")
        })?;
        if turns.len() > budget.max_turns || bytes > budget.max_text_bytes {
            return Err(ContextRefusal::SelectionRequired {
                turns: turns.len(),
                text_bytes: bytes,
                tokens: None,
            }
            .into());
        }
        if let Some(token_count) = token_count {
            let tokens = token_count(&turns)?;
            if tokens > token_limit {
                return Err(ContextRefusal::SelectionRequired {
                    turns: turns.len(),
                    text_bytes: bytes,
                    tokens: Some(tokens),
                }
                .into());
            }
        }
        Ok((turns, bytes))
    }

    fn context_records_for(
        records: Vec<Record>,
        selection: Option<TurnRange>,
        budget: &ContextBudget,
        token_count: Option<&TurnCounter<'_>>,
        media_available: impl Fn(&Media) -> bool,
        purpose: ContextPurpose<'_>,
    ) -> Result<ContextView> {
        let (turns, bytes) =
            Self::context_turns(&records, selection, budget, token_count, purpose)?;
        let handwritten = match purpose {
            ContextPurpose::Model | ContextPurpose::BoundReader(..) => {
                receiving::handwritten_inputs(&turns, &records)
            }
            _ => BTreeSet::new(),
        };
        let turn_ids = turns.iter().map(|turn| turn.id).collect::<BTreeSet<_>>();
        let target_uses = records
            .iter()
            .filter_map(|record| match record {
                Record::TargetUse(used) if turn_ids.contains(&used.turn) => Some((**used).clone()),
                _ => None,
            })
            .collect::<Vec<_>>();
        let about_bytes = target_uses.iter().try_fold(bytes, |sum, used| {
            sum.checked_add(used.about.as_ref().map_or(0, String::len))
                .context("target context text overflow")
        })?;
        ensure!(
            target_uses.len() <= budget.max_turns && about_bytes <= budget.max_text_bytes,
            "target context budget exhausted"
        );
        let source_ids = turns
            .iter()
            .flat_map(|t| t.sources.iter())
            .collect::<BTreeSet<_>>();
        let mut sources = Vec::new();
        let mut captures = Vec::new();
        let mut normalized_text = Vec::new();
        let mut region_sources = Vec::new();
        let mut archived_sources = Vec::new();
        let mut legacy_captures = Vec::new();
        let mut development_captures = Vec::new();
        let mut resident_captures = Vec::new();
        for record in records {
            match record {
                Record::Source(source) if source_ids.contains(&source.id) => sources.push(source),
                Record::Capture(capture) if source_ids.contains(&capture.id) => {
                    captures.push(*capture)
                }
                Record::NormalizedText(source) if source_ids.contains(&source.id) => {
                    normalized_text.push(*source)
                }
                Record::RegionSource(source) if source_ids.contains(&source.id) => {
                    region_sources.push(*source);
                }
                Record::ArchivedNormalizedSource(source) if source_ids.contains(&source.id) => {
                    archived_sources.push(*source)
                }
                Record::DevelopmentCapture(capture) if source_ids.contains(&capture.id) => {
                    development_captures.push(*capture)
                }
                Record::ResidentCapture(capture) if source_ids.contains(&capture.id) => {
                    resident_captures.push(*capture)
                }
                Record::LegacyCapture(capture) if source_ids.contains(&capture.id) => {
                    legacy_captures.push(capture)
                }
                _ => {}
            }
        }
        ensure!(
            sources.len()
                + captures.len()
                + legacy_captures.len()
                + development_captures.len()
                + resident_captures.len()
                + normalized_text.len()
                + region_sources.len()
                + archived_sources.len()
                == source_ids.len(),
            "source reference absent"
        );
        let mut missing_media = Vec::new();
        let mut capture_media = Vec::new();
        for capture in &captures {
            capture_media.extend(capture.facts.media()?);
        }
        for capture in &resident_captures {
            capture_media.extend(capture.media()?);
        }
        for capture in &development_captures {
            capture_media.extend(capture.media()?);
        }
        for capture in &legacy_captures {
            capture_media.extend(capture.media()?);
        }
        for region in &region_sources {
            capture_media.extend(region.media());
        }
        for media in &capture_media {
            if !media_available(media) && !missing_media.contains(media) {
                missing_media.push(media.clone());
            }
        }
        for source in &archived_sources {
            if !media_available(&source.media) && !missing_media.contains(&source.media) {
                missing_media.push(source.media.clone());
            }
        }
        for source in &sources {
            for media in std::iter::once(&source.image).chain(source.parent.iter()) {
                if !media_available(media) && !missing_media.contains(media) {
                    missing_media.push(media.clone());
                }
            }
        }
        Ok(ContextView {
            handwritten,
            targets: vec![],
            target_uses,
            region_sources,
            turns,
            sources,
            captures,
            normalized_text,
            archived_sources,
            legacy_captures,
            development_captures,
            resident_captures,
            missing_media,
            selection,
        })
    }
    /// Explicit retained-history inspection reports bytes; logical delete is not erasure.
    pub fn retained_media(&self, conversation: Uuid) -> Result<Vec<RetainedMedia>> {
        self.inspect(conversation, true)?;
        let identity = conversation.to_string();
        let revisions = self.store.snapshot_revisions_matching(
            &[Namespace::Source],
            MAX_ITEMS,
            |envelope| envelope.payload["record"]["conversation"].as_str() == Some(&identity),
        )?;
        let mut media = BTreeMap::new();
        for envelope in revisions {
            let references = match Self::decode(&envelope)? {
                Record::ArchivedNormalizedSource(source) => vec![source.media],
                Record::Source(source) => {
                    std::iter::once(source.image).chain(source.parent).collect()
                }
                Record::Capture(capture) => capture.facts.media()?,
                Record::LegacyCapture(capture) => capture.media()?,
                Record::DevelopmentCapture(capture) => capture.media()?,
                Record::ResidentCapture(capture) => capture.media()?,
                _ => vec![],
            };
            for item in references {
                if let Some(prior) = media.insert(item.sha256.clone(), item.clone()) {
                    ensure!(prior == item, "inconsistent media descriptors");
                }
            }
        }
        media
            .into_values()
            .map(|media| {
                let retained_revision_references = self.store.media_references(&media)?;
                let available = self
                    .store
                    .open_object(&ObjectRef {
                        sha256: media.sha256.clone(),
                        bytes: media.bytes,
                    })
                    .is_ok();
                Ok(RetainedMedia {
                    media,
                    retained_revision_references,
                    available,
                })
            })
            .collect()
    }
    /// Decide from explicit verified discovery, without retrying an external effect.
    pub fn reconcile_export(
        &self,
        association: Uuid,
        matches: &[ExportMatch],
    ) -> Result<ExportReconciliation> {
        ensure!(matches.len() <= MAX_ITEMS, "export discovery exceeds bound");
        let e = self
            .store
            .value(Namespace::ExportAssociation, association)?
            .context("export association absent")?;
        let Record::Export(association) = Self::decode(&e)? else {
            bail!("invalid export association");
        };
        ensure!(
            association.capacities.is_none(),
            "Capacities reconciliation requires an exact candidate ID"
        );
        self.live_root(association.conversation, None)?;
        let mut notes = BTreeSet::new();
        for found in matches {
            ensure!(
                found.marker == association.id
                    && found.backend == association.backend
                    && found.scope == association.source_scope
                    && found.revision == association.source_revision
                    && !found.native_note.is_empty(),
                "unverified export discovery identity"
            );
            notes.insert(found.native_note.clone());
        }
        Ok(match notes.len() {
            0 => ExportReconciliation::Uncertain,
            1 => ExportReconciliation::Unique(
                notes.into_iter().next().context("export match absent")?,
            ),
            _ => ExportReconciliation::Conflict(notes.into_iter().collect()),
        })
    }
}

#[cfg(test)]
mod append_replay_tests;

// A Local keyboard refusal marks the generated reply Failed and appends a
// separate notice. Recover its model role only in this submitted reply's
// private history, before normal range and size checks. Never change delivery.
fn include_saved_reader_answers(
    store: &Store,
    records: &mut [Record],
    binding: &BindingReceipt,
) -> Result<()> {
    use crate::conversation_feedback::{is_opened_reply, SAVED_ANSWER_UNDISPLAYABLE};

    // Ledger::inspect places the unique chronological turns before their evidence.
    let end = records.partition_point(|r| matches!(r, Record::Turn(_)));
    let (turns, evidence) = records.split_at_mut(end);
    if !binding
        .observed_order
        .windows(2)
        .any(|pair| pair == [binding.source.page, binding.observed_page])
    {
        return Ok(());
    }
    let refused: BTreeSet<_> = evidence
        .iter()
        .filter_map(|record| match record {
            Record::OutcomeFact(fact)
                if fact.conversation == binding.conversation
                    && fact.outcome == Outcome::Failed
                    && fact.reason == AttemptReason::NativeOutputUnavailable
                    && fact.settlement.is_none() =>
            {
                Some(fact.turn)
            }
            _ => None,
        })
        .collect();
    if refused.is_empty() {
        return Ok(());
    }
    for i in 2..turns.len() {
        let [Record::Turn(question), Record::Turn(answer), Record::Turn(notice)] =
            &mut turns[i - 2..=i]
        else {
            continue;
        };
        if answer.outcome == Outcome::Failed
            && refused.contains(&answer.id)
            && answer.conversation == binding.conversation
            && answer.role == Role::Assistant
            && answer.mode == Mode::Reader
            && answer.completion.is_none()
            && answer.correction_of.is_none()
            && answer.text.as_deref().is_some_and(|s| !s.trim().is_empty())
            && answer.exchange == question.exchange
            && answer.sources == question.sources
            && notice.exchange == answer.exchange
            && notice.mode == Mode::Reader
            && notice.completion.is_none()
            && notice.text.as_deref() == Some(SAVED_ANSWER_UNDISPLAYABLE)
            && is_opened_reply(notice)
            && evidence.iter().any(|r| {
                matches!(r, Record::ResidentCapture(capture)
                if capture.before.document == binding.source.document
                    && capture.before.page == binding.source.page
                    && capture.owns_reader_question(question))
            })
        {
            // Prepared requests can fail too. Require the exact answer Buddy
            // retained before its display attempt, including the same text.
            let Some(parent) =
                store.sole_value_parent(Namespace::Conversation, answer.id, Kind::Value)?
            else {
                continue;
            };
            if let Record::Turn(mut generated) = Ledger::decode(&parent)? {
                if generated.outcome != Outcome::Generated {
                    continue;
                }
                generated.updated_ms = answer.updated_ms;
                generated.outcome = Outcome::Failed;
                if generated == *answer {
                    answer.outcome = Outcome::Generated;
                }
            }
        }
    }
    Ok(())
}

// Reconciliation alone is insufficient. Only ordinary page output facts
// can identify a reconciled turn as an already-generated answer.
fn reader_output_pending(fact: &OutcomeFact, conversation: Uuid) -> bool {
    fact.conversation == conversation
        && fact.outcome == Outcome::ReconcileRequired
        && fact.settlement.is_none()
        && matches!(
            fact.reason,
            AttemptReason::OutputPending
                | AttemptReason::SubmittedUnverified
                | AttemptReason::DeviceUncertain
        )
}

fn unconfirmed_reader_turns(records: &[Record], binding: &BindingReceipt) -> BTreeSet<Uuid> {
    records
        .iter()
        .filter_map(|record| match record {
            Record::OutcomeFact(fact) if reader_output_pending(fact, binding.conversation) => {
                Some(fact.turn)
            }
            _ => None,
        })
        .collect()
}

#[derive(Clone, Copy)]
enum ContextPurpose<'a> {
    Model,
    BoundReader(
        &'a BindingReceipt,
        Option<&'a BTreeSet<Uuid>>,
        Option<&'a Turn>,
    ),
    Presentation,
    Pair(&'a Turn),
}

impl ContextPurpose<'_> {
    fn admits(self, turn: &Turn) -> bool {
        match (&turn.outcome, self) {
            (Outcome::Completed | Outcome::Interpreted | Outcome::Clarification, _) => true,
            (_, Self::Pair(draft)) if turn == draft => true,
            (Outcome::AwaitingPage { .. }, Self::Presentation) => true,
            (Outcome::Generated, Self::BoundReader(_, _, Some(draft))) if turn == draft => {
                turn.mode == Mode::Writer && turn.role == Role::Assistant
            }
            (Outcome::AwaitingPage { document, page, .. }, Self::BoundReader(binding, _, _)) => {
                turn.mode == Mode::Reader
                    && turn.role == Role::Assistant
                    && turn.conversation == binding.conversation
                    && *document == binding.observed_document
                    && *page == binding.observed_page
            }
            (
                Outcome::Generated | Outcome::ReconcileRequired,
                Self::BoundReader(binding, Some(unconfirmed_outputs), _),
            ) => {
                turn.mode == Mode::Reader
                    && turn.role == Role::Assistant
                    && turn.conversation == binding.conversation
                    && turn
                        .text
                        .as_deref()
                        .is_some_and(|text| !text.trim().is_empty())
                    && (turn.outcome == Outcome::Generated
                        || unconfirmed_outputs.contains(&turn.id))
            }
            (Outcome::Generated, Self::Presentation | Self::Pair(_)) => {
                turn.mode == Mode::Writer && turn.role == Role::Assistant
            }
            _ => false,
        }
    }
}
