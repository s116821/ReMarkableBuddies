//! Versioned local persistence, independent of Reader/Writer domain semantics.
pub(crate) mod captured;
pub mod compound_generation;
pub(crate) mod conditional;
pub(crate) mod conversation_cleanup;
pub mod drive;
pub(crate) mod feedback_generation;
pub mod files;
pub mod inspection;
pub mod inspection_v3;
#[cfg(all(test, unix))]
mod lease_tests;
pub mod maintenance;
pub mod migration;
pub(crate) mod notebook_generation;
mod recovery;
pub(crate) use recovery::notebook_backup::command as notebook_archive;
#[cfg(test)]
mod selected_projection_tests;
pub mod selection;
#[cfg(test)]
mod snapshot_status_tests;
pub mod sync;
pub(crate) mod target_generation;
pub mod types;
use anyhow::{ensure, Context, Result};
pub(crate) use recovery::ordinary_restore;
#[cfg(test)]
pub(crate) use recovery::ConfigFault;
pub(crate) use recovery::ConfigPublication;
pub use recovery::{ArchivedSelectedSnapshot, BackupInspection};
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs::{self, File, OpenOptions},
    path::{Path, PathBuf},
    sync::{mpsc::SyncSender, Arc, Mutex},
};
pub use types::*;
pub const CONTRACT_V1: &str = include_str!("contract-v1.json");

#[derive(Debug)]
pub struct Conflict {
    pub heads: BTreeSet<Uuid>,
}
impl std::fmt::Display for Conflict {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("conflict: expected parents changed")
    }
}
impl std::error::Error for Conflict {}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct StorePaths {
    pub data: PathBuf,
    pub cache: PathBuf,
    pub credentials: PathBuf,
}
impl Default for StorePaths {
    fn default() -> Self {
        Self {
            data: "/home/root/.local/share/remarkable-buddies".into(),
            cache: "/home/root/.cache/remarkable-buddies".into(),
            credentials: "/home/root/.config/remarkable-buddies/credentials".into(),
        }
    }
}
impl StorePaths {
    pub fn validate(&self) -> Result<()> {
        let paths = [&self.data, &self.cache, &self.credentials];
        for (i, path) in paths.iter().enumerate() {
            files::safe_path(path)?;
            for other in &paths[i + 1..] {
                ensure!(
                    !path.starts_with(other) && !other.starts_with(path),
                    "overlapping owned roots"
                );
            }
        }
        Ok(())
    }
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Identity {
    format: u32,
    actor: Uuid,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Fault {
    None,
    BeforeObjects,
    AfterObjects,
    BeforeCommit,
    AfterCommit,
    #[cfg(test)]
    ReadObject,
    BeforeActivation,
    AfterActivation,
}

#[derive(Default)]
struct Index {
    // A reader can compare two observations without retaining any records.
    // Allocated on demand, discarded on publication or index replacement.
    #[cfg(any(test, all(target_os = "linux", feature = "installed-resident-output")))]
    observation: Option<Arc<()>>,
    records: BTreeMap<Uuid, (Envelope, String)>,
    operations: BTreeMap<Uuid, String>,
    heads: BTreeMap<(Namespace, Uuid), BTreeSet<Uuid>>,
    manifests: BTreeMap<Uuid, Manifest>,
    // Derived from accepted manifests, rebuilt on recovery; no on-disk format.
    record_origins: BTreeMap<String, RecordOrigin>,
    unavailable: usize,
}

// The manifest identifies each object by hash. Its validated envelope supplies
// the revision, independently of the order in which records were imported.
struct RecordOrigin {
    reference: ObjectRef,
    revision: Option<Uuid>,
    transactions: BTreeSet<Uuid>,
}

impl Index {
    fn record_ref(&self, hash: &str) -> Option<&ObjectRef> {
        self.record_origins
            .get(hash)
            .map(|origin| &origin.reference)
    }
}

/// One ordinary commit or one selected publication with its retained manifests.
struct IndexBatch {
    manifests: Vec<Manifest>,
    records: Vec<(Envelope, String)>,
    selected_publication: bool,
}
impl IndexBatch {
    fn manifest_ids_match(&self, index: &Index) -> bool {
        self.manifests.iter().all(|manifest| {
            index
                .manifests
                .get(&manifest.transaction_id)
                .is_none_or(|prior| prior == manifest)
        })
    }

    fn target_links_valid(&self, index: &Index) -> bool {
        // Selected targets have already been checked against each manifest's own
        // user turns. The global index can include conflicting historical alternatives.
        self.selected_publication
            || target_generation::validate_records(index, &self.records, &self.manifests[0].records)
                .is_ok()
    }
}

struct Inner {
    generation: Uuid,
    index: Index,
    fault: Fault,
    legacy_sync_handles: usize,
    mode_handles: usize,
    legacy_publisher_handles: usize,
    local_domain_handles: usize,
    selected_effect_pins: BTreeMap<String, Option<Uuid>>,
}
pub struct Store {
    pub paths: StorePaths,
    pub actor_id: Uuid,
    runtime_policy: Option<crate::config::SourceSnapshot>,
    _lease: Lease,
    inner: Mutex<Inner>,
    wake: Mutex<Option<SyncSender<()>>>,
    #[cfg(all(target_os = "linux", feature = "installed-resident-output"))]
    selected_winners: tokio::sync::broadcast::Sender<selection::SelectedWinnerEvent>,
    // Selected recognition holds a read guard across local proof and its effect.
    // Checkpoint writers take the write guard without acquiring domain gates.
    selected_checkpoint: std::sync::RwLock<()>,
    // Process-local export invocation exclusion, shared by every Ledger over
    // this Store. Independent of the index mutex; no index lock spans HTTP.
    pub(crate) export_active: std::sync::atomic::AtomicBool,
    pub(crate) writer_active: std::sync::atomic::AtomicBool,
}

struct Lease(File);

#[derive(Clone, Copy, PartialEq, Eq)]
enum OpenPreparation {
    None,
    Feedback,
    Notebook,
    Targets,
}

impl Drop for Lease {
    fn drop(&mut self) {
        // A concurrent subprocess fork can temporarily inherit this descriptor.
        // Closing our copy alone would retain flock until that child execs.
        let _ = self.0.unlock();
    }
}

pub(crate) struct LegacySyncLease(Arc<Store>);
impl Drop for LegacySyncLease {
    fn drop(&mut self) {
        if let Ok(mut inner) = self.0.inner.lock() {
            inner.legacy_sync_handles -= 1;
        }
    }
}

pub(crate) struct LegacyPublisherLease {
    store: Arc<Store>,
    _legacy: LegacySyncLease,
}
/// Pins a local-only domain against existing and future legacy publishers.
pub(crate) struct LocalDomainLease {
    store: Arc<Store>,
    _legacy: LegacySyncLease,
}
impl Drop for LocalDomainLease {
    fn drop(&mut self) {
        if let Ok(mut inner) = self.store.inner.lock() {
            inner.local_domain_handles -= 1;
        }
    }
}
impl Drop for LegacyPublisherLease {
    fn drop(&mut self) {
        if let Ok(mut inner) = self.store.inner.lock() {
            inner.legacy_publisher_handles -= 1;
        }
    }
}
impl Store {
    pub(crate) fn with_runtime_policy(mut self, config: &crate::config::Config) -> Self {
        self.runtime_policy = config.source_snapshot.clone();
        self
    }
    pub(crate) fn check_runtime_policy(
        &self,
        reads: &mut selection::SelectedReadBudget,
    ) -> Result<()> {
        if let Some(policy) = &self.runtime_policy {
            policy.check(reads)?;
        }
        Ok(())
    }
    /// Serialize domain-owned local journal IO under the existing Store lease.
    /// The callback may perform bounded owned-file IO, never network/native work.
    pub(crate) fn with_owned_local_io<T>(
        &self,
        action: impl FnOnce(&std::path::Path, Uuid) -> Result<T>,
    ) -> Result<T> {
        let _guard = self
            .inner
            .lock()
            .map_err(|_| anyhow::anyhow!("store mutex poisoned"))?;
        action(&self.paths.data, self.actor_id)
    }

    pub(crate) fn local_domain_lease(self: &Arc<Self>) -> Result<LocalDomainLease> {
        let legacy = self.local_compatibility_lease(true)?;
        let mut inner = self
            .inner
            .lock()
            .map_err(|_| anyhow::anyhow!("store mutex unavailable"))?;
        ensure!(
            inner.legacy_publisher_handles == 0,
            "legacy publisher is active"
        );
        inner.local_domain_handles = inner
            .local_domain_handles
            .checked_add(1)
            .context("local domain lease overflow")?;
        Ok(LocalDomainLease {
            store: self.clone(),
            _legacy: legacy,
        })
    }
    pub(crate) fn legacy_publisher_lease(self: &Arc<Self>) -> Result<LegacyPublisherLease> {
        // Preserve the domain lease while adding publisher-only lifetime accounting.
        let legacy = self.local_compatibility_lease(false)?;
        let mut inner = self
            .inner
            .lock()
            .map_err(|_| anyhow::anyhow!("store mutex unavailable"))?;
        ensure!(
            sync::mode::load(self)?.is_none(),
            "explicit sync mode requires its matched worker"
        );
        ensure!(
            inner.local_domain_handles == 0,
            "local-only domain is active"
        );
        inner.legacy_publisher_handles = inner
            .legacy_publisher_handles
            .checked_add(1)
            .context("publisher lease overflow")?;
        Ok(LegacyPublisherLease {
            store: self.clone(),
            _legacy: legacy,
        })
    }
    pub(crate) fn legacy_sync_lease(self: &Arc<Self>) -> Result<LegacySyncLease> {
        self.local_compatibility_lease(false)
    }
    fn local_compatibility_lease(
        self: &Arc<Self>,
        local_notebook: bool,
    ) -> Result<LegacySyncLease> {
        let mut inner = self
            .inner
            .lock()
            .map_err(|_| anyhow::anyhow!("store mutex unavailable"))?;
        let root = self.generation(inner.generation);
        ensure!(
            target_generation::base_version(&root)? != compound_generation::VERSION,
            "compound storage requires its selected producer/worker"
        );
        if target_generation::base_version(&root)? == notebook_generation::VERSION {
            ensure!(
                local_notebook,
                "notebook storage does not support legacy sync"
            );
            notebook_generation::validate_ready(&self.paths, self.actor_id, inner.generation)?;
        }
        ensure!(
            !selection::has_selected(&self.generation(inner.generation))?,
            "selected storage requires coordinated sync, not the legacy all-history worker"
        );
        inner.legacy_sync_handles = inner
            .legacy_sync_handles
            .checked_add(1)
            .context("sync lease overflow")?;
        Ok(LegacySyncLease(self.clone()))
    }
    pub fn open(paths: StorePaths) -> Result<Self> {
        Self::open_policy(paths, OpenPreparation::None)
    }
    pub(crate) fn open_for_feedback(paths: StorePaths) -> Result<Self> {
        Self::open_policy(paths, OpenPreparation::Feedback)
    }
    fn open_policy(paths: StorePaths, preparation: OpenPreparation) -> Result<Self> {
        paths.validate()?;
        let identity_path = paths.data.join("identity.json");
        if !identity_path.exists() {
            if paths.data.exists() {
                ensure!(
                    fs::read_dir(&paths.data)?.next().is_none(),
                    "non-owned data root refused"
                );
            }
            files::directory(&paths.data)?;
            files::create_identity(
                &identity_path,
                &Identity {
                    format: FORMAT,
                    actor: Uuid::new_v4(),
                },
            )?;
        }
        let identity: Identity = files::json(&identity_path, MAX_RECORD as u64)?;
        ensure!(
            identity.format == FORMAT && !identity.actor.is_nil(),
            "unsupported store identity"
        );
        let lock_path = paths.data.join("store.lock");
        files::safe_path(&lock_path)?;
        let lease = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(lock_path)?;
        lease
            .try_lock()
            .map_err(|_| anyhow::anyhow!("store is owned by another process"))?;
        let lease = Lease(lease);
        if matches!(
            preparation,
            OpenPreparation::Feedback | OpenPreparation::Notebook
        ) && paths.data.join("CURRENT").exists()
        {
            let generation: Uuid = files::json(&paths.data.join("CURRENT"), 128)?;
            let root = paths.data.join("generations").join(generation.to_string());
            ensure!(
                feedback_generation::version(&root)? != compound_generation::VERSION,
                "legacy preparation does not support compound storage"
            );
        }
        for root in [&paths.cache, &paths.credentials] {
            if root.exists() && !root.join("owner.json").exists() {
                ensure!(
                    fs::read_dir(root)?.next().is_none(),
                    "non-owned auxiliary root refused"
                );
            }
            files::directory(root)?;
            let marker = root.join("owner.json");
            if marker.exists() {
                let owner: Identity = files::json(&marker, MAX_RECORD as u64)?;
                ensure!(
                    owner.actor == identity.actor && owner.format == FORMAT,
                    "auxiliary ownership mismatch"
                );
            } else {
                files::atomic_json(&marker, &identity)?;
            }
        }
        for child in ["generations", "quarantine", "sync"] {
            files::directory(&paths.data.join(child))?;
        }
        let current = paths.data.join("CURRENT");
        let generation: Uuid = if current.exists() {
            files::json(&current, 128)?
        } else {
            ensure!(
                fs::read_dir(paths.data.join("generations"))?
                    .next()
                    .is_none(),
                "CURRENT is missing from an existing store; explicit recovery required"
            );
            let id = Uuid::new_v4();
            Self::create_generation(&paths.data, id)?;
            files::atomic_json(&current, &id)?;
            id
        };
        let store = Self {
            paths,
            runtime_policy: None,
            actor_id: identity.actor,
            _lease: lease,
            inner: Mutex::new(Inner {
                generation,
                index: Index::default(),
                fault: Fault::None,
                legacy_sync_handles: 0,
                mode_handles: 0,
                legacy_publisher_handles: 0,
                local_domain_handles: 0,
                selected_effect_pins: BTreeMap::new(),
            }),
            wake: Mutex::new(None),
            #[cfg(all(target_os = "linux", feature = "installed-resident-output"))]
            selected_winners: tokio::sync::broadcast::channel(32).0,
            selected_checkpoint: std::sync::RwLock::new(()),
            export_active: std::sync::atomic::AtomicBool::new(false),
            writer_active: std::sync::atomic::AtomicBool::new(false),
        };
        if preparation == OpenPreparation::Targets {
            selection::validate_generation_preparing_targets(
                &store.generation(generation),
                store.actor_id,
                generation,
            )?;
        } else if preparation == OpenPreparation::Notebook {
            selection::validate_generation_preparing_notebook(
                &store.generation(generation),
                store.actor_id,
                generation,
            )?;
        } else if preparation == OpenPreparation::Feedback {
            selection::validate_generation_preparing(
                &store.generation(generation),
                store.actor_id,
                generation,
            )?;
        } else {
            selection::validate_generation(
                &store.generation(generation),
                store.actor_id,
                generation,
            )?;
        }
        if preparation != OpenPreparation::Targets
            && feedback_generation::version(&store.generation(generation))?
                == compound_generation::VERSION
        {
            compound_generation::validate_ready(&store.paths, store.actor_id, generation)?;
        }
        if !matches!(
            preparation,
            OpenPreparation::Notebook | OpenPreparation::Targets
        ) && feedback_generation::version(&store.generation(generation))?
            == notebook_generation::VERSION
        {
            notebook_generation::validate_ready(&store.paths, store.actor_id, generation)?;
        }
        if preparation != OpenPreparation::Targets
            && target_generation::is_target(&store.generation(generation))?
        {
            target_generation::validate_ready(&store.paths, store.actor_id, generation)?;
        }
        for directory in [
            store.paths.data.clone(),
            store.paths.credentials.clone(),
            store.paths.data.join("sync"),
            store.paths.data.join("sync/incoming"),
            store.paths.data.join("sync/selected-outbox"),
            store.generation(generation),
            store.generation(generation).join("objects"),
            store.generation(generation).join("commits"),
            store.generation(generation).join("selections"),
            store.generation(generation).join("selection-history"),
        ] {
            if preparation != OpenPreparation::Targets {
                files::cleanup_staging(&directory)?;
            }
        }
        {
            let mut inner = store
                .inner
                .lock()
                .map_err(|_| anyhow::anyhow!("store mutex unavailable"))?;
            inner.index = store.recover(generation)?;
        }
        if !matches!(
            preparation,
            OpenPreparation::Notebook | OpenPreparation::Targets
        ) {
            store.publish_capabilities(&store.generation(generation))?;
        }
        Ok(store)
    }
    fn publish_capabilities(&self, root: &Path) -> Result<()> {
        if target_generation::is_target(root)? {
            let generation = Uuid::parse_str(
                root.file_name()
                    .and_then(|n| n.to_str())
                    .context("invalid target generation path")?,
            )?;
            return target_generation::validate_ready(&self.paths, self.actor_id, generation);
        }
        if feedback_generation::version(root)? == compound_generation::VERSION {
            let generation = Uuid::parse_str(
                root.file_name()
                    .and_then(|n| n.to_str())
                    .context("invalid compound generation path")?,
            )?;
            // Normal open validates; only the exact original preparation repairs.
            return compound_generation::validate_ready(&self.paths, self.actor_id, generation);
        }
        if feedback_generation::version(root)? == notebook_generation::VERSION {
            let generation = Uuid::parse_str(
                root.file_name()
                    .and_then(|s| s.to_str())
                    .context("invalid notebook generation path")?,
            )?;
            return notebook_generation::publish_capabilities(self, generation);
        }
        files::atomic(
            &self.paths.data.join("contract-v1.json"),
            CONTRACT_V1.as_bytes(),
        )?;
        let store = self;
        let mut capabilities = serde_json::json!({
        "contract_version": 1, "schema_file":"contract-v1.json", "store_versions": [1, 2], "selected_store_feature": "actor-generation-bound-v1", "envelope_versions": [1], "config_versions": [1],
            "paths": store.paths, "lock": "stable-inode-exclusive-os-lease", "linux_lock": "flock",
            "maintenance": "stop-confirm-lock-stage-commit-release-restart", "namespaces": ["conversation","source","export-association","subject-memory","handwriting"], "sync": "optional-immutable-drive-v1"
        });
        if feedback_generation::version(root)? == feedback_generation::VERSION {
            let contract = include_str!("contract-v2.json");
            files::atomic(
                &self.paths.data.join("contract-v2.json"),
                contract.as_bytes(),
            )?;
            capabilities["contract_version"] = serde_json::json!(2);
            capabilities["schema_file"] = serde_json::json!("contract-v2.json");
            capabilities["store_versions"] = serde_json::json!([1, 2, 3]);
            capabilities["unassociated_feedback_feature"] =
                serde_json::json!("actor-generation-bound-v1");
            capabilities["namespaces"]
                .as_array_mut()
                .context("invalid capabilities")?
                .push(serde_json::json!("unassociated-feedback"));
        }
        files::atomic_json(&self.paths.data.join("capabilities.json"), &capabilities)?;
        ensure!(
            files::json::<serde_json::Value>(
                &self.paths.data.join("capabilities.json"),
                MAX_RECORD as u64
            )? == capabilities,
            "capability publication unverified"
        );
        Ok(())
    }
    fn create_generation(root: &Path, id: Uuid) -> Result<()> {
        for child in ["objects", "commits"] {
            files::directory(&root.join("generations").join(id.to_string()).join(child))?;
        }
        files::atomic_json(
            &root
                .join("generations")
                .join(id.to_string())
                .join("format.json"),
            &FORMAT,
        )
    }
    fn generation(&self, id: Uuid) -> PathBuf {
        self.paths.data.join("generations").join(id.to_string())
    }
    fn recover(&self, generation: Uuid) -> Result<Index> {
        let root = self.generation(generation);
        let retained_authors = recovery::notebook_backup::target_restore::retained_authors(&root)?;
        self.recover_generation(generation, None, &retained_authors)
    }
    fn recover_generation(
        &self,
        generation: Uuid,
        staged_restore: Option<&recovery::notebook_backup::target_restore::RestoreContext<'_>>,
        retained_authors: &BTreeMap<String, Uuid>,
    ) -> Result<Index> {
        let root = self.generation(generation);
        let mut index = Index::default();
        let mut pending = Vec::new();
        for entry in fs::read_dir(root.join("commits"))? {
            let path = entry?.path();
            if path
                .file_name()
                .is_some_and(|s| s.to_string_lossy().starts_with(".stage-"))
            {
                continue;
            }
            let result = (|| {
                let manifest: Manifest = files::json(&path, MAX_METADATA as u64)?;
                let records = Self::validate_objects_context(
                    &root,
                    &manifest,
                    None,
                    staged_restore.map(|restore| restore.actor()),
                    None,
                    staged_restore,
                    true,
                )?;
                Ok::<_, anyhow::Error>((manifest, records))
            })();
            match result {
                Ok((manifest, records)) => pending.push(IndexBatch {
                    manifests: vec![manifest],
                    records,
                    selected_publication: false,
                }),
                Err(_) => index.unavailable += 1,
            }
        }
        pending.extend(selection::recover_selected(&root, generation)?);
        while !pending.is_empty() {
            let before = pending.len();
            pending.retain_mut(|batch| {
                if batch.manifest_ids_match(&index)
                    && feedback_generation::admit(
                        &root,
                        self.actor_id,
                        generation,
                        &index,
                        &batch.records,
                        &batch.manifests[0].scope,
                        feedback_generation::Admission::Recover(Some(retained_authors)),
                    )
                    .is_ok()
                    && Self::can_apply(&index, &batch.records).is_ok()
                    && notebook_generation::validate_records(&root, &index, &batch.records).is_ok()
                    && batch.target_links_valid(&index)
                {
                    Self::apply_index(
                        &mut index,
                        std::mem::take(&mut batch.manifests),
                        std::mem::take(&mut batch.records),
                    );
                    false
                } else {
                    true
                }
            });
            if pending.len() == before {
                index.unavailable += pending
                    .iter()
                    .map(|batch| batch.manifests.len())
                    .sum::<usize>();
                break;
            }
        }
        Ok(index)
    }
    fn validate_objects(root: &Path, manifest: &Manifest) -> Result<Vec<(Envelope, String)>> {
        Self::validate_objects_with_budget(root, manifest, None)
    }
    fn validate_namespace_family(root: &Path, manifest: &Manifest) -> Result<()> {
        Self::validate_namespace_family_with_budget(root, manifest, None)
    }
    fn validate_namespace_family_with_budget(
        root: &Path,
        manifest: &Manifest,
        mut budget: Option<&mut selection::SelectedReadBudget>,
    ) -> Result<()> {
        if manifest
            .record_namespaces
            .values()
            .any(|n| *n == Namespace::PortableConfiguration)
        {
            ensure!(
                manifest.scope == Scope::SelectedRecords
                    && target_generation::base_version_with_budget(root, budget.as_deref_mut())?
                        == compound_generation::VERSION,
                "portable configuration requires compound selected storage"
            );
            compound_generation::validate_portable_generation(root, budget)?;
        }
        Ok(())
    }
    fn validate_objects_with_budget(
        root: &Path,
        manifest: &Manifest,
        budget: Option<&mut selection::SelectedReadBudget>,
    ) -> Result<Vec<(Envelope, String)>> {
        Self::validate_objects_policy(root, manifest, budget, None)
    }
    fn validate_objects_policy(
        root: &Path,
        manifest: &Manifest,
        budget: Option<&mut selection::SelectedReadBudget>,
        notebook_archive_actor: Option<Uuid>,
    ) -> Result<Vec<(Envelope, String)>> {
        Self::validate_objects_archive(root, manifest, budget, notebook_archive_actor, None)
    }

    fn validate_objects_inner(
        root: &Path,
        manifest: &Manifest,
        budget: Option<&mut selection::SelectedReadBudget>,
        notebook_archive_actor: Option<Uuid>,
        verify_media: bool,
    ) -> Result<Vec<(Envelope, String)>> {
        Self::validate_objects_context(
            root,
            manifest,
            budget,
            notebook_archive_actor,
            None,
            None,
            verify_media,
        )
    }
    fn validate_objects_archive(
        root: &Path,
        manifest: &Manifest,
        budget: Option<&mut selection::SelectedReadBudget>,
        notebook_archive_actor: Option<Uuid>,
        target_archive: Option<&recovery::notebook_backup::TargetArchiveContext<'_>>,
    ) -> Result<Vec<(Envelope, String)>> {
        Self::validate_objects_context(
            root,
            manifest,
            budget,
            notebook_archive_actor,
            target_archive,
            None,
            true,
        )
    }
    fn validate_objects_context(
        root: &Path,
        manifest: &Manifest,
        mut budget: Option<&mut selection::SelectedReadBudget>,
        notebook_archive_actor: Option<Uuid>,
        target_archive: Option<&recovery::notebook_backup::TargetArchiveContext<'_>>,
        target_restore: Option<&recovery::notebook_backup::target_restore::RestoreContext<'_>>,
        verify_media: bool,
    ) -> Result<Vec<(Envelope, String)>> {
        ensure!(
            target_archive.is_none() || target_restore.is_none(),
            "ambiguous target object admission"
        );
        manifest.validate()?;
        Self::validate_namespace_family_with_budget(root, manifest, budget.as_deref_mut())?;
        ensure!(
            verify_media
                || manifest
                    .record_namespaces
                    .values()
                    .all(|ns| *ns == Namespace::Handwriting),
            "handwriting discovery cannot read another namespace"
        );
        for (item, media) in manifest.records.iter().map(|r| (r, false)).chain(
            manifest
                .media
                .iter()
                .filter(|_| verify_media)
                .map(|r| (r, true)),
        ) {
            if let Some(budget) = budget.as_deref_mut() {
                budget.charge(0, 1, 0, 0)?;
            }
            let _ = files::Source::open_with_budget(
                &root.join("objects").join(&item.sha256),
                item,
                budget.as_deref_mut(),
                media,
            )?;
        }
        let mut records = Vec::new();
        let mut descriptors = BTreeMap::new();
        // All target records in this manifest use the same generation root.
        // Validate it once here, but still check each record and its author.
        let mut ready_target = None;
        for item in &manifest.records {
            ensure!(item.bytes <= MAX_RECORD as u64, "record exceeds bound");
            let encoded = files::read_with_budget(
                &root.join("objects").join(&item.sha256),
                MAX_RECORD as u64,
                budget.as_deref_mut(),
            )?;
            ensure!(
                encoded.len() as u64 == item.bytes && digest(&encoded) == item.sha256,
                "record changed after verification"
            );
            crate::config::portable::record::validate_raw_if_portable(&encoded)?;
            let envelope: Envelope = serde_json::from_slice(&encoded)
                .map_err(|_| anyhow::anyhow!("invalid or unsupported stored JSON"))?;
            envelope.validate()?;
            if envelope.domain_schema_version == crate::conversation::target::SCHEMA {
                if let Some(archive) = target_archive {
                    archive.validate_record(root, &envelope, &item.sha256)?;
                } else if let Some(restore) = target_restore {
                    restore.validate_record(root, &envelope, &item.sha256)?;
                } else {
                    ensure!(
                        notebook_archive_actor.is_none(),
                        "target records require explicit archive format6"
                    );
                    let (kind, owner) = match ready_target {
                        Some(ready) => ready,
                        None => {
                            let ready = target_generation::validate_ready_root_with_budget(
                                root,
                                budget.as_deref_mut(),
                            )?;
                            ready_target = Some(ready);
                            ready
                        }
                    };
                    if kind == target_generation::BaseKind::OrdinaryNotebook
                        && envelope.actor_id != owner
                    {
                        let original =
                            recovery::notebook_backup::target_restore::verified_original(
                                root,
                                budget.as_deref_mut(),
                            )?
                            .context("foreign target record has no original restore")?;
                        original.validate_author(&envelope, &item.sha256)?;
                    }
                }
            }
            if envelope.namespace == Namespace::PortableConfiguration {
                ensure!(
                    manifest.scope == Scope::SelectedRecords
                        && target_generation::base_version_with_budget(
                            root,
                            budget.as_deref_mut()
                        )? == compound_generation::VERSION,
                    "portable configuration requires compound selected storage"
                );
                compound_generation::validate_portable_generation(root, budget.as_deref_mut())?;
                crate::config::portable::selected::Artifact::from_value(envelope.payload.clone())
                    .map_err(|_| anyhow::anyhow!("invalid portable configuration declaration"))?;
            }
            if envelope.domain_schema_version == 3 {
                if let Some(archive) = target_archive {
                    archive.validate_record(root, &envelope, &item.sha256)?;
                } else if let Some(restore) = target_restore {
                    restore.validate_record(root, &envelope, &item.sha256)?;
                } else if let Some(actor) = notebook_archive_actor {
                    ensure!(
                        envelope.actor_id == actor,
                        "notebook archive actor mismatch"
                    );
                } else if target_generation::base_version_with_budget(root, budget.as_deref_mut())?
                    == compound_generation::VERSION
                {
                    compound_generation::validate_portable_generation(root, budget.as_deref_mut())?;
                } else {
                    ensure!(
                        target_generation::base_version_with_budget(root, budget.as_deref_mut())?
                            == notebook_generation::VERSION,
                        "notebook records require adopted generation4"
                    );
                    let generation = Uuid::parse_str(
                        root.file_name()
                            .and_then(|s| s.to_str())
                            .context("invalid notebook generation path")?,
                    )?;
                    let local = notebook_generation::validate_version(
                        root,
                        envelope.actor_id,
                        generation,
                        notebook_generation::VERSION,
                        false,
                        budget.as_deref_mut(),
                    );
                    if let Err(error) = local {
                        let Some(original) =
                            recovery::notebook_backup::target_restore::verified_original(
                                root,
                                budget.as_deref_mut(),
                            )?
                        else {
                            return Err(error);
                        };
                        original.validate_author(&envelope, &item.sha256)?;
                        notebook_generation::validate_version(
                            root,
                            original.actor,
                            generation,
                            notebook_generation::VERSION,
                            false,
                            budget.as_deref_mut(),
                        )?;
                    }
                }
                if let crate::conversation::Record::ArchivedNormalizedSource(source) =
                    crate::conversation::Ledger::decode(&envelope)?
                {
                    ensure!(
                        manifest
                            .media
                            .iter()
                            .any(|reference| reference.sha256 == source.media.sha256
                                && reference.bytes == source.media.bytes),
                        "notebook archive requires complete JSON media"
                    );
                    let path = root.join("objects").join(&source.media.sha256);
                    let limit = crate::writer::notebook::MAX_CANONICAL_BYTES as u64;
                    let bytes = if notebook_archive_actor.is_some() {
                        files::read_with_budget(&path, limit, budget.as_deref_mut())?
                    } else {
                        if let Some(budget) = budget.as_deref_mut() {
                            budget.charge(0, 0, 0, source.media.bytes)?;
                        }
                        files::read(&path, limit)?
                    };
                    source.validate_bytes(&bytes)?;
                }
            }
            ensure!(
                manifest.record_namespaces.get(&item.sha256) == Some(&envelope.namespace),
                "manifest namespace mismatch"
            );
            for media in &envelope.media_descriptors {
                if let Some(previous) = descriptors.insert(media.sha256.clone(), media.clone()) {
                    ensure!(previous == *media, "inconsistent media descriptors");
                }
            }
            records.push((envelope, item.sha256.clone()));
        }
        ensure!(
            descriptors
                .keys()
                .map(String::as_str)
                .collect::<BTreeSet<_>>()
                == manifest.media_coverage.iter().map(Coverage::hash).collect(),
            "coverage must describe every media descriptor"
        );
        for item in &manifest.media {
            ensure!(
                descriptors
                    .get(&item.sha256)
                    .is_some_and(|d| d.bytes == item.bytes),
                "media size mismatch"
            );
        }
        Ok(records)
    }
    fn can_apply(index: &Index, records: &[(Envelope, String)]) -> Result<()> {
        let batch: BTreeMap<_, _> = records
            .iter()
            .map(|(e, h)| (e.revision_id, (e, h)))
            .collect();
        ensure!(
            batch.len() == records.len(),
            "duplicate revision in transaction"
        );
        let mut operations = BTreeMap::new();
        for (e, hash) in records {
            if let Some(previous) = index.records.get(&e.revision_id) {
                ensure!(&previous.1 == hash, "revision identity collision");
            }
            if let Some(previous) = index
                .operations
                .get(&e.operation_id)
                .or_else(|| operations.get(&e.operation_id))
            {
                ensure!(previous == hash, "operation identity collision");
            }
            operations.insert(e.operation_id, hash.clone());
            let mut stack: Vec<_> = e.parents.iter().copied().collect();
            let mut visited = BTreeSet::new();
            while let Some(id) = stack.pop() {
                ensure!(id != e.revision_id, "cyclic lineage");
                if !visited.insert(id) {
                    continue;
                }
                let parent = index
                    .records
                    .get(&id)
                    .map(|p| &p.0)
                    .or_else(|| batch.get(&id).map(|p| p.0))
                    .context("pending parent dependency")?;
                ensure!(
                    parent.namespace == e.namespace && parent.record_id == e.record_id,
                    "parent belongs to different record"
                );
                stack.extend(parent.parents.iter().copied());
            }
        }
        Ok(())
    }
    /// Observe the entire in-memory index across a read-only operation. No
    /// lock spans the operation, and even an unrelated publication invalidates it.
    #[cfg(any(test, all(target_os = "linux", feature = "installed-resident-output")))]
    pub(crate) fn watch_index(&self) -> Result<impl Fn() -> Result<bool> + '_> {
        let observed = {
            let mut inner = self
                .inner
                .lock()
                .map_err(|_| anyhow::anyhow!("store mutex unavailable"))?;
            inner.index.observation.get_or_insert_default().clone()
        };
        Ok(move || {
            let inner = self
                .inner
                .lock()
                .map_err(|_| anyhow::anyhow!("store mutex unavailable"))?;
            Ok(inner.index.unavailable == 0
                && inner
                    .index
                    .observation
                    .as_ref()
                    .is_some_and(|current| Arc::ptr_eq(current, &observed)))
        })
    }

    fn apply_index(
        index: &mut Index,
        manifests: impl IntoIterator<Item = Manifest>,
        records: Vec<(Envelope, String)>,
    ) {
        #[cfg(any(test, all(target_os = "linux", feature = "installed-resident-output")))]
        index.observation.take();
        for manifest in manifests {
            for reference in &manifest.records {
                index
                    .record_origins
                    .entry(reference.sha256.clone())
                    .or_insert_with(|| RecordOrigin {
                        reference: reference.clone(),
                        revision: None,
                        transactions: BTreeSet::new(),
                    })
                    .transactions
                    .insert(manifest.transaction_id);
            }
            index.manifests.insert(manifest.transaction_id, manifest);
        }
        // A previously imported revision may already have been superseded.
        for (record, _) in &records {
            if !index.records.contains_key(&record.revision_id) {
                index
                    .heads
                    .entry((record.namespace, record.record_id))
                    .or_default()
                    .insert(record.revision_id);
            }
        }
        // Remove parents after adding all candidates, including parents listed last.
        for (record, hash) in records {
            if let Some(origin) = index.record_origins.get_mut(&hash) {
                origin.revision = Some(record.revision_id);
            }
            if let Some(heads) = index.heads.get_mut(&(record.namespace, record.record_id)) {
                for parent in &record.parents {
                    heads.remove(parent);
                }
            }
            index.operations.insert(record.operation_id, hash.clone());
            index.records.insert(record.revision_id, (record, hash));
        }
    }
    pub fn heads(&self, namespace: Namespace, record: Uuid) -> Result<Vec<Envelope>> {
        let inner = self
            .inner
            .lock()
            .map_err(|_| anyhow::anyhow!("store mutex unavailable"))?;
        Ok(inner
            .index
            .heads
            .get(&(namespace, record))
            .into_iter()
            .flatten()
            .filter_map(|id| {
                inner.index.records.get(id).map(|p| {
                    #[cfg(test)]
                    captured::head_cloned();
                    p.0.clone()
                })
            })
            .collect())
    }
    pub fn value(&self, namespace: Namespace, record: Uuid) -> Result<Option<Envelope>> {
        let mut heads = self.heads(namespace, record)?;
        if heads.len() > 1 {
            return Err(Conflict {
                heads: heads.iter().map(|e| e.revision_id).collect(),
            }
            .into());
        }
        Ok(heads.pop().filter(|e| e.kind == Kind::Value))
    }

    /// The single retained value immediately preceding an unambiguous head.
    pub(crate) fn sole_value_parent(
        &self,
        namespace: Namespace,
        record: Uuid,
        head_kind: Kind,
    ) -> Result<Option<Envelope>> {
        let inner = self
            .inner
            .lock()
            .map_err(|_| anyhow::anyhow!("store mutex unavailable"))?;
        let Some(heads) = inner.index.heads.get(&(namespace, record)) else {
            return Ok(None);
        };
        let Some(head) = heads.first().filter(|_| heads.len() == 1) else {
            return Ok(None);
        };
        let (head, _) = inner.index.records.get(head).context("missing head")?;
        let Some(parent) = head
            .parents
            .first()
            .filter(|_| head.kind == head_kind && head.parents.len() == 1)
        else {
            return Ok(None);
        };
        let (parent, _) = inner
            .index
            .records
            .get(parent)
            .context("missing record parent")?;
        Ok((parent.namespace == namespace
            && parent.record_id == record
            && parent.kind == Kind::Value)
            .then(|| parent.clone()))
    }
    /// One bounded snapshot of heads, including conflicts and tombstones.
    /// Refuses an oversized result instead of returning a partial history.
    pub fn snapshot_heads_matching(
        &self,
        namespaces: &[Namespace],
        limit: usize,
        matches: impl Fn(&Envelope) -> bool,
    ) -> Result<Vec<Envelope>> {
        self.snapshot_heads_matching_with_status(namespaces, limit, matches)
            .map(|(_, records)| records)
    }

    /// Availability and cloned heads describe the same locked index snapshot.
    /// Domain callers decide whether incomplete history permits their query.
    pub(crate) fn snapshot_heads_matching_with_status(
        &self,
        namespaces: &[Namespace],
        limit: usize,
        matches: impl Fn(&Envelope) -> bool,
    ) -> Result<(usize, Vec<Envelope>)> {
        self.snapshot_linked_heads(&[], namespaces, limit, matches)
    }

    /// Always include the required keys. Search for related records only when
    /// every key has heads. A tombstone or a conflict still has heads.
    pub(crate) fn snapshot_linked_heads(
        &self,
        required: &[(Namespace, Uuid)],
        namespaces: &[Namespace],
        limit: usize,
        matches: impl Fn(&Envelope) -> bool,
    ) -> Result<(usize, Vec<Envelope>)> {
        ensure!((1..=MAX_ITEMS).contains(&limit), "invalid inspection bound");
        let inner = self
            .inner
            .lock()
            .map_err(|_| anyhow::anyhow!("store mutex unavailable"))?;
        let index = &inner.index;
        if required
            .iter()
            .any(|key| index.heads.get(key).is_none_or(BTreeSet::is_empty))
        {
            return Self::collect_snapshot(
                index,
                limit,
                required.iter().filter_map(|key| index.heads.get(key)),
            );
        }
        let selected = index.heads.iter().filter_map(|(key, heads)| {
            (required.contains(key)
                || (namespaces.contains(&key.0)
                    && heads.iter().any(|revision| {
                        index
                            .records
                            .get(revision)
                            .is_some_and(|(record, _)| matches(record))
                    })))
            .then_some(heads)
        });
        Self::collect_snapshot(index, limit, selected)
    }

    fn collect_snapshot<'a>(
        index: &Index,
        limit: usize,
        selected: impl Iterator<Item = &'a BTreeSet<Uuid>>,
    ) -> Result<(usize, Vec<Envelope>)> {
        let mut result = Vec::new();
        let mut metadata_bytes = 0usize;
        let mut encoded = Vec::new();
        for heads in selected {
            ensure!(
                result
                    .len()
                    .checked_add(heads.len())
                    .is_some_and(|n| n <= limit),
                "inspection exceeds explicit bound"
            );
            for revision in heads {
                let record = &index
                    .records
                    .get(revision)
                    .context("head record unavailable")?
                    .0;
                encoded.clear();
                serde_json::to_writer(&mut encoded, record)?;
                metadata_bytes = metadata_bytes
                    .checked_add(encoded.len())
                    .context("inspection byte overflow")?;
                ensure!(
                    metadata_bytes <= MAX_METADATA,
                    "inspection exceeds metadata byte bound"
                );
                result.push(record.clone());
            }
        }
        Ok((index.unavailable, result))
    }
    /// Check exact revision provenance in the active replacement generation.
    #[cfg(all(target_os = "linux", feature = "installed-resident-output"))]
    pub(crate) fn is_replacement_restored_revision(&self, revision: Uuid) -> Result<bool> {
        let inner = self
            .inner
            .lock()
            .map_err(|_| anyhow::anyhow!("store mutex unavailable"))?;
        let Some((record, hash)) = inner.index.records.get(&revision) else {
            return Ok(false);
        };
        recovery::notebook_backup::target_restore::contains_replacement_record(
            &self.generation(inner.generation),
            inner.generation,
            self.actor_id,
            hash,
            record.actor_id,
        )
    }

    /// Bounded retained revisions, including superseded facts; never a live lookup.
    pub fn snapshot_revisions_matching(
        &self,
        namespaces: &[Namespace],
        limit: usize,
        matches: impl Fn(&Envelope) -> bool,
    ) -> Result<Vec<Envelope>> {
        ensure!((1..=MAX_ITEMS).contains(&limit), "invalid inspection bound");
        let inner = self
            .inner
            .lock()
            .map_err(|_| anyhow::anyhow!("store mutex unavailable"))?;
        let mut result = Vec::new();
        let mut metadata_bytes = 0usize;
        let mut encoded = Vec::new();
        for (record, _) in inner.index.records.values() {
            if !namespaces.contains(&record.namespace) || !matches(record) {
                continue;
            }
            ensure!(
                result.len() < limit,
                "retained inspection exceeds explicit bound"
            );
            encoded.clear();
            serde_json::to_writer(&mut encoded, record)?;
            metadata_bytes = metadata_bytes
                .checked_add(encoded.len())
                .context("retained inspection byte overflow")?;
            ensure!(
                metadata_bytes <= MAX_METADATA,
                "retained inspection exceeds metadata byte bound"
            );
            result.push(record.clone());
        }
        Ok(result)
    }
    pub fn unavailable_commits(&self) -> Result<usize> {
        Ok(self
            .inner
            .lock()
            .map_err(|_| anyhow::anyhow!("store mutex unavailable"))?
            .index
            .unavailable)
    }
    /// Count retained revision references; this is inspection, never garbage collection.
    pub fn media_references(&self, media: &Media) -> Result<usize> {
        media.validate()?;
        let inner = self
            .inner
            .lock()
            .map_err(|_| anyhow::anyhow!("store mutex unavailable"))?;
        Ok(inner
            .index
            .records
            .values()
            .filter(|(e, _)| {
                e.media_descriptors
                    .iter()
                    .any(|m| m.sha256 == media.sha256 && m.bytes == media.bytes)
            })
            .count())
    }
    pub fn set_fault(&self, fault: Fault) -> Result<()> {
        self.inner
            .lock()
            .map_err(|_| anyhow::anyhow!("store mutex unavailable"))?
            .fault = fault;
        Ok(())
    }
    fn trip(inner: &mut Inner, fault: Fault) -> Result<()> {
        if inner.fault == fault {
            inner.fault = Fault::None;
            anyhow::bail!("injected storage interruption");
        }
        Ok(())
    }
    pub fn commit(&self, records: Vec<Envelope>, media: BTreeMap<String, Vec<u8>>) -> Result<Uuid> {
        let (manifest, objects) = Self::ordinary_transaction(records, media)?;
        self.publish(manifest, objects, true)
    }
    /// Existing atomic publication disposition; no new persisted format or grant.
    pub(crate) fn commit_with_disposition(
        &self,
        records: Vec<Envelope>,
        media: BTreeMap<String, Vec<u8>>,
    ) -> Result<(Uuid, bool)> {
        let (manifest, objects) = Self::ordinary_transaction(records, media)?;
        self.publish_with_disposition(manifest, objects, true)
    }
    fn ordinary_transaction(
        records: Vec<Envelope>,
        media: BTreeMap<String, Vec<u8>>,
    ) -> Result<(Manifest, BTreeMap<String, Vec<u8>>)> {
        let mut objects = media;
        let mut refs = Vec::new();
        let mut record_namespaces = BTreeMap::new();
        let mut descriptors = BTreeMap::new();
        for envelope in &records {
            let bytes = envelope.validated_bytes()?;
            let sha256 = digest(&bytes);
            record_namespaces.insert(sha256.clone(), envelope.namespace);
            refs.push(ObjectRef {
                sha256: sha256.clone(),
                bytes: bytes.len() as u64,
            });
            objects.insert(sha256, bytes);
            for item in &envelope.media_descriptors {
                descriptors.insert(item.sha256.clone(), item.clone());
            }
        }
        let manifest = Manifest {
            format: FORMAT,
            transaction_id: Uuid::new_v4(),
            scope: Scope::LocalTransaction,
            records: refs,
            record_namespaces,
            media: descriptors
                .values()
                .map(|m| ObjectRef {
                    sha256: m.sha256.clone(),
                    bytes: m.bytes,
                })
                .collect(),
            media_coverage: descriptors
                .keys()
                .map(|h| Coverage::Included { sha256: h.clone() })
                .collect(),
        };
        Ok((manifest, objects))
    }
    pub fn import(&self, manifest: Manifest, objects: BTreeMap<String, Vec<u8>>) -> Result<Uuid> {
        self.publish(manifest, objects, false)
    }
    fn publish(
        &self,
        manifest: Manifest,
        objects: BTreeMap<String, Vec<u8>>,
        local: bool,
    ) -> Result<Uuid> {
        self.publish_with_disposition(manifest, objects, local)
            .map(|(receipt, _)| receipt)
    }
    fn publish_with_disposition(
        &self,
        manifest: Manifest,
        objects: BTreeMap<String, Vec<u8>>,
        local: bool,
    ) -> Result<(Uuid, bool)> {
        manifest.validate()?;
        let mut inner = self
            .inner
            .lock()
            .map_err(|_| anyhow::anyhow!("store mutex unavailable"))?;
        let (receipt, changed) = self.publish_locked(&mut inner, manifest, objects, local)?;
        drop(inner);
        if changed {
            self.notify_commit();
        }
        Ok((receipt, changed))
    }
    // Callers hold exactly one inner mutex guard. Legacy publish keeps its old
    // admission/order; conditional publication validates its extra evidence first.
    fn publish_locked(
        &self,
        inner: &mut Inner,
        manifest: Manifest,
        objects: BTreeMap<String, Vec<u8>>,
        local: bool,
    ) -> Result<(Uuid, bool)> {
        let root = self.generation(inner.generation);
        ensure!(
            target_generation::base_version(&root)? != compound_generation::VERSION,
            "compound storage requires selected publication"
        );
        Self::validate_namespace_family(&root, &manifest)?;
        for reference in &manifest.records {
            if let Some(bytes) = objects.get(&reference.sha256) {
                if let Ok(envelope) = serde_json::from_slice::<Envelope>(bytes) {
                    if envelope.domain_schema_version == crate::conversation::target::SCHEMA {
                        target_generation::validate_ready(
                            &self.paths,
                            self.actor_id,
                            inner.generation,
                        )?;
                    }
                    if envelope.domain_schema_version == 3 {
                        ensure!(
                            target_generation::base_version(&root)? == notebook_generation::VERSION,
                            "notebook records require adopted generation4"
                        );
                    }
                }
            }
        }
        if target_generation::base_version(&root)? == notebook_generation::VERSION {
            notebook_generation::validate_ready(&self.paths, self.actor_id, inner.generation)?;
            ensure!(
                inner.index.unavailable == 0
                    && sync::mode::ordinary_writes(
                        self,
                        local && target_generation::is_target(&root)?
                    )?
                    && manifest.scope == Scope::LocalTransaction,
                "notebook publication requires complete ordinary local custody"
            );
        }
        if let Some(previous) = inner.index.manifests.get(&manifest.transaction_id) {
            ensure!(previous == &manifest, "transaction identity collision");
            return Ok((manifest.transaction_id, false));
        }
        Self::trip(inner, Fault::BeforeObjects)?;
        for item in manifest.records.iter().chain(&manifest.media) {
            if let Some(bytes) = objects.get(&item.sha256) {
                ensure!(bytes.len() as u64 == item.bytes, "object size mismatch");
                files::object(
                    &root.join("objects").join(&item.sha256),
                    &item.sha256,
                    bytes,
                )?;
            }
        }
        Self::trip(inner, Fault::AfterObjects)?;
        let records = Self::validate_objects(&root, &manifest)?;
        if records
            .iter()
            .any(|(e, _)| e.namespace == Namespace::UnassociatedFeedback)
        {
            ensure!(
                if target_generation::base_version(&root)? == notebook_generation::VERSION {
                    sync::mode::ordinary_local(self)?
                } else {
                    inner.mode_handles == 0 && sync::mode::load(self)?.is_none()
                },
                "feedback publication requires ordinary local mode"
            );
        }
        feedback_generation::admit(
            &root,
            self.actor_id,
            inner.generation,
            &inner.index,
            &records,
            &manifest.scope,
            feedback_generation::Admission::Commit,
        )?;
        Self::can_apply(&inner.index, &records)?;
        notebook_generation::validate_records(&root, &inner.index, &records)?;
        target_generation::validate_records(&inner.index, &records, &manifest.records)?;
        if local {
            for (e, hash) in &records {
                if inner.index.operations.get(&e.operation_id) == Some(hash) {
                    continue;
                }
                let heads = inner
                    .index
                    .heads
                    .get(&(e.namespace, e.record_id))
                    .cloned()
                    .unwrap_or_default();
                if heads != e.parents {
                    return Err(Conflict { heads }.into());
                }
            }
            if records
                .iter()
                .all(|(e, h)| inner.index.operations.get(&e.operation_id) == Some(h))
            {
                if let Some(prior) = inner
                    .index
                    .manifests
                    .values()
                    .find(|m| {
                        m.records.iter().map(|r| &r.sha256).collect::<BTreeSet<_>>()
                            == manifest
                                .records
                                .iter()
                                .map(|r| &r.sha256)
                                .collect::<BTreeSet<_>>()
                            && m.media == manifest.media
                    })
                    .map(|m| m.transaction_id)
                {
                    return Ok((prior, false));
                }
            }
        }
        Self::trip(inner, Fault::BeforeCommit)?;
        files::atomic_json(
            &root
                .join("commits")
                .join(format!("{}.json", manifest.transaction_id)),
            &manifest,
        )?;
        let after_commit = inner.fault == Fault::AfterCommit;
        let transaction_id = manifest.transaction_id;
        Self::apply_index(&mut inner.index, [manifest], records);
        if after_commit {
            Self::trip(inner, Fault::AfterCommit)?;
        }
        Ok((transaction_id, true))
    }
    fn notify_commit(&self) {
        if let Ok(wake) = self.wake.lock() {
            if let Some(wake) = wake.as_ref() {
                let _ = wake.try_send(());
            }
        }
    }
    pub fn set_wake(&self, wake: Option<SyncSender<()>>) {
        if let Ok(mut target) = self.wake.lock() {
            *target = wake;
        }
    }
    pub fn manifests(&self) -> Result<Vec<Manifest>> {
        Ok(self
            .inner
            .lock()
            .map_err(|_| anyhow::anyhow!("store mutex unavailable"))?
            .index
            .manifests
            .values()
            .cloned()
            .collect())
    }
    pub fn read_object(&self, reference: &ObjectRef) -> Result<Vec<u8>> {
        #[cfg(test)]
        {
            let mut inner = self
                .inner
                .lock()
                .map_err(|_| anyhow::anyhow!("store mutex unavailable"))?;
            Self::trip(&mut inner, Fault::ReadObject)?;
        }
        let path = self.committed_object_path(reference)?;
        let bytes = files::read(&path, reference.bytes)?;
        ensure!(
            bytes.len() as u64 == reference.bytes && digest(&bytes) == reference.sha256,
            "object integrity failure"
        );
        Ok(bytes)
    }
    pub fn open_object(&self, reference: &ObjectRef) -> Result<files::Source> {
        files::Source::open(&self.committed_object_path(reference)?, reference)
    }
    fn committed_object_path(&self, reference: &ObjectRef) -> Result<PathBuf> {
        ensure!(
            valid_digest(&reference.sha256) && reference.bytes <= MAX_MEDIA,
            "invalid object reference"
        );
        let inner = self
            .inner
            .lock()
            .map_err(|_| anyhow::anyhow!("store mutex unavailable"))?;
        ensure!(
            inner.index.manifests.values().any(|m| m
                .records
                .iter()
                .chain(&m.media)
                .any(|r| r == reference)),
            "object is not reachable from a committed manifest"
        );
        Ok(self
            .generation(inner.generation)
            .join("objects")
            .join(&reference.sha256))
    }
    /// Stage streaming media; it is invisible until a subsequent commit references it.
    pub fn stage_blob(&self, reference: &ObjectRef, reader: impl std::io::Read) -> Result<()> {
        let inner = self
            .inner
            .lock()
            .map_err(|_| anyhow::anyhow!("store mutex unavailable"))?;
        files::copy_verified(
            &self
                .generation(inner.generation)
                .join("objects")
                .join(&reference.sha256),
            reader,
            reference,
        )
    }
    pub fn import_staged(&self, manifest: Manifest, incoming: &Path) -> Result<Uuid> {
        manifest.validate()?;
        for reference in manifest.records.iter().chain(&manifest.media) {
            if self.open_object(reference).is_ok() {
                continue;
            }
            let path = incoming.join(&reference.sha256);
            files::safe_path(&path)?;
            self.stage_blob(reference, File::open(path)?)?;
        }
        self.import(manifest, BTreeMap::new())
    }
}

pub(crate) use recovery::ordinary_export;
