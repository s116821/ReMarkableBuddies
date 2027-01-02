//! Explicit supplied text is historical source data, never a native observation.
use super::*;
use crate::retrieval::{Index, NormalizedDocument};
use serde::{Deserialize, Serialize};

pub const MAX_WRITER_SOURCE: usize = 48 * 1024;

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(tag = "scope", rename_all = "kebab-case", deny_unknown_fields)]
pub enum TextScope {
    Page { page: u32 },
    SuppliedNotebook,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct NormalizedTextSource {
    pub id: Uuid,
    pub conversation: Uuid,
    pub turn: Uuid,
    pub document: NormalizedDocument,
    pub selection: TextScope,
    pub guidance: Option<String>,
}
impl NormalizedTextSource {
    pub fn new(
        conversation: Uuid,
        turn: Uuid,
        document: NormalizedDocument,
        selection: TextScope,
        guidance: Option<String>,
    ) -> Result<Self> {
        let mut value = Self {
            id: Uuid::nil(),
            conversation,
            turn,
            document,
            selection,
            guidance,
        };
        value.id = value.identity()?;
        value.validate()?;
        Ok(value)
    }
    fn identity(&self) -> Result<Uuid> {
        let hash = digest(&serde_json::to_vec(&(
            self.conversation,
            self.turn,
            &self.document,
            &self.selection,
            &self.guidance,
        ))?);
        Ok(Uuid::new_v5(
            &Uuid::NAMESPACE_URL,
            format!("urn:rmb:normalized-text:v1:{hash}").as_bytes(),
        ))
    }
    pub fn validate(&self) -> Result<()> {
        ensure!(
            !self.conversation.is_nil() && !self.turn.is_nil() && self.id == self.identity()?,
            "invalid normalized source identity"
        );
        ensure!(
            serde_json::to_vec(self)?.len() <= MAX_WRITER_SOURCE,
            "normalized source exceeds Writer bound"
        );
        ensure!(
            self.guidance
                .as_ref()
                .is_none_or(|s| !s.trim().is_empty() && s.len() <= 4096 && !s.contains('\0')),
            "invalid explicit guidance"
        );
        Index::build(self.document.clone())?;
        let selected = self.selected();
        ensure!(
            !selected.is_empty() && selected.iter().any(|unit| !unit.text.trim().is_empty()),
            "empty source selection"
        );
        Ok(())
    }
    pub fn selected(&self) -> Vec<&crate::retrieval::SourceUnit> {
        self.document
            .units
            .iter()
            .filter(|unit| match self.selection {
                TextScope::Page { page } => unit.page == Some(page),
                TextScope::SuppliedNotebook => true,
            })
            .collect()
    }
}

/// Typed regional provenance stays outside the legacy schema-2 wire shape.
#[derive(Clone)]
pub(crate) struct WriterSource {
    pub normalized: NormalizedTextSource,
    pub region: Option<target::RegionSource>,
}
impl Serialize for WriterSource {
    fn serialize<S: serde::Serializer>(
        &self,
        serializer: S,
    ) -> std::result::Result<S::Ok, S::Error> {
        match &self.region {
            Some(region) => region.serialize(serializer),
            None => self.normalized.serialize(serializer),
        }
    }
}
impl std::ops::Deref for WriterSource {
    type Target = NormalizedTextSource;
    fn deref(&self) -> &Self::Target {
        &self.normalized
    }
}
impl WriterSource {
    pub(crate) fn ordinary(normalized: NormalizedTextSource) -> Self {
        Self {
            normalized,
            region: None,
        }
    }
    pub(crate) fn decode(record: Record) -> Result<Self> {
        match record {
            Record::NormalizedText(v) => Ok(Self::ordinary(*v)),
            Record::RegionSource(v) => {
                v.validate()?;
                Ok(Self {
                    normalized: v.normalized.clone(),
                    region: Some(*v),
                })
            }
            _ => bail!("not a Writer source"),
        }
    }
    fn record(&self) -> Record {
        match &self.region {
            Some(v) => Record::RegionSource(Box::new(v.clone())),
            None => Record::NormalizedText(Box::new(self.normalized.clone())),
        }
    }
    pub(crate) fn scope(&self) -> String {
        if self.document.extractor_revision == crate::writer::CONVERSATION_SOURCE {
            return format!("conversation:{}", self.conversation);
        }
        if let Some(region) = self
            .region
            .as_ref()
            .and_then(|r| r.installed_region.as_ref())
        {
            return region.scope();
        }
        format!(
            "normalized-document:{}:{}",
            self.document.document,
            if let Some(region) = &self.region {
                format!("target:{}", region.target.record)
            } else {
                match self.selection {
                    TextScope::Page { page } => format!("page:{page}"),
                    TextScope::SuppliedNotebook => "supplied-notebook".into(),
                }
            }
        )
    }
}

pub(crate) struct WriterPreparation {
    pub fresh: bool,
    pub root: ExpectedHeads,
    pub guards: Vec<Envelope>,
}

#[derive(Clone, Copy)]
pub(crate) enum WriterUser<'a> {
    Fresh,
    Regional(&'a Turn),
    Composer(&'a SubmittedUser),
}

impl Ledger {
    pub(crate) fn inherits_writer_target(
        &self,
        turn: &Turn,
        reference: &target::RecordRef,
    ) -> Result<bool> {
        let Some(envelope) = self
            .store
            .value(Namespace::Conversation, target::TargetUse::id(turn.id))?
        else {
            return Ok(false);
        };
        let Record::TargetUse(used) = Self::decode(&envelope)? else {
            return Ok(false);
        };
        Ok(used.action == target::Action::Inherit
            && used.turn == turn.id
            && used.conversation == turn.conversation
            && used.target.as_ref() == Some(reference)
            && self.current_target_reference(turn.conversation)?.as_ref() == Some(reference))
    }

    pub(crate) fn writer_preparation_current(
        &self,
        conversation: Uuid,
        prepared: &WriterPreparation,
    ) -> Result<bool> {
        self.complete_store()?;
        let heads = self.store.snapshot_heads_matching(
            &[Namespace::Conversation, Namespace::Source],
            MAX_ITEMS,
            |e| {
                (e.namespace == Namespace::Conversation && e.record_id == conversation)
                    || prepared.guards.iter().any(|guard| {
                        guard.namespace == e.namespace && guard.record_id == e.record_id
                    })
            },
        )?;
        let current = |namespace, id| {
            heads
                .iter()
                .filter(|e| e.namespace == namespace && e.record_id == id)
                .map(|e| e.revision_id)
                .collect::<BTreeSet<_>>()
        };
        Ok(
            current(Namespace::Conversation, conversation) == prepared.root.0
                && prepared
                    .guards
                    .iter()
                    .all(|guard| current(guard.namespace, guard.record_id) == guard.parents),
        )
    }
    /// Resolve the captured stock request and append its reply in one revision of the conversation.
    #[cfg(all(target_os = "linux", feature = "installed-resident-output"))]
    pub(crate) fn settle_stock_writer_capture(
        &self,
        conversation: Uuid,
        exchange: Uuid,
        expected: ExpectedHeads,
        request: &str,
        clarification: Option<&str>,
        now: u64,
    ) -> Result<()> {
        crate::writer::validate_request(request)?;
        let (_, root) = self.live_root(conversation, Some(&expected))?;
        let evidence = crate::writer::stage(exchange, "source-evidence");
        let saved = self
            .store
            .value(Namespace::Source, evidence)?
            .context("stock Writer original absent")?;
        let Record::Source(image) = Self::decode(&saved)? else {
            bail!("stock Writer original is not image evidence")
        };
        let id = image.turn;
        let circled = id == crate::writer::stage(exchange, "user");
        ensure!(
            image.conversation == conversation
                && (circled || id == crate::writer::stage(exchange, "source-capture")),
            "stock Writer original belongs to another submission"
        );
        let head = self
            .store
            .value(Namespace::Conversation, id)?
            .context("stock Writer capture absent")?;
        let Record::Turn(mut user) = Self::decode(&head)? else {
            bail!("stock Writer capture is not a turn")
        };
        ensure!(
            root.binding.is_some()
                && user.id == id
                && user.conversation == conversation
                && user.exchange == exchange
                && user.role == Role::User
                && user.mode == Mode::Writer
                && (user.outcome == Outcome::Prepared
                    || (circled
                        && clarification.is_none()
                        && user.outcome == Outcome::Interpreted
                        && user.text.as_deref() == Some(request)))
                && user.sources == [evidence],
            "stock Writer capture is no longer pending"
        );
        user.updated_ms = now;
        user.text = Some(request.into());
        let operation = crate::writer::stage(exchange, "stock-writer-feedback");
        let fingerprint = Self::fingerprint(&(operation, &expected, request, clarification))?;
        let reply = if let Some(message) = clarification {
            user.outcome = Outcome::Interpreted;
            Turn {
                id: crate::writer::stage(exchange, "clarification"),
                role: Role::Assistant,
                outcome: Outcome::Clarification,
                text: Some(message.into()),
                sequence: 0,
                sources: vec![],
                created_ms: now,
                ..user.clone()
            }
        } else {
            user.outcome = Outcome::Failed;
            crate::conversation_feedback::opened_failure_reply(&user, &AttemptReason::RequestFailed)
        };
        Self::validate_turn(&user)?;
        Self::validate_append_input(&reply, &[])?;
        let mut batch = self.prepare_append(expected, reply, vec![], root)?;
        batch.records.push(self.envelope(
            Namespace::Conversation,
            id,
            ExpectedHeads([head.revision_id].into()),
            Record::Turn(user),
            vec![],
        )?);
        if clarification.is_none() {
            let fact_id = Self::attempt_outcome_id(operation);
            batch.records.push(self.envelope(
                Namespace::Conversation,
                fact_id,
                ExpectedHeads::default(),
                Record::OutcomeFact(OutcomeFact {
                    id: fact_id,
                    conversation,
                    turn: id,
                    outcome: Outcome::Failed,
                    reason: AttemptReason::RequestFailed,
                    settlement: None,
                }),
                vec![],
            )?);
        }
        self.publish(
            operation,
            fingerprint,
            batch.root,
            batch.records,
            batch.binding,
        )?;
        Ok(())
    }

    pub(crate) fn writer_turn(&self, id: Uuid, conversation: Uuid) -> Result<Turn> {
        self.live_root(conversation, None)?;
        let e = self
            .store
            .value(Namespace::Conversation, id)?
            .context("Writer turn absent")?;
        let Record::Turn(turn) = Self::decode(&e)? else {
            bail!("not a turn")
        };
        ensure!(
            turn.conversation == conversation && turn.mode == Mode::Writer,
            "foreign Writer turn"
        );
        Ok(turn)
    }
    pub(crate) fn prepare_writer(
        &self,
        operation: Uuid,
        expected: ExpectedHeads,
        mut turn: Turn,
        source: WriterSource,
        selected: Option<Turn>,
        accepted: WriterUser<'_>,
    ) -> Result<WriterPreparation> {
        source.validate()?;
        if let Some(region) = &source.region {
            region.validate()?;
        }
        Self::validate_turn(&turn)?;
        ensure!(
            turn.role == Role::User
                && turn.mode == Mode::Writer
                && turn.outcome == Outcome::Interpreted
                && turn.sequence == 0
                && turn.sources == vec![source.id]
                && turn.conversation == source.conversation,
            "invalid Writer preparation"
        );
        let publication = match accepted {
            WriterUser::Composer(_) => crate::writer::stage(operation, "prepare-composer-writer"),
            _ => operation,
        };
        let fingerprint = match accepted {
            WriterUser::Regional(accepted) => {
                Self::fingerprint(&("prepare-fresh-regional-writer-v1", &turn, &source, accepted))?
            }
            WriterUser::Composer(accepted) if selected.is_some() => Self::fingerprint(&(
                "prepare-composer-writer-refinement-v1",
                accepted.turn_revision(),
                &turn,
                &source,
            ))?,
            WriterUser::Composer(accepted) => Self::fingerprint(&(
                "prepare-composer-writer-v1",
                accepted.turn_revision(),
                &source,
            ))?,
            WriterUser::Fresh => Self::fingerprint(&(
                "prepare-writer-v1",
                &turn,
                &source,
                selected.as_ref().map(|draft| draft.id),
            ))?,
        };
        if let WriterUser::Composer(submitted) = accepted {
            submitted.check_current(self)?;
        }
        if let Some(prior) = self.replay(publication, &fingerprint)? {
            return Ok(WriterPreparation {
                fresh: false,
                root: ExpectedHeads(BTreeSet::from([prior.historical.applied_root_revision])),
                guards: vec![],
            });
        }
        let (_, mut root) = self.live_root(turn.conversation, Some(&expected))?;
        let prior_user = if let WriterUser::Regional(accepted) = accepted {
            let region = source
                .region
                .as_ref()
                .context("fresh regional source absent")?;
            let current = self
                .store
                .value(Namespace::Conversation, accepted.id)?
                .context("fresh regional Writer request absent")?;
            let Record::Turn(saved) = Self::decode(&current)? else {
                anyhow::bail!("fresh regional Writer request kind differs");
            };
            ensure!(
                &saved == accepted
                    && saved.id == turn.id
                    && saved.conversation == turn.conversation
                    && saved.exchange == turn.exchange
                    && saved.role == turn.role
                    && saved.mode == turn.mode
                    && saved.outcome == turn.outcome
                    && saved.text == turn.text
                    && saved.sources.len() == 1
                    && saved.correction_of.is_none()
                    && selected.is_none()
                    && self.current_target_reference(turn.conversation)?.as_ref()
                        == Some(&region.target),
                "fresh regional Writer request changed"
            );
            turn = saved;
            turn.sources.push(source.id);
            Some(ExpectedHeads(BTreeSet::from([current.revision_id])))
        } else if let WriterUser::Composer(submitted) = accepted {
            let saved = submitted.turn();
            SubmittedUser::require_reader(saved)?;
            let (submitted_root, submitted_user) = submitted.heads();
            let exact_source = if let Some(prior) = &selected {
                prior.sequence < saved.sequence && turn.correction_of == Some(prior.id)
            } else {
                source.turn == saved.id
                    && match &source.region {
                        Some(region) => self.inherits_writer_target(saved, &region.target)?,
                        None => true,
                    }
            };
            ensure!(
                expected == submitted_root
                    && exact_source
                    && saved.id == turn.id
                    && saved.exchange == operation
                    && saved.conversation == turn.conversation
                    && saved.text == turn.text
                    && submitted
                        .composer_visit()
                        .is_some_and(|(document, page, _)| {
                            source.document.document == document
                                && root.binding == Some(Self::binding_id(document, page))
                        }),
                "composer Writer request changed"
            );
            turn.sequence = saved.sequence;
            turn.created_ms = saved.created_ms;
            turn.updated_ms = saved.updated_ms;
            Some(submitted_user)
        } else {
            // Publication time is assigned after replay comparison.
            turn.created_ms = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_millis()
                .min(u64::MAX as u128) as u64;
            turn.updated_ms = turn.created_ms;
            None
        };
        let mut records = Vec::new();
        let source_parents = if source.turn == turn.id {
            ExpectedHeads::default()
        } else {
            let current = self
                .store
                .value(Namespace::Source, source.id)?
                .context("source absent")?;
            ensure!(
                serde_json::to_vec(&WriterSource::decode(Self::decode(&current)?)?)?
                    == serde_json::to_vec(&source)?,
                "source changed"
            );
            ExpectedHeads(BTreeSet::from([current.revision_id]))
        };
        records.push(self.envelope(
            Namespace::Source,
            source.id,
            source_parents,
            source.record(),
            source.region.as_ref().map_or_else(Vec::new, |r| r.media()),
        )?);
        if let Some(selected) = selected {
            let id = selected.id;
            let current = self
                .store
                .value(Namespace::Conversation, id)?
                .context("selected draft absent")?;
            let draft = self.writer_turn(id, turn.conversation)?;
            ensure!(
                draft == selected
                    && draft.role == Role::Assistant
                    && draft.outcome == Outcome::Generated
                    && draft.sources == vec![source.id],
                "invalid selected draft"
            );
            records.push(self.envelope(
                Namespace::Conversation,
                id,
                ExpectedHeads(BTreeSet::from([current.revision_id])),
                Record::Turn(draft),
                vec![],
            )?);
        }
        self.validate_correction_target(&turn)?;
        if prior_user.is_none() {
            turn.sequence = root.next_sequence;
            root.next_sequence = root
                .next_sequence
                .checked_add(1)
                .context("sequence exhausted")?;
            root.updated_ms = turn.updated_ms;
        }
        if let Some(region) = source.region.as_ref().filter(|_| prior_user.is_none()) {
            let used = target::TargetUse {
                id: target::TargetUse::id(turn.id),
                conversation: turn.conversation,
                turn: turn.id,
                action: target::Action::Inherit,
                target: Some(region.target.clone()),
                about: None,
                inline_body_sha256: None,
            };
            records.push(self.envelope(
                Namespace::Conversation,
                used.id,
                ExpectedHeads::default(),
                Record::TargetUse(Box::new(used)),
                vec![],
            )?);
        }
        let guards = records
            .iter()
            .map(|e| {
                let mut guard = e.clone();
                guard.parents = BTreeSet::from([e.revision_id]);
                guard.revision_id = Uuid::new_v4();
                guard.operation_id = Uuid::new_v4();
                guard
            })
            .collect();
        records.push(self.envelope(
            Namespace::Conversation,
            turn.id,
            prior_user.unwrap_or_default(),
            Record::Turn(turn),
            vec![],
        )?);
        let binding = root.binding;
        let root_envelope = self.envelope(
            Namespace::Conversation,
            root.id,
            expected,
            Record::Root(root),
            vec![],
        )?;
        let root_heads = ExpectedHeads(BTreeSet::from([root_envelope.revision_id]));
        let (_, fresh) =
            self.publish_observed(publication, fingerprint, root_envelope, records, binding)?;
        Ok(WriterPreparation {
            fresh,
            root: root_heads,
            guards,
        })
    }
    pub(crate) fn finish_writer(
        &self,
        operation: Uuid,
        prepared: WriterPreparation,
        mut turn: Turn,
    ) -> Result<(WriteResult, Option<WriterSelection>)> {
        ensure!(
            prepared.fresh
                && turn.role == Role::Assistant
                && turn.mode == Mode::Writer
                && matches!(
                    turn.outcome,
                    Outcome::Generated | Outcome::Failed | Outcome::Canceled
                ),
            "invalid Writer finish"
        );
        Self::validate_turn(&turn)?;
        let fingerprint = Self::fingerprint(&("finish-writer-v1", &turn))?;
        let (_, mut root) = self.live_root(turn.conversation, Some(&prepared.root))?;
        turn.sequence = root.next_sequence;
        root.next_sequence = root
            .next_sequence
            .checked_add(1)
            .context("sequence exhausted")?;
        root.updated_ms = turn.updated_ms;
        let generated = turn.outcome == Outcome::Generated;
        let source = prepared
            .guards
            .iter()
            .find(|e| e.namespace == Namespace::Source)
            .cloned();
        let mut records = prepared.guards;
        let draft = self.envelope(
            Namespace::Conversation,
            turn.id,
            ExpectedHeads::default(),
            Record::Turn(turn),
            vec![],
        )?;
        records.push(draft.clone());
        let binding = root.binding;
        let root_envelope = self.envelope(
            Namespace::Conversation,
            root.id,
            prepared.root,
            Record::Root(root),
            vec![],
        )?;
        let selection = if generated {
            Some(WriterSelection::published(
                &root_envelope,
                &draft,
                &source.context("Writer source guard absent")?,
            )?)
        } else {
            None
        };
        let (result, fresh) =
            self.publish_observed(operation, fingerprint, root_envelope, records, binding)?;
        Ok((result, if fresh { selection } else { None }))
    }
}
