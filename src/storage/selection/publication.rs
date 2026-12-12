use super::*;

/// Caller supplies a domain-validated winner and unresolved evidence closure.
/// This storage primitive does not establish document ownership or native authority.
#[derive(Clone, Serialize)]
pub struct SelectionChange {
    pub operation: Uuid,
    pub accepted_base_sha256: String,
    pub selected: Manifest,
    pub retained: Vec<Manifest>,
}

/// Replay returns the ORIGINAL transaction and token, which may now be stale.
/// Read a fresh snapshot for further mutations; replay never mints current authority.
pub struct SelectionPublication {
    pub transaction: SelectionTransaction,
    pub token: SelectionToken,
    pub replayed: bool,
}

/// A short process-local publication pin. The native journal still owns the
/// durable effect before socket dispatch. No mutex is held by this value.
#[cfg(all(target_os = "linux", feature = "installed-resident-output"))]
pub(crate) struct SelectedEffectPin<'a> {
    store: &'a Store,
    keys: Vec<String>,
}

#[cfg(all(target_os = "linux", feature = "installed-resident-output"))]
impl Drop for SelectedEffectPin<'_> {
    fn drop(&mut self) {
        if let Ok(mut inner) = self.store.inner.lock() {
            for key in &self.keys {
                inner.selected_effect_pins.remove(key);
            }
        }
    }
}
pub(super) fn token(transaction: &SelectionTransaction) -> Result<SelectionToken> {
    Ok(SelectionToken {
        scope: transaction.scope.clone(),
        store_generation: transaction.store_generation,
        aggregate_generation: transaction.aggregate_generation,
        accepted_base_sha256: transaction.accepted_base_sha256.clone(),
        selection_sha256: digest(&serde_json::to_vec(transaction)?),
    })
}
fn receipt(transaction: SelectionTransaction, replayed: bool) -> Result<SelectionPublication> {
    Ok(SelectionPublication {
        token: token(&transaction)?,
        transaction,
        replayed,
    })
}
fn path(root: &Path, scope: &SelectionScope) -> Result<PathBuf> {
    Ok(root.join("selections").join(scope.filename()?))
}
pub(super) fn current(
    root: &Path,
    generation: Uuid,
    scope: &SelectionScope,
) -> Result<Option<SelectionTransaction>> {
    current_with_budget(root, generation, scope, None)
}

fn current_with_budget(
    root: &Path,
    generation: Uuid,
    scope: &SelectionScope,
    mut budget: Option<&mut SelectedReadBudget>,
) -> Result<Option<SelectionTransaction>> {
    let path = path(root, scope)?;
    files::safe_path(&path)?;
    if !path.exists() {
        return Ok(None);
    }
    if let Some(budget) = budget.as_deref_mut() {
        budget.charge(0, 1, 0, 0)?;
    }
    let bytes = files::read_with_budget(&path, MAX_METADATA as u64, budget)?;
    let transaction: SelectionTransaction = serde_json::from_slice(&bytes)
        .map_err(|_| anyhow::anyhow!("invalid or unsupported stored JSON"))?;
    transaction.validate(MAX_ITEMS)?;
    ensure!(
        transaction.store_generation == generation && &transaction.scope == scope,
        "selection scope/store generation mismatch"
    );
    Ok(Some(transaction))
}

/// Follow only metadata reachable from the published current transaction. Orphan
/// staging never counts as a receipt. Bound the entire scan, not only each node.
pub(super) fn history(
    root: &Path,
    generation: Uuid,
    scope: &SelectionScope,
    transaction: SelectionTransaction,
) -> Result<Vec<SelectionTransaction>> {
    history_with_budget(root, generation, scope, transaction, None)
}
pub(super) fn history_with_budget(
    root: &Path,
    generation: Uuid,
    scope: &SelectionScope,
    transaction: SelectionTransaction,
    budget: Option<&mut SelectedReadBudget>,
) -> Result<Vec<SelectionTransaction>> {
    history_directory_with_budget(
        &root.join("selection-history"),
        generation,
        scope,
        transaction,
        budget,
    )
}
pub(super) fn history_directory(
    directory: &Path,
    generation: Uuid,
    scope: &SelectionScope,
    transaction: SelectionTransaction,
) -> Result<Vec<SelectionTransaction>> {
    history_directory_with_budget(directory, generation, scope, transaction, None)
}
fn history_directory_with_budget(
    directory: &Path,
    generation: Uuid,
    scope: &SelectionScope,
    transaction: SelectionTransaction,
    mut budget: Option<&mut SelectedReadBudget>,
) -> Result<Vec<SelectionTransaction>> {
    let mut chain = Vec::new();
    let mut seen = BTreeSet::new();
    let mut operations = BTreeSet::new();
    let mut bytes = 0usize;
    let mut next = transaction;
    loop {
        next.validate(MAX_ITEMS)?;
        ensure!(
            next.store_generation == generation && &next.scope == scope,
            "selection history scope/generation mismatch"
        );
        let encoded = serde_json::to_vec(&next)?;
        bytes = bytes
            .checked_add(encoded.len())
            .context("selection history overflow")?;
        ensure!(
            bytes <= MAX_METADATA && chain.len() < MAX_ITEMS,
            "selection history exceeds bound; explicit compaction required"
        );
        ensure!(
            seen.insert(digest(&encoded)) && operations.insert(next.operation),
            "selection history identity collision"
        );
        let previous = next.previous_sha256.clone();
        let depth = next.history_depth;
        chain.push(next);
        let Some(hash) = previous else {
            break;
        };
        if let Some(budget) = budget.as_deref_mut() {
            budget.charge(0, 1, 0, 0)?;
        }
        let encoded = files::read_with_budget(
            &directory.join(&hash),
            MAX_METADATA as u64,
            budget.as_deref_mut(),
        )?;
        ensure!(
            digest(&encoded) == hash,
            "selection history integrity failure"
        );
        next = serde_json::from_slice(&encoded).context("unsupported selection history")?;
        ensure!(
            next.history_depth + 1 == depth,
            "selection history depth mismatch"
        );
    }
    Ok(chain)
}
pub(super) fn closure_index(records: &[(Envelope, String)], unique_heads: bool) -> Result<Index> {
    let mut index = Index::default();
    Store::can_apply(&index, records)?;
    // Build the same causal index without giving the closure a local commit ID.
    for (record, hash) in records {
        index
            .records
            .insert(record.revision_id, (record.clone(), hash.clone()));
        index.operations.insert(record.operation_id, hash.clone());
        index
            .heads
            .entry((record.namespace, record.record_id))
            .or_default()
            .insert(record.revision_id);
    }
    for (record, _) in records {
        for parent in &record.parents {
            index
                .heads
                .get_mut(&(record.namespace, record.record_id))
                .unwrap()
                .remove(parent);
        }
    }
    ensure!(
        !unique_heads || index.heads.values().all(|heads| heads.len() == 1),
        "conflicted selected record membership"
    );
    Ok(index)
}
pub(super) fn validate_closure(
    root: &Path,
    transaction: &SelectionTransaction,
) -> Result<Vec<ValidatedManifest>> {
    validate_closure_with_budget(root, transaction, None)
}
pub(super) fn validate_closure_with_budget(
    root: &Path,
    transaction: &SelectionTransaction,
    budget: Option<&mut SelectedReadBudget>,
) -> Result<Vec<ValidatedManifest>> {
    validate_closure_for_read(root, transaction, budget, true)
}

pub(super) fn validate_closure_for_read(
    root: &Path,
    transaction: &SelectionTransaction,
    mut budget: Option<&mut SelectedReadBudget>,
    verify_media: bool,
) -> Result<Vec<ValidatedManifest>> {
    transaction.validate(MAX_ITEMS)?;
    let active = Store::validate_objects_inner(
        root,
        &transaction.selected,
        budget.as_deref_mut(),
        None,
        verify_media,
    )?;
    closure_index(&active, true)?;
    let mut combined = active.clone();
    let mut parts = vec![(transaction.selected.clone(), active)];
    for manifest in &transaction.retained {
        let records = Store::validate_objects_inner(
            root,
            manifest,
            budget.as_deref_mut(),
            None,
            verify_media,
        )?;
        combined.extend(records.clone());
        parts.push((manifest.clone(), records));
    }
    let mut unique = BTreeMap::new();
    for (record, hash) in combined {
        if let Some((_, prior)) = unique.get(&record.revision_id) {
            ensure!(prior == &hash, "retained revision identity collision");
        }
        unique.insert(record.revision_id, (record, hash));
    }
    closure_index(&unique.into_values().collect::<Vec<_>>(), false)?;
    Ok(parts)
}
pub(super) fn validate_index_batch(
    root: &Path,
    transaction: &SelectionTransaction,
    mut budget: Option<&mut SelectedReadBudget>,
) -> Result<IndexBatch> {
    let mut manifests = BTreeMap::new();
    let mut unique = BTreeMap::new();
    let parts = validate_closure_with_budget(root, transaction, budget.as_deref_mut())?;
    for (manifest, records) in parts {
        // Each retained notebook or target must stand on its own evidence.
        notebook_generation::validate_records_with_budget(
            root,
            &Index::default(),
            &records,
            budget.as_deref_mut(),
        )?;
        target_generation::validate_records(&Index::default(), &records, &manifest.records)?;
        if let Some(prior) = manifests.get(&manifest.transaction_id) {
            ensure!(prior == &manifest, "selection manifest identity collision");
        }
        manifests.insert(manifest.transaction_id, manifest);
        for record in records {
            unique.insert(record.0.revision_id, record);
        }
    }
    // A retained revision can depend on a parent in another manifest. The
    // whole closure is one index update, with each manifest's refs kept intact.
    Ok(IndexBatch {
        manifests: manifests.into_values().collect(),
        records: unique.into_values().collect(),
        selected_publication: true,
    })
}

pub(super) fn request(
    kind: &str,
    scope: &SelectionScope,
    expected: Option<&SelectionToken>,
    value: impl Serialize,
) -> Result<String> {
    // Live tokens are not serializable. Only their exact identity digest enters
    // this storage request fingerprint; it cannot manufacture a live token.
    Ok(digest(&serde_json::to_vec(&(
        kind,
        scope,
        expected.map(SelectionToken::selection_sha256),
        value,
    ))?))
}

fn visit_selection_heads(
    root: &Path,
    generation: Uuid,
    budget: &mut SelectedReadBudget,
    mut visit: impl FnMut(SelectionTransaction, &mut SelectedReadBudget) -> Result<()>,
) -> Result<()> {
    let directory = root.join("selections");
    files::safe_path(&directory)?;
    if !directory.exists() {
        return Ok(());
    }
    for item in fs::read_dir(directory)? {
        let path = item?.path();
        // Atomic staging is never a published receipt and is not deleted here.
        if path
            .file_name()
            .is_some_and(|n| n.to_string_lossy().starts_with(".stage-"))
        {
            continue;
        }
        budget.charge(1, 1, 0, 0)?;
        let bytes = files::read_with_budget(&path, MAX_METADATA as u64, Some(budget))?;
        let current: SelectionTransaction = serde_json::from_slice(&bytes)?;
        current.validate(MAX_ITEMS)?;
        ensure!(
            current.store_generation == generation
                && path.file_name().and_then(|n| n.to_str()) == Some(&current.scope.filename()?),
            "local operation inventory identity differs"
        );
        visit(current, budget)?;
    }
    Ok(())
}

/// Check accepted Store transactions under the publication mutex. Imported
/// envelope operation IDs are deliberately absent from this inventory.
fn claim_local_operation(
    root: &Path,
    generation: Uuid,
    operation: Uuid,
    prerequisites: &[Uuid],
    budget: Option<&mut SelectedReadBudget>,
) -> Result<()> {
    let mut compatibility_budget;
    let budget = if let Some(budget) = budget {
        budget
    } else {
        compatibility_budget =
            SelectedReadBudget::new(MAX_ITEMS as u64, MAX_ITEMS as u64, MAX_METADATA as u64, 0);
        &mut compatibility_budget
    };
    visit_selection_heads(root, generation, budget, |current, budget| {
        let scope = current.scope.clone();
        for accepted in history_with_budget(root, generation, &scope, current, Some(budget))? {
            if accepted.operation == operation || prerequisites.contains(&accepted.operation) {
                return Err(LocalOperationConflict.into());
            }
        }
        Ok(())
    })
}

fn require_unclaimed_indexed_operations(
    index: &Index,
    operations: impl IntoIterator<Item = Uuid>,
) -> Result<()> {
    for id in operations {
        if index.operations.contains_key(&id)
            || index
                .manifests
                .get(&id)
                .is_some_and(|manifest| manifest.scope == Scope::LocalTransaction)
        {
            return Err(LocalOperationConflict.into());
        }
    }
    Ok(())
}

struct CommitGuard<'a> {
    reads: &'a mut SelectedReadBudget,
    prerequisites: &'a [Uuid],
    check: &'a mut dyn FnMut() -> Result<()>,
}
pub(super) fn replay(
    chain: &[SelectionTransaction],
    operation: Uuid,
    request: &str,
) -> Result<Option<SelectionPublication>> {
    if let Some(original) = chain.iter().find(|t| t.operation == operation) {
        ensure!(
            original.request_sha256 == request,
            "selection operation identity collision"
        );
        return Ok(Some(receipt(original.clone(), true)?));
    }
    Ok(None)
}

impl Store {
    /// Bounded discovery hints. Callers verify reachable genesis and the
    /// domain closure again under the applicable gates before registration.
    pub(crate) fn selected_scope_candidates(
        &self,
        group: Uuid,
        binding: &str,
        namespace: Namespace,
        budget: &mut SelectedReadBudget,
    ) -> Result<Vec<SelectionScope>> {
        let inner = self
            .inner
            .lock()
            .map_err(|_| anyhow::anyhow!("store mutex unavailable"))?;
        let root = self.generation(inner.generation);
        if target_generation::base_version(&root)? != COMPOUND_STORE_FORMAT {
            return Ok(Vec::new());
        }
        compound_generation::validate_ready(&self.paths, self.actor_id, inner.generation)?;
        let mut scopes = Vec::new();
        visit_selection_heads(&root, inner.generation, budget, |head, _| {
            if head.scope.group == group
                && head.scope.binding_sha256 == binding
                && head
                    .selected
                    .record_namespaces
                    .values()
                    .any(|n| *n == namespace)
            {
                scopes.push(head.scope);
            }
            Ok(())
        })?;
        scopes.sort_by(|a, b| a.key_sha256.cmp(&b.key_sha256));
        Ok(scopes)
    }

    /// Lightweight cancellation evidence only. It issues no new token and does
    /// not validate object history or authorize a handoff/publication. Those
    /// effects still require their complete current snapshot under domain gates.
    pub(crate) fn selection_unchanged_for_progress(
        &self,
        scope: &SelectionScope,
        expected: Option<&SelectionToken>,
        budget: &mut SelectedReadBudget,
    ) -> Result<bool> {
        scope.validate()?;
        ensure!(
            expected.is_none_or(|t| t.scope() == scope),
            "foreign progress selection"
        );
        let inner = self
            .inner
            .lock()
            .map_err(|_| anyhow::anyhow!("store mutex unavailable"))?;
        let root = self.generation(inner.generation);
        let path = path(&root, scope)?;
        files::safe_path(&path)?;
        budget.charge(0, 1, 0, 0)?;
        if !path.exists() {
            return Ok(expected.is_none());
        }
        let bytes = files::read_with_budget(&path, MAX_METADATA as u64, Some(budget))?;
        let transaction: SelectionTransaction = serde_json::from_slice(&bytes)
            .map_err(|_| anyhow::anyhow!("invalid progress selection"))?;
        transaction.validate(MAX_ITEMS)?;
        ensure!(
            transaction.scope == *scope && transaction.store_generation == inner.generation,
            "progress selection scope/generation differs"
        );
        Ok(expected
            .is_some_and(|expected| token(&transaction).is_ok_and(|actual| actual == *expected)))
    }
    /// Read accepted publication evidence after process restart. This does not
    /// mint a live token or publish a mutation. Persisted intent pins are compared
    /// by the domain owner; an unaccepted operation returns None, not permission.
    pub fn selected_receipt(
        &self,
        scope: &SelectionScope,
        operation: Uuid,
    ) -> Result<Option<SelectionTransaction>> {
        self.selected_receipt_inner(scope, operation, None)
    }

    pub(crate) fn selected_receipt_with_budget(
        &self,
        scope: &SelectionScope,
        operation: Uuid,
        budget: &mut SelectedReadBudget,
    ) -> Result<Option<SelectionTransaction>> {
        self.selected_receipt_inner(scope, operation, Some(budget))
    }

    pub(crate) fn selected_receipt_inner(
        &self,
        scope: &SelectionScope,
        operation: Uuid,
        mut budget: Option<&mut SelectedReadBudget>,
    ) -> Result<Option<SelectionTransaction>> {
        scope.validate()?;
        ensure!(!operation.is_nil(), "nil selection operation");
        let inner = self
            .inner
            .lock()
            .map_err(|_| anyhow::anyhow!("store mutex unavailable"))?;
        let root = self.generation(inner.generation);
        let Some(current) =
            current_with_budget(&root, inner.generation, scope, budget.as_deref_mut())?
        else {
            return Ok(None);
        };
        let chain = history_with_budget(
            &root,
            inner.generation,
            scope,
            current,
            budget.as_deref_mut(),
        )?;
        let original = chain.into_iter().find(|t| t.operation == operation);
        if let Some(transaction) = &original {
            validate_closure_with_budget(&root, transaction, budget)?;
        }
        Ok(original)
    }
    /// Read the immediate predecessor of an exact accepted original operation.
    /// Returns historical evidence only: no token, membership mutation or wake.
    /// An absent scope/operation returns None. A known first publication without
    /// a predecessor, corrupt/foreign history, or unavailable original/parent
    /// closure refuses. Later replacements never substitute their current head.
    pub fn selected_predecessor(
        &self,
        scope: &SelectionScope,
        original_operation: Uuid,
    ) -> Result<Option<SelectionTransaction>> {
        self.selected_predecessor_inner(scope, original_operation, None)
    }

    pub(crate) fn selected_predecessor_with_budget(
        &self,
        scope: &SelectionScope,
        original_operation: Uuid,
        budget: &mut SelectedReadBudget,
    ) -> Result<Option<SelectionTransaction>> {
        self.selected_predecessor_inner(scope, original_operation, Some(budget))
    }

    pub(crate) fn selected_predecessor_inner(
        &self,
        scope: &SelectionScope,
        original_operation: Uuid,
        mut budget: Option<&mut SelectedReadBudget>,
    ) -> Result<Option<SelectionTransaction>> {
        scope.validate()?;
        ensure!(
            !original_operation.is_nil(),
            "nil original selection operation"
        );
        let inner = self
            .inner
            .lock()
            .map_err(|_| anyhow::anyhow!("store mutex unavailable"))?;
        let root = self.generation(inner.generation);
        let Some(current) =
            current_with_budget(&root, inner.generation, scope, budget.as_deref_mut())?
        else {
            return Ok(None);
        };
        let chain = history_with_budget(
            &root,
            inner.generation,
            scope,
            current,
            budget.as_deref_mut(),
        )?;
        let Some(position) = chain.iter().position(|t| t.operation == original_operation) else {
            return Ok(None);
        };
        let original = &chain[position];
        ensure!(
            original.previous_sha256.is_some(),
            "original selection publication has no predecessor"
        );
        let predecessor = chain
            .get(position + 1)
            .context("original predecessor missing")?;
        validate_closure_with_budget(&root, original, budget.as_deref_mut())?;
        validate_closure_with_budget(&root, predecessor, budget)?;
        Ok(Some(predecessor.clone()))
    }
    /// Explicit bootstrap only. Snapshot absence does not authorize this call;
    /// the domain/coordinator must separately qualify the initial winner.
    pub fn initialize_selected(
        &self,
        scope: &SelectionScope,
        change: SelectionChange,
        objects: BTreeMap<String, Vec<u8>>,
    ) -> Result<SelectionPublication> {
        let fingerprint = request("initialize", scope, None, &change)?;
        self.publish_selection(
            scope,
            None,
            change,
            objects,
            (fingerprint, SelectionMutation::Initialize),
        )
    }
    pub fn activate_selected(
        &self,
        expected: &SelectionToken,
        change: SelectionChange,
        objects: BTreeMap<String, Vec<u8>>,
    ) -> Result<SelectionPublication> {
        let fingerprint = request("activate", &expected.scope, Some(expected), &change)?;
        self.publish_selection(
            &expected.scope,
            Some(expected),
            change,
            objects,
            (fingerprint, SelectionMutation::Activate),
        )
    }
    fn publish_selection(
        &self,
        scope: &SelectionScope,
        expected: Option<&SelectionToken>,
        change: SelectionChange,
        objects: BTreeMap<String, Vec<u8>>,
        fingerprint: (String, SelectionMutation),
    ) -> Result<SelectionPublication> {
        scope.validate()?;
        ensure!(!change.operation.is_nil(), "nil selection operation");
        let mut inner = self
            .inner
            .lock()
            .map_err(|_| anyhow::anyhow!("store mutex unavailable"))?;
        let root = self.generation(inner.generation);
        let previous = current(&root, inner.generation, scope)?;
        let chain = previous
            .clone()
            .map(|t| history(&root, inner.generation, scope, t))
            .transpose()?
            .unwrap_or_default();
        if let Some(receipt) = replay(&chain, change.operation, &fingerprint.0)? {
            return Ok(receipt);
        }
        if previous.is_none() {
            let directory = root.join("selections");
            files::safe_path(&directory)?;
            ensure!(
                !directory.exists() || fs::read_dir(directory)?.count() < MAX_ITEMS,
                "selection count exceeds bound"
            );
        }
        match (&previous, expected) {
            (None, None) => (),
            (Some(previous), Some(expected)) => {
                ensure!(token(previous)? == *expected, "stale selection token")
            }
            _ => anyhow::bail!("explicit selection initialization or captured token required"),
        }
        let transaction = self.next_selection(
            inner.generation,
            scope,
            previous.as_ref(),
            change,
            fingerprint,
        )?;
        self.write_selection(
            &mut inner,
            &root,
            previous.as_ref(),
            transaction,
            objects,
            &chain,
        )
    }
    pub(super) fn next_selection(
        &self,
        generation: Uuid,
        scope: &SelectionScope,
        previous: Option<&SelectionTransaction>,
        change: SelectionChange,
        fingerprint: (String, SelectionMutation),
    ) -> Result<SelectionTransaction> {
        let mut selected = change.selected;
        // A closure is not the source's all-history commit. Give each accepted
        // publication its own manifest identity so it never overwrites that commit.
        selected.transaction_id = change.operation;
        let retained = change
            .retained
            .into_iter()
            .map(|mut manifest| {
                if !previous.is_some_and(|t| t.retained.contains(&manifest)) {
                    manifest.transaction_id = Uuid::new_v4();
                }
                manifest
            })
            .collect();
        let transaction = SelectionTransaction {
            format: FORMAT,
            operation: change.operation,
            mutation: fingerprint.1,
            store_generation: generation,
            aggregate_generation: Uuid::new_v4(),
            scope: scope.clone(),
            accepted_base_sha256: change.accepted_base_sha256,
            request_sha256: fingerprint.0,
            previous_sha256: previous.map(token).transpose()?.map(|t| t.selection_sha256),
            history_depth: previous.map_or(1, |t| t.history_depth + 1),
            selected,
            retained,
        };
        transaction.validate(MAX_ITEMS)?;
        Ok(transaction)
    }
    pub(super) fn write_selection(
        &self,
        inner: &mut Inner,
        root: &Path,
        previous: Option<&SelectionTransaction>,
        transaction: SelectionTransaction,
        objects: BTreeMap<String, Vec<u8>>,
        chain: &[SelectionTransaction],
    ) -> Result<SelectionPublication> {
        self.write_selection_inner(inner, root, previous, transaction, objects, chain, None)
    }

    #[allow(clippy::too_many_arguments)]
    fn write_selection_inner(
        &self,
        inner: &mut Inner,
        root: &Path,
        previous: Option<&SelectionTransaction>,
        transaction: SelectionTransaction,
        objects: BTreeMap<String, Vec<u8>>,
        chain: &[SelectionTransaction],
        mut guard: Option<&mut CommitGuard<'_>>,
    ) -> Result<SelectionPublication> {
        if let Some(allowed) = inner
            .selected_effect_pins
            .get(&transaction.scope.filename()?)
        {
            ensure!(
                transaction.mutation == SelectionMutation::Commit
                    && *allowed == Some(transaction.operation),
                "selected scope has an active native effect"
            );
        }
        // Replay was resolved by the target method before entering this new
        // publication boundary. Independent scope gates still serialize here.
        for manifest in std::iter::once(&transaction.selected).chain(&transaction.retained) {
            Self::validate_namespace_family_with_budget(
                root,
                manifest,
                guard.as_mut().map(|g| &mut *g.reads),
            )?;
        }
        let base_version = target_generation::base_version_with_budget(
            root,
            guard.as_mut().map(|g| &mut *g.reads),
        )?;
        let prerequisites = guard.as_ref().map_or(&[][..], |g| g.prerequisites);
        ensure!(
            prerequisites.is_empty() || inner.index.unavailable == 0,
            "cannot verify selected commit prerequisites with unavailable history"
        );
        if guard.is_some() {
            require_unclaimed_indexed_operations(
                &inner.index,
                std::iter::once(transaction.operation).chain(prerequisites.iter().copied()),
            )?;
        }
        if guard.is_some() || base_version == COMPOUND_STORE_FORMAT {
            claim_local_operation(
                root,
                inner.generation,
                transaction.operation,
                prerequisites,
                guard.as_mut().map(|g| &mut *g.reads),
            )?;
        }
        if base_version == compound_generation::VERSION {
            compound_generation::validate_ready_with_budget(
                &self.paths,
                self.actor_id,
                inner.generation,
                guard.as_mut().map(|g| &mut *g.reads),
            )?;
        }
        ensure!(
            inner.legacy_sync_handles == 0,
            "stop all legacy sync handles before selected publication"
        );
        let total = chain
            .iter()
            .try_fold(serde_json::to_vec(&transaction)?.len(), |n, t| {
                n.checked_add(serde_json::to_vec(t)?.len())
                    .context("selection history overflow")
            })?;
        ensure!(
            total <= MAX_METADATA,
            "selection history exceeds bound; explicit compaction required"
        );
        let required: BTreeMap<_, _> = std::iter::once(&transaction.selected)
            .chain(&transaction.retained)
            .flat_map(|m| {
                m.records
                    .iter()
                    .map(|r| (r, false))
                    .chain(m.media.iter().map(|r| (r, true)))
            })
            .map(|(r, media)| (r.sha256.clone(), (r.bytes, media)))
            .collect();
        ensure!(
            objects.keys().all(|h| required.contains_key(h)),
            "unreferenced selection object"
        );
        Self::trip(inner, Fault::BeforeObjects)?;
        for (hash, bytes) in objects {
            let (length, media) = required[&hash];
            ensure!(
                length == bytes.len() as u64,
                "selection object size mismatch"
            );
            files::object_with_budget(
                &root.join("objects").join(&hash),
                &hash,
                &bytes,
                guard.as_mut().map(|g| &mut *g.reads),
                media,
            )?;
        }
        Self::trip(inner, Fault::AfterObjects)?;
        let batch =
            validate_index_batch(root, &transaction, guard.as_mut().map(|g| &mut *g.reads))?;
        Self::can_apply(&inner.index, &batch.records)?;
        ensure!(
            batch.manifest_ids_match(&inner.index),
            "selection manifest identity collision"
        );
        files::directory(&root.join("selections"))?;
        files::directory(&root.join("selection-history"))?;
        if let Some(previous) = previous {
            let bytes = serde_json::to_vec(previous)?;
            files::object_with_budget(
                &root.join("selection-history").join(digest(&bytes)),
                &digest(&bytes),
                &bytes,
                guard.as_mut().map(|g| &mut *g.reads),
                false,
            )?;
        }
        prepare_generation_with_budget(
            root,
            self.actor_id,
            inner.generation,
            guard.as_mut().map(|g| &mut *g.reads),
        )?;
        Self::trip(inner, Fault::BeforeCommit)?;
        Self::trip(inner, Fault::BeforeActivation)?;
        // One fsync/rename publication commits BOTH winner and retained closure.
        // The lock still protects the token and causal checks performed above.
        let marker = path(root, &transaction.scope)?;
        let is_guarded = guard.is_some();
        let mut rename_started = !is_guarded;
        let new_head = is_guarded.then(|| token(&transaction)).transpose()?;
        let old_head = previous.filter(|_| is_guarded).map(token).transpose()?;
        let result = if let Some(guard) = guard {
            files::atomic_json_guarded(&marker, &transaction, || {
                (guard.check)()?;
                rename_started = true;
                Ok(())
            })
        } else {
            files::atomic_json(&marker, &transaction)
        };
        let uncertain = match result {
            Ok(()) => None,
            Err(error) if !rename_started => return Err(error),
            Err(error) if is_guarded => {
                // The guarded path has already validated the exact staged
                // closure. Observe only this head after a possible rename.
                // This read is independently bounded by MAX_METADATA.
                let observed = current(root, inner.generation, &transaction.scope)
                    .and_then(|transaction| transaction.as_ref().map(token).transpose());
                match observed {
                    Ok(observed) if observed == new_head => Some(error),
                    Ok(observed) if observed == old_head => return Err(error),
                    _ => {
                        // Preserve the legacy integrity recovery if neither
                        // exact head can be established.
                        inner.index = self.recover(inner.generation)?;
                        return Err(error);
                    }
                }
            }
            Err(error) => {
                inner.index = self.recover(inner.generation)?;
                return Err(error);
            }
        };
        Self::apply_index(&mut inner.index, batch.manifests, batch.records);
        self.notify_commit();
        if let Some(error) = uncertain {
            return Err(error);
        }
        Self::trip(inner, Fault::AfterCommit)?;
        Self::trip(inner, Fault::AfterActivation)?;
        receipt(transaction, false)
    }

    /// A selected append is one full-closure selection publication. It does not
    /// first publish an independent ordinary commit then switch an overlay.
    pub fn commit_selected(
        &self,
        expected: &SelectionToken,
        operation: Uuid,
        records: Vec<Envelope>,
        media: BTreeMap<String, Vec<u8>>,
    ) -> Result<SelectionPublication> {
        self.commit_selected_inner(expected, operation, records, media, None)
    }

    /// Pin the winning scope and its admitted dependent scopes across a bounded
    /// effect. Only the original operation may publish into the winning scope.
    #[cfg(all(target_os = "linux", feature = "installed-resident-output"))]
    pub(crate) fn pin_selected_effect<'a>(
        &'a self,
        expected: &SelectionToken,
        operation: Uuid,
        dependencies: &[&SelectionScope],
        reads: &mut SelectedReadBudget,
    ) -> Result<SelectedEffectPin<'a>> {
        ensure!(!operation.is_nil(), "nil selected effect operation");
        let key = expected.scope.filename()?;
        let mut keys = dependencies
            .iter()
            .map(|scope| scope.filename())
            .collect::<Result<Vec<_>>>()?;
        keys.push(key.clone());
        keys.sort_unstable();
        keys.dedup();
        let mut inner = self
            .inner
            .lock()
            .map_err(|_| anyhow::anyhow!("store mutex unavailable"))?;
        ensure!(
            inner.generation == expected.store_generation && inner.index.unavailable == 0,
            "selected effect Store changed or is incomplete"
        );
        let root = self.generation(inner.generation);
        let selected = current_with_budget(&root, inner.generation, &expected.scope, Some(reads))?
            .context("selected effect scope is absent")?;
        ensure!(
            token(&selected)? == *expected,
            "stale selected effect token"
        );
        require_unclaimed_indexed_operations(&inner.index, [operation])?;
        claim_local_operation(&root, inner.generation, operation, &[], Some(reads))?;
        ensure!(
            keys.iter()
                .all(|key| !inner.selected_effect_pins.contains_key(key)),
            "selected scope has an active native effect"
        );
        for scope in &keys {
            inner
                .selected_effect_pins
                .insert(scope.clone(), (scope == &key).then_some(operation));
        }
        Ok(SelectedEffectPin { store: self, keys })
    }

    /// Serialize an immediate handoff with publication of the same operation.
    /// Both callbacks run under the Store mutex. They must avoid Store/gate
    /// reentry and return before waiting for a provider response.
    #[allow(
        dead_code,
        reason = "the regional Writer caller lands with the paired change"
    )]
    pub(crate) fn with_selected_operation_absent<T>(
        &self,
        expected: &SelectionToken,
        operation: Uuid,
        reads: &mut SelectedReadBudget,
        check: impl FnOnce() -> Result<()>,
        submit: impl FnOnce() -> Result<T>,
    ) -> Result<T> {
        ensure!(!operation.is_nil(), "nil selected handoff operation");
        expected.scope.validate()?;
        let inner = self
            .inner
            .lock()
            .map_err(|_| anyhow::anyhow!("store mutex unavailable"))?;
        ensure!(
            inner.generation == expected.store_generation,
            "stale selection token"
        );
        ensure!(
            inner.index.unavailable == 0,
            "cannot authorize selected handoff with unavailable history"
        );
        let root = self.generation(inner.generation);
        let current = current_with_budget(&root, inner.generation, &expected.scope, Some(reads))?
            .context("selected handoff scope is absent")?;
        ensure!(token(&current)? == *expected, "stale selection token");
        require_unclaimed_indexed_operations(&inner.index, [operation])?;
        claim_local_operation(&root, inner.generation, operation, &[], Some(reads))?;
        check()?;
        submit()
    }

    /// Check time/cancellation under the publication mutex and after syncing the
    /// staged head, just before rename. The callback must not re-enter the Store.
    /// An exact historical replay only spends read allowance. Prerequisites
    /// test absence at this commit and create no durable reservation.
    #[allow(clippy::too_many_arguments)]
    #[allow(
        dead_code,
        reason = "the regional Writer caller lands with the paired change"
    )]
    pub(crate) fn commit_selected_guarded(
        &self,
        expected: &SelectionToken,
        operation: Uuid,
        records: Vec<Envelope>,
        media: BTreeMap<String, Vec<u8>>,
        reads: &mut SelectedReadBudget,
        prerequisites: &[Uuid],
        check: &mut dyn FnMut() -> Result<()>,
    ) -> Result<SelectionPublication> {
        ensure!(
            prerequisites.len() <= 3 && prerequisites.iter().all(|id| !id.is_nil()),
            "invalid selected commit prerequisites"
        );
        self.commit_selected_inner(
            expected,
            operation,
            records,
            media,
            Some(CommitGuard {
                reads,
                prerequisites,
                check,
            }),
        )
    }

    fn commit_selected_inner(
        &self,
        expected: &SelectionToken,
        operation: Uuid,
        records: Vec<Envelope>,
        media: BTreeMap<String, Vec<u8>>,
        mut guard: Option<CommitGuard<'_>>,
    ) -> Result<SelectionPublication> {
        ensure!(
            !operation.is_nil() && !records.is_empty(),
            "invalid selected commit"
        );
        let fingerprint = request(
            "commit",
            &expected.scope,
            Some(expected),
            (&operation, &records),
        )?;
        let mut inner = self
            .inner
            .lock()
            .map_err(|_| anyhow::anyhow!("store mutex unavailable"))?;
        let root = self.generation(inner.generation);
        let previous = current_with_budget(
            &root,
            inner.generation,
            &expected.scope,
            guard.as_mut().map(|g| &mut *g.reads),
        )?
        .context("selected scope is absent")?;
        let chain = history_with_budget(
            &root,
            inner.generation,
            &expected.scope,
            previous.clone(),
            guard.as_mut().map(|g| &mut *g.reads),
        )?;
        if let Some(receipt) = replay(&chain, operation, &fingerprint)? {
            return Ok(receipt);
        }
        if let Some(guard) = guard.as_mut() {
            (guard.check)()?;
        }
        ensure!(token(&previous)? == *expected, "stale selection token");
        let selected_records = Self::validate_objects_with_budget(
            &root,
            &previous.selected,
            guard.as_mut().map(|g| &mut *g.reads),
        )?;
        let selected_index = closure_index(&selected_records, true)?;
        let mut objects = media;
        let mut selected = previous.selected.clone();
        let mut new_keys = BTreeSet::new();
        for record in records {
            record.validate()?;
            ensure!(
                new_keys.insert((record.namespace, record.record_id)),
                "multiple selected edits of one record"
            );
            let heads = selected_index
                .heads
                .get(&(record.namespace, record.record_id))
                .cloned()
                .unwrap_or_default();
            if heads != record.parents {
                return Err(Conflict { heads }.into());
            }
            ensure!(
                !selected_index.records.contains_key(&record.revision_id)
                    && !inner.index.operations.contains_key(&record.operation_id),
                "selected record identity already committed"
            );
            let encoded = serde_json::to_vec(&record)?;
            let hash = digest(&encoded);
            selected
                .record_namespaces
                .insert(hash.clone(), record.namespace);
            selected.records.push(ObjectRef {
                sha256: hash.clone(),
                bytes: encoded.len() as u64,
            });
            objects.insert(hash, encoded);
            for descriptor in record.media_descriptors {
                let reference = ObjectRef {
                    sha256: descriptor.sha256.clone(),
                    bytes: descriptor.bytes,
                };
                if let Some(prior) = selected
                    .media
                    .iter()
                    .find(|r| r.sha256 == descriptor.sha256)
                {
                    ensure!(prior == &reference, "selected media reference collision");
                } else {
                    selected.media.push(reference);
                }
                selected
                    .media_coverage
                    .retain(|c| c.hash() != descriptor.sha256);
                selected.media_coverage.push(Coverage::Included {
                    sha256: descriptor.sha256,
                });
            }
        }
        selected.records.sort_by(|a, b| a.sha256.cmp(&b.sha256));
        selected.media.sort_by(|a, b| a.sha256.cmp(&b.sha256));
        selected
            .media_coverage
            .sort_by(|a, b| a.hash().cmp(b.hash()));
        let transaction = self.next_selection(
            inner.generation,
            &expected.scope,
            Some(&previous),
            SelectionChange {
                operation,
                accepted_base_sha256: previous.accepted_base_sha256.clone(),
                selected,
                retained: previous.retained.clone(),
            },
            (fingerprint, SelectionMutation::Commit),
        )?;
        self.write_selection_inner(
            &mut inner,
            &root,
            Some(&previous),
            transaction,
            objects,
            &chain,
            guard.as_mut(),
        )
    }
}
