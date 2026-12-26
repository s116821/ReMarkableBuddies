//! Persisted historical subjects. No record grants model, native or export authority.
#[path = "target_geometry.rs"]
pub mod geometry;
pub use crate::storage::captured::RecordRef;
use crate::storage::{valid_digest, Media, Namespace, Uuid, MAX_RECORD};
use anyhow::{ensure, Result};
use serde::{Deserialize, Serialize};
pub const SCHEMA: u32 = 4;
const ABOUT_MARKDOWN_ESCAPES: &str = "\\`*_[]<>";

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "kebab-case")]
pub enum CaptureKind {
    ImageUse,
    Resident,
    Sdk,
    Legacy,
    Development,
}
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct RetainedSourceRef {
    pub kind: CaptureKind,
    pub record: RecordRef,
    pub turn: Uuid,
    pub original: Media,
    pub dimensions: [u32; 2],
    pub overview: Media,
    pub overview_dimensions: [u32; 2],
}
fn reference(value: &RecordRef, namespace: Namespace) -> Result<()> {
    ensure!(
        value.namespace == namespace
            && !value.record.is_nil()
            && !value.revision.is_nil()
            && valid_digest(&value.object.sha256)
            && value.object.bytes > 0
            && value.object.bytes <= MAX_RECORD as u64,
        "invalid target reference"
    );
    Ok(())
}
impl RetainedSourceRef {
    pub fn validate(&self) -> Result<()> {
        reference(&self.record, Namespace::Source)?;
        ensure!(!self.turn.is_nil(), "nil target origin");
        for (media, dimensions) in [
            (&self.original, self.dimensions),
            (&self.overview, self.overview_dimensions),
        ] {
            media.validate()?;
            ensure!(
                media.media_type == "image/png"
                    && media.bytes > 0
                    && media.bytes <= geometry::MAX_PNG_BYTES as u64,
                "target PNG descriptor bound"
            );
            ensure!(
                dimensions[0] > 0
                    && dimensions[1] > 0
                    && u64::from(dimensions[0]) * u64::from(dimensions[1]) <= geometry::MAX_PIXELS,
                "target frame pixel bound"
            );
        }
        Ok(())
    }
}
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "kebab-case", tag = "status", deny_unknown_fields)]
pub enum Understanding {
    Interpreted,
    Uncertain { reason: String },
}
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Candidate {
    pub subject: String,
    pub geometry: Option<geometry::Geometry>,
    pub understanding: Understanding,
}
/// Shared bounded response parser; a subject never substitutes for geometry.
pub(crate) fn parse_candidate(raw: &str) -> Option<Candidate> {
    if raw.len() > 32 * 1024 {
        return None;
    }
    serde_json::from_str::<Candidate>(raw)
        .ok()?
        .canonicalize()
        .ok()
}

impl Candidate {
    pub(crate) fn canonicalize(mut self) -> Result<Self> {
        self.geometry = self
            .geometry
            .map(geometry::Geometry::canonicalize)
            .transpose()?;
        self.validate()?;
        Ok(self)
    }

    pub fn validate(&self) -> Result<()> {
        ensure!(
            crate::analysis::ReaderSourceSubject::valid_stored_text(&self.subject),
            "invalid target subject"
        );
        if let Some(geometry) = &self.geometry {
            geometry.validate()?;
        }
        match &self.understanding {
            Understanding::Interpreted => ensure!(
                self.geometry.is_some(),
                "interpreted target requires explicit geometry"
            ),
            Understanding::Uncertain { reason } => ensure!(
                !reason.trim().is_empty()
                    && reason.len() <= 128
                    && !reason.chars().any(char::is_control),
                "invalid target uncertainty"
            ),
        }
        ensure!(
            serde_json::to_vec(self)?.len() <= 32 * 1024,
            "target metadata bound"
        );
        Ok(())
    }
    pub fn about(&self) -> Result<String> {
        self.validate()?;
        let mut subject = String::new();
        for c in self.subject.chars() {
            if ABOUT_MARKDOWN_ESCAPES.contains(c) {
                subject.push('\\');
            }
            subject.push(c);
        }
        Ok(format!(
            "About: {}{}",
            if matches!(self.understanding, Understanding::Uncertain { .. }) {
                "Uncertain - "
            } else {
                ""
            },
            subject
        ))
    }
}

/// Recover the literal label from the bound Markdown About line for tablet display.
pub(crate) fn about_display_text(markdown_about: &str) -> String {
    let mut text = String::with_capacity(markdown_about.len());
    let mut chars = markdown_about.chars().peekable();
    while let Some(ch) = chars.next() {
        if ch == '\\'
            && chars
                .peek()
                .is_some_and(|next| ABOUT_MARKDOWN_ESCAPES.contains(*next))
        {
            text.push(chars.next().expect("peeked About escape"));
        } else {
            text.push(ch);
        }
    }
    text
}
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct SourceTarget {
    pub id: Uuid,
    pub conversation: Uuid,
    pub introduced_by: Uuid,
    pub source: RetainedSourceRef,
    pub candidate: Candidate,
    pub previous: Option<RecordRef>,
}
impl SourceTarget {
    pub fn validate(&self) -> Result<()> {
        ensure!(
            !self.id.is_nil()
                && !self.conversation.is_nil()
                && !self.introduced_by.is_nil()
                && self.id != self.conversation
                && self.id != self.introduced_by
                && self.id != self.source.record.record
                && self.id != self.source.turn,
            "invalid target identity"
        );
        self.source.validate()?;
        self.candidate.validate()?;
        if let Some(previous) = &self.previous {
            reference(previous, Namespace::Source)?;
            ensure!(
                previous.record == self.id,
                "subject correction changed target scope"
            );
        }
        ensure!(
            serde_json::to_vec(self)?.len() <= 32 * 1024,
            "target metadata bound"
        );
        Ok(())
    }
    pub fn media(&self) -> Vec<Media> {
        let mut result = vec![self.source.original.clone(), self.source.overview.clone()];
        result.sort_by(|a, b| a.sha256.cmp(&b.sha256));
        result.dedup();
        result
    }
}
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "kebab-case")]
pub enum Action {
    Introduce,
    Inherit,
    CorrectSubject,
    Retarget,
    None,
}
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct TargetUse {
    pub id: Uuid,
    pub conversation: Uuid,
    pub turn: Uuid,
    pub action: Action,
    pub target: Option<RecordRef>,
    pub about: Option<String>,
    pub inline_body_sha256: Option<String>,
}
impl TargetUse {
    pub fn id(turn: Uuid) -> Uuid {
        Uuid::new_v5(
            &Uuid::NAMESPACE_URL,
            format!("urn:rmb:target-use:v1:{turn}").as_bytes(),
        )
    }
    pub fn validate(&self) -> Result<()> {
        ensure!(
            !self.conversation.is_nil() && !self.turn.is_nil() && self.id == Self::id(self.turn),
            "target use identity"
        );
        ensure!(
            (self.action == Action::None) == self.target.is_none(),
            "target use action/reference differs"
        );
        if let Some(target) = &self.target {
            reference(target, Namespace::Source)?;
        }
        ensure!(
            (self.action == Action::None || self.action == Action::Inherit) == self.about.is_none(),
            "target About/action differs"
        );
        if let Some(about) = &self.about {
            ensure!(
                about.starts_with("About: ")
                    && about.len() <= 1200
                    && !about.chars().any(char::is_control),
                "invalid target About presentation"
            );
        }
        ensure!(
            self.inline_body_sha256
                .as_ref()
                .is_none_or(|s| valid_digest(s) && self.about.is_some()),
            "invalid target inline body identity"
        );
        Ok(())
    }
}
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct TargetState {
    pub id: Uuid,
    pub conversation: Uuid,
    pub use_reference: RecordRef,
}
impl TargetState {
    pub fn id(conversation: Uuid) -> Uuid {
        Uuid::new_v5(
            &Uuid::NAMESPACE_URL,
            format!("urn:rmb:target-state:v1:{conversation}").as_bytes(),
        )
    }
    pub fn validate(&self) -> Result<()> {
        ensure!(
            !self.conversation.is_nil() && self.id == Self::id(self.conversation),
            "target state identity"
        );
        reference(&self.use_reference, Namespace::Conversation)
    }
}
/// Exact identity for an ordinary installed save. Historical target records
/// remain the provenance of the draft and retain their existing export scope.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct InstalledRegion {
    pub(crate) id: Uuid,
    pub(crate) document: Uuid,
    pub(crate) page: Uuid,
    pub(crate) dimensions: [u32; 2],
    pub(crate) geometry: geometry::Geometry,
    pub(crate) mask_sha256: String,
    pub(crate) coverage_sha256: String,
    /// Original association input when this draft captures different ink.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    association_mask_sha256: Option<String>,
}

pub(crate) struct InstalledRegionCapture {
    pub(crate) region: InstalledRegion,
    pub(crate) original_sha256: String,
    pub(crate) masked: Vec<u8>,
}

#[cfg(all(target_os = "linux", feature = "installed-resident-output"))]
impl InstalledRegionCapture {
    pub(crate) fn from_png(
        document: Uuid,
        page: Uuid,
        dimensions: [u32; 2],
        original: &[u8],
        geometry: geometry::Geometry,
        progress: &mut dyn FnMut() -> Result<()>,
    ) -> Result<Self> {
        let (masked, coverage_sha256) =
            geometry.mask_with_coverage(original, dimensions, progress)?;
        let region = InstalledRegion::new(
            document,
            page,
            dimensions,
            geometry,
            crate::storage::digest(&masked),
            coverage_sha256,
        )?;
        Ok(Self {
            region,
            original_sha256: crate::storage::digest(original),
            masked,
        })
    }
}

impl InstalledRegion {
    #[cfg(all(target_os = "linux", feature = "installed-resident-output"))]
    pub(crate) fn new(
        document: Uuid,
        page: Uuid,
        dimensions: [u32; 2],
        geometry: geometry::Geometry,
        mask_sha256: String,
        coverage_sha256: String,
    ) -> Result<Self> {
        let mut region = Self {
            id: Uuid::nil(),
            document,
            page,
            dimensions,
            geometry,
            mask_sha256,
            coverage_sha256,
            association_mask_sha256: None,
        };
        region.id = region.identity()?;
        region.validate()?;
        Ok(region)
    }

    fn identity(&self) -> Result<Uuid> {
        Ok(Uuid::new_v5(
            &Uuid::NAMESPACE_URL,
            &serde_json::to_vec(&(
                "rmb-installed-region-v1",
                self.document,
                self.page,
                self.dimensions,
                &self.coverage_sha256,
                self.association_mask_sha256
                    .as_ref()
                    .unwrap_or(&self.mask_sha256),
            ))?,
        ))
    }

    fn validate(&self) -> Result<()> {
        self.geometry.validate()?;
        ensure!(
            !self.document.is_nil()
                && !self.page.is_nil()
                && self.geometry.components.len() == 1
                && valid_digest(&self.mask_sha256)
                && valid_digest(&self.coverage_sha256)
                && self
                    .association_mask_sha256
                    .as_deref()
                    .is_none_or(valid_digest)
                && self.id == self.identity()?,
            "invalid installed region identity"
        );
        Ok(())
    }

    #[cfg(all(target_os = "linux", feature = "installed-resident-output"))]
    pub(crate) fn same_footprint(&self, other: &Self) -> bool {
        self.document == other.document
            && self.page == other.page
            && self.dimensions == other.dimensions
            && self.coverage_sha256 == other.coverage_sha256
    }

    #[cfg(all(target_os = "linux", feature = "installed-resident-output"))]
    pub(crate) fn retain_association(&mut self, previous: &Self) -> Result<()> {
        ensure!(
            self.same_footprint(previous),
            "different installed region footprint"
        );
        let initial_mask = previous
            .association_mask_sha256
            .as_ref()
            .unwrap_or(&previous.mask_sha256);
        self.association_mask_sha256 =
            (initial_mask != &self.mask_sha256).then(|| initial_mask.clone());
        self.id = previous.id;
        self.validate()
    }

    pub(crate) fn scope(&self) -> String {
        Self::scope_for(self.document, self.page, self.id)
    }

    pub(crate) fn scope_for(document: Uuid, page: Uuid, id: Uuid) -> String {
        format!("normalized-document:{document}:installed-region:{page}:{id}")
    }

    #[cfg(all(target_os = "linux", feature = "installed-resident-output"))]
    pub(crate) fn correlation(id: Uuid) -> Uuid {
        crate::writer::stage(id, "installed-region-note")
    }
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct RegionSource {
    pub id: Uuid,
    pub conversation: Uuid,
    pub turn: Uuid,
    pub target: RecordRef,
    pub original: Media,
    pub derived: Media,
    pub dimensions: [u32; 2],
    pub recipe: String,
    pub normalization_profile: String,
    pub normalized_sha256: String,
    pub about: String,
    pub normalized: super::NormalizedTextSource,
    pub normalization_proof: NormalizationProof,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub installed_region: Option<InstalledRegion>,
}
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct NormalizationProof {
    pub profile: serde_json::Value,
    pub prompt_sha256: String,
    pub response_sha256: String,
    pub source_sha256: String,
    pub extractor_revision: String,
}
impl RegionSource {
    pub fn validate(&self) -> Result<()> {
        ensure!(
            !self.id.is_nil() && !self.conversation.is_nil() && !self.turn.is_nil(),
            "region source identity"
        );
        reference(&self.target, Namespace::Source)?;
        self.normalized.validate()?;
        if let Some(region) = &self.installed_region {
            region.validate()?;
            ensure!(
                region.document == self.normalized.document.document
                    && region.dimensions == self.dimensions
                    && region.mask_sha256 == self.derived.sha256,
                "installed region does not match its retained source"
            );
        }
        ensure!(
            self.id == self.normalized.id
                && self.turn == self.normalized.turn
                && self.conversation == self.normalized.conversation
                && matches!(
                    self.normalized.selection,
                    super::TextScope::Page { page: 1 }
                )
                && self.normalized.document.units.len() == 1
                && self.normalized.document.format == crate::retrieval::SourceFormat::Notebook
                && self.normalized.document.extractor_revision
                    == format!(
                        "region-v1:{}",
                        crate::storage::digest(&serde_json::to_vec(&(
                            &self.target,
                            &self.normalization_proof.extractor_revision
                        ))?)
                    )
                && self.normalized_sha256
                    == crate::storage::digest(&serde_json::to_vec(
                        &self.normalized.document.units
                    )?)
                && self.normalization_proof.source_sha256 == self.normalized.document.source_sha256
                && self.normalization_proof.profile.is_object()
                && serde_json::to_vec(&self.normalization_proof.profile)?.len() <= 4096
                && valid_digest(&self.normalization_proof.prompt_sha256)
                && valid_digest(&self.normalization_proof.response_sha256),
            "region normalized correspondence differs"
        );
        let profile = &self.normalization_proof.profile;
        ensure!(
            profile.as_object().is_some_and(|fields| fields.len()
                == 3 + usize::from(fields.contains_key("confirmed_context"))
                && fields.keys().all(|key| [
                    "protocol",
                    "prompt_revision",
                    "caller_model_profile",
                    "confirmed_context"
                ]
                .contains(&key.as_str()))),
            "region normalization profile has unknown or missing fields"
        );
        let prefix = match (
            profile["protocol"].as_u64(),
            profile["prompt_revision"].as_str(),
        ) {
            (Some(1), Some("transcribe-visible-v2"))
                if profile.get("confirmed_context").is_none() =>
            {
                "notebook-ocr-unverified-v2:"
            }
            (Some(2), Some("transcribe-confirmed-examples-v2"))
                if profile["confirmed_context"].is_object() =>
            {
                "notebook-ocr-confirmed-v2:"
            }
            (Some(1), Some("transcribe-writer-region-guidance-v1"))
                if profile.get("confirmed_context").is_none()
                    && self.normalized.guidance.is_some() =>
            {
                "notebook-ocr-writer-region-guidance-v1:"
            }
            (Some(2), Some("transcribe-writer-region-guidance-confirmed-v1"))
                if profile["confirmed_context"].is_object()
                    && self.normalized.guidance.is_some() =>
            {
                "notebook-ocr-writer-region-guidance-confirmed-v1:"
            }
            _ => anyhow::bail!("region requires complete-image normalization profile"),
        };
        ensure!(
            profile["caller_model_profile"].as_str() == Some(self.normalization_profile.as_str())
                && self.normalization_proof.extractor_revision
                    == format!(
                        "{prefix}{}",
                        crate::storage::digest(&crate::retrieval::notebook::profile_bytes(
                            profile
                        )?)
                    ),
            "region normalization profile differs"
        );
        self.original.validate()?;
        self.derived.validate()?;
        ensure!(
            self.recipe == geometry::RECIPE
                && valid_digest(&self.normalized_sha256)
                && !self.normalization_profile.is_empty()
                && self.normalization_profile.len() <= 256,
            "region recipe/normalization identity"
        );
        ensure!(
            self.original.media_type == "image/png"
                && self.derived.media_type == "image/png"
                && self.original.bytes <= geometry::MAX_PNG_BYTES as u64
                && self.derived.bytes <= geometry::MAX_PNG_BYTES as u64,
            "region PNG bound"
        );
        ensure!(
            self.dimensions[0] > 0
                && self.dimensions[1] > 0
                && u64::from(self.dimensions[0]) * u64::from(self.dimensions[1])
                    <= geometry::MAX_PIXELS,
            "region canvas bound"
        );
        Ok(())
    }
    pub fn media(&self) -> Vec<Media> {
        let mut result = vec![self.original.clone(), self.derived.clone()];
        result.sort_by(|a, b| a.sha256.cmp(&b.sha256));
        result.dedup();
        result
    }
}

impl RetainedSourceRef {
    pub(crate) fn validate_record(
        &self,
        record: &super::Record,
        conversation: Uuid,
    ) -> Result<Option<Uuid>> {
        use super::Record;
        self.validate()?;
        let (id, owner, turn, original, dimensions, overview, overview_dimensions, document) =
            match (&self.kind, record) {
                (CaptureKind::ImageUse, Record::Source(value)) => {
                    let (original, dimensions) = if let Some(parent) = &value.parent {
                        let dimensions = value
                            .parent_dimensions
                            .ok_or_else(|| anyhow::anyhow!("target parent frame absent"))?;
                        ensure!(
                            value.crop == Some([0, 0, dimensions[0], dimensions[1]]),
                            "detail crop cannot become original target frame"
                        );
                        (parent.clone(), dimensions)
                    } else {
                        (value.image.clone(), [value.width, value.height])
                    };
                    // The same full-frame normalization used by ImageUse is explicit;
                    // arbitrary affine/strip mappings do not establish region custody.
                    ensure!(
                        value.transform
                            == [
                                1.0 / f64::from(value.width),
                                0.0,
                                0.0,
                                1.0 / f64::from(value.height),
                                0.0,
                                0.0
                            ],
                        "target image mapping is not full-frame normalized"
                    );
                    (
                        value.id,
                        value.conversation,
                        value.turn,
                        original,
                        dimensions,
                        value.image.clone(),
                        [value.width, value.height],
                        Some(value.observation.document),
                    )
                }
                (CaptureKind::Resident, Record::ResidentCapture(value)) => {
                    let overview = value
                        .images
                        .first()
                        .ok_or_else(|| anyhow::anyhow!("target resident overview absent"))?;
                    ensure!(
                        overview.provider_ordinal == 0
                            && overview.parent_crop
                                == [
                                    0,
                                    0,
                                    value.original_dimensions[0],
                                    value.original_dimensions[1]
                                ],
                        "target resident overview mapping differs"
                    );
                    (
                        value.id,
                        value.conversation,
                        value.turn,
                        value.original_png.clone(),
                        value.original_dimensions,
                        overview.media.clone(),
                        overview.dimensions,
                        Some(value.before.document),
                    )
                }
                (CaptureKind::Development, Record::DevelopmentCapture(value)) => {
                    let overview = value
                        .images
                        .first()
                        .ok_or_else(|| anyhow::anyhow!("target development overview absent"))?;
                    ensure!(
                        overview.provider_ordinal == 0
                            && overview.parent_crop
                                == [
                                    0,
                                    0,
                                    value.original_dimensions[0],
                                    value.original_dimensions[1]
                                ],
                        "target development overview mapping differs"
                    );
                    (
                        value.id,
                        value.conversation,
                        value.turn,
                        value.original_png.clone(),
                        value.original_dimensions,
                        overview.media.clone(),
                        overview.dimensions,
                        None,
                    )
                }
                (CaptureKind::Legacy, Record::LegacyCapture(value)) => {
                    let overview = value
                        .images
                        .iter()
                        .find(|i| i.role == super::LegacyImageRole::Overview)
                        .ok_or_else(|| anyhow::anyhow!("legacy target overview absent"))?;
                    let parent = value.parent.as_ref().unwrap_or(overview);
                    // Legacy has no derivation mapping. Only the exact parent itself
                    // can serve as its target frame; unknown resized evidence refuses.
                    ensure!(
                        parent.media == overview.media && parent.dimensions == overview.dimensions,
                        "legacy target overview mapping unproved"
                    );
                    (
                        value.id,
                        value.conversation,
                        value.turn,
                        parent.media.clone(),
                        parent.dimensions,
                        overview.media.clone(),
                        overview.dimensions,
                        None,
                    )
                }
                (CaptureKind::Sdk, Record::Capture(value)) => {
                    let parent = &value.facts.native_parent;
                    let overview = value
                        .facts
                        .images
                        .iter()
                        .find(|i| i.role == super::capture_facts::Role::Overview)
                        .ok_or_else(|| anyhow::anyhow!("SDK target overview absent"))?;
                    // Initial support requires the exact retained parent frame, not
                    // an arbitrary historical derivation or a synthetic native lease.
                    ensure!(
                        overview.full_frame_of(parent),
                        "SDK target overview mapping unproved"
                    );
                    (
                        value.id,
                        value.conversation,
                        value.turn,
                        parent.media(),
                        parent.dimensions,
                        overview.media(),
                        overview.dimensions,
                        Some(value.facts.source.document.value()),
                    )
                }
                _ => anyhow::bail!("target retained source kind differs"),
            };
        ensure!(
            id == self.record.record
                && owner == conversation
                && turn == self.turn
                && original == self.original
                && dimensions == self.dimensions
                && overview == self.overview
                && overview_dimensions == self.overview_dimensions,
            "target original/source correspondence differs"
        );
        Ok(document)
    }
}

/// Common closure validation over exact immutable references. The caller chooses
/// ordinary committed records or the selected included closure, never a fallback.
pub(crate) fn validate_links(
    record: &super::Record,
    exact: &impl Fn(&RecordRef) -> Result<super::Record>,
    turn: &impl Fn(Uuid) -> Result<super::Turn>,
) -> Result<Option<Uuid>> {
    use super::Record;
    match record {
        Record::SourceTarget(value) => {
            value.validate()?;
            let source = exact(&value.source.record)?;
            let document = value.source.validate_record(&source, value.conversation)?;
            let origin = turn(value.source.turn)?;
            let introduced = turn(value.introduced_by)?;
            ensure!(
                origin.role == super::Role::User
                    && origin.conversation == value.conversation
                    && origin.sources.contains(&value.source.record.record)
                    && introduced.role == super::Role::User
                    && introduced.conversation == value.conversation
                    && origin.sequence <= introduced.sequence,
                "target original/introducing turn differs"
            );
            if let Some(previous) = &value.previous {
                let Record::SourceTarget(prior) = exact(previous)? else {
                    anyhow::bail!("target correction predecessor differs")
                };
                ensure!(
                    prior.id == value.id
                        && prior.conversation == value.conversation
                        && prior.source == value.source
                        && prior.candidate.geometry == value.candidate.geometry,
                    "subject correction changed original region"
                );
            }
            Ok(document)
        }
        Record::TargetUse(value) => {
            value.validate()?;
            let user = turn(value.turn)?;
            ensure!(
                user.role == super::Role::User && user.conversation == value.conversation,
                "target use user differs"
            );
            if let Some(reference) = &value.target {
                let Record::SourceTarget(target) = exact(reference)? else {
                    anyhow::bail!("target use exact target absent")
                };
                ensure!(
                    target.conversation == value.conversation,
                    "foreign target use"
                );
                if let Some(about) = &value.about {
                    ensure!(
                        *about == target.candidate.about()?,
                        "target About differs from exact target revision"
                    );
                }
            }
            Ok(None)
        }
        Record::TargetState(value) => {
            value.validate()?;
            let Record::TargetUse(used) = exact(&value.use_reference)? else {
                anyhow::bail!("target state exact use absent")
            };
            ensure!(
                used.conversation == value.conversation && used.action != Action::Inherit,
                "target state update requires explicit target action"
            );
            Ok(None)
        }
        Record::RegionSource(value) => {
            value.validate()?;
            let Record::SourceTarget(target) = exact(&value.target)? else {
                anyhow::bail!("region target exact revision absent")
            };
            let source = exact(&target.source.record)?;
            let document = target
                .source
                .validate_record(&source, target.conversation)?
                .unwrap_or_else(|| {
                    Uuid::new_v5(
                        &target.conversation,
                        format!("historical-unbound:{}", target.source.record.record).as_bytes(),
                    )
                });
            ensure!(
                value.normalized.document.document == document,
                "regional historical document differs"
            );
            let user = turn(value.turn)?;
            ensure!(
                target.conversation == value.conversation
                    && user.conversation == value.conversation
                    && user.role == super::Role::User
                    && target.source.original == value.original
                    && target.source.dimensions == value.dimensions
                    && matches!(target.candidate.understanding, Understanding::Interpreted)
                    && target.candidate.geometry.is_some()
                    && user.sources.contains(&value.id)
                    && value.about == target.candidate.about()?,
                "region original/target custody differs"
            );
            if let Some(installed) = &value.installed_region {
                let view = TargetView::new(value.target.clone(), *target, source)?;
                ensure!(
                    view.regional_original_page(value)
                        == Some((installed.document, installed.page))
                        && view.target.candidate.geometry.as_ref() == Some(&installed.geometry),
                    "installed region differs from its original page or geometry"
                );
            }
            Ok(None)
        }
        _ => Ok(None),
    }
}

#[derive(Clone, Debug, Serialize)]
pub struct TargetView {
    pub reference: RecordRef,
    pub target: SourceTarget,
    #[serde(skip)]
    pub(crate) source: super::Record,
}
impl TargetView {
    pub(crate) fn new(
        reference: RecordRef,
        target: SourceTarget,
        source: super::Record,
    ) -> Result<Self> {
        target.validate()?;
        ensure!(
            reference.namespace == Namespace::Source && reference.record == target.id,
            "target view identity differs"
        );
        target
            .source
            .validate_record(&source, target.conversation)?;
        Ok(Self {
            reference,
            target,
            source,
        })
    }
    pub(crate) fn media(&self) -> Result<Vec<Media>> {
        use super::Record;
        let mut media = self.target.media();
        media.extend(match &self.source {
            Record::Source(v) => {
                let mut m = vec![v.image.clone()];
                m.extend(v.parent.iter().cloned());
                m
            }
            Record::Capture(v) => v.facts.media()?,
            Record::ResidentCapture(v) => v.media()?,
            Record::DevelopmentCapture(v) => v.media()?,
            Record::LegacyCapture(v) => v.media()?,
            _ => anyhow::bail!("target view capture variant"),
        });
        media.sort_by(|a, b| a.sha256.cmp(&b.sha256));
        media.dedup();
        Ok(media)
    }
}

/// Original-frame geometry contract shared by Reader and fresh Writer.
pub(crate) const GEOMETRY_CONTRACT: &str = "Also emit one TARGET_JSON: line before --- with strict JSON {\"subject\":\"concise selected concept\",\"geometry\":{\"components\":[[[0,0],[1000000,0],[1000000,1000000],[0,1000000]]]},\"understanding\":{\"status\":\"interpreted\"}}. Replace the example polygon with the actual selected-content boundary; coordinates are integers on the full-page original image, top-left origin, normalized edge scale 1000000. The overview is a full-frame resize, so normalized coordinates map directly to the original. Exclude the handwritten instruction/question. At most 8 simple polygons, 3..64 vertices each, 512 total; canonical positive image-axis shoelace orientation, lexicographically first start and sorted components. Do not expand a point into a guessed rectangle. Subject is one line <=512 UTF-8 bytes. If the target is ambiguous return geometry:null and understanding:{\"status\":\"uncertain\",\"reason\":\"brief uncertainty\"}. The subject is inference, not confirmed transcription.";

#[cfg(any(
    test,
    all(
        target_os = "linux",
        feature = "development-resident-bootstrap",
        feature = "development-input-diagnostics"
    )
))]
pub(crate) fn candidate_geometry_contract() -> &'static str {
    // Reader retains its exact wire-header instruction; Writer requests just the
    // same bounded Candidate schema/geometry, without the Reader answer header.
    GEOMETRY_CONTRACT
        .strip_prefix("Also emit one TARGET_JSON: line before --- with strict JSON ")
        .expect("static geometry contract prefix")
}
