//! Domain-opaque atomic selected references. No domain/native admission or worker.
mod budget;
pub(crate) use budget::SelectedReadCheckpoint;
pub use budget::{SelectedReadBudget, SelectedReadUsage};
mod outbox;
pub(crate) mod portable;
mod publication;
pub(crate) use outbox::InventoryRefusal;
pub use outbox::{SelectedAttempt, SelectedAttemptRequest, SelectedAttemptState};
mod retained;
pub use retained::RetainedCommit;
#[cfg(test)]
mod publication_tests;
use super::*;
type ValidatedManifest = (Manifest, Vec<(Envelope, String)>);
#[cfg(all(target_os = "linux", feature = "installed-resident-output"))]
pub(crate) use publication::SelectedEffectPin;
pub use publication::{SelectionChange, SelectionPublication};

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SelectionScope {
    pub group: Uuid,
    pub key_sha256: String,
    /// Digest of the selected provider/account/application binding, not credentials.
    pub binding_sha256: String,
}
impl SelectionScope {
    pub fn validate(&self) -> Result<()> {
        ensure!(!self.group.is_nil(), "nil selected group");
        ensure!(
            valid_digest(&self.key_sha256) && valid_digest(&self.binding_sha256),
            "invalid selected scope"
        );
        Ok(())
    }
    fn filename(&self) -> Result<String> {
        self.validate()?;
        Ok(format!("{}.json", digest(&serde_json::to_vec(self)?)))
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum SelectionMutation {
    Initialize,
    Activate,
    Commit,
    Retained,
}

/// One durable transaction must reference winner AND unresolved evidence together.
/// Domain owners validate ownership/intent state; storage keeps payloads opaque.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SelectionTransaction {
    pub format: u32,
    pub operation: Uuid,
    pub mutation: SelectionMutation,
    pub store_generation: Uuid,
    pub aggregate_generation: Uuid,
    pub scope: SelectionScope,
    pub accepted_base_sha256: String,
    /// Storage publication identity, not a domain intent journal.
    pub request_sha256: String,
    pub previous_sha256: Option<String>,
    pub history_depth: usize,
    pub selected: Manifest,
    pub retained: Vec<Manifest>,
}
impl SelectionTransaction {
    pub fn validate(&self, limit: usize) -> Result<()> {
        self.scope.validate()?;
        ensure!(
            (1..=MAX_ITEMS).contains(&limit),
            "invalid selected snapshot bound"
        );
        ensure!(
            self.format == FORMAT
                && !self.operation.is_nil()
                && !self.store_generation.is_nil()
                && !self.aggregate_generation.is_nil(),
            "invalid selection transaction identity"
        );
        ensure!(
            valid_digest(&self.accepted_base_sha256) && valid_digest(&self.request_sha256),
            "invalid accepted base digest"
        );
        ensure!(
            self.history_depth > 0
                && (self.history_depth == 1) == (self.mutation == SelectionMutation::Initialize)
                && self.history_depth <= MAX_ITEMS
                && (self.history_depth == 1) == self.previous_sha256.is_none()
                && self
                    .previous_sha256
                    .as_ref()
                    .is_none_or(|h| valid_digest(h)),
            "invalid selection history"
        );
        ensure!(
            self.retained.len() <= limit,
            "retained closure exceeds bound"
        );
        self.selected.validate()?;
        ensure!(
            self.selected.scope == Scope::SelectedRecords
                && self
                    .retained
                    .iter()
                    .all(|m| m.scope == Scope::SelectedRecords),
            "selection requires explicit reference closures"
        );
        let selected: BTreeSet<_> = self.selected.records.iter().map(|r| &r.sha256).collect();
        let mut count = 0usize;
        let mut bytes = 0u64;
        for manifest in std::iter::once(&self.selected).chain(&self.retained) {
            manifest.validate()?;
            ensure!(
                !manifest
                    .record_namespaces
                    .values()
                    .any(|n| *n == Namespace::UnassociatedFeedback),
                "unassociated feedback is not selected/group data"
            );
            count = count
                .checked_add(manifest.records.len() + manifest.media.len())
                .context("selected item overflow")?;
            bytes = bytes
                .checked_add(manifest.records.iter().map(|r| r.bytes).sum::<u64>())
                .context("selected byte overflow")?;
            ensure!(
                count <= limit && bytes <= MAX_METADATA as u64,
                "selected closure exceeds bound"
            );
        }
        for manifest in &self.retained {
            ensure!(
                manifest
                    .records
                    .iter()
                    .any(|r| !selected.contains(&r.sha256)),
                "retained closure has no historical evidence outside active membership"
            );
        }
        ensure!(
            serde_json::to_vec(self)?.len() <= MAX_METADATA,
            "selection metadata exceeds bound"
        );
        Ok(())
    }
}

/// Only the store can mint this live token. Persisted pins are evidence, not tokens.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SelectionToken {
    scope: SelectionScope,
    store_generation: Uuid,
    aggregate_generation: Uuid,
    accepted_base_sha256: String,
    selection_sha256: String,
}

/// A live notification from the shared Worker after it applies a verified slot.
/// Receiving it never renews a request or makes a historical receipt actionable.
#[derive(Clone, Debug)]
#[cfg(all(target_os = "linux", feature = "installed-resident-output"))]
pub(crate) struct SelectedWinnerEvent {
    pub(crate) previous: SelectionToken,
    pub(crate) current: SelectionToken,
    pub(crate) original_won: bool,
}

#[cfg(all(target_os = "linux", feature = "installed-resident-output"))]
impl Store {
    pub(crate) fn selected_winner_events(
        &self,
    ) -> tokio::sync::broadcast::Receiver<SelectedWinnerEvent> {
        self.selected_winners.subscribe()
    }

    pub(crate) fn notify_selected_winner(&self, event: SelectedWinnerEvent) {
        let _ = self.selected_winners.send(event);
    }

    pub(crate) fn selected_winner_observed(&self) -> bool {
        self.selected_winners.receiver_count() != 0
    }
}
impl Store {
    pub(crate) fn read_selected_proof_record(
        &self,
        reference: &ObjectRef,
        reads: Option<&mut SelectedReadBudget>,
    ) -> Result<Vec<u8>> {
        ensure!(
            reference.bytes <= MAX_RECORD as u64,
            "selected proof record too large"
        );
        if let Some(reads) = reads {
            // Reachability and integrity verification stream once before the
            // content read. Account for the final verification buffer too.
            reads.charge(0, 1, 2 * reference.bytes + 64 * 1024, 0)?;
        }
        self.read_object(reference)
    }

    pub(crate) fn historical_predecessor_token(
        &self,
        scope: &SelectionScope,
        operation: Uuid,
    ) -> Result<Option<SelectionToken>> {
        self.historical_predecessor_token_inner(scope, operation, None)
    }
    pub(crate) fn historical_predecessor_token_inner(
        &self,
        scope: &SelectionScope,
        operation: Uuid,
        reads: Option<&mut SelectedReadBudget>,
    ) -> Result<Option<SelectionToken>> {
        self.selected_predecessor_inner(scope, operation, reads)?
            .as_ref()
            .map(publication::token)
            .transpose()
    }
    /// Exact original receipt token for domain reconciliation only. May be stale;
    /// this never establishes current membership or a fresh model/effect permit.
    pub(crate) fn historical_selection_token(
        &self,
        scope: &SelectionScope,
        operation: Uuid,
    ) -> Result<Option<SelectionToken>> {
        self.selected_receipt(scope, operation)?
            .as_ref()
            .map(publication::token)
            .transpose()
    }
}
impl SelectionToken {
    pub fn scope(&self) -> &SelectionScope {
        &self.scope
    }
    pub fn store_generation(&self) -> Uuid {
        self.store_generation
    }
    pub fn aggregate_generation(&self) -> Uuid {
        self.aggregate_generation
    }
    pub fn accepted_base_sha256(&self) -> &str {
        &self.accepted_base_sha256
    }
    pub fn selection_sha256(&self) -> &str {
        &self.selection_sha256
    }
}

pub struct SelectedSnapshot {
    pub token: SelectionToken,
    pub transaction: SelectionTransaction,
    /// Exact immutable envelopes, never a later lookup of all-history heads.
    /// Order matches transaction.selected.records. Pair with those Store-verified
    /// ObjectRefs; reserializing an envelope cannot recover its original digest.
    pub selected_records: Vec<Envelope>,
    pub retained_records: Vec<Envelope>,
    pub media: BTreeMap<String, files::Source>,
}

/// Already verified accepted metadata, ordered current head back to Initialize.
/// sha256 identifies original raw bytes, not a reserialization of transaction.
pub struct AcceptedSelectionTransaction {
    pub sha256: String,
    pub transaction: SelectionTransaction,
    /// Already verified historical selected envelopes, in the original manifest
    /// ObjectRef order. Custody evidence only, never the current winning view.
    pub selected_records: Vec<Envelope>,
}

/// Budgeted snapshot plus its already validated lineage, without extra I/O.
/// Historical entries are evidence and never carry live tokens of their own.
pub struct SelectedReadSnapshot {
    pub snapshot: SelectedSnapshot,
    pub accepted_history: Vec<AcceptedSelectionTransaction>,
}

impl Store {
    /// Historical immutable staging; no selection/admission is minted. The full
    /// exact closure is validated independently of the all-history index.
    pub(crate) fn stage_selected_candidate(
        &self,
        manifest: &Manifest,
        objects: &BTreeMap<String, Vec<u8>>,
    ) -> Result<Vec<Envelope>> {
        manifest.validate()?;
        let required: BTreeMap<_, _> = manifest
            .records
            .iter()
            .chain(&manifest.media)
            .map(|r| (r.sha256.as_str(), r.bytes))
            .collect();
        ensure!(
            objects.len() == required.len()
                && objects.iter().all(|(hash, bytes)| {
                    required.get(hash.as_str()) == Some(&(bytes.len() as u64))
                        && digest(bytes) == *hash
                }),
            "candidate object closure differs"
        );
        let media_bytes = manifest.media.iter().try_fold(0u64, |n, r| {
            n.checked_add(r.bytes).context("candidate media overflow")
        })?;
        ensure!(
            media_bytes <= MAX_MEDIA,
            "candidate media exceeds receiving bound"
        );
        let inner = self
            .inner
            .lock()
            .map_err(|_| anyhow::anyhow!("store mutex unavailable"))?;
        let root = self.generation(inner.generation);
        Self::validate_namespace_family(&root, manifest)?;
        if target_generation::base_version(&root)? == compound_generation::VERSION {
            compound_generation::validate_ready(&self.paths, self.actor_id, inner.generation)?;
        }
        for (hash, bytes) in objects {
            files::object(&root.join("objects").join(hash), hash, bytes)?;
        }
        let records = Self::validate_objects(&root, manifest)?;
        publication::closure_index(&records, true)?;
        notebook_generation::validate_records(&root, &Index::default(), &records)?;
        target_generation::validate_records(&Index::default(), &records, &manifest.records)?;
        Ok(records.into_iter().map(|(envelope, _)| envelope).collect())
    }

    /// Read an existing complete selection. Absence is not an empty winner or
    /// permission to bootstrap/publish. Bootstrap is a separate explicit call.
    /// Reachable accepted history and required historical closures must remain
    /// valid, including when corruption occurs after the Store was opened.
    pub fn selected_snapshot(
        &self,
        scope: &SelectionScope,
        limit: usize,
    ) -> Result<Option<SelectedSnapshot>> {
        Ok(self
            .selected_snapshot_inner(scope, limit, None, true)?
            .map(|read| read.snapshot))
    }

    /// Share this caller-owned budget across every catalogue/aggregate read.
    /// Charges all historical/repeated I/O before reading; exhaustion refuses
    /// without a partial snapshot. The caller discards the entire incomplete
    /// receiving result, rather than using previously returned snapshots.
    pub fn selected_snapshot_with_budget(
        &self,
        scope: &SelectionScope,
        limit: usize,
        budget: &mut SelectedReadBudget,
    ) -> Result<Option<SelectedReadSnapshot>> {
        self.selected_snapshot_inner(scope, limit, Some(budget), true)
    }

    // Metadata-only historical evidence for handwriting ranking. Callers
    // verify the selected sample independently before admitting an example.
    pub(crate) fn selected_handwriting_metadata(
        &self,
        scope: &SelectionScope,
        budget: &mut SelectedReadBudget,
    ) -> Result<Option<SelectedReadSnapshot>> {
        self.selected_snapshot_inner(scope, MAX_ITEMS, Some(budget), false)
    }

    fn selected_snapshot_inner(
        &self,
        scope: &SelectionScope,
        limit: usize,
        mut budget: Option<&mut SelectedReadBudget>,
        verify_media: bool,
    ) -> Result<Option<SelectedReadSnapshot>> {
        scope.validate()?;
        ensure!(
            (1..=MAX_ITEMS).contains(&limit),
            "invalid selected snapshot bound"
        );
        if let Some(budget) = budget.as_deref_mut() {
            budget.charge(1, 0, 0, 0)?;
        }
        let inner = self
            .inner
            .lock()
            .map_err(|_| anyhow::anyhow!("store mutex unavailable"))?;
        let root = self.generation(inner.generation);
        if target_generation::base_version(&root)? == compound_generation::VERSION {
            compound_generation::validate_ready(&self.paths, self.actor_id, inner.generation)?;
        }
        let path = root.join("selections").join(scope.filename()?);
        files::safe_path(&path)?;
        if !path.exists() {
            return Ok(None);
        }
        if let Some(budget) = budget.as_deref_mut() {
            budget.charge(0, 1, 0, 0)?;
        }
        let head_bytes =
            files::read_with_budget(&path, MAX_METADATA as u64, budget.as_deref_mut())?;
        let head_sha256 = digest(&head_bytes);
        let transaction: SelectionTransaction = serde_json::from_slice(&head_bytes)
            .map_err(|_| anyhow::anyhow!("invalid or unsupported stored JSON"))?;
        transaction.validate(limit)?;
        ensure!(
            &transaction.scope == scope && transaction.store_generation == inner.generation,
            "selection scope/store generation mismatch"
        );
        let token = SelectionToken {
            scope: transaction.scope.clone(),
            store_generation: inner.generation,
            aggregate_generation: transaction.aggregate_generation,
            accepted_base_sha256: transaction.accepted_base_sha256.clone(),
            selection_sha256: digest(&serde_json::to_vec(&transaction)?),
        };
        // Pin one immutable generation path before disk/media validation. Do not
        // follow a new CURRENT or new selection while opening the closure.
        drop(inner);
        // A complete snapshot cannot issue authority after losing accepted
        // lineage, even if the current winner's own objects are still readable.
        let history = publication::history_with_budget(
            &root,
            transaction.store_generation,
            scope,
            transaction.clone(),
            budget.as_deref_mut(),
        )?;
        let keep_history = budget.is_some();
        let mut accepted_history = Vec::new();
        let mut sha256 = head_sha256;
        for transaction in history {
            let parts = publication::validate_closure_for_read(
                &root,
                &transaction,
                budget.as_deref_mut(),
                verify_media,
            )?;
            let previous = transaction.previous_sha256.clone();
            if keep_history {
                // Move the envelopes already parsed/charged during validation.
                // Do not reread history or reserialize its original references.
                let selected_records = parts
                    .into_iter()
                    .next()
                    .context("validated selected closure is absent")?
                    .1
                    .into_iter()
                    .map(|(record, _)| record)
                    .collect();
                accepted_history.push(AcceptedSelectionTransaction {
                    sha256,
                    transaction,
                    selected_records,
                });
            }
            let Some(previous) = previous else {
                break;
            };
            sha256 = previous;
        }
        let selected_records = Self::validate_objects_inner(
            &root,
            &transaction.selected,
            budget.as_deref_mut(),
            None,
            verify_media,
        )?;
        publication::closure_index(&selected_records, true)?;
        let mut retained_records = Vec::new();
        for manifest in &transaction.retained {
            retained_records.extend(
                Self::validate_objects_inner(
                    &root,
                    manifest,
                    budget.as_deref_mut(),
                    None,
                    verify_media,
                )?
                .into_iter()
                .map(|(record, _)| record),
            );
        }
        let mut media = BTreeMap::new();
        for manifest in std::iter::once(&transaction.selected)
            .chain(&transaction.retained)
            .filter(|_| verify_media)
        {
            for reference in &manifest.media {
                if let Some(existing) = media.get(&reference.sha256) {
                    let existing: &files::Source = existing;
                    ensure!(
                        existing.reference() == *reference,
                        "conflicting media reference"
                    );
                } else {
                    if let Some(budget) = budget.as_deref_mut() {
                        budget.charge(0, 1, 0, 0)?;
                    }
                    media.insert(
                        reference.sha256.clone(),
                        files::Source::open_with_budget(
                            &root.join("objects").join(&reference.sha256),
                            reference,
                            budget.as_deref_mut(),
                            true,
                        )?,
                    );
                }
            }
        }
        Ok(Some(SelectedReadSnapshot {
            accepted_history,
            snapshot: SelectedSnapshot {
                token,
                transaction,
                selected_records: selected_records
                    .into_iter()
                    .map(|(record, _)| record)
                    .collect(),
                retained_records,
                media,
            },
        }))
    }
}

pub(crate) const SELECTED_STORE_FORMAT: u32 = 2;
pub(crate) const COMPOUND_STORE_FORMAT: u32 = 5;

#[derive(Debug)]
pub(crate) struct LocalOperationConflict;
impl std::fmt::Display for LocalOperationConflict {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("local selected operation already has a publication receipt")
    }
}
impl std::error::Error for LocalOperationConflict {}
#[derive(Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
struct SelectionFeature {
    format: u32,
    actor: Uuid,
    generation: Uuid,
}
pub(crate) fn validate_generation(root: &Path, actor: Uuid, generation: Uuid) -> Result<()> {
    validate_generation_with_budget(root, actor, generation, None)
}
pub(super) fn validate_generation_with_budget(
    root: &Path,
    actor: Uuid,
    generation: Uuid,
    budget: Option<&mut SelectedReadBudget>,
) -> Result<()> {
    validate_generation_policy(root, actor, generation, false, false, false, budget)
}
pub(crate) fn validate_generation_preparing(
    root: &Path,
    actor: Uuid,
    generation: Uuid,
) -> Result<()> {
    validate_generation_policy(root, actor, generation, true, false, false, None)
}
pub(crate) fn validate_generation_preparing_notebook(
    root: &Path,
    actor: Uuid,
    generation: Uuid,
) -> Result<()> {
    validate_generation_policy(root, actor, generation, false, true, false, None)
}
pub(crate) fn validate_generation_preparing_targets(
    root: &Path,
    actor: Uuid,
    generation: Uuid,
) -> Result<()> {
    validate_generation_policy(root, actor, generation, false, true, true, None)
}
fn validate_generation_policy(
    root: &Path,
    actor: Uuid,
    generation: Uuid,
    preparing: bool,
    preparing_notebook: bool,
    preparing_targets: bool,
    mut budget: Option<&mut SelectedReadBudget>,
) -> Result<()> {
    ensure!(
        !actor.is_nil() && !generation.is_nil(),
        "nil selected store identity"
    );
    let raw_version: u32 =
        files::json_with_budget(&root.join("format.json"), 64, budget.as_deref_mut())?;
    if raw_version == target_generation::VERSION {
        target_generation::validate_feature_with_budget(
            root,
            actor,
            generation,
            budget.as_deref_mut(),
        )?;
    } else if root.join(target_generation::MARKER).exists() {
        ensure!(preparing_targets, "interrupted source-target preparation");
    }
    let version = target_generation::base_version_with_budget(root, budget.as_deref_mut())?;
    ensure!(
        matches!(
            version,
            FORMAT
                | SELECTED_STORE_FORMAT
                | feedback_generation::VERSION
                | notebook_generation::VERSION
                | compound_generation::VERSION
        ),
        "unsupported generation format"
    );
    feedback_generation::validate_version_with_budget(
        root,
        actor,
        generation,
        version,
        preparing,
        budget.as_deref_mut(),
    )?;
    notebook_generation::validate_version(
        root,
        actor,
        generation,
        version,
        preparing_notebook,
        budget.as_deref_mut(),
    )?;
    if version == FORMAT {
        ensure!(
            !has_selected(root)?,
            "legacy generation contains unsupported selected metadata"
        );
    }
    let feature = root.join("selection-feature.json");
    files::safe_path(&feature)?;
    if version == SELECTED_STORE_FORMAT
        || version == compound_generation::VERSION
        || feature.exists()
    {
        ensure!(
            files::json_with_budget::<SelectionFeature>(&feature, MAX_RECORD as u64, budget)?
                == SelectionFeature {
                    format: FORMAT,
                    actor,
                    generation
                },
            "unsupported or foreign selected generation feature"
        );
    }
    Ok(())
}
pub(crate) fn prepare_generation(root: &Path, actor: Uuid, generation: Uuid) -> Result<()> {
    prepare_generation_with_budget(root, actor, generation, None)
}
fn prepare_generation_with_budget(
    root: &Path,
    actor: Uuid,
    generation: Uuid,
    mut budget: Option<&mut SelectedReadBudget>,
) -> Result<()> {
    validate_generation_with_budget(root, actor, generation, budget.as_deref_mut())?;
    let version = files::json_with_budget::<u32>(&root.join("format.json"), 64, budget)?;
    ensure!(
        version != notebook_generation::VERSION,
        "selected notebook storage unsupported"
    );
    if version == FORMAT
        || (version == feedback_generation::VERSION
            && !root.join("selection-feature.json").exists())
    {
        files::atomic_json(
            &root.join("selection-feature.json"),
            &SelectionFeature {
                format: FORMAT,
                actor,
                generation,
            },
        )?;
        if version == FORMAT {
            files::atomic_json(&root.join("format.json"), &SELECTED_STORE_FORMAT)?;
        }
    }
    Ok(())
}

pub(super) fn stage_compound_feature(root: &Path, actor: Uuid, generation: Uuid) -> Result<()> {
    compound_generation::validate_owned_staging(root, actor, generation)?;
    files::atomic_json(
        &root.join("selection-feature.json"),
        &SelectionFeature {
            format: FORMAT,
            actor,
            generation,
        },
    )
}

pub(crate) fn has_selected(root: &Path) -> Result<bool> {
    let dir = root.join("selections");
    files::safe_path(&dir)?;
    Ok(dir.exists() && fs::read_dir(dir)?.next().is_some())
}
pub(crate) fn refuse_selected_maintenance(root: &Path) -> Result<()> {
    ensure!(
        !has_selected(root)?,
        "selected metadata requires an explicit portable maintenance policy"
    );
    Ok(())
}

pub(super) fn recover_selected(root: &Path, generation: Uuid) -> Result<Vec<IndexBatch>> {
    let mut pending = Vec::new();
    let directory = root.join("selections");
    files::safe_path(&directory)?;
    if !directory.exists() {
        return Ok(pending);
    }
    let mut scopes = 0;
    for entry in fs::read_dir(&directory)? {
        scopes += 1;
        ensure!(scopes <= MAX_ITEMS, "selection count exceeds bound");
        let path = entry?.path();
        let current: SelectionTransaction = files::json(&path, MAX_METADATA as u64)?;
        ensure!(
            path.file_name().and_then(|n| n.to_str()) == Some(&current.scope.filename()?),
            "selection filename mismatch"
        );
        let scope = current.scope.clone();
        for transaction in publication::history(root, generation, &scope, current)? {
            pending.push(publication::validate_index_batch(root, &transaction, None)?);
        }
    }
    Ok(pending)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    struct Fixture(PathBuf);
    impl Fixture {
        fn new() -> Self {
            Self(std::env::temp_dir().join(format!("buddy-selected-{}", Uuid::new_v4())))
        }
        fn store(&self) -> Store {
            Store::open(StorePaths {
                data: self.0.join("data"),
                cache: self.0.join("cache"),
                credentials: self.0.join("credentials"),
            })
            .unwrap()
        }
    }
    impl Drop for Fixture {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }
    fn scope() -> SelectionScope {
        SelectionScope {
            group: Uuid::new_v4(),
            key_sha256: digest(b"scope"),
            binding_sha256: digest(b"binding"),
        }
    }
    fn commit(store: &Store) -> Manifest {
        let record = Envelope {
            envelope_version: FORMAT,
            namespace: Namespace::Conversation,
            domain_schema_version: 1,
            record_id: Uuid::new_v4(),
            revision_id: Uuid::new_v4(),
            parents: BTreeSet::new(),
            operation_id: Uuid::new_v4(),
            actor_id: store.actor_id,
            kind: Kind::Value,
            payload: json!({"opaque":"fixture"}),
            media_descriptors: vec![],
        };
        let id = store.commit(vec![record], BTreeMap::new()).unwrap();
        store
            .manifests()
            .unwrap()
            .into_iter()
            .find(|m| m.transaction_id == id)
            .unwrap()
    }
    fn fixture_transaction(store: &Store, scope: SelectionScope) -> SelectionTransaction {
        let store_generation = store.inner.lock().unwrap().generation;
        let mut selected = commit(store);
        selected.scope = Scope::SelectedRecords;
        let mut retained = commit(store);
        retained.scope = Scope::SelectedRecords;
        SelectionTransaction {
            format: FORMAT,
            operation: Uuid::new_v4(),
            mutation: SelectionMutation::Initialize,
            store_generation,
            aggregate_generation: Uuid::new_v4(),
            scope,
            accepted_base_sha256: digest(b"accepted base"),
            request_sha256: digest(b"fixture request"),
            previous_sha256: None,
            history_depth: 1,
            selected,
            retained: vec![retained],
        }
    }
    fn persist_fixture(store: &Store, transaction: &SelectionTransaction) {
        let path = store
            .generation(transaction.store_generation)
            .join("selections")
            .join(transaction.scope.filename().unwrap());
        prepare_generation(
            &store.generation(transaction.store_generation),
            store.actor_id,
            transaction.store_generation,
        )
        .unwrap();
        files::directory(path.parent().unwrap()).unwrap();
        files::atomic_json(&path, transaction).unwrap();
    }
    #[test]
    fn absent_selection_is_not_an_empty_winner() {
        let f = Fixture::new();
        let store = f.store();
        assert!(store
            .selected_snapshot(&scope(), MAX_ITEMS)
            .unwrap()
            .is_none());
    }
    #[test]
    fn one_transaction_reopens_winner_and_retained_refs_together() {
        let f = Fixture::new();
        let store = f.store();
        let s = scope();
        let t = fixture_transaction(&store, s.clone());
        persist_fixture(&store, &t);
        drop(store);
        let store = f.store();
        let snapshot = store.selected_snapshot(&s, MAX_ITEMS).unwrap().unwrap();
        assert_eq!(snapshot.selected_records.len(), 1);
        assert_eq!(snapshot.retained_records.len(), 1);
        assert_eq!(
            snapshot.token.aggregate_generation(),
            t.aggregate_generation
        );
        assert_eq!(
            snapshot.token.accepted_base_sha256(),
            t.accepted_base_sha256
        );
    }
    #[test]
    fn corrupted_or_wrong_generation_transaction_refuses() {
        let f = Fixture::new();
        let store = f.store();
        let s = scope();
        let mut t = fixture_transaction(&store, s.clone());
        let generation = t.store_generation;
        t.store_generation = Uuid::new_v4();
        let path = store
            .generation(generation)
            .join("selections")
            .join(s.filename().unwrap());
        files::directory(path.parent().unwrap()).unwrap();
        files::atomic_json(&path, &t).unwrap();
        assert!(store.selected_snapshot(&s, MAX_ITEMS).is_err());
        fs::write(&path, b"broken").unwrap();
        assert!(store.selected_snapshot(&s, MAX_ITEMS).is_err());
    }
    #[test]
    fn retained_active_overlap_and_combined_bounds_refuse() {
        let f = Fixture::new();
        let store = f.store();
        let mut t = fixture_transaction(&store, scope());
        assert!(t.validate(1).is_err());
        t.retained = vec![t.selected.clone()];
        assert!(t.validate(MAX_ITEMS).is_err());
    }
}
