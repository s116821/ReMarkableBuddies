//! Eligibility of ordinary settled history; no native operation or migration.
use super::*;
use crate::{
    conversation_maintenance::{Binding as ExpectedBinding, Expected, Summary},
    storage::conversation_cleanup::Snapshot,
};
pub(crate) struct Eligibility {
    pub root: Expected,
    pub binding: Option<ExpectedBinding>,
    pub summary: Summary,
    pub requires_deleted_page: bool,
}
pub(crate) fn eligible(
    snapshot: &Snapshot,
    target: Uuid,
    budget: &mut crate::storage::conversation_cleanup::Budget,
) -> Result<Eligibility> {
    evidence::validate_cleanup(snapshot)?;
    let mut by_hash = BTreeMap::new();
    let mut by_revision = BTreeMap::new();
    let mut first_turns = BTreeMap::new();
    for e in &snapshot.history {
        budget.charge(0, 1)?;
        by_revision.insert(e.revision_id, e);
        by_hash.insert(
            snapshot
                .raw_hashes
                .get(&e.revision_id)
                .context("raw envelope identity")?
                .clone(),
            e,
        );
    }
    let mut membership = BTreeMap::<String, Vec<&crate::storage::Manifest>>::new();
    for m in &snapshot.manifests {
        for r in &m.records {
            budget.charge(0, 1)?;
            membership.entry(r.sha256.clone()).or_default().push(m);
        }
    }
    let mut decoded = BTreeMap::new();
    let mut heads = BTreeMap::<(Namespace, Uuid), Vec<&Envelope>>::new();
    for e in &snapshot.history {
        budget.charge(0, 1)?;
        let record = (e.kind == Kind::Value)
            .then(|| Ledger::decode(e))
            .transpose()?;
        ensure!(
            e.domain_schema_version == SCHEMA
                || (e.namespace == Namespace::Source
                    && e.domain_schema_version == TEXT_SOURCE_SCHEMA
                    && (matches!(record.as_ref(), Some(Record::ResidentCapture(_)))
                        || matches!(record.as_ref(), Some(Record::NormalizedText(source))
                            if source.document.extractor_revision == crate::writer::CONVERSATION_SOURCE))),
            "selected/future history excluded"
        );
        if let Some(r) = record {
            if e.parents.is_empty()
                && matches!(&r, Record::Turn(turn) if turn.mode == Mode::Writer
                    && turn.role == Role::Assistant && turn.outcome == Outcome::Generated)
            {
                ensure!(
                    first_turns.insert(e.record_id, e).is_none(),
                    "ambiguous turn origin"
                );
            }
            let payload = &e.payload["record"];
            let belongs = match &r {
                Record::Root(r) => r.id == target,
                Record::Receipt(r) => r.acknowledgment.conversation == target,
                _ => payload["conversation"].as_str() == Some(target.to_string().as_str()),
            };
            ensure!(belongs, "foreign target history");
            match &r {
                Record::Receipt(r) => {
                    ensure!(r.admitted_intent.is_none(), "selected intent excluded")
                }
                Record::OutcomeFact(r) => ensure!(r.settlement.is_none(), "settlement excluded"),
                Record::Export(r) => ensure!(r.attempt.is_none(), "export attempt excluded"),
                _ => {}
            }
            decoded.insert(e.revision_id, r);
        }
    }
    for e in &snapshot.current {
        heads.entry((e.namespace, e.record_id)).or_default().push(e);
    }
    ensure!(
        heads.values().all(|h| h.len() == 1),
        "conflicted descendant"
    );
    let root_e = *heads
        .get(&(Namespace::Conversation, target))
        .and_then(|v| v.first())
        .context("root absent")?;
    let Record::Root(root) = decoded
        .get(&root_e.revision_id)
        .context("live root required")?
    else {
        bail!("invalid root")
    };
    ensure!(root.id == target, "foreign root");
    let mut binding = None;
    let mut turns = Vec::new();
    let mut summary = Summary::default();
    for e in &snapshot.current {
        if e.kind == Kind::Tombstone {
            continue;
        }
        let r = decoded
            .get(&e.revision_id)
            .context("current domain record")?;
        match r {
            Record::Root(r) => ensure!(r.id == target, "foreign root"),
            Record::Binding(b) => {
                ensure!(
                    b.conversation == target && Some(b.id) == root.binding && binding.is_none(),
                    "foreign/extra binding"
                );
                binding = Some(ExpectedBinding {
                    id: b.id.to_string(),
                    revision: e.revision_id.to_string(),
                    sha256: crate::storage::digest(&serde_json::to_vec(e)?),
                });
            }
            Record::Turn(t) => {
                ensure!(t.conversation == target, "foreign turn");
                turns.push((e, t));
                summary.turns += 1;
            }
            record if source_link(record).is_some() => {
                let (_, conversation, _) = source_link(record).context("source link")?;
                ensure!(conversation == target, "foreign source");
                summary.source_records += 1;
            }
            Record::Export(a) => {
                ensure!(
                    a.conversation == target && a.outcome == Outcome::Completed,
                    "unfinished export"
                );
                summary.export_associations += 1;
            }
            _ => {}
        }
    }
    ensure!(
        root.binding.is_some() == binding.is_some(),
        "binding absent"
    );
    let sequences: BTreeSet<_> = turns.iter().map(|(_, t)| t.sequence).collect();
    ensure!(
        sequences.len() == turns.len()
            && sequences.len() as u64 == root.next_sequence
            && sequences.iter().all(|n| *n < root.next_sequence),
        "incomplete chronology"
    );
    let current_sources: BTreeMap<_, _> = snapshot
        .current
        .iter()
        .filter_map(|e| {
            decoded
                .get(&e.revision_id)
                .and_then(|record| source_link(record).map(|(id, _, _)| (id, record)))
        })
        .collect();
    turns.sort_by_key(|(_, turn)| turn.sequence);
    let turns_by_id: BTreeMap<_, _> = turns.iter().map(|(_, turn)| (turn.id, *turn)).collect();
    let mut writer_users = BTreeMap::<Uuid, &Turn>::new();
    let mut writer_drafts = BTreeSet::new();
    for (envelope, turn) in &turns {
        for source_id in &turn.sources {
            budget.charge(0, 1)?;
            let record = current_sources
                .get(source_id)
                .context("turn source absent")?;
            match record {
                Record::ResidentCapture(capture) if capture.turn != turn.id => {
                    let owner = turns_by_id.get(&capture.turn).filter(|owner| {
                        owner.role == Role::User
                            && owner.mode == Mode::Reader
                            && owner.exchange == turn.exchange
                            && owner.sequence < turn.sequence
                    });
                    ensure!(
                        turn.role == Role::Assistant && turn.mode == Mode::Reader,
                        "foreign inherited Reader source"
                    );
                    validate_source_link(record, owner.context("Reader source owner absent")?)?;
                }
                Record::NormalizedText(source) => {
                    ensure!(
                        turn.mode == Mode::Writer && turn.sources == [source.id],
                        "foreign inherited Writer source"
                    );
                    if turn.role == Role::User {
                        if source.turn == turn.id {
                            validate_source_link(record, turn)?;
                        } else {
                            let prior = turn
                                .correction_of
                                .and_then(|id| turns_by_id.get(&id))
                                .filter(|draft| {
                                    writer_drafts.contains(&draft.id)
                                        && draft.exchange != turn.exchange
                                        && draft.sources == [source.id]
                                })
                                .context(
                                    "inherited Writer source lacks a verified earlier draft",
                                )?;
                            ensure!(
                                root.binding.is_some()
                                    && turn.id
                                        == crate::writer::stage(turn.exchange, "composer-user")
                                    && turn.outcome == Outcome::Interpreted
                                    && envelope.parents.len() == 1,
                                "inherited Writer source lacks a submitted refinement"
                            );
                            verify_typed_receipt(
                                snapshot,
                                (envelope, turn.conversation),
                                (
                                    crate::writer::stage(turn.exchange, "prepare-composer-writer"),
                                    &[turn.id, source.id, prior.id],
                                ),
                                root.binding,
                                &by_hash,
                                &membership,
                                budget,
                            )?;
                        }
                        writer_users.insert(turn.exchange, turn);
                    } else {
                        let user = writer_users
                            .get(&turn.exchange)
                            .filter(|user| user.sources == [source.id])
                            .context("Writer source owner absent")?;
                        if crate::conversation_feedback::typed_reply_operation(turn).is_none() {
                            let origin = first_turns
                                .get(&turn.id)
                                .context("Writer draft origin absent")?;
                            ensure!(
                                user.id == crate::writer::stage(turn.exchange, "composer-user")
                                    && turn.id == crate::writer::stage(turn.exchange, "draft")
                                    && matches!(
                                        turn.outcome,
                                        Outcome::Generated | Outcome::Completed
                                    )
                                    && matches!(decoded.get(&origin.revision_id), Some(Record::Turn(draft))
                                        if draft.outcome == Outcome::Generated && draft.sources == turn.sources),
                                "inherited Writer source lacks a typed draft"
                            );
                            let mut records = vec![turn.id, source.id];
                            records.extend(user.correction_of);
                            verify_typed_receipt(
                                snapshot,
                                (origin, turn.conversation),
                                (crate::writer::stage(turn.exchange, "finish"), &records),
                                root.binding,
                                &by_hash,
                                &membership,
                                budget,
                            )?;
                            writer_drafts.insert(turn.id);
                        }
                    }
                }
                _ => validate_source_link(record, turn)?,
            }
        }
    }
    for (source_id, record) in &current_sources {
        budget.charge(0, 1)?;
        let (_, _, turn_id) = source_link(record).context("source shape")?;
        let turn = turns_by_id.get(&turn_id).context("source turn absent")?;
        ensure!(
            turn.sources.contains(source_id),
            "unreferenced source record"
        );
        validate_source_link(record, turn)?;
    }
    let mut exchanges = BTreeMap::<Uuid, Vec<(&Envelope, &Turn)>>::new();
    for (e, t) in &turns {
        Ledger::validate_turn(t)?;
        exchanges.entry(t.exchange).or_default().push((e, t));
    }
    let mut requires_deleted_page = false;
    for exchange in exchanges.values() {
        let users: Vec<_> = exchange
            .iter()
            .filter(|(_, t)| t.role == Role::User)
            .collect();
        let assistants: Vec<_> = exchange
            .iter()
            .filter(|(_, t)| t.role == Role::Assistant)
            .collect();
        ensure!(
            users.len() == 1 && assistants.len() <= 1,
            "ambiguous exchange"
        );
        let (ue, user) = *users[0];
        if let Some((_, a)) = assistants.first() {
            ensure!(
                a.sequence > user.sequence
                    && (a.mode == user.mode || crate::conversation_feedback::is_composer_notice(a)),
                "foreign response"
            );
        }
        let user_terminal = match user.outcome {
            Outcome::Interpreted => {
                ensure!(assistants.len() == 1, "unsettled interpreted request");
                None
            }
            Outcome::Failed | Outcome::Canceled => {
                Some(terminal(snapshot, ue, user, &by_hash, &membership, budget)?)
            }
            _ => bail!("unfinished request"),
        };
        for (e, a) in assistants {
            match a.outcome {
                Outcome::Completed | Outcome::Clarification => {}
                Outcome::Failed if crate::conversation_feedback::is_opened_reply(a) => {
                    let (reason, transaction) = user_terminal
                        .as_ref()
                        .context("opened failure lacks terminal request")?;
                    let hash = snapshot
                        .raw_hashes
                        .get(&e.revision_id)
                        .context("opened failure identity")?;
                    let manifests = membership.get(hash).context("opened failure manifest")?;
                    let matches_message =
                        crate::conversation_feedback::matches_saved_reason(a, reason)
                            || (*reason == AttemptReason::NativeOutputUnavailable
                                && a.text.as_deref()
                                    == Some(
                                        crate::conversation_feedback::SAVED_ANSWER_UNDISPLAYABLE,
                                    ));
                    ensure!(
                        user.mode == Mode::Reader
                            && user.outcome == Outcome::Failed
                            && matches_message
                            && a.created_ms == user.updated_ms
                            && a.completion.is_none()
                            && e.parents.is_empty()
                            && matches!(manifests.as_slice(), [m] if m.transaction_id == *transaction),
                        "opened failure differs from the terminal request"
                    );
                }
                Outcome::Failed
                    if crate::conversation_feedback::typed_reply_operation(a).is_some() =>
                {
                    verify_typed_reply(
                        snapshot,
                        (ue, user),
                        (e, a),
                        root.binding,
                        &by_hash,
                        &membership,
                        budget,
                    )?;
                }
                Outcome::Failed | Outcome::Canceled => {
                    terminal(snapshot, e, a, &by_hash, &membership, budget)?;
                }
                Outcome::ReconcileRequired => {
                    ensure!(
                        user.mode == Mode::Reader
                            && user.outcome == Outcome::Interpreted
                            && a.text.as_ref().is_some_and(|text| !text.is_empty())
                            && a.completion.is_none()
                            && a.sources == user.sources
                            && matches!(
                                user.sources.as_slice(),
                                [id] if matches!(current_sources.get(id), Some(Record::ResidentCapture(_)))
                            ),
                        "unsettled response is not an installed Reader submission"
                    );
                    let (reason, _) = terminal(snapshot, e, a, &by_hash, &membership, budget)?;
                    ensure!(
                        reason == AttemptReason::SubmittedUnverified,
                        "Reader effect remains uncertain"
                    );
                    let parent = |record: &Envelope| -> Result<&Envelope> {
                        ensure!(
                            record.parents.len() == 1,
                            "ambiguous Reader submission ancestry"
                        );
                        by_revision
                            .get(
                                record
                                    .parents
                                    .first()
                                    .context("Reader submission parent absent")?,
                            )
                            .copied()
                            .context("Reader submission parent absent")
                    };
                    let pending = parent(e)?;
                    let Record::Turn(pending_turn) = decoded
                        .get(&pending.revision_id)
                        .context("Reader pending turn absent")?
                    else {
                        bail!("invalid Reader pending turn")
                    };
                    let (reason, _) = terminal(
                        snapshot,
                        pending,
                        pending_turn,
                        &by_hash,
                        &membership,
                        budget,
                    )?;
                    let generated = parent(pending)?;
                    ensure!(
                        pending_turn.outcome == Outcome::ReconcileRequired
                            && reason == AttemptReason::OutputPending
                            && matches!(decoded.get(&generated.revision_id),
                                Some(Record::Turn(turn)) if turn.outcome == Outcome::Generated),
                        "missing original Reader output preparation"
                    );
                    ancestry(&by_revision, e, generated.revision_id, None, budget)?;
                    requires_deleted_page = true;
                }
                _ => bail!("unfinished response"),
            }
        }
    }
    // Immutable facts are assigned through exact transaction membership and turn ancestry.
    for e in &snapshot.history {
        budget.charge(0, 1)?;
        if let Some(Record::OutcomeFact(f)) = decoded.get(&e.revision_id) {
            let (current, latest) = turns
                .iter()
                .find(|(_, t)| t.id == f.turn)
                .context("orphan outcome fact")?;
            let completion = latest.completion.as_ref().filter(|proof| {
                f.reason == AttemptReason::OutputPending
                    && f.outcome == Outcome::ReconcileRequired
                    && latest.outcome == Outcome::Completed
                    && latest.mode == Mode::Reader
                    && latest.role == Role::Assistant
                    && Ledger::attempt_outcome_id(proof.native_operation) == f.id
                    && proof.procedure == proof.observation.evidence_procedure
                    && matches!(
                        proof.procedure.as_str(),
                        settlement::INSTALLED_FIRST_READER_READBACK
                            | settlement::INSTALLED_SUBMITTED_READBACK
                            | "installed-quiet-reused-scene-exact-readback-v1"
                    )
                    && proof
                        .observation
                        .content_revision
                        .as_deref()
                        .is_some_and(crate::storage::valid_digest)
                    && root.binding
                        == Some(Ledger::binding_id(
                            proof.observation.document,
                            proof.observation.page,
                        ))
            });
            let sha = snapshot
                .raw_hashes
                .get(&e.revision_id)
                .context("fact bytes absent")?;
            let ms = membership.get(sha).context("fact manifest absent")?;
            ensure!(ms.len() == 1, "ambiguous fact manifest");
            let mut related = Vec::new();
            let mut pending_receipt = None;
            for r in &ms[0].records {
                budget.charge(0, 1)?;
                if let Some(x) = by_hash.get(&r.sha256) {
                    if x.record_id == f.turn && x.kind == Kind::Value {
                        related.push(*x);
                    }
                    if x.namespace == Namespace::Conversation
                        && completion.is_some_and(|proof| {
                            x.record_id == Ledger::receipt_id(proof.native_operation)
                        })
                    {
                        ensure!(
                            pending_receipt.replace(*x).is_none(),
                            "ambiguous pending Reader receipt"
                        );
                    }
                }
            }
            ensure!(related.len() == 1, "ambiguous outcome transaction");
            let original = related[0];
            let Record::Turn(t) = decoded.get(&original.revision_id).context("outcome turn")?
            else {
                bail!("outcome turn shape")
            };
            ensure!(
                t.outcome == f.outcome && t.conversation == f.conversation,
                "contradictory outcome"
            );
            let saved_reader = completion.zip(pending_receipt).is_some_and(|(proof, receipt)| {
                original.actor_id == e.actor_id
                    && current.actor_id == e.actor_id
                    && receipt.actor_id == e.actor_id
                    && matches!(decoded.get(&receipt.revision_id), Some(Record::Receipt(receipt))
                        if receipt.acknowledgment.operation == proof.native_operation
                            && receipt.acknowledgment.conversation == f.conversation
                            && receipt.acknowledgment.binding == root.binding
                            && receipt.acknowledgment.records.contains(&f.id)
                            && receipt.acknowledgment.records.contains(&f.turn))
            });
            ancestry(
                &by_revision,
                current,
                original.revision_id,
                saved_reader.then_some(original.revision_id),
                budget,
            )?;
        }
    }
    Ok(Eligibility {
        root: Expected {
            revision: root_e.revision_id.to_string(),
            sha256: crate::storage::digest(&serde_json::to_vec(root_e)?),
        },
        binding,
        summary,
        requires_deleted_page,
    })
}
fn verify_typed_reply(
    snapshot: &Snapshot,
    (user_envelope, user): (&Envelope, &Turn),
    (reply_envelope, reply): (&Envelope, &Turn),
    binding: Option<Uuid>,
    by_hash: &BTreeMap<String, &Envelope>,
    membership: &BTreeMap<String, Vec<&crate::storage::Manifest>>,
    budget: &mut crate::storage::conversation_cleanup::Budget,
) -> Result<()> {
    let operation = crate::conversation_feedback::typed_reply_operation(reply)
        .context("typed reply operation missing")?;
    let notice = crate::conversation_feedback::is_composer_notice(reply);
    ensure!(
        binding.is_some()
            && user.id == crate::writer::stage(user.exchange, "composer-user")
            && user.outcome == Outcome::Interpreted
            && user.sources == reply.sources
            && user.mode == if notice { Mode::Reader } else { Mode::Writer }
            && user_envelope.actor_id == reply_envelope.actor_id
            && reply_envelope.parents.is_empty(),
        "typed reply differs from its submitted turn"
    );
    let mut records = vec![reply.id];
    records.extend(&user.sources);
    if !notice {
        records.extend(user.correction_of);
    }
    verify_typed_receipt(
        snapshot,
        (reply_envelope, reply.conversation),
        (operation, &records),
        binding,
        by_hash,
        membership,
        budget,
    )
}

fn verify_typed_receipt(
    snapshot: &Snapshot,
    (record, conversation): (&Envelope, Uuid),
    (operation, expected_records): (Uuid, &[Uuid]),
    binding: Option<Uuid>,
    by_hash: &BTreeMap<String, &Envelope>,
    membership: &BTreeMap<String, Vec<&crate::storage::Manifest>>,
    budget: &mut crate::storage::conversation_cleanup::Budget,
) -> Result<()> {
    let hash = snapshot
        .raw_hashes
        .get(&record.revision_id)
        .context("typed reply identity absent")?;
    let manifests = membership
        .get(hash)
        .context("typed reply manifest absent")?;
    let [manifest] = manifests.as_slice() else {
        bail!("ambiguous typed reply manifest");
    };
    let mut receipt = None;
    let mut root = None;
    for entry in &manifest.records {
        budget.charge(0, 1)?;
        let Some(envelope) = by_hash.get(&entry.sha256) else {
            continue;
        };
        if envelope.namespace != Namespace::Conversation || envelope.actor_id != record.actor_id {
            continue;
        }
        if envelope.record_id == Ledger::receipt_id(operation) {
            ensure!(
                receipt.replace(*envelope).is_none(),
                "ambiguous typed reply receipt"
            );
        } else if envelope.record_id == conversation {
            ensure!(
                root.replace(*envelope).is_none(),
                "ambiguous typed reply root"
            );
        }
    }
    let root = root.context("typed reply root absent")?;
    let receipt = receipt.context("typed reply receipt absent")?;
    let Record::Receipt(receipt_record) = Ledger::decode(receipt)? else {
        bail!("invalid typed reply receipt");
    };
    let ack = receipt_record.acknowledgment;
    ensure!(
        ack.operation == operation
            && ack.conversation == conversation
            && ack.binding == binding
            && ack.records.len() == expected_records.len()
            && expected_records.iter().all(|id| ack.records.contains(id))
            && ack.applied_root_revision == root.revision_id
            && root.parents.len() == 1
            && receipt.parents.is_empty()
            && original_root(root, conversation)? == binding,
        "typed reply receipt differs"
    );
    Ok(())
}

fn terminal(
    snapshot: &Snapshot,
    envelope: &Envelope,
    turn: &Turn,
    by_hash: &BTreeMap<String, &Envelope>,
    membership: &BTreeMap<String, Vec<&crate::storage::Manifest>>,
    budget: &mut crate::storage::conversation_cleanup::Budget,
) -> Result<(AttemptReason, Uuid)> {
    let sha = snapshot
        .raw_hashes
        .get(&envelope.revision_id)
        .context("terminal identity")?;
    let ms = membership.get(sha).context("terminal manifest")?;
    ensure!(ms.len() == 1, "ambiguous terminal manifest");
    let mut facts = Vec::new();
    for r in &ms[0].records {
        budget.charge(0, 1)?;
        if let Some(e) = by_hash.get(&r.sha256) {
            if e.kind == Kind::Value {
                if let Record::OutcomeFact(f) = Ledger::decode(e)? {
                    if f.turn == turn.id {
                        facts.push(f);
                    }
                }
            }
        }
    }
    if envelope.parents.len() == 1 {
        if let Some(parent) = snapshot
            .history
            .iter()
            .find(|e| envelope.parents.contains(&e.revision_id))
        {
            if let Record::Turn(old) = Ledger::decode(parent)? {
                if old.outcome == Outcome::ReconcileRequired && turn.outcome == Outcome::Failed {
                    ensure!(
                        facts.len() == 1
                            && matches!(
                                facts[0].reason,
                                AttemptReason::NoSuccessor | AttemptReason::InvalidSuccessor
                            ),
                        "uncertain request not explicitly settled"
                    );
                }
            }
        }
    }
    ensure!(
        facts.len() == 1
            && facts[0].outcome == turn.outcome
            && facts[0].conversation == turn.conversation,
        "terminal proof absent/contradictory"
    );
    Ok((facts.remove(0).reason, ms[0].transaction_id))
}
fn ancestry(
    by_revision: &BTreeMap<Uuid, &Envelope>,
    current: &Envelope,
    wanted: Uuid,
    saved_predecessor: Option<Uuid>,
    budget: &mut crate::storage::conversation_cleanup::Budget,
) -> Result<()> {
    let mut e = current;
    let mut seen = BTreeSet::new();
    loop {
        budget.charge(0, 1)?;
        ensure!(seen.insert(e.revision_id), "cyclic turn ancestry");
        if e.revision_id == wanted {
            return Ok(());
        }
        ensure!(e.parents.len() == 1, "ambiguous turn ancestry");
        let parent = *by_revision
            .get(e.parents.first().context("ancestry absent")?)
            .context("parent absent")?;
        ensure!(
            parent.record_id == current.record_id && parent.namespace == current.namespace,
            "foreign turn parent"
        );
        let Record::Turn(old) = Ledger::decode(parent)? else {
            bail!("invalid parent turn")
        };
        let Record::Turn(new) = Ledger::decode(e)? else {
            bail!("invalid turn")
        };
        ensure!(
            old.id == new.id
                && old.conversation == new.conversation
                && old.exchange == new.exchange
                && old.sequence == new.sequence
                && old.role == new.role
                && old.mode == new.mode
                && old.sources == new.sources
                && old.correction_of == new.correction_of
                && old.created_ms == new.created_ms,
            "immutable turn changed"
        );
        let permitted = matches!(
            (&old.outcome, &new.outcome),
            (
                Outcome::Prepared,
                Outcome::Interpreted
                    | Outcome::Failed
                    | Outcome::Canceled
                    | Outcome::ReconcileRequired
            ) | (
                Outcome::Generated,
                Outcome::Completed
                    | Outcome::Failed
                    | Outcome::Canceled
                    | Outcome::ReconcileRequired
            ) | (
                Outcome::ReconcileRequired,
                Outcome::Failed | Outcome::ReconcileRequired
            )
        );
        // A retained readback authorizes cleanup of only its exact pending predecessor.
        let verified_save = saved_predecessor == Some(parent.revision_id)
            && e.revision_id == current.revision_id
            && old.outcome == Outcome::ReconcileRequired
            && old.completion.is_none()
            && new.outcome == Outcome::Completed;
        ensure!(permitted || verified_save, "invalid outcome transition");
        if matches!(old.outcome, Outcome::Generated | Outcome::ReconcileRequired) {
            ensure!(old.text == new.text, "draft text changed");
        }
        e = parent;
    }
}

pub(crate) fn original_root(e: &Envelope, target: Uuid) -> Result<Option<Uuid>> {
    ensure!(
        e.namespace == Namespace::Conversation && e.domain_schema_version == SCHEMA,
        "original root schema"
    );
    let Record::Root(root) = Ledger::decode(e)? else {
        bail!("original root shape")
    };
    ensure!(
        root.id == target && e.record_id == target,
        "original root identity"
    );
    Ok(root.binding)
}

/// Classifies owned ordinary values without evaluating descendant eligibility.
pub(crate) fn inventory_value_is_root(e: &Envelope) -> Result<bool> {
    ensure!(
        e.namespace == Namespace::Conversation && e.domain_schema_version == SCHEMA,
        "ordinary conversation value required"
    );
    Ok(matches!(Ledger::decode(e)?, Record::Root(_)))
}
pub(crate) fn original_binding(e: &Envelope, target: Uuid, id: Uuid) -> Result<()> {
    ensure!(
        e.namespace == Namespace::Conversation && e.domain_schema_version == SCHEMA,
        "original binding schema"
    );
    let Record::Binding(binding) = Ledger::decode(e)? else {
        bail!("original binding shape")
    };
    ensure!(
        binding.conversation == target && binding.id == id && e.record_id == id,
        "original binding identity"
    );
    Ok(())
}

#[cfg(target_os = "linux")]
pub(crate) fn installed_inventory_binding(
    e: &Envelope,
    conversation: Uuid,
    id: Uuid,
) -> Result<Option<BindingReceipt>> {
    ensure!(
        e.namespace == Namespace::Conversation && e.domain_schema_version == SCHEMA,
        "ordinary inventory binding required"
    );
    let Record::Binding(binding) = Ledger::decode(e)? else {
        bail!("inventory binding shape")
    };
    ensure!(
        binding.id == id && binding.conversation == conversation && e.record_id == id,
        "inventory binding identity"
    );
    let receipt = binding.receipt;
    if receipt.evidence_origin != "installed-native-guarded-v1"
        || !receipt.acquisition.is_inserted()
    {
        return Ok(None);
    }
    Ledger::validate_binding_receipt(&receipt)?;
    Ok(Some(receipt))
}

#[cfg(target_os = "linux")]
pub(crate) fn verify_inventory_binding_ack(
    e: &Envelope,
    binding: &Envelope,
    placement: &BindingReceipt,
) -> Result<()> {
    let Record::Receipt(receipt) = Ledger::decode(e)? else {
        bail!("inventory binding acknowledgment shape")
    };
    let ack = &receipt.acknowledgment;
    ensure!(
        e.domain_schema_version == SCHEMA
            && e.actor_id == binding.actor_id
            && receipt.fingerprint == Ledger::fingerprint(&("bind", placement))?
            && ack.operation == placement.operation
            && ack.conversation == placement.conversation
            && ack.binding == Some(binding.record_id)
            && ack.records == [binding.record_id],
        "inventory binding acknowledgment differs"
    );
    Ok(())
}

fn source_link(record: &Record) -> Option<(Uuid, Uuid, Uuid)> {
    match record {
        Record::Source(s) => Some((s.id, s.conversation, s.turn)),
        Record::Capture(s) => Some((s.id, s.conversation, s.turn)),
        Record::LegacyCapture(s) => Some((s.id, s.conversation, s.turn)),
        Record::DevelopmentCapture(s) => Some((s.id, s.conversation, s.turn)),
        Record::ResidentCapture(s) => Some((s.id, s.conversation, s.turn)),
        Record::NormalizedText(s)
            if s.document.extractor_revision == crate::writer::CONVERSATION_SOURCE =>
        {
            Some((s.id, s.conversation, s.turn))
        }
        _ => None,
    }
}
fn validate_source_link(record: &Record, turn: &Turn) -> Result<()> {
    let (id, conversation, turn_id) = source_link(record).context("source shape")?;
    ensure!(
        conversation == turn.conversation && turn_id == turn.id && turn.sources.contains(&id),
        "source identity/linkage mismatch"
    );
    // Ledger::decode already applies each variant's original historical shape,
    // provenance and descriptor validation. Never reconstruct live SDK authority.
    if let Record::Source(source) = record {
        Ledger::validate_source(source, turn)?;
    }
    Ok(())
}
