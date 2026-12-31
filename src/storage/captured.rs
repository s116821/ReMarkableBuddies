//! Private ordinary read-set admission. No selected or maintenance authority.
use super::*;
use std::{io::Read, sync::Weak};

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RecordRef {
    pub namespace: Namespace,
    pub record: Uuid,
    pub revision: Uuid,
    pub object: ObjectRef,
}
#[derive(Clone)]
enum HeadSelection {
    Conversation(Uuid, fn(&Envelope, Uuid) -> bool),
    Values(BTreeSet<(Namespace, Uuid)>),
}
#[derive(Clone)]
pub(crate) struct Captured {
    store: Weak<Store>,
    pub generation: Uuid,
    pub actor: Uuid,
    selection: HeadSelection,
    pub records: Vec<(Envelope, RecordRef)>,
}
impl Captured {
    pub fn digest(&self) -> Result<String> {
        Ok(digest(&serde_json::to_vec(
            &self.records.iter().map(|(_, r)| r).collect::<Vec<_>>(),
        )?))
    }

    pub(crate) fn with_current<T>(
        &self,
        store: &Arc<Store>,
        consume: impl FnOnce() -> Result<T>,
    ) -> Result<T> {
        ensure!(
            Weak::ptr_eq(&self.store, &Arc::downgrade(store)),
            "preparation belongs to another Store"
        );
        let inner = store
            .inner
            .lock()
            .map_err(|_| anyhow::anyhow!("store mutex unavailable"))?;
        ensure!(
            inner.generation == self.generation && inner.index.unavailable == 0,
            "captured generation unavailable"
        );
        for (_, reference) in &self.records {
            let heads = inner
                .index
                .heads
                .get(&(reference.namespace, reference.record));
            ensure!(
                heads.is_some_and(|heads| heads.len() == 1 && heads.contains(&reference.revision))
                    && inner
                        .index
                        .records
                        .get(&reference.revision)
                        .is_some_and(|(_, hash)| hash == &reference.object.sha256)
                    && inner.index.record_ref(&reference.object.sha256) == Some(&reference.object),
                "captured reference changed"
            );
        }
        consume()
    }

    // Only advance with the exact envelopes of a definite fresh commit.
    pub(crate) fn advance(&mut self, records: Vec<Envelope>) -> Result<()> {
        for envelope in records {
            let bytes = serde_json::to_vec(&envelope)?;
            let reference = RecordRef {
                namespace: envelope.namespace,
                record: envelope.record_id,
                revision: envelope.revision_id,
                object: ObjectRef {
                    sha256: digest(&bytes),
                    bytes: bytes.len() as u64,
                },
            };
            self.records.retain(|(_, old)| {
                old.namespace != reference.namespace || old.record != reference.record
            });
            self.records.push((envelope, reference));
        }
        self.records.sort_by_key(|(_, reference)| {
            (reference.namespace, reference.record, reference.revision)
        });
        ensure!(self.records.len() <= MAX_ITEMS, "captured head bound");
        let bytes = self.records.iter().try_fold(0u64, |sum, (_, reference)| {
            sum.checked_add(reference.object.bytes)
                .context("capture byte overflow")
        })?;
        ensure!(bytes <= MAX_METADATA as u64, "captured metadata bound");
        Ok(())
    }
}
#[derive(Default)]
pub(crate) struct ReadBudget {
    bytes: u64,
    visits: usize,
    cache: BTreeMap<Uuid, (RecordRef, Envelope)>,
}
impl ReadBudget {
    pub fn charge(&mut self, bytes: u64) -> Result<()> {
        self.visits = self
            .visits
            .checked_add(1)
            .context("reference work overflow")?;
        self.bytes = self
            .bytes
            .checked_add(bytes)
            .context("reference byte overflow")?;
        ensure!(
            self.visits <= 8192 && self.bytes <= MAX_METADATA as u64,
            "historical reference work bound"
        );
        Ok(())
    }
}
fn capture_records(inner: &Inner, selection: &HeadSelection) -> Result<Vec<(Envelope, RecordRef)>> {
    let mut records = Vec::new();
    let mut bytes = 0u64;
    let mut append = |heads: &BTreeSet<Uuid>| -> Result<()> {
        for id in heads {
            ensure!(records.len() < MAX_ITEMS, "captured head bound");
            let (e, hash) = inner.index.records.get(id).context("head absent")?;
            let object = inner
                .index
                .record_ref(hash)
                .context("original committed reference absent")?
                .clone();
            ensure!(object.bytes <= MAX_RECORD as u64, "original record bound");
            let reference = RecordRef {
                namespace: e.namespace,
                record: e.record_id,
                revision: *id,
                object,
            };
            bytes = bytes
                .checked_add(reference.object.bytes)
                .context("capture byte overflow")?;
            ensure!(bytes <= MAX_METADATA as u64, "captured metadata bound");
            records.push((e.clone(), reference));
        }
        Ok(())
    };
    match selection {
        HeadSelection::Conversation(conversation, matches) => {
            for heads in inner.index.heads.values() {
                if heads.iter().any(|id| {
                    inner
                        .index
                        .records
                        .get(id)
                        .is_some_and(|(e, _)| matches(e, *conversation))
                }) {
                    append(heads)?;
                }
            }
        }
        HeadSelection::Values(keys) => {
            ensure!(
                inner.index.unavailable == 0,
                "unavailable committed history"
            );
            for key in keys {
                let heads = inner.index.heads.get(key).ok_or(conditional::Refused)?;
                if heads.len() != 1
                    || !heads.iter().any(|revision| {
                        inner
                            .index
                            .records
                            .get(revision)
                            .is_some_and(|(e, _)| e.kind == Kind::Value)
                    })
                {
                    return Err(conditional::Refused.into());
                }
                append(heads)?;
            }
        }
    }
    Ok(records)
}
fn admitted_heads(
    inner: &Inner,
    namespace: Namespace,
    record: Uuid,
    limit: usize,
) -> Result<Vec<&Envelope>> {
    let Some(heads) = inner.index.heads.get(&(namespace, record)) else {
        return Ok(vec![]);
    };
    ensure!(
        heads.len() <= limit.min(MAX_ITEMS),
        "historical head count bound"
    );
    let mut bytes = 0u64;
    for revision in heads {
        let (_, hash) = inner
            .index
            .records
            .get(revision)
            .context("historical head absent")?;
        bytes = bytes
            .checked_add(
                inner
                    .index
                    .record_ref(hash)
                    .context("historical object absent")?
                    .bytes,
            )
            .context("head byte overflow")?;
        ensure!(bytes <= MAX_METADATA as u64, "historical head byte bound");
    }
    Ok(heads.iter().map(|id| &inner.index.records[id].0).collect())
}
#[cfg(test)]
thread_local! { static HEAD_CLONES: std::cell::Cell<usize> = const { std::cell::Cell::new(0) }; }
#[cfg(test)]
pub(crate) fn head_cloned() {
    HEAD_CLONES.with(|n| n.set(n.get() + 1));
}
#[cfg(test)]
pub(crate) fn take_head_clones() -> usize {
    HEAD_CLONES.with(|n| n.replace(0))
}
fn clone_head(envelope: &Envelope) -> Envelope {
    #[cfg(test)]
    head_cloned();
    envelope.clone()
}
impl Store {
    pub(crate) fn bounded_heads(
        &self,
        namespace: Namespace,
        record: Uuid,
        limit: usize,
    ) -> Result<Vec<Envelope>> {
        let inner = self
            .inner
            .lock()
            .map_err(|_| anyhow::anyhow!("store mutex unavailable"))?;
        Ok(admitted_heads(&inner, namespace, record, limit)?
            .into_iter()
            .map(clone_head)
            .collect())
    }
    /// Admit both sets before cloning either, under one mutex observation.
    pub(crate) fn bounded_head_pair(
        &self,
        namespace: Namespace,
        first: Uuid,
        second: Uuid,
    ) -> Result<[Option<Envelope>; 2]> {
        let inner = self
            .inner
            .lock()
            .map_err(|_| anyhow::anyhow!("store mutex unavailable"))?;
        let first = admitted_heads(&inner, namespace, first, 1)?;
        let second = admitted_heads(&inner, namespace, second, 1)?;
        Ok([
            first.first().map(|e| clone_head(e)),
            second.first().map(|e| clone_head(e)),
        ])
    }

    /// Hold exact heads through synchronous acceptance, without cloning their payloads.
    /// The callback cannot re-enter the Store or wait for device readback.
    pub(crate) fn with_current_heads<T, const N: usize>(
        &self,
        generation: Uuid,
        namespace: Namespace,
        expected: [(Uuid, Uuid); N],
        accept: impl FnOnce() -> T,
    ) -> Result<T> {
        let inner = self
            .inner
            .lock()
            .map_err(|_| anyhow::anyhow!("store mutex unavailable"))?;
        ensure!(
            inner.generation == generation && inner.index.unavailable == 0,
            "submission generation or Store availability changed"
        );
        ensure!(
            expected.into_iter().all(|(record, revision)| {
                inner
                    .index
                    .heads
                    .get(&(namespace, record))
                    .is_some_and(|heads| heads.len() == 1 && heads.contains(&revision))
            }),
            "submission record heads changed"
        );
        Ok(accept())
    }

    pub(crate) fn capture(
        self: &Arc<Self>,
        conversation: Uuid,
        matches: fn(&Envelope, Uuid) -> bool,
    ) -> Result<Captured> {
        self.capture_selection(HeadSelection::Conversation(conversation, matches))
    }

    pub(crate) fn capture_values(
        self: &Arc<Self>,
        keys: BTreeSet<(Namespace, Uuid)>,
    ) -> Result<Captured> {
        ensure!(
            !keys.is_empty() && keys.len() <= MAX_ITEMS,
            "invalid captured value count"
        );
        self.capture_selection(HeadSelection::Values(keys))
    }

    fn capture_selection(self: &Arc<Self>, selection: HeadSelection) -> Result<Captured> {
        let inner = self
            .inner
            .lock()
            .map_err(|_| anyhow::anyhow!("store mutex unavailable"))?;
        Ok(Captured {
            store: Arc::downgrade(self),
            generation: inner.generation,
            actor: self.actor_id,
            records: capture_records(&inner, &selection)?,
            selection,
        })
    }
    pub(crate) fn commit_captured(
        self: &Arc<Self>,
        captured: &Captured,
        records: Vec<Envelope>,
        require_complete: bool,
    ) -> Result<(Uuid, bool)> {
        ensure!(
            Weak::ptr_eq(&captured.store, &Arc::downgrade(self)),
            "preparation belongs to another Store"
        );
        let (manifest, objects) = Self::ordinary_transaction(records, BTreeMap::new())?;
        manifest.validate()?;
        let mut inner = self
            .inner
            .lock()
            .map_err(|_| anyhow::anyhow!("store mutex unavailable"))?;
        if inner.generation != captured.generation
            || (require_complete && inner.index.unavailable != 0)
        {
            return Err(
                anyhow::Error::new(conditional::Refused).context("stale captured generation")
            );
        }
        let current = capture_records(&inner, &captured.selection)?;
        if !current
            .iter()
            .map(|(_, r)| r)
            .eq(captured.records.iter().map(|(_, r)| r))
        {
            return Err(anyhow::Error::new(conditional::Refused).context("stale captured heads"));
        }
        let mut budget = ReadBudget::default();
        for (_, reference) in &captured.records {
            self.resolve_locked(&inner, reference, &mut budget)?;
        }
        let (receipt, changed) = self.publish_locked(&mut inner, manifest, objects, true)?;
        drop(inner);
        if changed {
            self.notify_commit();
        }
        Ok((receipt, changed))
    }
    fn resolve_locked(
        &self,
        inner: &Inner,
        reference: &RecordRef,
        budget: &mut ReadBudget,
    ) -> Result<Envelope> {
        budget.charge(0)?;
        if let Some((old, envelope)) = budget.cache.get(&reference.revision) {
            ensure!(old == reference, "contradictory pinned ref");
            return Ok(envelope.clone());
        }
        let (e, hash) = inner
            .index
            .records
            .get(&reference.revision)
            .context("pinned revision absent")?;
        ensure!(
            e.namespace == reference.namespace
                && e.record_id == reference.record
                && hash == &reference.object.sha256,
            "pinned identity mismatch"
        );
        ensure!(
            reference.object.bytes <= MAX_RECORD as u64,
            "pinned record bound"
        );
        ensure!(
            inner.index.record_ref(hash) == Some(&reference.object),
            "pinned original ref mismatch"
        );
        // Charge the bounded file read and content-hash pass before either.
        budget.charge(
            reference
                .object
                .bytes
                .checked_mul(2)
                .context("reference work overflow")?,
        )?;
        let path = self.generation(inner.generation).join("objects").join(hash);
        files::safe_path(&path)?;
        ensure!(
            fs::symlink_metadata(&path)?.is_file(),
            "pinned regular file required"
        );
        let mut file = File::open(&path)?;
        ensure!(
            file.metadata()?.len() == reference.object.bytes,
            "pinned size mismatch"
        );
        let mut bytes = Vec::with_capacity(reference.object.bytes as usize);
        file.by_ref()
            .take(reference.object.bytes)
            .read_to_end(&mut bytes)?;
        ensure!(
            bytes.len() as u64 == reference.object.bytes
                && file.metadata()?.len() == reference.object.bytes,
            "pinned size changed"
        );
        ensure!(digest(&bytes) == *hash, "pinned bytes changed");
        let decoded: Envelope = serde_json::from_slice(&bytes)?;
        ensure!(&decoded == e, "pinned envelope mismatch");
        budget
            .cache
            .insert(reference.revision, (reference.clone(), decoded.clone()));
        Ok(decoded)
    }
    pub(crate) fn resolve_record(
        &self,
        reference: &RecordRef,
        budget: &mut ReadBudget,
    ) -> Result<Envelope> {
        let inner = self
            .inner
            .lock()
            .map_err(|_| anyhow::anyhow!("store mutex unavailable"))?;
        self.resolve_locked(&inner, reference, budget)
    }
    /// Exact original transaction, bounded and unambiguous; never selects a winner.
    pub(crate) fn original_transaction(
        &self,
        revision: Uuid,
        member_limit: usize,
        budget: &mut ReadBudget,
    ) -> Result<Vec<Envelope>> {
        let inner = self
            .inner
            .lock()
            .map_err(|_| anyhow::anyhow!("store mutex unavailable"))?;
        let (e, hash) = inner
            .index
            .records
            .get(&revision)
            .context("transaction revision absent")?;
        let transactions = &inner
            .index
            .record_origins
            .get(hash)
            .filter(|origin| origin.revision == Some(revision))
            .context("original transaction absent")?
            .transactions;
        ensure!(transactions.len() == 1, "ambiguous evidence transaction");
        let manifest = inner
            .index
            .manifests
            .get(transactions.first().unwrap())
            .context("transaction absent")?;
        ensure!(
            (3..=member_limit).contains(&manifest.records.len()),
            "evidence transaction size"
        );
        let mut result = Vec::with_capacity(manifest.records.len());
        for object in &manifest.records {
            let revision = inner
                .index
                .record_origins
                .get(&object.sha256)
                .and_then(|origin| origin.revision)
                .context("transaction member absent")?;
            let envelope = inner
                .index
                .records
                .get(&revision)
                .filter(|(_, hash)| hash == &object.sha256)
                .map(|(e, _)| e)
                .context("transaction member absent")?;
            let reference = RecordRef {
                namespace: envelope.namespace,
                record: envelope.record_id,
                revision: envelope.revision_id,
                object: object.clone(),
            };
            result.push(self.resolve_locked(&inner, &reference, budget)?);
        }
        ensure!(
            result.iter().any(|r| r.revision_id == e.revision_id),
            "transaction identity mismatch"
        );
        Ok(result)
    }
}
