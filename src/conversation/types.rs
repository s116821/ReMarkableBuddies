//! Buddy-owned persisted facts. None of these records authorizes a native mutation.
use crate::storage::{Media, Uuid};
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;

pub const SCHEMA: u32 = 1;

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct CaptureEvidence {
    pub id: Uuid,
    pub conversation: Uuid,
    pub turn: Uuid,
    pub facts: super::capture_facts::HistoricalCapture,
}
/// Buddy-only history. Explicit absence never substitutes for native identity.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct LegacyCapture {
    pub schema: u32,
    pub id: Uuid,
    pub conversation: Uuid,
    pub turn: Uuid,
    pub origin: LegacyOrigin,
    #[serde(deserialize_with = "required_absent")]
    pub identity: (),
    #[serde(deserialize_with = "required_absent")]
    pub qualification: (),
    #[serde(deserialize_with = "required_option")]
    pub parent: Option<LegacyImage>,
    pub images: Vec<LegacyImage>,
}
fn required_option<'de, D: serde::Deserializer<'de>, T: Deserialize<'de>>(
    deserializer: D,
) -> Result<Option<T>, D::Error> {
    Option::deserialize(deserializer)
}
fn required_absent<'de, D: serde::Deserializer<'de>>(deserializer: D) -> Result<(), D::Error> {
    <()>::deserialize(deserializer)
}
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub enum LegacyOrigin {
    LegacyUnqualified,
}
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct LegacyImage {
    pub media: Media,
    pub dimensions: [u32; 2],
    pub role: LegacyImageRole,
    #[serde(deserialize_with = "required_option")]
    pub provider_ordinal: Option<u32>,
}
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub enum LegacyImageRole {
    AcquisitionParent,
    Overview,
    Detail,
}
pub struct LegacyImageInput {
    pub descriptor: LegacyImage,
    pub bytes: Vec<u8>,
}
pub struct PreparedLegacyCapture {
    pub evidence: LegacyCapture,
    pub parent: Option<Vec<u8>>,
    pub images: Vec<Vec<u8>>,
}
/// Owned historical bytes only, preserving the source variant's qualification.
pub enum SelectedCaptureImages {
    Sdk(PreparedSdkCapture),
    Legacy(PreparedLegacyCapture),
    Development(Box<super::PreparedDevelopmentCapture>),
    Resident(Box<super::PreparedResidentCapture>),
}
#[derive(Clone, Debug)]
pub struct PreparedSdkImage {
    /// Native parent has no provider ordinal; derivatives keep original order.
    pub ordinal: Option<u32>,
    pub media: Media,
    pub bytes: Vec<u8>,
}
#[derive(Clone, Debug)]
pub struct PreparedSdkCapture {
    pub turn: Uuid,
    pub capture: Uuid,
    pub native_parent: PreparedSdkImage,
    pub images: Vec<PreparedSdkImage>,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "kebab-case")]
pub enum Mode {
    Reader,
    Writer,
}
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "kebab-case")]
pub enum Role {
    User,
    Assistant,
}
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "kebab-case")]
pub enum Outcome {
    Prepared,
    Interpreted,
    Generated,
    /// Reader saved the reply for this page before an answer write was submitted.
    AwaitingPage {
        document: Uuid,
        page: Uuid,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        prewrite: Option<Box<ReaderPrewrite>>,
    },
    Clarification,
    Completed,
    Failed,
    Canceled,
    ReconcileRequired,
}
/// Historical evidence of the saved destination before any answer input.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct ReaderPrewrite {
    pub(crate) binding_revision: Uuid,
    pub(crate) question: Uuid,
    pub(crate) question_revision: Uuid,
    pub(crate) scene_sha256: String,
}
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub enum AttemptReason {
    RequestFailed,
    ReaderDisabled,
    NativeOutputUnavailable,
    NoSelection,
    UnclearRequest,
    TranscriptionDisagreement,
    ProviderFailure,
    Canceled,
    OutputPending,
    SubmittedUnverified,
    DeviceUncertain,
    NoSuccessor,
    InvalidSuccessor,
}
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct OutcomeFact {
    pub id: Uuid,
    pub conversation: Uuid,
    pub turn: Uuid,
    pub outcome: Outcome,
    pub reason: AttemptReason,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub settlement: Option<super::IntentSettlement>,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct Root {
    pub id: Uuid,
    pub next_sequence: u64,
    pub binding: Option<Uuid>,
    pub created_ms: u64,
    pub updated_ms: u64,
}
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct Turn {
    pub id: Uuid,
    pub conversation: Uuid,
    pub exchange: Uuid,
    pub sequence: u64,
    pub role: Role,
    pub mode: Mode,
    pub outcome: Outcome,
    pub text: Option<String>,
    pub sources: Vec<Uuid>,
    pub correction_of: Option<Uuid>,
    pub created_ms: u64,
    pub updated_ms: u64,
    pub completion: Option<CompletionEvidence>,
}
/// Adapter-reported verification facts, not permission to render or repeat output.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct CompletionEvidence {
    pub native_operation: Uuid,
    pub exact_text: String,
    pub observation: SourceObservation,
    pub procedure: String,
}
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct SourceObservation {
    pub document: Uuid,
    pub page: Uuid,
    pub session: String,
    pub visit: String,
    pub content_revision: Option<String>,
    pub order_revision: Option<String>,
    pub capability_revision: String,
    /// Records evidence strength; absent qualification is never inferred from IDs.
    pub evidence_procedure: String,
}
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct ImageUse {
    pub id: Uuid,
    pub conversation: Uuid,
    pub turn: Uuid,
    pub image: Media,
    pub observation: SourceObservation,
    /// Exact page order captured with a stock Writer source.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stock_page_order: Option<Vec<Uuid>>,
    pub width: u32,
    pub height: u32,
    pub purpose: String,
    pub ordinal: u32,
    pub parent: Option<Media>,
    pub parent_dimensions: Option<[u32; 2]>,
    /// Crop in parent pixels: x, y, width, height.
    pub crop: Option<[u32; 4]>,
    /// Affine mapping from image pixels into normalized source coordinates.
    pub transform: [f64; 6],
    pub target: Option<[f64; 2]>,
    pub captured_ms: u64,
}
/// Historical acquisition shape, never current-device qualification.
#[derive(Clone, Copy, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
pub enum BindingAcquisition {
    #[default]
    Inserted,
    ExistingCurrent,
    ExistingAdjacent,
}
impl BindingAcquisition {
    pub(crate) fn is_inserted(&self) -> bool {
        *self == Self::Inserted
    }
}
pub const EXISTING_BINDING_SCHEMA: u32 = 2;

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct BindingReceipt {
    pub operation: Uuid,
    pub conversation: Uuid,
    pub request_fingerprint: String,
    pub adapter_fingerprint: String,
    pub source: SourceObservation,
    pub intended_target: Option<Uuid>,
    pub observed_document: Uuid,
    pub observed_page: Uuid,
    pub expected_order: Vec<Uuid>,
    pub observed_order: Vec<Uuid>,
    pub persisted_revision: String,
    pub observed_ms: u64,
    /// Domain fixtures are synthetic; SDK native qualification is a separate gate.
    pub evidence_origin: String,
    /// Omission preserves the exact schema-1 insertion serialization/fingerprint.
    /// Nondefault forms require a schema-2 Binding envelope and unchanged order.
    #[serde(default, skip_serializing_if = "BindingAcquisition::is_inserted")]
    pub acquisition: BindingAcquisition,
}
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct Binding {
    pub id: Uuid,
    pub conversation: Uuid,
    pub receipt: BindingReceipt,
}
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct ExportAssociation {
    pub id: Uuid,
    pub conversation: Uuid,
    pub backend: String,
    pub native_note: Option<String>,
    pub source_scope: String,
    pub source_revision: String,
    pub operation: Uuid,
    pub outcome: Outcome,
    /// Schema-two export attempt; absent in unchanged schema-one history.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub attempt: Option<super::ExportAttempt>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub capacities: Option<super::CapacitiesAttempt>,
}
impl ExportAssociation {
    pub fn title_marker(&self) -> String {
        let correlation = self.capacities.as_ref().map_or(self.id, |a| a.correlation);
        format!("[RMB:{correlation}]")
    }
    pub const METADATA_KEY: &'static str = "remarkable_buddies_export_id";
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct Acknowledgment {
    pub operation: Uuid,
    pub conversation: Uuid,
    pub records: Vec<Uuid>,
    pub applied_root_revision: Uuid,
    pub binding: Option<Uuid>,
}
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct Receipt {
    pub fingerprint: String,
    pub acknowledgment: Acknowledgment,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub admitted_intent: Option<super::AdmittedIntent>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub marked_question: Option<Box<super::MarkedQuestion>>,
}
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(
    tag = "record_kind",
    content = "record",
    rename_all = "kebab-case",
    deny_unknown_fields
)]
pub enum Record {
    Root(Root),
    SourceTarget(Box<super::target::SourceTarget>),
    RegionSource(Box<super::target::RegionSource>),
    TargetUse(Box<super::target::TargetUse>),
    TargetState(Box<super::target::TargetState>),
    RequestEvidence(Box<super::evidence::RequestEvidence>),
    Turn(Turn),
    Source(ImageUse),
    Capture(Box<CaptureEvidence>),
    NormalizedText(Box<super::NormalizedTextSource>),
    ArchivedNormalizedSource(Box<super::ArchivedNormalizedSource>),
    NotebookPlan(Box<super::notebook::NotebookPlan>),
    NotebookStage(Box<super::notebook::NotebookStage>),
    LegacyCapture(LegacyCapture),
    DevelopmentCapture(Box<super::development::DevelopmentCaptureHistory>),
    ResidentCapture(Box<super::ResidentCaptureHistory>),
    OutcomeFact(OutcomeFact),
    Binding(Binding),
    Export(ExportAssociation),
    Receipt(Receipt),
}

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct ExpectedHeads(pub BTreeSet<Uuid>);
#[derive(Debug, PartialEq, Eq)]
pub struct IncompleteStore {
    pub unavailable_commits: usize,
}
impl std::fmt::Display for IncompleteStore {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "conversation storage is incomplete: {} unavailable committed transactions",
            self.unavailable_commits
        )
    }
}
impl std::error::Error for IncompleteStore {}
#[derive(Clone)]
pub struct WriteResult {
    pub historical: Acknowledgment,
    /// A historical acknowledgment does not restore a deleted or conflicted root.
    pub current_root: Vec<crate::storage::Envelope>,
    pub current_binding: Vec<crate::storage::Envelope>,
}
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ContextBudget {
    pub max_text_bytes: usize,
    pub max_turns: usize,
    /// Supplied by the provider adapter; None refuses provider context assembly.
    pub provider_token_limit: Option<usize>,
}
#[derive(Clone, Debug, Default)]
pub struct ContextView {
    /// Interpreted requests tied to original ink in this snapshot. This is
    /// model context only, never permission to teach the handwriting profile.
    pub handwritten: BTreeSet<Uuid>,
    pub target_uses: Vec<super::target::TargetUse>,
    pub region_sources: Vec<super::target::RegionSource>,
    pub targets: Vec<super::target::TargetView>,
    pub turns: Vec<Turn>,
    pub sources: Vec<ImageUse>,
    pub captures: Vec<CaptureEvidence>,
    pub normalized_text: Vec<super::NormalizedTextSource>,
    pub archived_sources: Vec<super::ArchivedNormalizedSource>,
    pub legacy_captures: Vec<LegacyCapture>,
    pub development_captures: Vec<super::development::DevelopmentCaptureHistory>,
    pub resident_captures: Vec<super::ResidentCaptureHistory>,
    pub missing_media: Vec<Media>,
    pub selection: Option<TurnRange>,
}
#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct TurnRange {
    pub start: u64,
    pub end_exclusive: u64,
}
#[derive(Debug, PartialEq, Eq)]
pub enum ContextRefusal {
    UnknownProviderBudget,
    SelectionRequired {
        turns: usize,
        text_bytes: usize,
        tokens: Option<usize>,
    },
}
impl std::fmt::Display for ContextRefusal {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::UnknownProviderBudget=>f.write_str("provider token bound unknown"),
            Self::SelectionRequired {turns,text_bytes,tokens}=>write!(f,"explicit context selection required: {turns} turns, {text_bytes} text bytes, tokens {tokens:?}"),
        }
    }
}
impl std::error::Error for ContextRefusal {}

#[derive(Clone, Debug)]
pub struct RetainedMedia {
    pub media: Media,
    pub retained_revision_references: usize,
    pub available: bool,
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ExportReconciliation {
    Unique(String),
    Conflict(Vec<String>),
    Uncertain,
}
/// Backend-verified discovery result. No write or create operation is provided.
#[derive(Clone, Debug)]
pub struct ExportMatch {
    pub marker: Uuid,
    pub backend: String,
    pub scope: String,
    pub revision: String,
    pub native_note: String,
}

pub struct ImageInput {
    pub source: ImageUse,
    pub bytes: Vec<u8>,
    pub parent_bytes: Option<Vec<u8>>,
}
#[derive(Clone, Debug)]
pub struct PreparedImages {
    pub turn: Uuid,
    pub images: Vec<(Uuid, Vec<u8>)>,
}
