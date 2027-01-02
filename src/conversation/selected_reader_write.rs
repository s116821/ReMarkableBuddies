//! Selected text publication. Acknowledgment and historical evidence are not effects.
use super::*;
pub(super) mod targets;
use crate::storage::selection::{
    SelectedReadBudget, SelectionMutation, SelectionPublication, SelectionToken,
    SelectionTransaction,
};
use crate::storage::{MAX_METADATA, MAX_RECORD};
use serde::Serialize;

#[derive(Clone, Debug, Serialize, PartialEq)]
pub enum SelectedReaderText {
    Interpret,
    InterpretMarked {
        region: [i32; 4],
        stock_overview: Option<StockMarkedOverview>,
        #[serde(skip_serializing_if = "Option::is_none")]
        candidate: Option<target::Candidate>,
    },
    InterpretTarget {
        candidate: target::Candidate,
    },
    Generate {
        assistant: Uuid,
    },
    GenerateAwaitingStockPage {
        assistant: Uuid,
    },
}
/// The exact full-page model input used to report overview coordinates.
#[derive(Clone, Debug, Serialize, PartialEq)]
pub struct StockMarkedOverview {
    pub(super) media: Media,
    #[serde(skip)]
    pub(super) png: std::sync::Arc<[u8]>,
}

impl StockMarkedOverview {
    #[cfg(all(target_os = "linux", feature = "installed-resident-output"))]
    pub(crate) fn from_png(png: Vec<u8>) -> Result<Self> {
        let media = Media {
            sha256: digest(&png),
            bytes: png.len() as u64,
            media_type: "image/png".into(),
        };
        ensure!(
            media.bytes <= MAX_METADATA as u64,
            "stock marked overview exceeds bound"
        );
        Ledger::validate_image_bytes(&media, &png, 768, 1024)?;
        Ok(Self {
            media,
            png: png.into(),
        })
    }
}

#[derive(Clone, Debug, Serialize, PartialEq)]
pub struct SelectedReaderWrite {
    pub operation: Uuid,
    pub root: IntentRecordRef,
    pub user: IntentRecordRef,
    pub updated_ms: u64,
    pub text: String,
    pub kind: SelectedReaderText,
}
#[derive(Clone, Debug)]
pub struct SelectedReaderAcknowledgment {
    pub receipt: Receipt,
    pub root: IntentRecordRef,
    pub turn: IntentRecordRef,
    pub user: Turn,
    pub written: Turn,
}
pub enum SelectedReaderPublication {
    Published {
        publication: SelectionPublication,
        acknowledgment: Box<SelectedReaderAcknowledgment>,
    },
    Historical {
        transaction: SelectionTransaction,
        acknowledgment: Box<SelectedReaderAcknowledgment>,
    },
}
fn input(request: &SelectedReaderWrite) -> Result<()> {
    request.root.validate()?;
    request.user.validate()?;
    ensure!(
        !request.operation.is_nil()
            && request.root.namespace == Namespace::Conversation
            && request.user.namespace == Namespace::Conversation
            && request.root.record_id != request.user.record_id
            && !request.text.is_empty()
            && request.text.len() <= MAX_RECORD
            && serde_json::to_vec(request)?.len() <= MAX_RECORD,
        "invalid selected Reader text request"
    );
    if let SelectedReaderText::Generate { assistant }
    | SelectedReaderText::GenerateAwaitingStockPage { assistant } = request.kind
    {
        ensure!(
            !assistant.is_nil()
                && assistant != request.root.record_id
                && assistant != request.user.record_id
                && assistant != Ledger::receipt_id(request.operation),
            "invalid selected assistant identity"
        );
    }
    Ok(())
}
fn fingerprint(accepted: &SelectionToken, request: &SelectedReaderWrite) -> Result<String> {
    Ledger::fingerprint(&(
        "selected-reader-text-v1",
        IntentSelectionEvidence::from_token(accepted),
        request,
    ))
}
fn record(
    actor: Uuid,
    request: &SelectedReaderWrite,
    parents: BTreeSet<Uuid>,
    value: Record,
) -> Result<Envelope> {
    let id = match &value {
        Record::SourceTarget(v) => v.id,
        Record::TargetUse(v) => v.id,
        Record::TargetState(v) => v.id,
        Record::Root(root) => root.id,
        Record::Turn(turn) => turn.id,
        Record::Receipt(receipt) => Ledger::receipt_id(receipt.acknowledgment.operation),
        _ => bail!("invalid selected Reader write variant"),
    };
    let envelope = Envelope {
        envelope_version: FORMAT,
        namespace: if matches!(&value, Record::SourceTarget(_)) {
            Namespace::Source
        } else {
            Namespace::Conversation
        },
        domain_schema_version: match &value {
            Record::SourceTarget(_) | Record::TargetUse(_) | Record::TargetState(_) => {
                target::SCHEMA
            }
            Record::Receipt(receipt) if receipt.marked_question.is_some() => {
                marked_question::SCHEMA
            }
            _ => SCHEMA,
        },
        record_id: id,
        revision_id: Uuid::new_v5(
            &request.operation,
            format!("reader-text:revision:{id}").as_bytes(),
        ),
        operation_id: Uuid::new_v5(
            &request.operation,
            format!("reader-text:record:{id}").as_bytes(),
        ),
        actor_id: actor,
        parents,
        kind: Kind::Value,
        media_descriptors: match &value {
            Record::SourceTarget(target) => target.media(),
            Record::Receipt(receipt) => marked_question::receipt_overview_media(receipt, false)
                .cloned()
                .into_iter()
                .collect(),
            _ => vec![],
        },
        payload: serde_json::to_value(value)?,
    };
    envelope.validate()?;
    Ledger::decode(&envelope)?;
    ensure!(
        serde_json::to_vec(&envelope)?.len() <= MAX_RECORD,
        "selected Reader record exceeds bound"
    );
    Ok(envelope)
}
fn projection(
    store: &Store,
    transaction: &SelectionTransaction,
    mut reads: Option<&mut SelectedReadBudget>,
) -> Result<SelectedDomainProjection> {
    let records = transaction
        .selected
        .records
        .iter()
        .map(|reference| {
            if let Some(reads) = reads.as_deref_mut() {
                reads.charge(0, 1, reference.bytes, 0)?;
            }
            serde_json::from_slice::<Envelope>(&store.read_object(reference)?).map_err(Into::into)
        })
        .collect::<Result<Vec<_>>>()?;
    let projection = SelectedDomainProjection::from_mixed_records(
        &records,
        &transaction.selected.records,
        &transaction.scope,
    )?;
    projection.document_ownership()?;
    Ok(projection)
}
fn current<'a>(
    projection: &'a SelectedDomainProjection,
    reference: &IntentRecordRef,
) -> Result<(&'a Envelope, &'a Record)> {
    let value = projection.exact_reference(reference)?;
    let (envelope, Some(_)) = projection
        .head(reference.namespace, reference.record_id)
        .context("selected Reader head absent")?
    else {
        bail!("selected Reader head deleted")
    };
    ensure!(
        envelope.revision_id == reference.revision_id,
        "selected Reader head changed"
    );
    Ok((envelope, value))
}
fn prepare(
    store: &Store,
    transaction: &SelectionTransaction,
    request: &SelectedReaderWrite,
    actor: Uuid,
    fingerprint: &str,
    reads: Option<&mut SelectedReadBudget>,
) -> Result<(Vec<Envelope>, Turn, Turn, Receipt)> {
    let projection = projection(store, transaction, reads)?;
    let (_, Record::Root(root)) = current(&projection, &request.root)? else {
        bail!("selected Reader root variant")
    };
    let (_, Record::Turn(user)) = current(&projection, &request.user)? else {
        bail!("selected Reader user variant")
    };
    projection.inspect(root.id)?;
    ensure!(
        user.conversation == root.id
            && user.role == Role::User
            && user.mode == Mode::Reader
            && !user.sources.is_empty()
            && request.updated_ms >= root.updated_ms
            && request.updated_ms >= user.updated_ms,
        "selected Reader user or chronology unavailable"
    );
    for source in &user.sources {
        let (_, Some(value)) = projection
            .head(Namespace::Source, *source)
            .context("selected Reader source absent")?
        else {
            bail!("selected Reader source deleted")
        };
        let media = match value {
            Record::Source(source) if source.conversation == root.id && source.turn == user.id => {
                let mut media = vec![source.image.clone()];
                if let Some(parent) = &source.parent {
                    if parent.sha256 != source.image.sha256 {
                        media.push(parent.clone());
                    }
                }
                media
            }
            Record::Capture(capture)
                if capture.conversation == root.id && capture.turn == user.id =>
            {
                capture.facts.media()?
            }
            Record::LegacyCapture(capture)
                if capture.conversation == root.id && capture.turn == user.id =>
            {
                capture.media()?
            }
            Record::DevelopmentCapture(capture)
                if capture.conversation == root.id && capture.turn == user.id =>
            {
                capture.media()?
            }
            Record::ResidentCapture(capture)
                if capture.conversation == root.id && capture.turn == user.id =>
            {
                capture.media()?
            }
            _ => bail!("selected Reader source ownership mismatch"),
        };
        for media in media {
            let reference = transaction
                .selected
                .media
                .iter()
                .find(|reference| {
                    reference.sha256 == media.sha256 && reference.bytes == media.bytes
                })
                .context("selected Reader required media omitted")?;
            store.read_object(reference)?;
        }
    }
    let mut root = root.clone();
    root.updated_ms = request.updated_ms;
    let mut written = user.clone();
    let parents = match &request.kind {
        SelectedReaderText::Interpret
        | SelectedReaderText::InterpretMarked { .. }
        | SelectedReaderText::InterpretTarget { .. } => {
            ensure!(
                user.outcome == Outcome::Prepared && user.text.is_none(),
                "selected request already interpreted"
            );
            written.outcome = Outcome::Interpreted;
            BTreeSet::from([request.user.revision_id])
        }
        SelectedReaderText::Generate { assistant }
        | SelectedReaderText::GenerateAwaitingStockPage { assistant } => {
            ensure!(
                user.outcome == Outcome::Interpreted && user.text.is_some(),
                "selected request not interpreted"
            );
            ensure!(
                projection
                    .head(Namespace::Conversation, *assistant)
                    .is_none(),
                "selected assistant already exists"
            );
            written.id = *assistant;
            written.role = Role::Assistant;
            written.outcome = if matches!(
                request.kind,
                SelectedReaderText::GenerateAwaitingStockPage { .. }
            ) {
                let binding = root
                    .binding
                    .context("selected stock answer destination absent")?;
                let Some((_, Some(Record::Binding(binding)))) =
                    projection.head(Namespace::Conversation, binding)
                else {
                    bail!("selected stock answer destination deleted")
                };
                let [source] = user.sources.as_slice() else {
                    bail!("selected stock answer has ambiguous source")
                };
                ensure!(
                    binding.receipt.evidence_origin == settlement::STOCK_READER_ORIGIN
                        && binding.conversation == user.conversation
                        && matches!(projection.head(Namespace::Source, *source), Some((_, Some(Record::Source(capture))))
                            if capture.observation.evidence_procedure == settlement::STOCK_READER_ORIGIN
                                && capture.observation.document == binding.receipt.source.document
                                && capture.observation.page == binding.receipt.source.page),
                    "selected stock answer source differs from its destination"
                );
                Outcome::AwaitingPage {
                    document: binding.receipt.observed_document,
                    page: binding.receipt.observed_page,
                    prewrite: None,
                }
            } else {
                Outcome::Generated
            };
            written.sequence = root.next_sequence;
            written.sources.clear();
            written.correction_of = None;
            written.created_ms = request.updated_ms;
            root.next_sequence = root
                .next_sequence
                .checked_add(1)
                .context("selected sequence exhausted")?;
            BTreeSet::new()
        }
    };
    written.text = Some(request.text.clone());
    written.updated_ms = request.updated_ms;
    written.completion = None;
    Ledger::validate_turn(&written)?;
    let root_binding = root.binding;
    let mut records = vec![
        record(
            actor,
            request,
            BTreeSet::from([request.root.revision_id]),
            Record::Root(root),
        )?,
        record(actor, request, parents, Record::Turn(written.clone()))?,
    ];
    records.extend(targets::records(&projection, request, &written, actor)?);
    let acknowledgment = Acknowledgment {
        operation: request.operation,
        conversation: request.root.record_id,
        records: vec![written.id, request.root.record_id],
        applied_root_revision: records[0].revision_id,
        binding: root_binding,
    };
    let marked_question = match request.kind {
        SelectedReaderText::InterpretMarked {
            region,
            ref stock_overview,
            ..
        } => Some(Box::new(MarkedQuestion::from_selected(
            &projection,
            &pending::pin(&records[1])?,
            &written,
            region,
            stock_overview.as_ref().map(|overview| &overview.media),
        )?)),
        _ => None,
    };
    let fingerprint = match &marked_question {
        Some(mark) => mark.fingerprint(&acknowledgment)?,
        None => fingerprint.into(),
    };
    let receipt = Receipt {
        fingerprint,
        acknowledgment,
        admitted_intent: None,
        marked_question,
    };
    records.push(record(
        actor,
        request,
        BTreeSet::new(),
        Record::Receipt(receipt.clone()),
    )?);
    Ok((records, user.clone(), written, receipt))
}
fn recover(
    store: &Store,
    accepted: &SelectionToken,
    request: &SelectedReaderWrite,
    expected_fingerprint: &str,
    mut reads: Option<&mut SelectedReadBudget>,
) -> Result<Option<(SelectionTransaction, SelectedReaderAcknowledgment)>> {
    let transaction = match reads.as_deref_mut() {
        Some(reads) => {
            store.selected_receipt_with_budget(accepted.scope(), request.operation, reads)
        }
        None => store.selected_receipt(accepted.scope(), request.operation),
    }?;
    let Some(transaction) = transaction else {
        return Ok(None);
    };
    ensure!(
        transaction.mutation == SelectionMutation::Commit
            && transaction.previous_sha256.as_deref() == Some(accepted.selection_sha256()),
        "selected Reader original publication differs"
    );
    let predecessor = match reads.as_deref_mut() {
        Some(reads) => {
            store.selected_predecessor_with_budget(accepted.scope(), request.operation, reads)
        }
        None => store.selected_predecessor(accepted.scope(), request.operation),
    }?
    .context("selected Reader predecessor absent")?;
    ensure!(
        predecessor.store_generation == accepted.store_generation()
            && predecessor.aggregate_generation == accepted.aggregate_generation()
            && predecessor.accepted_base_sha256 == accepted.accepted_base_sha256()
            && predecessor.scope == *accepted.scope(),
        "selected Reader original token differs"
    );
    let actual = projection(store, &transaction, reads.as_deref_mut())?;
    let (receipt_envelope, Some(Record::Receipt(original_receipt))) = actual
        .head(
            Namespace::Conversation,
            Ledger::receipt_id(request.operation),
        )
        .context("selected Reader original receipt absent")?
    else {
        bail!("selected Reader original receipt variant")
    };
    let (expected, user, written, receipt) = prepare(
        store,
        &predecessor,
        request,
        receipt_envelope.actor_id,
        expected_fingerprint,
        reads,
    )?;
    ensure!(
        *original_receipt == receipt,
        "selected Reader original fingerprint or evidence differs"
    );
    // The mark pins the question and capture. Also reject a replay that
    // silently drops the selected subject from the original interpretation.
    ensure!(
        transaction.selected.records.len() == predecessor.selected.records.len() + expected.len(),
        "selected Reader original record count differs"
    );
    let root = pending::pin(&expected[0])?;
    let turn = pending::pin(&expected[1])?;
    actual.inspect(request.root.record_id)?;
    for envelope in expected {
        let reference = pending::pin(&envelope)?;
        ensure!(
            actual.exact_reference(&reference)? == &Ledger::decode(&envelope)?,
            "selected Reader original records differ"
        );
    }
    Ok(Some((
        transaction,
        SelectedReaderAcknowledgment {
            receipt,
            root,
            turn,
            user,
            written,
        },
    )))
}
impl SelectedAdmission {
    #[cfg(any(target_os = "linux", test))]
    pub(crate) fn recover_reader_text(
        &self,
        accepted: &SelectionToken,
        request: &SelectedReaderWrite,
        reads: &mut SelectedReadBudget,
    ) -> Result<bool> {
        input(request)?;
        ensure!(
            accepted.scope() == self.scope(),
            "foreign selected Reader scope"
        );
        Self::with_gates(&[self], |store| {
            Ok(recover(
                store,
                accepted,
                request,
                &fingerprint(accepted, request)?,
                Some(reads),
            )?
            .is_some())
        })
    }

    pub fn publish_reader_text(
        &self,
        accepted: &SelectionToken,
        request: SelectedReaderWrite,
    ) -> Result<SelectedReaderPublication> {
        self.publish_reader_text_joined(accepted, request, &[], |_| Ok(()))
    }
    /// Own the complete ordered set; the verifier must only use the supplied
    /// Store and must never reacquire a participating admission.
    pub(crate) fn publish_reader_text_joined(
        &self,
        accepted: &SelectionToken,
        request: SelectedReaderWrite,
        additional: &[&SelectedAdmission],
        verify_new: impl FnOnce(&Store) -> Result<()>,
    ) -> Result<SelectedReaderPublication> {
        self.publish_reader_text_with_reads(accepted, request, additional, None, |store, _| {
            verify_new(store)
        })
    }

    #[cfg(any(target_os = "linux", test))]
    pub(crate) fn publish_resident_reader_text_joined(
        &self,
        accepted: &SelectionToken,
        request: SelectedReaderWrite,
        additional: &[&SelectedAdmission],
        reads: &mut SelectedReadBudget,
        verify_new: impl FnOnce(&Store, &mut SelectedReadBudget) -> Result<()>,
    ) -> Result<SelectedReaderPublication> {
        self.publish_reader_text_with_reads(
            accepted,
            request,
            additional,
            Some(reads),
            |store, reads| verify_new(store, reads.context("resident Reader allowance absent")?),
        )
    }

    fn publish_reader_text_with_reads(
        &self,
        accepted: &SelectionToken,
        request: SelectedReaderWrite,
        additional: &[&SelectedAdmission],
        mut reads: Option<&mut SelectedReadBudget>,
        verify_new: impl FnOnce(&Store, Option<&mut SelectedReadBudget>) -> Result<()>,
    ) -> Result<SelectedReaderPublication> {
        input(&request)?;
        ensure!(
            accepted.scope() == self.scope(),
            "foreign selected Reader scope"
        );
        let fingerprint = fingerprint(accepted, &request)?;
        let mut admissions = Vec::with_capacity(additional.len() + 1);
        admissions.push(self);
        admissions.extend_from_slice(additional);
        let resident = reads.is_some();
        let publish = |store: &Store| {
            let mut verify = Some(verify_new);
            if let Some((transaction, acknowledgment)) = recover(
                store,
                accepted,
                &request,
                &fingerprint,
                reads.as_deref_mut(),
            )? {
                return Ok(SelectedReaderPublication::Historical {
                    transaction,
                    acknowledgment: Box::new(acknowledgment),
                });
            }
            if !resident {
                verify.take().unwrap()(store, reads.as_deref_mut())?;
            }
            ensure!(
                store.unavailable_commits()? == 0,
                "selected Reader store incomplete"
            );
            let _mode_lease = if resident {
                None
            } else {
                self.reader_mode_lease()?
            };
            let snapshot = match reads.as_deref_mut() {
                Some(reads) => store
                    .selected_snapshot_with_budget(self.scope(), MAX_ITEMS, reads)?
                    .map(|read| read.snapshot),
                None => store.selected_snapshot(self.scope(), MAX_ITEMS)?,
            }
            .context("selected Reader scope absent")?;
            ensure!(
                snapshot.token == *accepted,
                "selected Reader selection replaced"
            );
            let (records, _, _, _) = prepare(
                store,
                &snapshot.transaction,
                &request,
                store.actor_id,
                &fingerprint,
                reads.as_deref_mut(),
            )?;
            ensure!(
                records
                    .iter()
                    .map(|record| serde_json::to_vec(record).map(|bytes| bytes.len()))
                    .collect::<std::result::Result<Vec<_>, _>>()?
                    .iter()
                    .sum::<usize>()
                    <= MAX_METADATA,
                "selected Reader publication exceeds bound"
            );
            if let Some(verify) = verify {
                verify(store, reads.as_deref_mut())?;
            }
            let media = match &request.kind {
                SelectedReaderText::InterpretMarked {
                    stock_overview: Some(overview),
                    ..
                } => BTreeMap::from([(overview.media.sha256.clone(), overview.png.to_vec())]),
                _ => BTreeMap::new(),
            };
            let publication = store.commit_selected(accepted, request.operation, records, media);
            let recovered = recover(store, accepted, &request, &fingerprint, reads)?;
            match (publication, recovered) {
                (Ok(publication), Some((_, acknowledgment))) if !publication.replayed => {
                    Ok(SelectedReaderPublication::Published {
                        publication,
                        acknowledgment: Box::new(acknowledgment),
                    })
                }
                (_, Some((transaction, acknowledgment))) => {
                    Ok(SelectedReaderPublication::Historical {
                        transaction,
                        acknowledgment: Box::new(acknowledgment),
                    })
                }
                (Err(error), None) => Err(error),
                (Ok(_), None) => bail!("selected Reader acknowledgment unavailable"),
            }
        };
        if resident {
            Self::with_gates(&admissions, publish)
        } else {
            Self::with_ready_gate_set(&admissions, publish)
        }
    }
}
