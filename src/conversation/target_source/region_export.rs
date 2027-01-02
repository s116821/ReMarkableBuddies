//! Resolve one existing ordinary export for an exact installed footprint.
use super::{Ledger, Namespace, Record, RegionSource, TargetUse, Uuid};
use crate::conversation::{
    target::{Action, InstalledRegion},
    Outcome,
};
use anyhow::{ensure, Context, Result};
use std::collections::BTreeSet;

impl RegionSource {
    pub(crate) fn export_target_use(&self) -> TargetUse {
        TargetUse {
            id: TargetUse::id(self.turn),
            conversation: self.conversation,
            turn: self.turn,
            action: Action::Inherit,
            target: Some(self.target.clone()),
            about: None,
            inline_body_sha256: None,
        }
    }
}

impl crate::conversation::target::TargetView {
    pub(crate) fn reviewed_region_footprint(
        self,
        source: &RegionSource,
        original: &[u8],
        progress: &mut dyn FnMut() -> Result<()>,
    ) -> Result<InstalledRegion> {
        let (document, page) = self
            .regional_original_page(source)
            .context("reviewed region lacks a physical source page")?;
        let geometry = self
            .target
            .candidate
            .geometry
            .context("reviewed region lacks an outline")?;
        let captured = crate::conversation::target::InstalledRegionCapture::from_png(
            document,
            page,
            source.dimensions,
            original,
            geometry,
            progress,
        )?;
        ensure!(
            captured.region.mask_sha256 == source.derived.sha256,
            "reviewed region mask changed"
        );
        Ok(captured.region)
    }
}

impl Ledger {
    pub(crate) fn installed_region_association(
        &self,
        current: &InstalledRegion,
    ) -> Result<Option<InstalledRegion>> {
        let stable = format!(
            "normalized-document:{}:installed-region:{}:",
            current.document, current.page,
        );
        let legacy = format!("normalized-document:{}:target:", current.document);
        let (unavailable, heads) = self.store.snapshot_heads_matching_with_status(
            &[Namespace::ExportAssociation],
            256,
            |entry| {
                entry.payload["record"]["source_scope"]
                    .as_str()
                    .is_some_and(|scope| scope.starts_with(&stable) || scope.starts_with(&legacy))
            },
        )?;
        ensure!(unavailable == 0, "regional export history unavailable");
        let mut installed = BTreeSet::new();
        let mut historical = BTreeSet::new();
        let mut records = BTreeSet::new();
        for head in heads {
            ensure!(
                records.insert(head.record_id),
                "conflicted regional export history"
            );
            let Record::Export(export) = Self::decode(&head)? else {
                anyhow::bail!("unexpected regional export record");
            };
            if matches!(export.outcome, Outcome::Canceled | Outcome::Failed)
                && export.native_note.is_none()
                && export.attempt.is_some_and(|attempt| attempt.no_send)
            {
                continue;
            }
            if let Some(id) = export.source_scope.strip_prefix(&stable) {
                let id = Uuid::parse_str(id)?;
                let correlation = export
                    .capacities
                    .map_or(export.id, |attempt| attempt.correlation);
                // A deliberately separate save does not own the normal correlation.
                if correlation == InstalledRegion::correlation(id) {
                    installed.insert((export.conversation, id));
                }
            } else if let Some(id) = export.source_scope.strip_prefix(&legacy) {
                historical.insert((export.conversation, Uuid::parse_str(id)?));
            }
        }

        if installed.is_empty() && historical.is_empty() {
            return Ok(None);
        }
        let (unavailable, heads) =
            self.store
                .snapshot_heads_matching_with_status(&[Namespace::Source], 512, |entry| {
                    let record = &entry.payload["record"];
                    let uuid = |field: &serde_json::Value| {
                        field.as_str().and_then(|value| Uuid::parse_str(value).ok())
                    };
                    uuid(&record["conversation"]).is_some_and(|conversation| {
                        uuid(&record["installed_region"]["id"])
                            .is_some_and(|id| installed.contains(&(conversation, id)))
                            || uuid(&record["target"]["record"])
                                .is_some_and(|id| historical.contains(&(conversation, id)))
                    })
                })?;
        ensure!(unavailable == 0, "regional export provenance unavailable");
        let mut installed_proven = BTreeSet::new();
        let mut historical_proven = BTreeSet::new();
        let mut matched: Option<(Uuid, InstalledRegion)> = None;
        records.clear();
        for head in heads {
            ensure!(
                records.insert(head.record_id),
                "conflicted regional export source"
            );
            let Record::RegionSource(source) = Self::decode(&head)? else {
                anyhow::bail!("unexpected region provenance record");
            };
            source.validate()?;
            if let Some(prior) = &source.installed_region {
                let key = (source.conversation, prior.id);
                if installed.contains(&key) {
                    if current.same_footprint(prior) {
                        // Content is versioned by the draft. The backend note
                        // still belongs to the exact same captured footprint.
                        ensure!(
                            matched.as_ref().is_none_or(|(owner, same)| {
                                *owner == source.conversation && same.id == prior.id
                            }),
                            "multiple ordinary notes occupy the exact footprint"
                        );
                        if matched.is_none() {
                            matched = Some((source.conversation, prior.clone()));
                        }
                    } else {
                        ensure!(
                            prior.dimensions == current.dimensions
                                && !current.geometry.overlaps(&prior.geometry)?,
                            "a different installed region may overlap this selection"
                        );
                    }
                    installed_proven.insert(key);
                }
            }
            let key = (source.conversation, source.target.record);
            if historical.contains(&key) {
                ensure!(
                    !self.historical_region_may_overlap(&source, current)?,
                    "a historical export may overlap this selection"
                );
                historical_proven.insert(key);
            }
        }
        ensure!(
            installed == installed_proven && historical == historical_proven,
            "regional export provenance unavailable"
        );
        Ok(matched.map(|(_, region)| region))
    }

    fn original_export_target(
        &self,
        source: &RegionSource,
    ) -> Result<crate::conversation::target::TargetView> {
        self.target_views(&[source.export_target_use()])?
            .pop()
            .context("historical export target absent")
    }

    pub(crate) fn reviewed_region_footprint(
        &self,
        source: &RegionSource,
    ) -> Result<InstalledRegion> {
        if let Some(region) = &source.installed_region {
            return Ok(region.clone());
        }
        let view = self.original_export_target(source)?;
        let original = self.store.read_object(&crate::storage::ObjectRef {
            sha256: source.original.sha256.clone(),
            bytes: source.original.bytes,
        })?;
        view.reviewed_region_footprint(source, &original, &mut || Ok(()))
    }

    fn historical_region_may_overlap(
        &self,
        prior: &RegionSource,
        current: &InstalledRegion,
    ) -> Result<bool> {
        let view = self.original_export_target(prior)?;
        let Some((document, page)) = view.regional_original_page(prior) else {
            return Ok(true);
        };
        ensure!(
            document == current.document,
            "historical export source document differs"
        );
        if page != current.page {
            return Ok(false);
        }
        let geometry = view
            .target
            .candidate
            .geometry
            .context("historical export geometry absent")?;
        Ok(prior.dimensions != current.dimensions || current.geometry.overlaps(&geometry)?)
    }
}
