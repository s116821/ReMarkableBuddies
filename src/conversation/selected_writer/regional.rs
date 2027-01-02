//! Closed selected regional source. No caller-supplied mask can construct this proof.
use super::*;
use target::{RecordRef, SourceTarget, TargetState, Understanding};

#[derive(PartialEq, Eq)]
enum CapturedPage {
    Stock(Uuid),
    Resident(Uuid),
}

#[derive(PartialEq, Eq)]
struct RegionalOrigin {
    target: Box<SourceTarget>,
    reference: RecordRef,
    state: IntentRecordRef,
    document: Uuid,
    page: Option<CapturedPage>,
}

pub(crate) struct RegionalImage {
    origin: RegionalOrigin,
    png: Vec<u8>,
    derived: Media,
    installed_region: Option<target::InstalledRegion>,
}
impl RegionalImage {
    pub(crate) fn target(&self) -> &SourceTarget {
        &self.origin.target
    }

    pub(crate) fn reference(&self) -> &RecordRef {
        &self.origin.reference
    }

    pub(crate) fn document(&self) -> Uuid {
        self.origin.document
    }

    pub(crate) fn png(&self) -> &[u8] {
        &self.png
    }

    pub(crate) fn derived(&self) -> &Media {
        &self.derived
    }

    pub(crate) fn installed_region(&self) -> Option<&target::InstalledRegion> {
        self.installed_region.as_ref()
    }

    pub(crate) fn admit(&self, region: target::RegionSource) -> Result<SelectedWriterSource> {
        region.validate()?;
        ensure!(
            &region.target == self.reference()
                && region.original == self.target().source.original
                && &region.derived == self.derived()
                && region.dimensions == self.target().source.dimensions
                && region.installed_region.as_ref() == self.installed_region()
                && region.about == self.target().candidate.about()?,
            "regional admitted source differs"
        );
        Ok(SelectedWriterSource::GenerateRegion {
            regional: SelectedRegionalSource {
                region: Box::new(region),
                fresh_user: None,
            },
        })
    }
    pub(crate) fn admit_fresh(
        &self,
        source: SelectedWriterSource,
        user: IntentRecordRef,
    ) -> Result<SelectedWriterSource> {
        let SelectedWriterSource::GenerateRegion { mut regional } = source else {
            bail!("fresh source variant")
        };
        ensure!(
            &regional.region.target == self.reference()
                && regional.region.turn == user.record_id
                && user.record_id == self.target().introduced_by,
            "fresh region user differs"
        );
        regional.fresh_user = Some(user);
        Ok(SelectedWriterSource::GenerateRegion { regional })
    }
}
impl SelectedAdmission {
    pub(crate) fn selected_writer_region_locked(
        &self,
        store: &Store,
        accepted: &SelectionToken,
        root_ref: &IntentRecordRef,
        (reference, for_export): (&RecordRef, bool),
        reads: &mut SelectedReadBudget,
        progress: &mut dyn FnMut() -> Result<()>,
    ) -> Result<RegionalImage> {
        let (origin, original) = self.selected_writer_region_source_locked(
            store, accepted, root_ref, reference, reads, progress,
        )?;
        let geometry = origin
            .target
            .candidate
            .geometry
            .as_ref()
            .context("regional geometry absent")?;
        let dimensions = origin.target.source.dimensions;
        #[cfg(all(target_os = "linux", feature = "installed-resident-output"))]
        let captured = {
            // A native draft keeps its existing target identity. Only an
            // explicit Save needs a physical footprint for note association.
            let page = match &origin.page {
                Some(CapturedPage::Stock(page)) if for_export || geometry.components.len() == 1 => {
                    Some(*page)
                }
                Some(CapturedPage::Resident(page)) if for_export => Some(*page),
                None if for_export => bail!("regional export needs an installed capture"),
                _ => None,
            };
            page.map(|page| {
                target::InstalledRegionCapture::from_png(
                    origin.document,
                    page,
                    dimensions,
                    &original,
                    geometry.clone(),
                    progress,
                )
            })
            .transpose()?
        };
        #[cfg(not(all(target_os = "linux", feature = "installed-resident-output")))]
        let captured: Option<target::InstalledRegionCapture> = {
            ensure!(!for_export, "stock regional export is unavailable");
            None
        };
        let (png, installed_region) = match captured {
            Some(capture) => (capture.masked, Some(capture.region)),
            None => (geometry.mask_png(&original, dimensions, progress)?, None),
        };
        let derived = Media {
            sha256: digest(&png),
            bytes: png.len() as u64,
            media_type: "image/png".into(),
        };
        Ok(RegionalImage {
            origin,
            png,
            derived,
            installed_region,
        })
    }

    pub(crate) fn check_selected_writer_region_locked(
        &self,
        store: &Store,
        accepted: &SelectionToken,
        root_ref: &IntentRecordRef,
        image: &RegionalImage,
        reads: &mut SelectedReadBudget,
        progress: &mut dyn FnMut() -> Result<()>,
    ) -> Result<()> {
        // The normal snapshot and media readers still verify accepted objects,
        // including the derived object once it belongs to the selected closure.
        // Exact origin equality permits reusing the private deterministic mask.
        let (origin, _) = self.selected_writer_region_source_locked(
            store,
            accepted,
            root_ref,
            image.reference(),
            reads,
            progress,
        )?;
        ensure!(
            origin == image.origin,
            "regional Writer target/source changed"
        );
        Ok(())
    }

    fn selected_writer_region_source_locked(
        &self,
        store: &Store,
        accepted: &SelectionToken,
        root_ref: &IntentRecordRef,
        reference: &RecordRef,
        reads: &mut SelectedReadBudget,
        progress: &mut dyn FnMut() -> Result<()>,
    ) -> Result<(RegionalOrigin, Vec<u8>)> {
        ensure!(
            std::ptr::eq(store, self.writer_store().as_ref())
                && store.source_target_generation()?.is_some()
                && !store.ordinary_reader_family()?,
            "regional Writer requires selected target family"
        );
        let mut snapshot = self.writer_snapshot(store, Some(reads))?;
        ensure!(snapshot.token == *accepted, "regional selection changed");
        let p = SelectedDomainProjection::from_snapshot(&snapshot)?;
        let root = root(&p, root_ref)?;
        let pin = |r: &RecordRef| IntentRecordRef {
            namespace: r.namespace,
            record_id: r.record,
            revision_id: r.revision,
            object: r.object.clone(),
        };
        let Record::SourceTarget(target) = current(&p, &pin(reference))? else {
            bail!("regional target variant")
        };
        ensure!(
            target.conversation == root.id
                && matches!(target.candidate.understanding, Understanding::Interpreted),
            "regional target unavailable"
        );
        let state = p.current_reference(Namespace::Conversation, TargetState::id(root.id))?;
        let Record::TargetState(value) = current(&p, &state)? else {
            bail!("regional state variant")
        };
        // State pins the introducing use, whose presentation hash can advance
        // independently after a Generated answer. Intent still comes from this
        // exact immutable member of the selected closure, not its later head.
        let Record::TargetUse(used) = p.exact_reference(&pin(&value.use_reference))? else {
            bail!("regional use variant")
        };
        ensure!(
            used.target.as_ref() == Some(reference),
            "regional target is no longer current"
        );
        let source = current(&p, &pin(&target.source.record))?.clone();
        let (descriptor, conversation) =
            target_source::descriptor(target.source.record.clone(), &source)?;
        ensure!(
            descriptor == target.source && conversation == root.id,
            "regional source correspondence"
        );
        let Some((_, Some(Record::Turn(user)))) = p.head(Namespace::Conversation, descriptor.turn)
        else {
            bail!("regional source user absent")
        };
        ensure!(
            user.role == Role::User
                && user.conversation == root.id
                && user.sources.contains(&descriptor.record.record),
            "regional source user differs"
        );
        let document = match p.document_ownership()?.get(&root.id) {
            Some(DocumentOwnership::Document(document)) => *document,
            _ => bail!("regional document unbound"),
        };
        let source_document = descriptor
            .validate_record(&source, root.id)?
            .unwrap_or_else(|| {
                Uuid::new_v5(
                    &root.id,
                    format!("historical-unbound:{}", descriptor.record.record).as_bytes(),
                )
            });
        ensure!(
            document == source_document,
            "regional historical document differs"
        );
        let page = match &source {
            Record::Source(image) if image.purpose == "writer-saved-source" => {
                stock_capture_page(&p, user, image)?;
                Some(CapturedPage::Stock(image.observation.page))
            }
            Record::ResidentCapture(capture) => {
                ensure!(
                    capture.turn == user.id && capture.before.document == document,
                    "regional capture differs from the source turn"
                );
                Some(CapturedPage::Resident(capture.before.page))
            }
            _ => None,
        };
        let target = target.clone();
        drop(p);
        let mut load = |media: &crate::storage::Media| {
            progress()?;
            super::super::notebook::selected::read_selected_media(
                &mut snapshot,
                &crate::storage::ObjectRef {
                    sha256: media.sha256.clone(),
                    bytes: media.bytes,
                },
                reads,
            )
        };
        let original = match source {
            Record::ResidentCapture(c) => {
                Ledger::resident_images_from_evidence(*c, &mut load)?.original_png
            }
            Record::Capture(c) => {
                Ledger::sdk_images_from_evidence(*c, &mut load)?
                    .native_parent
                    .bytes
            }
            Record::DevelopmentCapture(c) => {
                Ledger::development_images_from_evidence(*c, &mut load)?.original_png
            }
            Record::LegacyCapture(c) => {
                let v = Ledger::legacy_images_from_evidence(c, &mut load)?;
                v.parent.unwrap_or_else(|| v.images[0].clone())
            }
            Record::Source(_) => load(&descriptor.original)?,
            _ => bail!("regional source variant"),
        };
        Ledger::validate_image_bytes(
            &descriptor.original,
            &original,
            descriptor.dimensions[0],
            descriptor.dimensions[1],
        )?;
        Ok((
            RegionalOrigin {
                target,
                reference: reference.clone(),
                state,
                document,
                page,
            },
            original,
        ))
    }

    pub(crate) fn prepare_regional_writer_locked(
        &self,
        store: &Store,
        accepted: &SelectionToken,
        req: &SelectedWriterPrepare,
        artifact: (&[u8], u64),
        reads: &mut SelectedReadBudget,
        progress: &mut dyn FnMut() -> Result<()>,
    ) -> Result<SelectedWriterPreparation> {
        let (masked, ms) = artifact;
        let SelectedWriterSource::GenerateRegion { regional } = &req.source else {
            bail!("regional preparation variant")
        };
        let regional = &regional.region;
        ensure!(
            regional.derived.sha256 == digest(masked)
                && regional.derived.bytes == masked.len() as u64,
            "regional mask differs"
        );
        ensure!(
            store
                .selected_receipt_with_budget(self.scope(), req.operation, reads)?
                .is_none(),
            "regional preparation already historical"
        );
        let fingerprint = Ledger::fingerprint(&(
            "selected-writer-prepare-v1",
            IntentSelectionEvidence::from_token(accepted),
            req,
        ))?;
        self.prepare_writer_current(
            store,
            accepted,
            req,
            (&fingerprint, ms),
            WriterPublication {
                reads: Some(reads),
                objects: BTreeMap::from([(regional.derived.sha256.clone(), masked.to_vec())]),
                check: Some(progress),
            },
        )
    }
}
