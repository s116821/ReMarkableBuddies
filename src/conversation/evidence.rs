//! Durable ordinary historical selections. These facts confer no effect authority.
use super::{
    receiving::*,
    resolution::{SourceDirective, SourceResolutionRefusal},
    *,
};
pub use crate::storage::captured::RecordRef;
use crate::storage::{
    captured::{Captured, ReadBudget},
    MAX_METADATA, MAX_RECORD,
};
use serde::{Deserialize, Serialize};

#[cfg(test)]
thread_local! {
    pub(crate) static LAST_CONTEXT_REQUEST: std::cell::Cell<Option<Uuid>> = const { std::cell::Cell::new(None) };
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SnapshotIdentity {
    pub actor: Uuid,
    pub generation: Uuid,
    pub heads_sha256: String,
}
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RequestEvidence {
    pub evidence_version: u32,
    pub id: Uuid,
    pub conversation: Uuid,
    pub request_turn: Uuid,
    pub operation: Uuid,
    pub recorded_ms: u64,
    pub frame_json: String,
    pub frame_sha256: String,
    pub counted_tokens: usize,
    pub limits: ReceivingBudget,
    pub snapshot: SnapshotIdentity,
    pub root: RecordRef,
    pub turns: Vec<RecordRef>,
    pub sources: Vec<RecordRef>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    bound_history: Option<BoundHistoryEvidence>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct BoundHistoryEvidence {
    binding: RecordRef,
    outputs: Vec<RecordRef>,
}

impl RequestEvidence {
    fn references(&self) -> impl Iterator<Item = &RecordRef> {
        std::iter::once(&self.root)
            .chain(&self.turns)
            .chain(&self.sources)
            .chain(
                self.bound_history
                    .iter()
                    .flat_map(|history| std::iter::once(&history.binding).chain(&history.outputs)),
            )
    }

    pub fn identity(operation: Uuid) -> Uuid {
        Uuid::new_v5(
            &Uuid::NAMESPACE_URL,
            format!("urn:rmb:request-evidence:v1:{operation}").as_bytes(),
        )
    }
    pub(super) fn validate_shape(&self) -> Result<()> {
        let limit = validate_budget(&self.limits)?;
        ensure!(
            matches!(
                (self.evidence_version, &self.bound_history),
                (1, None) | (2, Some(_))
            ) && !self.operation.is_nil()
                && self.id == Self::identity(self.operation)
                && !self.conversation.is_nil()
                && !self.request_turn.is_nil()
                && !self.snapshot.actor.is_nil()
                && !self.snapshot.generation.is_nil()
                && crate::storage::valid_digest(&self.snapshot.heads_sha256)
                && self.frame_json.len() <= self.limits.max_encoded_bytes
                && digest(self.frame_json.as_bytes()) == self.frame_sha256
                && self.counted_tokens > 0
                && self.counted_tokens <= limit,
            "invalid request evidence"
        );
        let mut ids = BTreeSet::new();
        let mut bytes = 0u64;
        for r in self.references() {
            ensure!(
                !r.record.is_nil()
                    && !r.revision.is_nil()
                    && crate::storage::valid_digest(&r.object.sha256)
                    && r.object.bytes > 0
                    && r.object.bytes <= MAX_RECORD as u64
                    && ids.insert((r.namespace, r.record)),
                "invalid evidence reference"
            );
            bytes = bytes
                .checked_add(r.object.bytes)
                .context("reference overflow")?;
        }
        ensure!(
            ids.len() <= MAX_ITEMS && bytes <= MAX_METADATA as u64,
            "evidence reference bound"
        );
        Ok(())
    }
    fn fingerprint(&self) -> Result<String> {
        let domain = if self.evidence_version == 2 {
            "request-evidence-v2"
        } else {
            "request-evidence-v1"
        };
        Ledger::fingerprint(&(
            domain,
            self.conversation,
            self.request_turn,
            self.recorded_ms,
            &self.frame_json,
            self.counted_tokens,
            &self.limits,
        ))
    }
}
pub struct PreparedRequestEvidence {
    context: FrozenRequestContext,
    capture: Captured,
    root: RecordRef,
    turns: Vec<RecordRef>,
    sources: Vec<RecordRef>,
    bound_history: Option<BoundHistoryEvidence>,
    limits: ReceivingBudget,
}
impl PreparedRequestEvidence {
    pub fn context(&self) -> &FrozenRequestContext {
        &self.context
    }

    #[cfg(all(target_os = "linux", feature = "installed-resident-output"))]
    pub(crate) fn original_root(&self) -> ExpectedHeads {
        ExpectedHeads(BTreeSet::from([self.root.revision]))
    }

    #[cfg(all(target_os = "linux", feature = "installed-resident-output"))]
    pub(crate) fn original_generation(&self) -> Uuid {
        self.capture.generation
    }
}

/// Exact ordinary ledger heads carried through one live source-aware follow-up.
pub(crate) struct FollowupEvidence {
    capture: Captured,
    root: Uuid,
    #[cfg(all(target_os = "linux", feature = "installed-resident-output"))]
    request: Uuid,
}

pub(crate) struct FollowupRequestHead {
    generation: Uuid,
    root: Uuid,
    user: Uuid,
}

impl SubmittedUser {
    pub(super) fn matches_reader(turn: &Turn) -> bool {
        turn.role == Role::User
            && turn.mode == Mode::Reader
            && turn.outcome == Outcome::Interpreted
            && ["reader-user", "composer-user"]
                .iter()
                .any(|stage| turn.id == crate::writer::stage(turn.exchange, stage))
    }

    pub(crate) fn require_reader(turn: &Turn) -> Result<()> {
        ensure!(
            Self::matches_reader(turn)
                && turn.sources.is_empty()
                && turn.correction_of.is_none()
                && turn.text.as_deref().is_some_and(|text| {
                    !text.trim().is_empty()
                        && text.len() <= super::MAX_REQUEST_BYTES
                        && !text.contains('\0')
                }),
            "invalid Reader submission"
        );
        Ok(())
    }

    pub(crate) fn followup_head(&self) -> FollowupRequestHead {
        FollowupRequestHead {
            generation: self.generation,
            root: self.root_revision,
            user: self.turn_revision,
        }
    }
}

#[cfg(all(target_os = "linux", feature = "installed-resident-output"))]
impl FollowupRequestHead {
    pub(crate) fn from_pdf_interpretation(
        receipt: &WriteResult,
        published: &[Envelope],
        user: Uuid,
        generation: Uuid,
    ) -> Result<Self> {
        let turn = published
            .iter()
            .find(|record| record.namespace == Namespace::Conversation && record.record_id == user)
            .context("Interpreted PDF turn missing from publication")?;
        Ok(Self {
            generation,
            root: receipt.historical.applied_root_revision,
            user: turn.revision_id,
        })
    }

    #[cfg(all(target_os = "linux", feature = "installed-resident-output"))]
    pub(crate) fn from_stock_interpretation(
        ledger: &Ledger,
        request: &Turn,
        expected_root: &ExpectedHeads,
        expected_user: &ExpectedHeads,
    ) -> Result<Self> {
        let (generation, roots) = ledger
            .store
            .conditional_snapshot(Namespace::Conversation, request.conversation)?;
        let [root] = roots.as_slice() else {
            bail!("Stock Reader interpreted root is not singular");
        };
        let mut user = expected_user.0.iter();
        let revision = *user
            .next()
            .context("Stock Reader interpreted turn absent")?;
        ensure!(
            expected_root.0 == [root.revision_id].into() && user.next().is_none(),
            "Stock Reader interpreted heads changed"
        );
        Ok(Self {
            generation,
            root: root.revision_id,
            user: revision,
        })
    }

    pub(crate) fn expected_root(&self) -> ExpectedHeads {
        ExpectedHeads(BTreeSet::from([self.root]))
    }

    pub(crate) fn generation(&self) -> Uuid {
        self.generation
    }

    pub(crate) fn capture_interpreted(&self, ledger: &Ledger, user: &Turn) -> Result<Captured> {
        let captured = ledger.capture_marked_question(user.conversation)?;
        ensure!(
            captured.generation == self.generation
                && captured.records.iter().any(|(record, _)| {
                    record.namespace == Namespace::Conversation
                        && record.record_id == user.conversation
                        && record.revision_id == self.root
                })
                && captured.records.iter().any(|(record, _)| {
                    record.namespace == Namespace::Conversation
                        && record.record_id == user.id
                        && record.revision_id == self.user
                }),
            "marked Reader interpretation changed before presentation"
        );
        Ok(captured)
    }
}

impl FollowupEvidence {
    // Installed notebooks and PDFs share this persisted operation name.
    #[cfg(all(target_os = "linux", feature = "installed-resident-output"))]
    pub(super) fn provider_failure_operation(exchange: Uuid) -> Uuid {
        crate::writer::stage(exchange, "reader-pdf-provider-failure")
    }

    pub(crate) fn with_current<T>(
        &self,
        ledger: &Ledger,
        consume: impl FnOnce() -> Result<T>,
    ) -> Result<T> {
        self.capture.with_current(&ledger.store, consume)
    }

    pub(crate) fn root(&self) -> ExpectedHeads {
        ExpectedHeads(BTreeSet::from([self.root]))
    }

    pub(crate) fn generated(
        &mut self,
        ledger: &Ledger,
        operation: Uuid,
        draft: Turn,
    ) -> Result<ExpectedHeads> {
        self.generated_with_target(ledger, operation, draft, None)
    }

    pub(crate) fn generated_with_target(
        &mut self,
        ledger: &Ledger,
        operation: Uuid,
        draft: Turn,
        about_user: Option<Uuid>,
    ) -> Result<ExpectedHeads> {
        let id = draft.id;
        let result = ledger.append_followup(
            operation,
            self.root(),
            draft,
            Some(&mut self.capture),
            about_user,
        )?;
        self.root = result.historical.applied_root_revision;
        self.with_current(ledger, || Ok(()))?;
        let revision = self
            .capture
            .records
            .iter()
            .find(|(_, reference)| {
                reference.namespace == Namespace::Conversation && reference.record == id
            })
            .context("published Reader draft absent")?
            .1
            .revision;
        Ok(ExpectedHeads(BTreeSet::from([revision])))
    }

    #[cfg(all(target_os = "linux", feature = "installed-resident-output"))]
    pub(crate) fn record_provider_failure(
        &mut self,
        ledger: &Ledger,
        mut user: Turn,
        timestamp: u64,
    ) -> Result<(Turn, super::OutcomeFact)> {
        ensure!(user.id == self.request, "Captured PDF request differs");
        let operation = Self::provider_failure_operation(user.exchange);
        let (envelope, reference) = self
            .capture
            .records
            .iter()
            .find(|(_, reference)| {
                reference.namespace == Namespace::Conversation && reference.record == user.id
            })
            .context("Captured PDF user turn absent")?;
        ensure!(
            matches!(Ledger::decode(envelope)?, Record::Turn(saved) if saved == user),
            "Captured PDF user turn differs"
        );
        user.outcome = Outcome::Failed;
        user.updated_ms = timestamp;
        let mut published = Vec::new();
        let (write, _) = ledger.advance_with_capture(
            operation,
            self.root(),
            ExpectedHeads(BTreeSet::from([reference.revision])),
            user.clone(),
            Some(super::AdvanceReason::Ordinary(
                AttemptReason::ProviderFailure,
            )),
            None,
            None,
            Some(&self.capture),
            None,
            Some(&mut published),
        )?;
        let fact_id = Ledger::attempt_outcome_id(operation);
        let envelope = published
            .iter()
            .find(|record| {
                record.namespace == Namespace::Conversation && record.record_id == fact_id
            })
            .context("Reader provider failure outcome absent")?;
        let Record::OutcomeFact(fact) = Ledger::decode(envelope)? else {
            anyhow::bail!("Reader provider failure outcome differs");
        };
        self.capture.advance(published)?;
        self.root = write.historical.applied_root_revision;
        Ok((user, fact))
    }

    pub(crate) fn complete(
        &self,
        ledger: &Ledger,
        operation: Uuid,
        draft: ExpectedHeads,
        turn: Turn,
    ) -> Result<()> {
        ledger.complete_followup(operation, self.root(), draft, turn, &self.capture)?;
        Ok(())
    }

    pub(crate) fn draft(&self, id: Uuid) -> Result<Turn> {
        let (envelope, _) = self
            .capture
            .records
            .iter()
            .find(|(envelope, _)| {
                envelope.namespace == Namespace::Conversation && envelope.record_id == id
            })
            .context("Reader draft unavailable")?;
        let Record::Turn(draft) = Ledger::decode(envelope)? else {
            bail!("Reader draft kind changed");
        };
        Ok(draft)
    }
}
#[derive(Debug)]
pub struct HistoricalRequestEvidence {
    pub record: RequestEvidence,
    pub acknowledgment: Acknowledgment,
    /// Present availability, separate from the unchanged recorded frame.
    pub unavailable_media: Vec<Media>,
}
pub(super) fn matches(envelope: &Envelope, conversation: Uuid) -> bool {
    if !matches!(
        envelope.namespace,
        Namespace::Conversation | Namespace::Source | Namespace::ExportAssociation
    ) {
        return false;
    }
    let identity = conversation.to_string();
    let payload = &envelope.payload["record"];
    payload["conversation"].as_str() == Some(&identity)
        || payload["acknowledgment"]["conversation"].as_str() == Some(&identity)
        || (envelope.namespace == Namespace::Conversation && envelope.record_id == conversation)
}
impl Ledger {
    #[cfg(all(target_os = "linux", feature = "installed-resident-output"))]
    pub(crate) fn capture_prepared_pdf(&self, user: &Turn, root: Uuid) -> Result<Captured> {
        let capture = self.store.capture(user.conversation, matches)?;
        ensure!(
            capture.records.iter().any(|(envelope, _)| {
                envelope.namespace == Namespace::Conversation
                    && envelope.record_id == user.conversation
                    && envelope.revision_id == root
            }),
            "Prepared PDF conversation root changed"
        );
        let (turn, _) = capture
            .records
            .iter()
            .find(|(envelope, _)| {
                envelope.namespace == Namespace::Conversation && envelope.record_id == user.id
            })
            .context("Prepared PDF turn absent")?;
        ensure!(
            turn.parents.is_empty()
                && matches!(Self::decode(turn)?, Record::Turn(saved) if saved == *user),
            "Prepared PDF turn changed"
        );
        capture.with_current(&self.store, || Ok(()))?;
        Ok(capture)
    }

    pub(crate) fn append_reader_submission(
        &self,
        expected: ExpectedHeads,
        user: Turn,
    ) -> Result<SubmittedUser> {
        SubmittedUser::require_reader(&user)?;
        self.append_submitted_user(expected, user)
    }

    #[allow(clippy::too_many_arguments)]
    pub fn prepare_request_evidence(
        &self,
        conversation: Uuid,
        request_turn: Uuid,
        selection: Option<TurnRange>,
        source: RequestSource,
        budget: ReceivingBudget,
        retrieval: Option<&dyn crate::retrieval::Provider>,
        token_count: impl Fn(&str) -> Result<usize>,
    ) -> Result<PreparedRequestEvidence> {
        validate_budget(&budget)?;
        let (capture, records) = self.capture_request_records(conversation, false)?;
        self.prepare_captured_evidence(
            conversation,
            request_turn,
            selection,
            source,
            budget,
            retrieval,
            token_count,
            capture,
            records,
            None,
            None,
            None,
        )
    }
    /// Declare and assemble against one capture; publication keeps existing guards.
    #[allow(clippy::too_many_arguments)]
    pub fn prepare_request_evidence_with_directive(
        &self,
        conversation: Uuid,
        request_turn: Uuid,
        selection: Option<TurnRange>,
        directive: SourceDirective,
        budget: ReceivingBudget,
        retrieval: Option<&dyn crate::retrieval::Provider>,
        token_count: impl Fn(&str) -> Result<usize>,
    ) -> Result<PreparedRequestEvidence> {
        self.prepare_declared_evidence(
            conversation,
            request_turn,
            selection,
            directive,
            budget,
            retrieval,
            token_count,
            None,
            None,
            FollowupMedia::All,
            None,
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn prepare_declared_evidence(
        &self,
        conversation: Uuid,
        request_turn: Uuid,
        selection: Option<TurnRange>,
        directive: SourceDirective,
        budget: ReceivingBudget,
        retrieval: Option<&dyn crate::retrieval::Provider>,
        token_count: impl Fn(&str) -> Result<usize>,
        followup: Option<FollowupRequestHead>,
        notebook: Option<&crate::retrieval::notebook::SuppliedNotebook<'_>>,
        media: FollowupMedia,
        history_binding: Option<&HistoricalPageAssociation>,
    ) -> Result<PreparedRequestEvidence> {
        #[cfg(test)]
        LAST_CONTEXT_REQUEST.set(Some(request_turn));
        validate_budget(&budget)?;
        let allow_notebook = notebook.is_some();
        ensure!(
            !allow_notebook || followup.is_some(),
            "notebook input requires a captured Reader follow-up"
        );
        let (capture, records) = self
            .capture_request_records(conversation, followup.is_some())
            .map_err(|_| SourceResolutionRefusal::HistoryUnavailable)?;
        if let Some(head) = &followup {
            ensure!(
                capture.generation == head.generation
                    && capture
                        .records
                        .iter()
                        .any(|(e, _)| e.namespace == Namespace::Conversation
                            && e.record_id == conversation
                            && e.revision_id == head.root)
                    && capture
                        .records
                        .iter()
                        .any(|(e, _)| e.namespace == Namespace::Conversation
                            && e.record_id == request_turn
                            && e.revision_id == head.user),
                "Reader follow-up changed before source preparation"
            );
        }
        let anchor = match (&directive, &followup) {
            (SourceDirective::Inherit { operation, .. }, Some(_)) => *operation,
            _ => None,
        };
        let source = super::resolution::for_frame(
            &records,
            conversation,
            request_turn,
            directive,
            followup.is_some(),
            allow_notebook,
        )?;
        let mut verified_notebook = None;
        if followup.is_some() {
            match &source {
                RequestSource::Original {
                    expected,
                    source_record,
                    origin_turn,
                } => {
                    use crate::retrieval::SourceFormat;
                    ensure!(
                        retrieval.is_some()
                            && match expected.format {
                                SourceFormat::Pdf | SourceFormat::Epub => !allow_notebook,
                                SourceFormat::Notebook => allow_notebook,
                            },
                        "Reader follow-up requires independently admitted source input"
                    );
                    if let Some(operation) = anchor {
                        let prior = records
                            .iter()
                            .find_map(|record| match record {
                                Record::RequestEvidence(evidence)
                                    if evidence.operation == operation =>
                                {
                                    Some(evidence)
                                }
                                _ => None,
                            })
                            .ok_or(SourceResolutionRefusal::AnchorUnavailable)?;
                        let pinned = prior
                            .sources
                            .iter()
                            .find(|reference| reference.record == *source_record)
                            .ok_or(SourceResolutionRefusal::InvalidSource)?;
                        ensure!(
                            capture
                                .records
                                .iter()
                                .any(|(_, reference)| reference == pinned),
                            SourceResolutionRefusal::ChangedSource
                        );
                        if allow_notebook {
                            let origin = prior.turns.iter().find(|reference| {
                                reference.namespace == Namespace::Conversation
                                    && reference.record == *origin_turn
                            });
                            ensure!(
                                origin.is_some_and(|pinned| capture
                                    .records
                                    .iter()
                                    .any(|(_, reference)| reference == pinned)),
                                SourceResolutionRefusal::ChangedSource
                            );
                        }
                    }
                    if let Some(input) = notebook {
                        verified_notebook = Some(self.verify_followup_notebook(
                            &records,
                            *source_record,
                            expected,
                            input.source(),
                        )?);
                    }
                }
                RequestSource::CapturedPage { source_record, .. } => {
                    ensure!(
                        retrieval.is_none() && !allow_notebook,
                        "captured-page Reader request has an unexpected index"
                    );
                    if let Some(operation) = anchor {
                        let pinned = records.iter().find_map(|record| match record {
                            Record::RequestEvidence(evidence)
                                if evidence.operation == operation =>
                            {
                                evidence.sources.iter().find(|r| r.record == *source_record)
                            }
                            _ => None,
                        });
                        ensure!(
                            pinned.is_some_and(|reference| capture
                                .records
                                .iter()
                                .any(|(_, r)| r == reference)),
                            SourceResolutionRefusal::ChangedSource
                        );
                    }
                }
                RequestSource::NoDocument => {
                    ensure!(
                        retrieval.is_none() && !allow_notebook,
                        "source-less follow-up has source input"
                    )
                }
            }
        }
        self.prepare_captured_evidence(
            conversation,
            request_turn,
            selection,
            source,
            budget,
            retrieval,
            token_count,
            capture,
            records,
            followup.is_some().then_some(media),
            verified_notebook.as_ref(),
            history_binding,
        )
    }

    fn verify_followup_notebook(
        &self,
        records: &[Record],
        source_record: Uuid,
        key: &crate::retrieval::IndexKey,
        input: &crate::writer::notebook::ValidatedNotebook,
    ) -> Result<Media> {
        let archive = records
            .iter()
            .find_map(|record| match record {
                Record::ArchivedNormalizedSource(archive) if archive.id == source_record => {
                    Some(archive.as_ref())
                }
                _ => None,
            })
            .ok_or(SourceResolutionRefusal::InvalidSource)?;
        ensure!(
            archive.format == crate::retrieval::SourceFormat::Notebook
                && archive.selection == super::TextScope::SuppliedNotebook
                && notebook_key_matches(archive, key)
                && input.raw_sha256() == archive.raw_input_sha256
                && input.raw_bytes() as u64 == archive.raw_input_bytes,
            SourceResolutionRefusal::ChangedSource
        );
        // The capture holds the Source3 revision and its media descriptor,
        // but no lock. Loading verifies reachable canonical media and lineage.
        let committed = archive
            .load(&self.store)
            .map_err(|_| ReceivingRefusal::OriginalUnavailable)?;
        ensure!(
            committed.canonical_bytes() == input.canonical_bytes()
                && committed.units_sha256() == input.units_sha256(),
            SourceResolutionRefusal::ChangedSource
        );
        Ok(archive.media.clone())
    }

    fn capture_request_records(
        &self,
        conversation: Uuid,
        frozen_evidence: bool,
    ) -> Result<(Captured, Vec<Record>)> {
        self.complete_store()?;
        let capture = self.store.capture(conversation, matches)?;
        let snapshot = ConversationSnapshot::new(capture.records.iter().map(|(e, _)| e));
        let records = snapshot.inspect(conversation, false)?;
        if frozen_evidence {
            self.validate_snapshot_evidence(&records, &snapshot)?;
        } else {
            self.validate_evidence_records(&records)?;
        }
        Ok((capture, records))
    }
    #[allow(clippy::too_many_arguments)]
    fn prepare_captured_evidence(
        &self,
        conversation: Uuid,
        request_turn: Uuid,
        selection: Option<TurnRange>,
        source: RequestSource,
        budget: ReceivingBudget,
        retrieval: Option<&dyn crate::retrieval::Provider>,
        token_count: impl Fn(&str) -> Result<usize>,
        capture: Captured,
        records: Vec<Record>,
        followup_media: Option<FollowupMedia>,
        verified_notebook: Option<&Media>,
        history_binding: Option<&HistoricalPageAssociation>,
    ) -> Result<PreparedRequestEvidence> {
        let context = self.assemble_ordinary_request_context(
            conversation,
            request_turn,
            selection,
            source,
            budget.clone(),
            retrieval,
            token_count,
            records,
            followup_media,
            verified_notebook,
            history_binding.map(HistoricalPageAssociation::receipt),
        )?;
        // Keep legacy evidence unchanged when the ordinary history already
        // includes every supplied turn. Pin the additional proof only when used.
        let stock_source = matches!(context.source(), receiving::SourceAssociation::CapturedPage { source_record, .. }
            if matches!(source_record.as_ref(), Record::Source(_)));
        let binding_ref = if stock_source
            || context
                .history()
                .iter()
                .any(|turn| !ContextPurpose::Model.admits(turn))
        {
            let binding = history_binding.context("Unconfirmed Reader history lacks a binding")?;
            let receipt = binding.receipt();
            let binding_id = Self::binding_id(receipt.observed_document, receipt.observed_page);
            let (envelope, reference) = capture
                .records
                .iter()
                .find(|(_, reference)| {
                    reference.namespace == Namespace::Conversation
                        && reference.record == binding_id
                        && reference.revision == binding.binding_revision()
                })
                .context("Bound Reader history changed before capture")?;
            ensure!(
                matches!(Self::decode(envelope)?, Record::Binding(saved) if saved.receipt == *receipt),
                "Bound Reader history binding changed"
            );
            Some(reference.clone())
        } else {
            None
        };
        let mut needs_output_fact = context
            .history()
            .iter()
            .filter_map(|turn| (turn.outcome == Outcome::ReconcileRequired).then_some(turn.id))
            .collect::<BTreeSet<_>>();
        let mut needed = context
            .history()
            .iter()
            .chain(std::iter::once(context.request()))
            .flat_map(|t| t.sources.iter().copied())
            .collect::<BTreeSet<_>>();
        if let Some(source_record) = context.source().source_record() {
            needed.insert(source_id(source_record).context("original source absent")?);
        }
        let root = capture
            .records
            .iter()
            .find(|(e, _)| e.namespace == Namespace::Conversation && e.record_id == conversation)
            .context("root absent")?
            .1
            .clone();
        let mut turns = Vec::new();
        let mut sources = Vec::new();
        let mut outputs = Vec::new();
        for (e, reference) in &capture.records {
            if e.kind != Kind::Value {
                continue;
            }
            match Self::decode(e)? {
                Record::Turn(t) if t.sequence <= context.request().sequence => {
                    turns.push((t.sequence, reference.clone()))
                }
                Record::OutcomeFact(fact)
                    if reader_output_pending(&fact, conversation)
                        && needs_output_fact.remove(&fact.turn) =>
                {
                    outputs.push(reference.clone());
                }
                r if source_id(&r).is_some_and(|id| needed.contains(&id)) => {
                    sources.push(reference.clone())
                }
                _ => {}
            }
        }
        ensure!(
            needs_output_fact.is_empty(),
            "Reader output evidence absent"
        );
        let bound_history = binding_ref.map(|binding| BoundHistoryEvidence { binding, outputs });
        turns.sort_by_key(|(sequence, _)| *sequence);
        Ok(PreparedRequestEvidence {
            context,
            capture,
            root,
            turns: turns.into_iter().map(|(_, r)| r).collect(),
            sources,
            bound_history,
            limits: budget,
        })
    }
    pub fn persist_request_evidence(
        &self,
        operation: Uuid,
        recorded_ms: u64,
        prepared: &PreparedRequestEvidence,
    ) -> Result<WriteResult> {
        self.publish_request_evidence(operation, recorded_ms, prepared, None)
    }

    pub(crate) fn persist_followup_evidence(
        &self,
        operation: Uuid,
        recorded_ms: u64,
        mut prepared: PreparedRequestEvidence,
    ) -> Result<(FrozenRequestContext, FollowupEvidence)> {
        let mut published = Vec::new();
        let written =
            self.publish_request_evidence(operation, recorded_ms, &prepared, Some(&mut published))?;
        prepared.capture.advance(published)?;
        let evidence = FollowupEvidence {
            capture: prepared.capture,
            root: written.historical.applied_root_revision,
            #[cfg(all(target_os = "linux", feature = "installed-resident-output"))]
            request: prepared.context.request().id,
        };
        evidence.with_current(self, || Ok(()))?;
        Ok((prepared.context, evidence))
    }

    fn publish_request_evidence(
        &self,
        operation: Uuid,
        recorded_ms: u64,
        prepared: &PreparedRequestEvidence,
        live_records: Option<&mut Vec<Envelope>>,
    ) -> Result<WriteResult> {
        ensure!(!operation.is_nil(), "nil evidence operation");
        let context = &prepared.context;
        let fact = RequestEvidence {
            evidence_version: if prepared.bound_history.is_some() {
                2
            } else {
                1
            },
            id: RequestEvidence::identity(operation),
            conversation: context.request().conversation,
            request_turn: context.request().id,
            operation,
            recorded_ms,
            frame_json: context.encoded_json().into(),
            frame_sha256: digest(context.encoded_json().as_bytes()),
            counted_tokens: context.counted_tokens(),
            limits: prepared.limits.clone(),
            snapshot: SnapshotIdentity {
                actor: prepared.capture.actor,
                generation: prepared.capture.generation,
                heads_sha256: prepared.capture.digest()?,
            },
            root: prepared.root.clone(),
            turns: prepared.turns.clone(),
            sources: prepared.sources.clone(),
            bound_history: prepared.bound_history.clone(),
        };
        fact.validate_shape()?;
        let fingerprint = fact.fingerprint()?;
        if let Some(prior) = self.replay_evidence(&fact, &fingerprint)? {
            ensure!(
                live_records.is_none(),
                "Reader follow-up evidence is historical"
            );
            return Ok(prior);
        }
        let pinned_records = fact
            .references()
            .map(|reference| {
                let (envelope, _) = prepared
                    .capture
                    .records
                    .iter()
                    .find(|(_, r)| r == reference)
                    .context("captured reference absent")?;
                Self::decode(envelope)
            })
            .collect::<Result<Vec<_>>>()?;
        validate_records(&fact, &pinned_records)?;
        let root_envelope = prepared
            .capture
            .records
            .iter()
            .find(|(_, r)| r == &fact.root)
            .context("captured root absent")?
            .0
            .clone();
        let Record::Root(mut root) = Self::decode(&root_envelope)? else {
            bail!("captured root invalid");
        };
        root.updated_ms = root.updated_ms.max(recorded_ms);
        let root = self.envelope(
            Namespace::Conversation,
            fact.conversation,
            ExpectedHeads(BTreeSet::from([root_envelope.revision_id])),
            Record::Root(root),
            vec![],
        )?;
        let ack = Acknowledgment {
            operation,
            conversation: fact.conversation,
            records: vec![fact.id],
            applied_root_revision: root.revision_id,
            binding: match Self::decode(&root)? {
                Record::Root(r) => r.binding,
                _ => unreachable!(),
            },
        };
        let evidence = self.envelope(
            Namespace::Conversation,
            fact.id,
            ExpectedHeads::default(),
            Record::RequestEvidence(Box::new(fact.clone())),
            vec![],
        )?;
        // Include string escaping and every envelope field in the bounded serialization.
        encoded(&evidence, MAX_RECORD)?;
        let receipt = self.envelope(
            Namespace::Conversation,
            Self::receipt_id(operation),
            ExpectedHeads::default(),
            Record::Receipt(Receipt {
                fingerprint: fingerprint.clone(),
                acknowledgment: ack,
                admitted_intent: None,
                marked_question: None,
            }),
            vec![],
        )?;
        // Admit the complete original readback before committing. Otherwise a
        // large but individually valid fact could commit and immediately exceed
        // the shared reference-work bound while recovering its acknowledgment.
        let mut readback = ReadBudget::default();
        for reference in fact.references() {
            readback.charge(0)?;
            readback.charge(
                reference
                    .object
                    .bytes
                    .checked_mul(2)
                    .context("readback work overflow")?,
            )?;
        }
        for envelope in [&evidence, &root, &receipt] {
            readback.charge(0)?;
            readback.charge(
                (encoded(envelope, MAX_RECORD)?.len() as u64)
                    .checked_mul(2)
                    .context("readback envelope work overflow")?,
            )?;
        }
        let records = vec![evidence, root, receipt];
        let kept = live_records.is_some().then(|| records.clone());
        let attempted =
            self.store
                .commit_captured(&prepared.capture, records, live_records.is_some());
        // Recover the original winner even after an interrupted durable commit or a race.
        if let Some(prior) = self.replay_evidence(&fact, &fingerprint)? {
            if let Some((published, records)) = live_records.zip(kept) {
                ensure!(
                    attempted.is_ok_and(|(_, fresh)| fresh)
                        && prior.historical.applied_root_revision == records[1].revision_id,
                    "Reader follow-up evidence publication is uncertain or historical"
                );
                *published = records;
            }
            return Ok(prior);
        }
        attempted?;
        bail!("evidence receipt unavailable after publication")
    }
    fn operation_heads(&self, operation: Uuid) -> Result<[Option<Envelope>; 2]> {
        let pair = self.store.bounded_head_pair(
            Namespace::Conversation,
            RequestEvidence::identity(operation),
            Self::receipt_id(operation),
        )?;
        // Test observation is after the Store guard is dropped, never a callback
        // under its mutex. Publication may occur here without tearing the pair.
        #[cfg(test)]
        tests::after_operation_snapshot(&pair);
        Ok(pair)
    }
    fn replay_evidence(
        &self,
        input: &RequestEvidence,
        fingerprint: &str,
    ) -> Result<Option<WriteResult>> {
        self.complete_store()?;
        let pair = self.operation_heads(input.operation)?;
        let [fact, receipt] = pair;
        let (fact, receipt) = match (fact, receipt) {
            (None, None) => return Ok(None),
            (Some(fact), Some(receipt)) => (fact, receipt),
            _ => bail!("incomplete request-evidence operation"),
        };
        let Record::Receipt(stored_receipt) = Self::decode(&receipt)? else {
            bail!("invalid evidence receipt");
        };
        ensure!(
            stored_receipt.fingerprint == fingerprint
                && stored_receipt.acknowledgment.operation == input.operation,
            "operation fingerprint conflict"
        );
        let historical = self.read_evidence_pair(
            input.conversation,
            input.request_turn,
            input.operation,
            &fact,
            &receipt,
            &mut ReadBudget::default(),
            false,
        )?;
        ensure!(
            historical.record.fingerprint()? == fingerprint
                && historical.acknowledgment == stored_receipt.acknowledgment,
            "evidence replay mismatch"
        );
        let ack = historical.acknowledgment;
        Ok(Some(WriteResult {
            current_root: self.store.bounded_heads(
                Namespace::Conversation,
                ack.conversation,
                MAX_ITEMS,
            )?,
            current_binding: match ack.binding {
                Some(id) => self
                    .store
                    .bounded_heads(Namespace::Conversation, id, MAX_ITEMS)?,
                None => vec![],
            },
            historical: ack,
        }))
    }
    pub fn request_evidence(
        &self,
        conversation: Uuid,
        request_turn: Uuid,
        operation: Uuid,
    ) -> Result<Option<HistoricalRequestEvidence>> {
        self.complete_store()?;
        ensure!(
            !conversation.is_nil() && !request_turn.is_nil() && !operation.is_nil(),
            "nil historical identity"
        );
        let [fact, receipt] = self.operation_heads(operation)?;
        match (fact, receipt) {
            (None, None) => Ok(None),
            (Some(fact), Some(receipt)) => self
                .read_evidence_pair(
                    conversation,
                    request_turn,
                    operation,
                    &fact,
                    &receipt,
                    &mut ReadBudget::default(),
                    true,
                )
                .map(Some),
            _ => bail!("incomplete request-evidence operation"),
        }
    }
    #[allow(clippy::too_many_arguments)]
    fn read_evidence_pair(
        &self,
        conversation: Uuid,
        request_turn: Uuid,
        operation: Uuid,
        envelope: &Envelope,
        receipt: &Envelope,
        budget: &mut ReadBudget,
        observe_media: bool,
    ) -> Result<HistoricalRequestEvidence> {
        ensure!(envelope.parents.is_empty(), "mutable evidence");
        let Record::RequestEvidence(fact) = Self::decode(envelope)? else {
            bail!("wrong evidence kind");
        };
        ensure!(
            fact.conversation == conversation
                && fact.request_turn == request_turn
                && fact.operation == operation,
            "historical evidence identity mismatch"
        );
        let (ack, media) =
            self.validate_evidence_pair(&fact, envelope, receipt, budget, observe_media)?;
        Ok(HistoricalRequestEvidence {
            record: *fact,
            acknowledgment: ack,
            unavailable_media: media,
        })
    }
    pub(super) fn validate_evidence_records(&self, records: &[Record]) -> Result<()> {
        let mut budget = ReadBudget::default();
        for record in records {
            if let Record::RequestEvidence(fact) = record {
                self.validate_evidence(fact, &mut budget)?;
            } else if let Record::Receipt(
                receipt @ super::Receipt {
                    marked_question: Some(_),
                    ..
                },
            ) = record
            {
                let ack = &receipt.acknowledgment;
                let envelope = self
                    .store
                    .value(Namespace::Conversation, Self::receipt_id(ack.operation))?
                    .context("marked question receipt absent")?;
                ensure!(
                    Self::decode(&envelope)? == *record,
                    "marked question receipt changed"
                );
                self.validate_marked_question(&envelope, ack.conversation, &mut budget)?;
            }
        }
        Ok(())
    }
    /// Validate evidence against the caller's one captured head set. Only the
    /// immutable referenced objects and original transaction are read afterward;
    /// evidence/receipt heads must not be refreshed independently of that set.
    pub(super) fn validate_snapshot_evidence<'a>(
        &self,
        records: &[Record],
        snapshot: &ConversationSnapshot<'a, impl Iterator<Item = &'a Envelope> + Clone>,
    ) -> Result<()> {
        let mut budget = ReadBudget::default();
        let head = |id| {
            snapshot
                .head(id)
                .context("evidence snapshot head absent")?
                .context("evidence snapshot head conflicted")
        };
        for record in records {
            if let Record::RequestEvidence(fact) = record {
                self.validate_evidence_pair(
                    fact,
                    head(RequestEvidence::identity(fact.operation))?,
                    head(Self::receipt_id(fact.operation))?,
                    &mut budget,
                    false,
                )?;
            } else if let Record::Receipt(
                receipt @ super::Receipt {
                    marked_question: Some(_),
                    ..
                },
            ) = record
            {
                let ack = &receipt.acknowledgment;
                self.validate_marked_question(
                    head(Self::receipt_id(ack.operation))?,
                    ack.conversation,
                    &mut budget,
                )?;
            }
        }
        Ok(())
    }
    fn validate_evidence(
        &self,
        fact: &RequestEvidence,
        budget: &mut ReadBudget,
    ) -> Result<(Acknowledgment, Vec<Media>)> {
        let [envelope, receipt] = self.operation_heads(fact.operation)?;
        self.validate_evidence_pair(
            fact,
            &envelope.context("evidence head absent")?,
            &receipt.context("evidence receipt absent")?,
            budget,
            false,
        )
    }
    fn validate_evidence_pair(
        &self,
        fact: &RequestEvidence,
        envelope: &Envelope,
        receipt: &Envelope,
        budget: &mut ReadBudget,
        observe_media: bool,
    ) -> Result<(Acknowledgment, Vec<Media>)> {
        fact.validate_shape()?;
        let mut records = Vec::new();
        for reference in fact.references() {
            records.push(Self::decode(
                &self.store.resolve_record(reference, budget)?,
            )?);
        }
        let media = validate_records(fact, &records)?;
        ensure!(
            envelope.parents.is_empty()
                && Self::decode(envelope)? == Record::RequestEvidence(Box::new(fact.clone())),
            "evidence head mismatch"
        );
        let transaction = self
            .store
            .original_transaction(envelope.revision_id, 3, budget)?;
        let ack = validate_transaction(fact, &transaction)?;
        validate_root_successor(fact, &records[0], &transaction)?;
        ensure!(
            transaction.iter().any(|e| e == receipt),
            "receipt head mismatch"
        );
        // Internal validations and replay need structural evidence only. Avoid
        // rereading every historical object's media while admitting a new turn.
        let unavailable = if observe_media {
            media
                .into_iter()
                .filter(|item| {
                    self.store
                        .open_object(&ObjectRef {
                            sha256: item.sha256.clone(),
                            bytes: item.bytes,
                        })
                        .is_err()
                })
                .collect()
        } else {
            Vec::new()
        };
        Ok((ack, unavailable))
    }
}
fn validate_root_successor(
    fact: &RequestEvidence,
    original: &Record,
    transaction: &[Envelope],
) -> Result<()> {
    let Record::Root(mut expected) = original.clone() else {
        bail!("original root kind");
    };
    expected.updated_ms = expected.updated_ms.max(fact.recorded_ms);
    ensure!(
        transaction
            .iter()
            .any(|e| Ledger::decode(e).ok() == Some(Record::Root(expected.clone()))),
        "evidence changed root allocation or binding"
    );
    Ok(())
}
/// Maintenance already verified the raw objects. Reuse the domain validators
/// against its immutable inventory, including exact original manifest refs.
pub(super) fn validate_cleanup(
    snapshot: &crate::storage::conversation_cleanup::Snapshot,
) -> Result<()> {
    let mut budget = ReadBudget::default();
    let mut cache = BTreeMap::<Uuid, Record>::new();
    for e in &snapshot.history {
        if e.kind != Kind::Value {
            continue;
        }
        let Record::RequestEvidence(fact) = Ledger::decode(e)? else {
            continue;
        };
        fact.validate_shape()?;
        ensure!(
            e.parents.is_empty()
                && snapshot
                    .current
                    .iter()
                    .filter(|h| h.namespace == e.namespace && h.record_id == e.record_id)
                    .eq(std::iter::once(e)),
            "mutable or conflicted evidence"
        );
        let mut records = Vec::new();
        for r in fact.references() {
            budget.charge(0)?;
            ensure!(
                snapshot.raw_hashes.get(&r.revision) == Some(&r.object.sha256),
                "cleanup pinned hash mismatch"
            );
            let envelope = snapshot
                .history
                .iter()
                .find(|h| h.revision_id == r.revision)
                .context("cleanup pinned record absent")?;
            ensure!(
                envelope.namespace == r.namespace && envelope.record_id == r.record,
                "cleanup pinned owner mismatch"
            );
            ensure!(
                snapshot
                    .manifests
                    .iter()
                    .any(|m| m.records.contains(&r.object)),
                "cleanup original ref absent"
            );
            if let std::collections::btree_map::Entry::Vacant(entry) = cache.entry(r.revision) {
                budget.charge(
                    r.object
                        .bytes
                        .checked_mul(2)
                        .context("cleanup ref work overflow")?,
                )?;
                entry.insert(Ledger::decode(envelope)?);
            }
            records.push(cache[&r.revision].clone());
        }
        validate_records(&fact, &records)?;
        let hash = snapshot
            .raw_hashes
            .get(&e.revision_id)
            .context("cleanup evidence raw hash")?;
        let mut manifests = Vec::new();
        for m in &snapshot.manifests {
            for r in &m.records {
                budget.charge(0)?;
                if &r.sha256 == hash {
                    manifests.push(m);
                }
            }
        }
        ensure!(
            manifests.len() == 1 && manifests[0].records.len() == 3,
            "ambiguous cleanup evidence transaction"
        );
        let mut transaction = Vec::new();
        for r in &manifests[0].records {
            let member = snapshot
                .history
                .iter()
                .find(|h| snapshot.raw_hashes.get(&h.revision_id) == Some(&r.sha256))
                .context("cleanup transaction member absent")?;
            budget.charge(r.bytes.checked_mul(2).context("cleanup transaction work")?)?;
            transaction.push(member.clone());
        }
        let ack = validate_transaction(&fact, &transaction)?;
        validate_root_successor(&fact, &records[0], &transaction)?;
        let receipt = transaction
            .iter()
            .find(|h| h.record_id == Ledger::receipt_id(ack.operation))
            .context("cleanup receipt absent")?;
        ensure!(
            snapshot
                .current
                .iter()
                .filter(|h| h.namespace == receipt.namespace && h.record_id == receipt.record_id)
                .eq(std::iter::once(receipt)),
            "cleanup receipt head mismatch"
        );
    }
    Ok(())
}
pub(super) fn validate_records(fact: &RequestEvidence, records: &[Record]) -> Result<Vec<Media>> {
    fact.validate_shape()?;
    ensure!(
        records.len() == fact.references().count(),
        "evidence reference count"
    );
    let Record::Root(root) = &records[0] else {
        bail!("historical root absent");
    };
    ensure!(
        root.id == fact.conversation
            && fact.root.record == root.id
            && fact.root.namespace == Namespace::Conversation,
        "historical root mismatch"
    );
    let mut turns = Vec::new();
    for (index, record) in records[1..1 + fact.turns.len()].iter().enumerate() {
        let Record::Turn(turn) = record else {
            bail!("historical turn absent");
        };
        ensure!(
            turn.conversation == fact.conversation
                && turn.sequence == index as u64
                && turn.sequence < root.next_sequence,
            "historical turn prefix incomplete"
        );
        turns.push(turn);
    }
    ensure!(
        turns.last().is_some_and(|t| t.id == fact.request_turn),
        "historical request not prefix endpoint"
    );
    for turn in &turns {
        if let Some(corrected) = turn.correction_of {
            ensure!(
                turn.role == Role::User
                    && turns
                        .iter()
                        .any(|prior| prior.id == corrected && prior.sequence < turn.sequence),
                "historical correction target absent or foreign"
            );
        }
    }
    let source_start = 1 + fact.turns.len();
    let history_start = source_start + fact.sources.len();
    for record in &records[source_start..history_start] {
        ensure!(source_id(record).is_some(), "historical source kind");
    }
    let binding = if let Some(history) = &fact.bound_history {
        let Record::Binding(binding) = &records[history_start] else {
            bail!("historical Reader binding absent");
        };
        let receipt = &binding.receipt;
        Ledger::validate_binding_receipt(receipt)?;
        ensure!(
            history.binding.namespace == Namespace::Conversation
                && binding.id == history.binding.record
                && root.binding == Some(binding.id)
                && receipt.conversation == fact.conversation
                && super::settlement::installed_reader_origin(&receipt.evidence_origin)
                && binding.id
                    == Ledger::binding_id(receipt.observed_document, receipt.observed_page),
            "historical Reader binding mismatch"
        );
        let mut outputs = BTreeSet::new();
        for (reference, record) in history.outputs.iter().zip(&records[history_start + 1..]) {
            let Record::OutcomeFact(output) = record else {
                bail!("historical Reader output fact absent");
            };
            ensure!(
                reference.namespace == Namespace::Conversation
                    && reference.record == output.id
                    && reader_output_pending(output, fact.conversation)
                    && outputs.insert(output.turn)
                    && turns.iter().any(|turn| turn.id == output.turn
                        && turn.mode == Mode::Reader
                        && turn.role == Role::Assistant
                        && turn.outcome == Outcome::ReconcileRequired),
                "historical Reader output fact mismatch"
            );
        }
        Some(receipt)
    } else {
        None
    };
    receiving::validate_historical(
        &fact.frame_json,
        fact.conversation,
        fact.request_turn,
        &fact.limits,
        records,
        binding,
    )
}
pub(super) fn validate_transaction(
    fact: &RequestEvidence,
    transaction: &[Envelope],
) -> Result<Acknowledgment> {
    ensure!(transaction.len() == 3, "evidence transaction size");
    let mut root = None;
    let mut receipt = None;
    let mut evidence = None;
    for e in transaction {
        match Ledger::decode(e)? {
            Record::Root(r) if r.id == fact.conversation && root.is_none() => root = Some((e, r)),
            Record::RequestEvidence(r)
                if *r == *fact && evidence.is_none() && e.parents.is_empty() =>
            {
                evidence = Some(e)
            }
            Record::Receipt(r) if receipt.is_none() && e.parents.is_empty() => receipt = Some(r),
            _ => bail!("invalid evidence transaction member"),
        }
    }
    let (root_e, root) = root.context("evidence root absent")?;
    let receipt = receipt.context("evidence receipt absent")?;
    ensure!(
        evidence.is_some()
            && root_e.parents == BTreeSet::from([fact.root.revision])
            && receipt.admitted_intent.is_none()
            && receipt.fingerprint == fact.fingerprint()?
            && receipt.acknowledgment
                == Acknowledgment {
                    operation: fact.operation,
                    conversation: fact.conversation,
                    records: vec![fact.id],
                    applied_root_revision: root_e.revision_id,
                    binding: root.binding
                },
        "evidence acknowledgment mismatch"
    );
    Ok(receipt.acknowledgment)
}

#[cfg(test)]
#[path = "evidence_tests.rs"]
mod tests;
