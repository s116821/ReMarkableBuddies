//! Explicit ordinary same-actor notebook archives. Legacy backup formats stay unchanged.
use super::*;

#[path = "notebook_backup/command.rs"]
pub(crate) mod command;
#[path = "notebook_backup/conditional_restore.rs"]
mod conditional_restore;

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct NotebookBackup {
    format: u32,
    origin_actor: Uuid,
    origin_generation: Uuid,
    notebook_feature: u32,
    feedback_feature: bool,
    selected_feature: bool,
    pub(super) manifests: Vec<Manifest>,
    pub(super) objects: Vec<ObjectRef>,
    complete_media: bool,
    pub(super) config_snapshot: Option<crate::config::Config>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "present_target_feature"
    )]
    target_feature: Option<target_generation::ArchiveOrigin>,
    /// Original authors of actor-bound records inherited by a replacement tablet.
    /// The hash names the exact immutable record, including its original author.
    #[serde(
        default,
        skip_serializing_if = "BTreeMap::is_empty",
        deserialize_with = "present_retained_authors"
    )]
    retained_authors: BTreeMap<String, Uuid>,
}

fn present_retained_authors<'de, D: serde::Deserializer<'de>>(
    input: D,
) -> std::result::Result<BTreeMap<String, Uuid>, D::Error> {
    let authors = BTreeMap::deserialize(input)?;
    if authors.is_empty() {
        return Err(serde::de::Error::custom(
            "empty historical notebook authors",
        ));
    }
    Ok(authors)
}

pub(super) fn actor_bound(record: &Envelope) -> bool {
    matches!(
        record.domain_schema_version,
        3 | crate::conversation::target::SCHEMA
    ) || record.namespace == Namespace::UnassociatedFeedback
}

fn validate_retained_authors(authors: &BTreeMap<String, Uuid>, owner: Uuid) -> Result<()> {
    ensure!(
        authors.len() <= MAX_ITEMS
            && authors
                .iter()
                .all(|(hash, actor)| valid_digest(hash) && !actor.is_nil() && *actor != owner),
        "invalid historical notebook authors"
    );
    Ok(())
}
fn present_target_feature<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> std::result::Result<Option<target_generation::ArchiveOrigin>, D::Error> {
    // An explicit null must not expand legacy format4's deny-unknown admission.
    Ok(Some(target_generation::ArchiveOrigin::deserialize(
        deserializer,
    )?))
}
/// Only a validated closed format6 header can construct this detached context.
/// No neighboring marker/capabilities file supplies domain4 authority.
pub(in crate::storage) struct TargetArchiveContext<'a> {
    archive: &'a NotebookBackup,
    root: &'a Path,
}
impl TargetArchiveContext<'_> {
    pub(in crate::storage) fn validate_record(
        &self,
        root: &Path,
        envelope: &Envelope,
        hash: &str,
    ) -> Result<()> {
        ensure!(
            root == self.root && envelope.actor_id == self.archive.author(hash),
            "target archive record origin differs"
        );
        Ok(())
    }
}
impl NotebookBackup {
    fn author(&self, hash: &str) -> Uuid {
        self.retained_authors
            .get(hash)
            .copied()
            .unwrap_or(self.origin_actor)
    }

    fn build(
        paths: &StorePaths,
        root: &Path,
        actor: Uuid,
        generation: Uuid,
        manifests: Vec<Manifest>,
        mut budget: Option<&mut selection::SelectedReadBudget>,
    ) -> Result<Self> {
        let mut archive =
            Self::data_only(root, actor, generation, manifests, budget.as_deref_mut())?;
        let snapshot = paths.data.join("config.snapshot.json");
        let config_snapshot = if budget.is_some() {
            match command::regular_if_present(&snapshot)? {
                true => Some(serde_json::from_slice::<crate::config::Config>(
                    &files::read_with_budget(&snapshot, MAX_RECORD as u64, budget)?,
                )?),
                false => None,
            }
        } else if snapshot.exists() {
            Some(files::json(&snapshot, MAX_RECORD as u64)?)
        } else {
            None
        };
        if let Some(config) = &config_snapshot {
            config.validate()?;
        }
        archive.config_snapshot = config_snapshot;
        Ok(archive)
    }

    pub(super) fn data_only(
        root: &Path,
        actor: Uuid,
        generation: Uuid,
        manifests: Vec<Manifest>,
        budget: Option<&mut selection::SelectedReadBudget>,
    ) -> Result<Self> {
        let mut inventory = BTreeMap::new();
        for manifest in &manifests {
            ensure!(
                matches!(manifest.scope, Scope::LocalTransaction),
                "selected notebook backup unsupported"
            );
            for item in manifest.records.iter().chain(&manifest.media) {
                if let Some(prior) = inventory.insert(item.sha256.clone(), item.clone()) {
                    ensure!(prior == *item, "notebook object collision");
                }
            }
        }
        ensure!(
            manifests
                .iter()
                .flat_map(|m| &m.media_coverage)
                .all(|coverage| inventory.contains_key(coverage.hash())),
            "incomplete notebook backup"
        );
        if let Some(reads) = budget {
            // Fixed readiness/origin reads retain the command's original allowance.
            reads.charge(0, 16, 16 * MAX_RECORD as u64, 0)?;
        }
        let target_feature = target_generation::archive_origin(root, actor, generation)?;
        Ok(Self {
            format: if target_feature.is_some() { 6 } else { 4 },
            origin_actor: actor,
            origin_generation: generation,
            notebook_feature: 1,
            feedback_feature: root.join(feedback_generation::MARKER).exists(),
            selected_feature: root.join("selection-feature.json").exists(),
            manifests,
            objects: inventory.into_values().collect(),
            complete_media: true,
            config_snapshot: None,
            target_feature,
            retained_authors: target_restore::retained_authors(root)?,
        })
    }

    pub(super) fn encode(&self) -> Result<Vec<u8>> {
        let bytes = serde_json::to_vec(self)?;
        ensure!(
            bytes.len() <= MAX_METADATA
                && self.objects.len() <= MAX_ITEMS
                && self.manifests.len() <= MAX_ITEMS,
            "notebook backup bound"
        );
        Ok(bytes)
    }

    fn read(source: &Path) -> Result<Self> {
        files::safe_path(source)?;
        let value: Self = files::json(&source.join("backup.json"), MAX_METADATA as u64)?;
        value.admit_format()
    }

    fn admit_format(self) -> Result<Self> {
        self.validate_format()?;
        Ok(self)
    }
    fn validate_format(&self) -> Result<()> {
        ensure!(
            self.notebook_feature == 1
                && !self.origin_actor.is_nil()
                && !self.origin_generation.is_nil(),
            "unsupported notebook backup"
        );
        validate_retained_authors(&self.retained_authors, self.origin_actor)?;
        match (self.format, &self.target_feature) {
            (4, None) if self.retained_authors.is_empty() => Ok(()),
            (6, Some(origin)) => origin.validate(self.origin_actor, self.origin_generation),
            _ => anyhow::bail!("unsupported notebook backup"),
        }
    }

    pub(super) fn replacement_origin(&self) -> Result<(Uuid, Uuid)> {
        self.validate_format()?;
        ensure!(
            self.format == target_generation::VERSION
                && self.config_snapshot.is_none()
                && self.complete_media,
            "replacement requires a complete data-only notebook backup"
        );
        Ok((self.origin_actor, self.origin_generation))
    }
    fn target_context<'a>(&'a self, root: &'a Path) -> Result<Option<TargetArchiveContext<'a>>> {
        self.validate_format()?;
        Ok(self.target_feature.as_ref().map(|_| TargetArchiveContext {
            archive: self,
            root,
        }))
    }
    pub(super) fn inspect(&self, source: &Path) -> Result<BackupInspection> {
        self.inspect_with_budget(source, None)
    }
    fn inspect_with_budget(
        &self,
        source: &Path,
        mut budget: Option<&mut selection::SelectedReadBudget>,
    ) -> Result<BackupInspection> {
        let target_context = self.target_context(source)?;
        if let Some(config) = &self.config_snapshot {
            config.validate_values()?;
        }
        ensure!(
            self.manifests.len() <= MAX_ITEMS && self.objects.len() <= MAX_ITEMS,
            "notebook backup inventory bound"
        );
        let mut inventory = BTreeMap::new();
        for item in &self.objects {
            ensure!(
                valid_digest(&item.sha256) && item.bytes <= MAX_MEDIA,
                "invalid notebook backup object"
            );
            ensure!(
                inventory
                    .insert(item.sha256.clone(), item.clone())
                    .is_none(),
                "duplicate notebook backup object"
            );
            files::Source::open_with_budget(
                &source.join("objects").join(&item.sha256),
                item,
                budget.as_deref_mut(),
                true,
            )?;
        }
        let mut required = BTreeSet::new();
        let mut manifests = BTreeSet::new();
        let mut records = BTreeMap::new();
        let mut bytes = 0u64;
        let mut record_hashes = BTreeSet::new();
        let mut historical = BTreeSet::new();
        for manifest in &self.manifests {
            ensure!(
                matches!(manifest.scope, Scope::LocalTransaction),
                "selected notebook backup unsupported"
            );
            ensure!(
                manifests.insert(manifest.transaction_id),
                "duplicate notebook manifest"
            );
            for item in manifest.records.iter().chain(&manifest.media) {
                ensure!(
                    inventory.get(&item.sha256) == Some(item),
                    "notebook inventory mismatch"
                );
                required.insert(item.sha256.clone());
            }
            for item in &manifest.records {
                if record_hashes.insert(item.sha256.clone()) {
                    bytes = bytes
                        .checked_add(item.bytes)
                        .context("notebook metadata overflow")?;
                    ensure!(bytes <= MAX_METADATA as u64, "notebook metadata bound");
                }
            }
            // Authority is the closed validated archive header, never a planted
            // neighboring owner file. Legacy format4 keeps its existing policy.
            for (record, hash) in Store::validate_objects_archive(
                source,
                manifest,
                budget.as_deref_mut(),
                Some(self.origin_actor),
                target_context.as_ref(),
            )? {
                if record.namespace == Namespace::UnassociatedFeedback {
                    ensure!(
                        self.feedback_feature,
                        "feedback feature absent from notebook archive"
                    );
                    crate::unassociated_feedback::validate_envelope(&record, self.author(&hash))?;
                }
                if let Some(actor) = self.retained_authors.get(&hash) {
                    ensure!(
                        actor_bound(&record) && record.actor_id == *actor,
                        "historical author differs from record"
                    );
                    historical.insert(hash.clone());
                }
                if let Some((_, previous)) =
                    records.insert(record.revision_id, (record, hash.clone()))
                {
                    ensure!(previous == hash, "notebook revision collision");
                }
            }
        }
        ensure!(
            historical.len() == self.retained_authors.len(),
            "unreachable historical notebook record"
        );
        ensure!(
            required.len() == inventory.len(),
            "unreachable notebook backup inventory"
        );
        let records = records.into_values().collect::<Vec<_>>();
        Store::can_apply(&Index::default(), &records)?;
        target_generation::validate_records(&Index::default(), &records, &self.objects)?;
        notebook_generation::validate_records_with_budget(
            source,
            &Index::default(),
            &records,
            budget,
        )?;
        let complete = self
            .manifests
            .iter()
            .flat_map(|m| &m.media_coverage)
            .all(|coverage| inventory.contains_key(coverage.hash()));
        ensure!(
            self.complete_media && complete,
            "incomplete notebook backup"
        );
        Ok(BackupInspection {
            format: self.format,
            manifests: self.manifests.len(),
            objects: self.objects.len(),
            selected_scopes: 0,
            selection_receipts: 0,
            complete_media: true,
            configuration_included: self.config_snapshot.is_some(),
        })
    }
}
impl Store {
    /// Validate the entire ordinary format4 archive, without granting runtime authority.
    pub fn inspect_notebook_backup(source: &Path) -> Result<BackupInspection> {
        NotebookBackup::read(source)?.inspect(source)
    }
    /// Preserve all reachable original record/media objects and manifest lineage.
    /// Retains a validated optional configuration snapshot; credentials are excluded.
    pub fn export_notebook_backup(&self, destination: &Path) -> Result<BackupInspection> {
        files::safe_path(destination)?;
        for owned in [&self.paths.data, &self.paths.cache, &self.paths.credentials] {
            ensure!(
                !destination.starts_with(owned) && !owned.starts_with(destination),
                "notebook backup overlaps owned roots"
            );
        }
        ensure!(
            !destination.exists(),
            "notebook backup requires new destination"
        );
        let inner = self
            .inner
            .lock()
            .map_err(|_| anyhow::anyhow!("store mutex unavailable"))?;
        self.notebook_archive_custody(&inner)?;
        let root = self.generation(inner.generation);
        for manifest in inner.index.manifests.values() {
            Self::validate_objects(&root, manifest)?;
        }
        let backup = NotebookBackup::build(
            &self.paths,
            &root,
            self.actor_id,
            inner.generation,
            inner.index.manifests.values().cloned().collect(),
            None,
        )?;
        let bytes = backup.encode()?;
        // All policy checks precede destination staging.
        files::directory(&destination.join("objects"))?;
        for item in &backup.objects {
            files::copy_verified(
                &destination.join("objects").join(&item.sha256),
                File::open(root.join("objects").join(&item.sha256))?,
                item,
            )?;
        }
        let report = backup.inspect(destination)?;
        files::atomic(&destination.join("backup.json"), &bytes)?;
        Ok(report)
    }
    fn notebook_archive_custody(&self, inner: &Inner) -> Result<()> {
        notebook_generation::validate_ready(&self.paths, self.actor_id, inner.generation)?;
        ensure!(
            inner.index.unavailable == 0
                && inner.mode_handles == 0
                && inner.legacy_sync_handles == 0
                && inner.local_domain_handles == 0
                && inner.legacy_publisher_handles == 0
                && !self.writer_active.load(std::sync::atomic::Ordering::SeqCst)
                && !self.export_active.load(std::sync::atomic::Ordering::SeqCst),
            "notebook archive requires complete idle custody"
        );
        ensure!(
            sync::mode::ordinary_local(self)?,
            "notebook archive requires local mode"
        );
        require_unselected(&self.generation(inner.generation))
    }
    /// Additive same-actor restore; no selected/group/cross-actor activation.
    /// A lost activation/capabilities acknowledgment requires explicit inspection
    /// and preparation; it must never be treated as a fresh execution grant.
    pub fn restore_notebook_backup(&self, source: &Path) -> Result<()> {
        for owned in [&self.paths.data, &self.paths.cache, &self.paths.credentials] {
            ensure!(
                !source.starts_with(owned) && !owned.starts_with(source),
                "notebook restore overlaps owned roots"
            );
        }
        let backup = NotebookBackup::read(source)?;
        backup.inspect(source)?;
        ensure!(
            backup.origin_actor == self.actor_id,
            "cross-actor notebook restore unsupported"
        );
        let mut inner = self
            .inner
            .lock()
            .map_err(|_| anyhow::anyhow!("store mutex unavailable"))?;
        self.notebook_archive_custody(&inner)?;
        target_restore::refuse_pending(&self.paths)?;
        if backup.target_feature.is_some()
            || target_generation::is_target(&self.generation(inner.generation))?
        {
            let (backup, hash) = conditional_restore::read_archive(source)?;
            let expected = self
                .notebook_restore_plan(&inner, source, &backup, hash, Uuid::new_v4(), false)?
                .conditions;
            return self.restore_target_locked(&mut inner, source, backup, &expected, &mut false);
        }
        self.restore_notebook_locked(
            &mut inner,
            source,
            backup,
            Uuid::new_v4(),
            false,
            &mut false,
        )
    }
    fn restore_notebook_locked(
        &self,
        inner: &mut Inner,
        source: &Path,
        backup: NotebookBackup,
        next: Uuid,
        exclusive: bool,
        attempted: &mut bool,
    ) -> Result<()> {
        let root = self.generation(inner.generation);
        // This is the legacy family4 activation writer. Target-family inputs
        // require their separate plan-bound staging owner even with no records.
        ensure!(
            backup.target_feature.is_none() && !target_generation::is_target(&root)?,
            "target restore requires plan-bound target activation"
        );
        let feedback = root.join(feedback_generation::MARKER).exists() || backup.feedback_feature;
        let selected_feature =
            root.join("selection-feature.json").exists() || backup.selected_feature;
        if exclusive {
            files::safe_path(&self.generation(next))?;
            fs::create_dir(self.generation(next))?;
        }
        notebook_generation::create(
            &self.paths.data,
            self.actor_id,
            next,
            feedback,
            selected_feature,
        )?;
        let next_root = self.generation(next);
        if let Some(config) = &backup.config_snapshot {
            files::atomic_json(&next_root.join("restored-config.json"), config)?;
        }
        for (origin, manifests) in [
            (
                &root,
                inner.index.manifests.values().cloned().collect::<Vec<_>>(),
            ),
            (&source.to_owned(), backup.manifests),
        ] {
            for manifest in manifests {
                for item in manifest.records.iter().chain(&manifest.media) {
                    files::copy_verified(
                        &next_root.join("objects").join(&item.sha256),
                        File::open(origin.join("objects").join(&item.sha256))?,
                        item,
                    )?;
                }
                let path = next_root
                    .join("commits")
                    .join(format!("{}.json", manifest.transaction_id));
                if path.exists() {
                    ensure!(
                        files::json::<Manifest>(&path, MAX_METADATA as u64)? == manifest,
                        "notebook restored transaction collision"
                    );
                } else {
                    files::atomic_json(&path, &manifest)?;
                }
            }
        }
        let rebuilt = self.recover(next)?;
        ensure!(
            rebuilt.unavailable == 0,
            "notebook restore unresolved lineage"
        );
        Self::trip(inner, Fault::BeforeActivation)?;
        *attempted = true;
        files::atomic_json(&self.paths.data.join("CURRENT"), &next)?;
        inner.generation = next;
        inner.index = rebuilt;
        notebook_generation::publish_capabilities(self, next)?;
        Self::trip(inner, Fault::AfterActivation)?;
        Ok(())
    }
}

pub(super) fn require_unselected(root: &Path) -> Result<()> {
    selection::refuse_selected_maintenance(root)?;
    let retained = root.join("selection-history");
    files::safe_path(&retained)?;
    ensure!(
        !retained.exists() || fs::read_dir(&retained)?.next().is_none(),
        "retained selected notebook archive unsupported"
    );
    Ok(())
}

#[cfg(test)]
#[path = "notebook_backup/target_archive_tests.rs"]
mod target_archive_tests;

#[cfg(test)]
#[path = "notebook_backup/target_restore_tests.rs"]
mod target_restore_tests;

#[path = "notebook_backup/target_restore.rs"]
pub(in crate::storage) mod target_restore;
