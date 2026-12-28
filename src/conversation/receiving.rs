//! Immutable ordinary historical data, never selected/native or model admission.
pub mod answer;
pub(crate) mod images;
pub mod memory;
use super::{
    resolution::{self, SourceDirective},
    unconfirmed_reader_turns, BindingReceipt, ContextBudget, ContextPurpose, ContextRefusal,
    ContextView, Ledger, Mode, Outcome, Record, Role, Turn, TurnRange,
};
use crate::{
    retrieval::{IndexKey, Provider, Retrieved},
    storage::{valid_digest, Media, ObjectRef, Uuid},
};
use anyhow::{ensure, Result};
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, BTreeSet},
    fmt,
    io::{self, Write},
};

const FRAME_BYTES: usize = 512 * 1024;
const TEXT_BYTES: usize = 64 * 1024;
const RESULT_BYTES: usize = 16 * 1024;

/// Turns are already selected for model use by the ledger. Keep their visible
/// text and associations separate from the evidence used to admit them.
#[derive(Serialize)]
pub(crate) struct ModelHistoryTurn<'a> {
    id: Uuid,
    conversation: Uuid,
    exchange: Uuid,
    sequence: u64,
    role: &'a Role,
    mode: &'a Mode,
    #[serde(serialize_with = "serialize_model_outcome")]
    outcome: &'a Outcome,
    text: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    input: Option<&'static str>,
    sources: &'a [Uuid],
    correction_of: Option<Uuid>,
    created_ms: u64,
    updated_ms: u64,
    completion: (),
}

fn serialize_model_outcome<S: serde::Serializer>(
    outcome: &Outcome,
    serializer: S,
) -> Result<S::Ok, S::Error> {
    match outcome {
        Outcome::AwaitingPage { .. } => serializer.serialize_str("awaiting-page"),
        _ => outcome.serialize(serializer),
    }
}

pub(crate) fn model_history(turns: &[Turn]) -> Vec<ModelHistoryTurn<'_>> {
    model_history_with_input(turns, &BTreeSet::new())
}

pub(crate) fn model_history_with_input<'a>(
    turns: &'a [Turn],
    handwritten: &BTreeSet<Uuid>,
) -> Vec<ModelHistoryTurn<'a>> {
    turns
        .iter()
        .map(|turn| ModelHistoryTurn {
            id: turn.id,
            conversation: turn.conversation,
            exchange: turn.exchange,
            sequence: turn.sequence,
            role: &turn.role,
            mode: &turn.mode,
            outcome: &turn.outcome,
            text: turn.text.as_deref(),
            input: handwritten.contains(&turn.id).then_some("handwriting"),
            sources: &turn.sources,
            correction_of: turn.correction_of,
            created_ms: turn.created_ms,
            updated_ms: turn.updated_ms,
            // Preserve the provider field as JSON null without exposing the receipt.
            completion: (),
        })
        .collect()
}

impl ContextView {
    /// Hosting a conversation in a notebook does not make that notebook a source.
    pub(crate) fn bound_memory_document(&self, document: Uuid) -> Option<Uuid> {
        (!self.resident_captures.is_empty() || !self.sources.is_empty()).then_some(document)
    }

    #[cfg(all(target_os = "linux", feature = "installed-resident-output"))]
    pub(crate) fn reader_history_prompt(&self) -> Result<Option<String>> {
        if self.turns.is_empty() {
            return Ok(None);
        }
        let transcript =
            serde_json::to_string(&model_history_with_input(&self.turns, &self.handwritten))?;
        ensure!(
            transcript.len() <= 64 * 1024,
            "Reader transcript exceeds bound"
        );
        Ok(Some(format!(
            "Previous turns are conversation context only. Use the current request and source as authority. A history turn marked as handwriting is a transcription. Give an explicit user correction priority over an earlier reply or transcription. A generated, awaiting-page, or reconcile-required Reader reply has unconfirmed delivery. Use its text without assuming it was shown.\nPRIOR_CONVERSATION: {transcript}"
        )))
    }
}

#[derive(Clone, Debug)]
pub enum RequestSource {
    /// Explicit caller declaration, not an inferred blank-page observation.
    NoDocument,
    CapturedPage {
        origin_turn: Uuid,
        source_record: Uuid,
    },
    Original {
        origin_turn: Uuid,
        source_record: Uuid,
        expected: IndexKey,
    },
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ReceivingBudget {
    /// Eligible context through the request, including the request itself.
    pub context: ContextBudget,
    pub max_encoded_bytes: usize,
    pub max_passages: usize,
    pub max_passage_bytes: usize,
    pub neighbors: bool,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "kebab-case", deny_unknown_fields)]
pub enum SourceAssociation {
    NoDocument,
    CapturedPage {
        origin_turn: Uuid,
        source_record: Box<Record>,
    },
    Original {
        origin_turn: Uuid,
        source_record: Box<Record>,
        expected: IndexKey,
    },
}

impl SourceAssociation {
    pub(super) fn source_record(&self) -> Option<&Record> {
        match self {
            Self::NoDocument => None,
            Self::CapturedPage { source_record, .. } | Self::Original { source_record, .. } => {
                Some(source_record)
            }
        }
    }

    pub(super) fn request_source(&self) -> Result<RequestSource> {
        let record_id = |record: &Record| -> Result<Uuid> {
            source_id(record).ok_or_else(|| ReceivingRefusal::OriginalUnavailable.into())
        };
        Ok(match self {
            Self::NoDocument => RequestSource::NoDocument,
            Self::CapturedPage {
                origin_turn,
                source_record,
            } => RequestSource::CapturedPage {
                origin_turn: *origin_turn,
                source_record: record_id(source_record)?,
            },
            Self::Original {
                origin_turn,
                source_record,
                expected,
            } => RequestSource::Original {
                origin_turn: *origin_turn,
                source_record: record_id(source_record)?,
                expected: expected.clone(),
            },
        })
    }
}

#[derive(Debug, PartialEq, Eq)]
pub enum ReceivingRefusal {
    InvalidBudget,
    InvalidRequest,
    InvalidHistory,
    InvalidSelection,
    OriginalUnavailable,
    AssociationMismatch,
    InvalidKey,
    RetrievalUnavailable,
    InvalidRetrieval,
    EncodedLimit,
    CounterUnavailable,
    TokenLimit { tokens: usize, limit: usize },
}
impl fmt::Display for ReceivingRefusal {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        // No request, history, source text, provider error or filesystem path.
        match self {
            Self::InvalidBudget => f.write_str("invalid receiving budget"),
            Self::InvalidRequest => f.write_str("invalid stored Reader request"),
            Self::InvalidHistory => f.write_str("receiving history unavailable or incomplete"),
            Self::InvalidSelection => f.write_str("invalid through-request history selection"),
            Self::OriginalUnavailable => f.write_str("original source identity unavailable"),
            Self::AssociationMismatch => f.write_str("original source association mismatch"),
            Self::InvalidKey => f.write_str("invalid independent source key"),
            Self::RetrievalUnavailable => {
                f.write_str("local source retrieval refused or unavailable")
            }
            Self::InvalidRetrieval => f.write_str("invalid local retrieval result"),
            Self::EncodedLimit => f.write_str("receiving encoded byte limit exhausted"),
            Self::CounterUnavailable => f.write_str("receiving token counter unavailable"),
            Self::TokenLimit { tokens, limit } => {
                write!(f, "receiving token limit exhausted: {tokens}/{limit}")
            }
        }
    }
}
impl std::error::Error for ReceivingRefusal {}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum FollowupMedia {
    All,
    BoundPage,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Frame {
    schema: u32,
    scope: String,
    conversation: Uuid,
    request: Turn,
    history: Vec<Turn>,
    selection: Option<TurnRange>,
    source: SourceAssociation,
    // This field is always present. Budget arithmetic replaces exactly `null`.
    retrieval: Option<Retrieved>,
    missing_media: Vec<Media>,
}

/// Only use after the ordinary historical evidence validator has admitted the frame.
pub(super) fn recorded_source(json: &str) -> Result<SourceAssociation> {
    Ok(serde_json::from_str::<Frame>(json)?.source)
}

pub struct FrozenRequestContext {
    frame: Frame,
    media_view: Option<ContextView>,
    #[cfg(all(target_os = "linux", feature = "installed-resident-output"))]
    pub(crate) handwritten: BTreeSet<Uuid>,
    encoded: String,
    tokens: usize,
}

/// Derive origins from the already admitted snapshot, independently of the
/// images selected for this particular model call.
pub(crate) fn handwritten_inputs(turns: &[Turn], records: &[Record]) -> BTreeSet<Uuid> {
    let capture = input_capture(records);
    turns
        .iter()
        .filter_map(|turn| capture(turn).map(|_| turn.id))
        .collect()
}

/// A displayed note and its source instruction have different text. Confirm
/// only the original request, paired with its actual retained editor image.
pub(crate) fn original_handwriting<'a>(
    question: &Turn,
    records: impl IntoIterator<Item = &'a Record>,
) -> Result<&'a super::ResidentCaptureHistory> {
    match input_capture(records)(question) {
        Some(Record::ResidentCapture(capture)) => Ok(capture),
        _ => anyhow::bail!("Original handwritten request unavailable"),
    }
}

#[cfg(all(target_os = "linux", feature = "installed-resident-output"))]
pub(crate) fn correction_stage(mode: &Mode) -> &'static str {
    match mode {
        Mode::Reader => "reader-handwriting-correction",
        Mode::Writer => "writer-handwriting-correction",
    }
}

#[cfg(all(target_os = "linux", feature = "installed-resident-output"))]
pub(crate) fn corrected_request(
    question: &Turn,
    message: &Turn,
    misread: &str,
    intended: &str,
) -> Result<String> {
    use anyhow::Context;
    super::SubmittedUser::require_reader(message)?;
    ensure!(
        question.role == Role::User
            && question.outcome == Outcome::Interpreted
            && question.conversation == message.conversation
            && question.sequence < message.sequence,
        "Not an earlier request in this conversation"
    );
    let text = message.text.as_deref().context("Missing clarification")?;
    ensure!(
        !misread.trim().is_empty()
            && !intended.trim().is_empty()
            && misread != intended
            && text.contains(intended),
        "Missing corrected wording in the submitted message"
    );
    let transcription = question.text.as_deref().context("Missing transcription")?;
    let start = transcription
        .find(misread)
        .context("Original words absent")?;
    ensure!(
        transcription.rfind(misread) == Some(start),
        "Ambiguous correction"
    );
    Ok(transcription.replacen(misread, intended, 1))
}

fn input_capture<'a>(
    records: impl IntoIterator<Item = &'a Record>,
) -> impl Fn(&Turn) -> Option<&'a Record> {
    let mut sources = BTreeMap::new();
    let mut prepared = BTreeMap::new();
    for record in records {
        let id = match record {
            Record::Turn(t)
                if t.role == Role::User
                    && t.mode == Mode::Writer
                    && t.outcome == Outcome::Prepared
                    && t.text.is_none() =>
            {
                prepared.insert(t.id, t);
                continue;
            }
            Record::ResidentCapture(c) => c.id,
            Record::Source(s) => s.id,
            Record::NormalizedText(s) => s.id,
            Record::ArchivedNormalizedSource(s) => s.id,
            _ => continue,
        };
        sources.insert(id, record);
    }
    move |turn| {
        if turn.role != Role::User || turn.outcome != Outcome::Interpreted {
            return None;
        }
        let source = *sources.get(turn.sources.first()?)?;
        let owns_ink = match turn.mode {
            Mode::Reader => match source {
                Record::ResidentCapture(c) => c.owns_reader_question(turn),
                Record::Source(image) => {
                    turn.id != crate::writer::stage(turn.exchange, "composer-user")
                        && turn.sources == [image.id]
                        && turn.text.as_deref().is_some_and(|s| !s.trim().is_empty())
                        && stock_question_image(image, turn)
                }
                _ => false,
            },
            Mode::Writer => return handwritten_writer(turn, source, &sources, &prepared),
        };
        owns_ink.then_some(source)
    }
}

fn handwritten_writer<'a>(
    turn: &Turn,
    source: &'a Record,
    sources: &BTreeMap<Uuid, &'a Record>,
    prepared: &BTreeMap<Uuid, &Turn>,
) -> Option<&'a Record> {
    let stage = |name| crate::writer::stage(turn.exchange, name);
    let user = stage("user");
    let owner = stage("source-capture");
    if (turn.id != user && turn.id != owner)
        || turn.text.as_deref().is_none_or(|s| s.trim().is_empty())
        || turn.correction_of.is_some()
    {
        return None;
    }

    let capture = |record: &Record| match record {
        Record::ResidentCapture(c) if c.conversation == turn.conversation => {
            Some((c.id, c.turn, c.before.document))
        }
        Record::Source(s)
            if s.conversation == turn.conversation
                && s.purpose == "writer-saved-source"
                && s.ordinal == 0
                && s.parent.is_none()
                && s.crop.is_none()
                && s.observation.evidence_procedure == super::settlement::STOCK_READER_ORIGIN
                && s.observation.capability_revision == super::settlement::STOCK_READER_ORIGIN =>
        {
            Some((s.id, s.turn, s.observation.document))
        }
        _ => None,
    };
    let ordinary = stage("source-evidence");
    if let Some((id, original, _)) = capture(source) {
        return (original == turn.id
            && (id == ordinary || (original == user && id == stage("fresh-capture"))))
        .then_some(source);
    }

    // Ordinary page and notebook drafts store the capture on a separate
    // preparation turn. The interpreted request owns the normalized source.
    if turn.id != user || turn.sources.len() != 1 {
        return None;
    }
    let document = match source {
        Record::NormalizedText(s) if s.turn == user && s.conversation == turn.conversation => {
            s.document.document
        }
        Record::ArchivedNormalizedSource(s)
            if s.turn == user && s.conversation == turn.conversation =>
        {
            s.document
        }
        _ => return None,
    };
    let t = prepared.get(&owner)?;
    let image = *sources.get(&ordinary)?;
    (t.exchange == turn.exchange
        && t.conversation == turn.conversation
        && t.sources == [ordinary]
        && capture(image) == Some((ordinary, owner, document)))
    .then_some(image)
}

impl fmt::Debug for FrozenRequestContext {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("FrozenRequestContext")
            .field("frame", &self.frame)
            .field("tokens", &self.tokens)
            .finish_non_exhaustive()
    }
}
impl FrozenRequestContext {
    pub(crate) fn media_view(&self) -> Result<&ContextView> {
        self.media_view
            .as_ref()
            .ok_or_else(|| ReceivingRefusal::InvalidHistory.into())
    }
    pub fn request(&self) -> &Turn {
        &self.frame.request
    }
    pub fn history(&self) -> &[Turn] {
        &self.frame.history
    }
    pub fn selection(&self) -> Option<TurnRange> {
        self.frame.selection
    }
    pub fn source(&self) -> &SourceAssociation {
        &self.frame.source
    }
    pub fn retrieval(&self) -> Option<&Retrieved> {
        self.frame.retrieval.as_ref()
    }
    pub fn missing_media(&self) -> &[Media] {
        &self.frame.missing_media
    }
    pub fn encoded_json(&self) -> &str {
        &self.encoded
    }
    /// Supplied caller count of the complete encoded frame, not a model window.
    pub fn counted_tokens(&self) -> usize {
        self.tokens
    }
}

struct Capped {
    bytes: Vec<u8>,
    limit: usize,
    exhausted: bool,
}
impl Write for Capped {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        if bytes.len() > self.limit.saturating_sub(self.bytes.len()) {
            self.exhausted = true;
            return Err(io::Error::other("receiving output bound"));
        }
        self.bytes.extend_from_slice(bytes);
        Ok(bytes.len())
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}
pub(super) fn encoded(value: &(impl Serialize + ?Sized), limit: usize) -> Result<String> {
    let mut out = Capped {
        bytes: Vec::new(),
        limit,
        exhausted: false,
    };
    if serde_json::to_writer(&mut out, value).is_err() {
        return Err(if out.exhausted {
            ReceivingRefusal::EncodedLimit
        } else {
            ReceivingRefusal::InvalidHistory
        }
        .into());
    }
    String::from_utf8(out.bytes).map_err(|_| ReceivingRefusal::InvalidHistory.into())
}
fn count(text: &str, counter: &impl Fn(&str) -> Result<usize>) -> Result<usize> {
    let count = counter(text).map_err(|_| ReceivingRefusal::CounterUnavailable)?;
    ensure!(count > 0, ReceivingRefusal::CounterUnavailable);
    Ok(count)
}

/// Structural replay only: no Provider and no invented historical tokenizer.
pub(super) fn validate_historical(
    json: &str,
    conversation: Uuid,
    request_turn: Uuid,
    budget: &ReceivingBudget,
    records: &[Record],
    binding: Option<&BindingReceipt>,
) -> Result<Vec<Media>> {
    validate_budget(budget)?;
    let mut frame: Frame = serde_json::from_str(json)?;
    ensure!(
        encoded(&frame, budget.max_encoded_bytes)? == json
            && frame.schema == 1
            && frame.scope == "ordinary-historical"
            && frame.conversation == conversation,
        "invalid historical frame encoding"
    );
    let request = records
        .iter()
        .find_map(|r| match r {
            Record::Turn(t) if t.id == request_turn => Some(t),
            _ => None,
        })
        .ok_or(ReceivingRefusal::InvalidRequest)?;
    ensure!(
        &frame.request == request
            && request.conversation == conversation
            && request.mode == Mode::Reader
            && request.role == Role::User
            && request.outcome == Outcome::Interpreted
            && request
                .text
                .as_ref()
                .is_some_and(|s| !s.trim().is_empty() && s.len() <= budget.context.max_text_bytes),
        ReceivingRefusal::InvalidRequest
    );
    if let Some(range) = frame.selection {
        ensure!(
            range.start <= request.sequence
                && request.sequence.checked_add(1) == Some(range.end_exclusive),
            ReceivingRefusal::InvalidSelection
        );
    }
    let allow_notebook = matches!(
        &frame.source,
        SourceAssociation::Original { source_record, .. }
            if matches!(source_record.as_ref(), Record::ArchivedNormalizedSource(_))
    );
    let choice = frame.source.request_source()?;
    ensure!(
        original(
            records,
            request,
            choice,
            budget.max_encoded_bytes,
            allow_notebook
        )? == frame.source,
        ReceivingRefusal::AssociationMismatch
    );
    if let Some(binding) = binding {
        ensure!(
            matches!(&frame.source, SourceAssociation::CapturedPage { origin_turn, source_record }
            if *origin_turn == request_turn && match source_record.as_ref() {
                Record::ResidentCapture(capture) =>
                    capture.correspondence.expected.document == binding.source.document
                        && capture.correspondence.expected.page == binding.source.page
                        && binding.observed_document == binding.source.document
                        && binding.observed_page != binding.source.page,
                Record::Source(image) => stock_captured_page_matches(image, request, binding),
                _ => false,
            }),
            ReceivingRefusal::AssociationMismatch
        );
    }
    let pending = binding.map(|binding| unconfirmed_reader_turns(records, binding));
    let purpose = binding.map_or(ContextPurpose::Model, |binding| {
        ContextPurpose::BoundReader(binding, pending.as_ref(), None)
    });
    let mut view = Ledger::context_records_for(
        records.to_vec(),
        frame.selection,
        &budget.context,
        None,
        |m| !frame.missing_media.contains(m),
        purpose,
    )?;
    ensure!(
        view.turns.last() == Some(request),
        ReceivingRefusal::InvalidHistory
    );
    view.turns.pop();
    ensure!(
        view.turns == frame.history,
        ReceivingRefusal::InvalidHistory
    );
    let mut source_ids = frame
        .history
        .iter()
        .chain(std::iter::once(request))
        .flat_map(|t| t.sources.iter().copied())
        .collect::<BTreeSet<_>>();
    if let Some(source_record) = frame.source.source_record() {
        source_ids.insert(source_id(source_record).ok_or(ReceivingRefusal::OriginalUnavailable)?);
    }
    let supplied = records
        .iter()
        .filter_map(source_id)
        .collect::<BTreeSet<_>>();
    ensure!(source_ids == supplied, "extra or absent historical source");
    let mut media = Vec::new();
    for record in records.iter().filter(|r| source_id(r).is_some()) {
        // Also verify source ownership against its referenced origin turn.
        let (owner, turn) = match record {
            Record::Source(s) => (s.conversation, s.turn),
            Record::Capture(s) => (s.conversation, s.turn),
            Record::LegacyCapture(s) => (s.conversation, s.turn),
            Record::DevelopmentCapture(s) => (s.conversation, s.turn),
            Record::ResidentCapture(s) => (s.conversation, s.turn),
            Record::ArchivedNormalizedSource(s) => (s.conversation, s.turn),
            _ => unreachable!(),
        };
        ensure!(owner == conversation && records.iter().any(|r| matches!(r, Record::Turn(t) if t.id == turn && t.sources.contains(&source_id(record).unwrap()))), "foreign historical source");
        for m in source_media(record)? {
            if !media.contains(&m) {
                media.push(m);
            }
        }
    }
    if let Some(source_record) = frame.source.source_record() {
        for m in source_media(source_record)? {
            if frame.missing_media.contains(&m) && !view.missing_media.contains(&m) {
                view.missing_media.push(m);
            }
        }
    }
    ensure!(
        view.missing_media == frame.missing_media,
        "contradictory historical missing media"
    );
    let retrieval = frame.retrieval.take();
    let base = encoded(&frame, budget.max_encoded_bytes)?;
    match (&frame.source, retrieval) {
        (SourceAssociation::NoDocument | SourceAssociation::CapturedPage { .. }, None) => {}
        (
            SourceAssociation::Original {
                expected,
                source_record,
                ..
            },
            Some(result),
        ) => {
            let text = request
                .text
                .as_deref()
                .ok_or(ReceivingRefusal::InvalidRequest)?;
            let words = crate::retrieval::terms(text);
            ensure!(
                text.len() <= 2048
                    && !text.contains('\0')
                    && !words.is_empty()
                    && words.len() <= 64,
                ReceivingRefusal::InvalidRequest
            );
            let room = budget
                .max_encoded_bytes
                .checked_sub(base.len())
                .and_then(|n| n.checked_add(4))
                .ok_or(ReceivingRefusal::EncodedLimit)?
                .min(budget.max_passage_bytes);
            ensure!(room >= 512, ReceivingRefusal::EncodedLimit);
            validate_retrieval(&result, expected, budget.max_passages, room)?;
            validate_notebook_locators(source_record, &result)?;
        }
        _ => return Err(ReceivingRefusal::InvalidRetrieval.into()),
    }
    Ok(media)
}
pub(super) fn validate_budget(budget: &ReceivingBudget) -> Result<usize> {
    let tokens = budget
        .context
        .provider_token_limit
        .ok_or(ContextRefusal::UnknownProviderBudget)?;
    ensure!(
        tokens > 0
            && (1..=64).contains(&budget.context.max_turns)
            && (1..=TEXT_BYTES).contains(&budget.context.max_text_bytes)
            && (512..=FRAME_BYTES).contains(&budget.max_encoded_bytes)
            && (1..=16).contains(&budget.max_passages)
            && (512..=RESULT_BYTES).contains(&budget.max_passage_bytes),
        ReceivingRefusal::InvalidBudget
    );
    Ok(tokens)
}
fn validate_key(key: &IndexKey) -> Result<()> {
    ensure!(
        !key.document.is_nil()
            && valid_digest(&key.source_sha256)
            && valid_digest(&key.normalized_sha256)
            && !key.extractor_revision.trim().is_empty()
            && key.extractor_revision.len() <= 128
            && !key.extractor_revision.chars().any(char::is_control),
        ReceivingRefusal::InvalidKey
    );
    Ok(())
}
pub(super) fn source_id(record: &Record) -> Option<Uuid> {
    match record {
        Record::ArchivedNormalizedSource(source) => Some(source.id),
        Record::Source(source) => Some(source.id),
        Record::Capture(source) => Some(source.id),
        Record::LegacyCapture(source) => Some(source.id),
        Record::DevelopmentCapture(source) => Some(source.id),
        Record::ResidentCapture(source) => Some(source.id),
        _ => None,
    }
}
pub(super) fn source_media(record: &Record) -> Result<Vec<Media>> {
    match record {
        Record::ArchivedNormalizedSource(source) => Ok(vec![source.media.clone()]),
        Record::Source(source) => Ok(std::iter::once(source.image.clone())
            .chain(source.parent.clone())
            .collect()),
        Record::Capture(source) => source.facts.media(),
        Record::LegacyCapture(source) => source.media(),
        Record::DevelopmentCapture(source) => source.media(),
        Record::ResidentCapture(source) => source.media(),
        _ => Err(ReceivingRefusal::OriginalUnavailable.into()),
    }
}
pub(super) fn stock_captured_page_matches(
    image: &super::ImageUse,
    request: &Turn,
    binding: &BindingReceipt,
) -> bool {
    let origin = super::settlement::STOCK_READER_ORIGIN;
    let observation = &image.observation;
    stock_question_image(image, request)
        && binding.conversation == request.conversation
        && binding.evidence_origin == origin
        && binding.source.evidence_procedure == origin
        && binding.source.capability_revision == origin
        && binding.acquisition.is_inserted()
        && observation.document == binding.source.document
        && observation.page == binding.source.page
        && binding.observed_document == observation.document
        && binding.observed_page != observation.page
}

fn stock_question_image(image: &super::ImageUse, request: &Turn) -> bool {
    let origin = super::settlement::STOCK_READER_ORIGIN;
    let observation = &image.observation;
    request.mode == Mode::Reader
        && request.role == Role::User
        && request.sources.contains(&image.id)
        && image.turn == request.id
        && image.conversation == request.conversation
        && observation.evidence_procedure == origin
        && observation.capability_revision == origin
        && observation
            .content_revision
            .as_deref()
            .is_some_and(valid_digest)
        && observation
            .order_revision
            .as_deref()
            .is_some_and(valid_digest)
        && image.purpose == "reader-saved-source"
        && image.ordinal == 0
        && image.parent.is_none()
        && image.parent_dimensions.is_none()
        && image.crop.is_none()
        && image.target.is_none()
        && image.width == 1404
        && image.height == 1872
        && image.image.media_type == "image/png"
}

pub(super) fn original(
    records: &[Record],
    request: &Turn,
    choice: RequestSource,
    cap: usize,
    allow_notebook: bool,
) -> Result<SourceAssociation> {
    let (origin_turn, source_record, expected) = match choice {
        RequestSource::NoDocument => return Ok(SourceAssociation::NoDocument),
        RequestSource::CapturedPage {
            origin_turn,
            source_record,
        } => (origin_turn, source_record, None),
        RequestSource::Original {
            origin_turn,
            source_record,
            expected,
        } => {
            validate_key(&expected)?;
            (origin_turn, source_record, Some(expected))
        }
    };
    let origin = records
        .iter()
        .find_map(|record| match record {
            Record::Turn(turn) if turn.id == origin_turn => Some(turn),
            _ => None,
        })
        .ok_or(ReceivingRefusal::OriginalUnavailable)?;
    ensure!(
        origin.conversation == request.conversation
            && origin.role == Role::User
            && origin.sequence <= request.sequence
            && origin.sources.contains(&source_record),
        ReceivingRefusal::AssociationMismatch
    );
    let record = records
        .iter()
        .find(|record| source_id(record) == Some(source_record))
        .ok_or(ReceivingRefusal::OriginalUnavailable)?;
    let Some(expected) = expected else {
        match record {
            Record::ResidentCapture(capture) => {
                capture.validate()?;
                ensure!(
                    capture.conversation == request.conversation && capture.turn == origin.id,
                    ReceivingRefusal::AssociationMismatch
                );
            }
            Record::Source(image) => {
                let bound = records.iter().find_map(|record| match record {
                    Record::Root(root) if root.id == request.conversation => root.binding,
                    _ => None,
                });
                ensure!(
                    records.iter().any(|record| matches!(record,
                        Record::Binding(binding) if Some(binding.id) == bound
                        && binding.id == Ledger::binding_id(binding.receipt.observed_document, binding.receipt.observed_page)
                        && binding.conversation == request.conversation
                        && stock_captured_page_matches(image, request, &binding.receipt)
                    )),
                    ReceivingRefusal::AssociationMismatch
                );
            }
            _ => return Err(ReceivingRefusal::OriginalUnavailable.into()),
        }
        encoded(record, cap)?;
        return Ok(SourceAssociation::CapturedPage {
            origin_turn,
            source_record: Box::new(record.clone()),
        });
    };
    let (conversation, turn, document) = match record {
        Record::Source(source) => (
            source.conversation,
            source.turn,
            source.observation.document,
        ),
        Record::Capture(source) => (
            source.conversation,
            source.turn,
            source.facts.source.document.value(),
        ),
        Record::ResidentCapture(source) => {
            (source.conversation, source.turn, source.before.document)
        }
        Record::ArchivedNormalizedSource(source) if allow_notebook => {
            source.validate()?;
            ensure!(
                source.format == crate::retrieval::SourceFormat::Notebook
                    && source.selection == super::TextScope::SuppliedNotebook
                    && notebook_key_matches(source, &expected),
                ReceivingRefusal::AssociationMismatch
            );
            (source.conversation, source.turn, source.document)
        }
        Record::DevelopmentCapture(source) => {
            let label = &source.expected_binding.document_id;
            let id = Uuid::parse_str(label).map_err(|_| ReceivingRefusal::OriginalUnavailable)?;
            ensure!(
                !id.is_nil() && id.to_string() == *label,
                ReceivingRefusal::OriginalUnavailable
            );
            (source.conversation, source.turn, id)
        }
        _ => return Err(ReceivingRefusal::OriginalUnavailable.into()),
    };
    ensure!(
        conversation == request.conversation && turn == origin.id && document == expected.document,
        ReceivingRefusal::AssociationMismatch
    );
    // Bound output before cloning potentially large caller/Store-owned metadata.
    encoded(record, cap)?;
    Ok(SourceAssociation::Original {
        origin_turn,
        source_record: Box::new(record.clone()),
        expected,
    })
}

fn validate_notebook_locators(source: &Record, result: &Retrieved) -> Result<()> {
    if matches!(source, Record::ArchivedNormalizedSource(_)) {
        ensure!(
            result
                .passages
                .iter()
                .all(|passage| passage.page.is_some() && passage.section.is_none()),
            ReceivingRefusal::InvalidRetrieval
        );
    }
    Ok(())
}

pub(super) fn notebook_key_matches(
    source: &super::ArchivedNormalizedSource,
    key: &IndexKey,
) -> bool {
    key.document == source.document
        && key.format == source.format
        && key.source_sha256 == source.source_sha256
        && key.extractor_revision == source.extractor_revision
        && key.normalized_sha256 == source.units_sha256
}

pub(super) fn validate_retrieval(
    result: &Retrieved,
    key: &IndexKey,
    count: usize,
    bytes: usize,
) -> Result<()> {
    ensure!(
        &result.source == key
            && result.passages.len() <= count
            && (result.passages.is_empty()
                || result.passages.iter().any(|passage| passage.direct_match))
            && (!result.passages.is_empty() || !result.budget_limited),
        ReceivingRefusal::InvalidRetrieval
    );
    let mut seen = BTreeSet::new();
    for passage in &result.passages {
        ensure!(
            passage.unit < 4096
                && passage.range[0] < passage.range[1]
                && passage.range[1] <= 512 * 1024
                && passage.range[1] - passage.range[0] == passage.text.len()
                && !passage.text.is_empty()
                && passage.text.len() <= bytes
                && !passage
                    .text
                    .chars()
                    .any(|ch| ch.is_control() && !matches!(ch, '\t' | '\n' | '\r'))
                && (passage.page.is_some() || passage.section.is_some())
                && passage.page.is_none_or(|page| page > 0)
                && passage
                    .section
                    .as_ref()
                    .is_none_or(|section| !section.trim().is_empty()
                        && section.len() <= 512
                        && !section.chars().any(char::is_control))
                && seen.insert((passage.unit, passage.range)),
            ReceivingRefusal::InvalidRetrieval
        );
        ensure!(
            result
                .passages
                .iter()
                .filter(|other| other.unit == passage.unit)
                .all(|other| other.page == passage.page && other.section == passage.section),
            ReceivingRefusal::InvalidRetrieval
        );
    }
    encoded(result, bytes)?;
    Ok(())
}

impl Ledger {
    /// One ordinary historical snapshot. No Source/Turn publication or dispatch.
    #[allow(clippy::too_many_arguments)]
    pub fn source_request_context(
        &self,
        conversation: Uuid,
        request_turn: Uuid,
        selection: Option<TurnRange>,
        source: RequestSource,
        budget: ReceivingBudget,
        retrieval: Option<&dyn Provider>,
        token_count: impl Fn(&str) -> Result<usize>,
    ) -> Result<FrozenRequestContext> {
        validate_budget(&budget)?;
        let records = self
            .inspect(conversation, false)
            .map_err(|_| ReceivingRefusal::InvalidHistory)?;
        self.assemble_request_context(
            conversation,
            request_turn,
            selection,
            source,
            budget,
            retrieval,
            token_count,
            records,
        )
    }
    /// Resolve a declaration inside the same validated records used for assembly.
    /// The returned frame is historical, not permission or unchanged current state.
    #[allow(clippy::too_many_arguments)]
    pub fn source_request_context_with_directive(
        &self,
        conversation: Uuid,
        request_turn: Uuid,
        selection: Option<TurnRange>,
        directive: SourceDirective,
        budget: ReceivingBudget,
        retrieval: Option<&dyn Provider>,
        token_count: impl Fn(&str) -> Result<usize>,
    ) -> Result<FrozenRequestContext> {
        validate_budget(&budget)?;
        let records = self
            .inspect(conversation, false)
            .map_err(|_| ReceivingRefusal::InvalidHistory)?;
        let source = resolution::for_frame(
            &records,
            conversation,
            request_turn,
            directive,
            false,
            false,
        )?;
        self.assemble_request_context(
            conversation,
            request_turn,
            selection,
            source,
            budget,
            retrieval,
            token_count,
            records,
        )
    }
    #[allow(clippy::too_many_arguments)]
    pub(super) fn assemble_request_context(
        &self,
        conversation: Uuid,
        request_turn: Uuid,
        selection: Option<TurnRange>,
        source: RequestSource,
        budget: ReceivingBudget,
        retrieval: Option<&dyn Provider>,
        token_count: impl Fn(&str) -> Result<usize>,
        records: Vec<Record>,
    ) -> Result<FrozenRequestContext> {
        self.assemble_ordinary_request_context(
            conversation,
            request_turn,
            selection,
            source,
            budget,
            retrieval,
            token_count,
            records,
            None,
            None,
            None,
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn assemble_ordinary_request_context(
        &self,
        conversation: Uuid,
        request_turn: Uuid,
        selection: Option<TurnRange>,
        source: RequestSource,
        budget: ReceivingBudget,
        retrieval: Option<&dyn Provider>,
        token_count: impl Fn(&str) -> Result<usize>,
        records: Vec<Record>,
        followup_media: Option<FollowupMedia>,
        verified_notebook: Option<&Media>,
        binding: Option<&BindingReceipt>,
    ) -> Result<FrozenRequestContext> {
        let bound_page = followup_media == Some(FollowupMedia::BoundPage);
        let bound_media = if bound_page {
            match &source {
                RequestSource::NoDocument => Vec::new(),
                RequestSource::CapturedPage { source_record, .. } => {
                    let record = records
                        .iter()
                        .find(|record| source_id(record) == Some(*source_record))
                        .ok_or(ReceivingRefusal::OriginalUnavailable)?;
                    source_media(record)?
                }
                RequestSource::Original { .. } => {
                    return Err(ReceivingRefusal::AssociationMismatch.into());
                }
            }
        } else {
            Vec::new()
        };
        let mut context = Self::assemble_request_data(
            conversation,
            request_turn,
            selection,
            source,
            budget,
            retrieval,
            token_count,
            records,
            "ordinary-historical",
            followup_media == Some(FollowupMedia::All),
            verified_notebook.is_some(),
            binding,
            None,
            |media| {
                // Keep the existing historical frame for replay. Its
                // missing-media list records failures only within the
                // media this answer actually needs to open.
                (bound_page && !bound_media.contains(media))
                    || verified_notebook == Some(media)
                    || self
                        .store
                        .open_object(&ObjectRef {
                            sha256: media.sha256.clone(),
                            bytes: media.bytes,
                        })
                        .is_ok()
            },
        )?;
        if let Some(view) = context.media_view.as_mut() {
            // The target uses are frozen with the frame. Resolve only their
            // exact historical objects, as the ordinary image path does.
            self.complete_target_view(view)?;
        }
        Ok(context)
    }

    /// Only the live Attempt can construct this admitted data view. It carries
    /// no authority to submit a model request or publish a result.
    #[cfg(target_os = "linux")]
    pub(crate) fn selected_researched_context(
        admitted: &crate::workflow::ResearchContext,
        budget: ReceivingBudget,
        retrieval: &dyn Provider,
        token_count: impl Fn(&str) -> Result<usize>,
    ) -> Result<FrozenRequestContext> {
        Self::assemble_request_data(
            admitted.conversation(),
            admitted.request_turn(),
            None,
            RequestSource::Original {
                origin_turn: admitted.request_turn(),
                source_record: admitted.capture(),
                expected: admitted.index_key().clone(),
            },
            budget,
            Some(retrieval),
            token_count,
            admitted.records().to_vec(),
            "selected-historical",
            false,
            false,
            None,
            None,
            |media| admitted.media_available(media),
        )
    }

    #[cfg(all(target_os = "linux", feature = "installed-resident-output"))]
    pub(crate) fn stock_research_range(
        records: &[Record],
        binding: &BindingReceipt,
        request: &Turn,
        budget: &ContextBudget,
    ) -> Result<TurnRange> {
        Self::bound_reader_range(records, binding, request, budget, None)
    }

    #[cfg(all(target_os = "linux", feature = "installed-resident-output"))]
    fn bound_reader_range(
        records: &[Record],
        binding: &BindingReceipt,
        request: &Turn,
        budget: &ContextBudget,
        reviewed_draft: Option<&Turn>,
    ) -> Result<TurnRange> {
        use anyhow::Context;

        let pending = unconfirmed_reader_turns(records, binding);
        let purpose = ContextPurpose::BoundReader(binding, Some(&pending), reviewed_draft);
        let turns = Self::recent_context_turns(records, purpose, budget, |turns| {
            Ok(turns
                .iter()
                .filter_map(|turn| turn.text.as_deref())
                .map(str::len)
                .sum())
        })?;
        ensure!(
            turns.last() == Some(request),
            "Stock Reader research turn changed"
        );
        Ok(TurnRange {
            start: turns
                .first()
                .context("Stock Reader research history absent")?
                .sequence,
            end_exclusive: request
                .sequence
                .checked_add(1)
                .context("Stock Reader history overflow")?,
        })
    }

    /// The selected stock source is a saved page capture. This supplies no
    /// document index and does not give the frozen data view dispatch authority.
    #[cfg(all(target_os = "linux", feature = "installed-resident-output"))]
    pub(crate) fn selected_stock_research_context(
        request: &Turn,
        capture: Uuid,
        binding: &BindingReceipt,
        records: Vec<Record>,
        media: &[crate::storage::ObjectRef],
    ) -> Result<FrozenRequestContext> {
        Self::selected_bound_reader_context(
            request,
            RequestSource::CapturedPage {
                origin_turn: request.id,
                source_record: capture,
            },
            binding,
            records,
            media,
            None,
        )
    }

    #[cfg(all(target_os = "linux", feature = "installed-resident-output"))]
    pub(super) fn selected_bound_reader_context(
        request: &Turn,
        source: RequestSource,
        binding: &BindingReceipt,
        records: Vec<Record>,
        media: &[crate::storage::ObjectRef],
        reviewed_draft: Option<&Turn>,
    ) -> Result<FrozenRequestContext> {
        let context = ContextBudget {
            max_text_bytes: 24 * 1024,
            max_turns: 7,
            provider_token_limit: Some(96 * 1024),
        };
        if let Some(draft) = reviewed_draft {
            ensure!(
                draft.conversation == binding.conversation
                    && draft.conversation == request.conversation
                    && draft.sequence < request.sequence
                    && draft.role == Role::Assistant
                    && draft.mode == Mode::Writer
                    && draft.outcome == Outcome::Generated
                    && records
                        .iter()
                        .any(|record| matches!(record, Record::Turn(turn) if turn == draft)),
                ReceivingRefusal::InvalidHistory
            );
        }
        let range = Self::bound_reader_range(&records, binding, request, &context, reviewed_draft)?;
        Self::assemble_request_data(
            request.conversation,
            request.id,
            Some(range),
            source,
            ReceivingBudget {
                context,
                max_encoded_bytes: 96 * 1024,
                max_passage_bytes: 16 * 1024,
                max_passages: 8,
                neighbors: false,
            },
            None,
            |text| Ok(text.len()),
            records,
            "selected-historical",
            false,
            false,
            Some(binding),
            reviewed_draft,
            |reference| {
                media.iter().any(|object| {
                    object.sha256 == reference.sha256 && object.bytes == reference.bytes
                })
            },
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn assemble_request_data(
        conversation: Uuid,
        request_turn: Uuid,
        selection: Option<TurnRange>,
        source: RequestSource,
        budget: ReceivingBudget,
        retrieval: Option<&dyn Provider>,
        token_count: impl Fn(&str) -> Result<usize>,
        records: Vec<Record>,
        scope: &str,
        keep_media: bool,
        allow_notebook: bool,
        binding: Option<&BindingReceipt>,
        reviewed_draft: Option<&Turn>,
        media_available: impl Fn(&Media) -> bool,
    ) -> Result<FrozenRequestContext> {
        let token_limit = validate_budget(&budget)?;
        let request = records
            .iter()
            .find_map(|record| match record {
                Record::Turn(turn) if turn.id == request_turn => Some(turn),
                _ => None,
            })
            .ok_or(ReceivingRefusal::InvalidRequest)?;
        ensure!(
            request.conversation == conversation
                && request.mode == Mode::Reader
                && request.role == Role::User
                && request.outcome == Outcome::Interpreted
                && request
                    .text
                    .as_ref()
                    .is_some_and(|text| !text.trim().is_empty()
                        && text.len() <= budget.context.max_text_bytes),
            ReceivingRefusal::InvalidRequest
        );
        if let Some(range) = selection {
            ensure!(
                range.start <= request.sequence
                    && request.sequence.checked_add(1) == Some(range.end_exclusive),
                ReceivingRefusal::InvalidSelection
            );
        }
        let association = original(
            &records,
            request,
            source,
            budget.max_encoded_bytes,
            allow_notebook,
        )?;
        if matches!(association, SourceAssociation::Original { .. }) {
            let text = request
                .text
                .as_ref()
                .ok_or(ReceivingRefusal::InvalidRequest)?;
            ensure!(
                text.len() <= 2048 && !text.contains('\0'),
                ReceivingRefusal::InvalidRequest
            );
            let words = crate::retrieval::terms(text);
            ensure!(
                !words.is_empty() && words.len() <= 64,
                ReceivingRefusal::InvalidRequest
            );
            ensure!(retrieval.is_some(), ReceivingRefusal::RetrievalUnavailable);
        }
        let request = request.clone();
        let through: Vec<_> = records
            .into_iter()
            .filter(
                |record| !matches!(record, Record::Turn(turn) if turn.sequence > request.sequence),
            )
            .collect();
        let pending = binding.map(|binding| unconfirmed_reader_turns(&through, binding));
        let purpose = binding.map_or(ContextPurpose::Model, |binding| {
            ContextPurpose::BoundReader(binding, pending.as_ref(), reviewed_draft)
        });
        let mut view = Self::context_records_for(
            through,
            selection,
            &budget.context,
            Some(&|turns| count(&encoded(turns, budget.max_encoded_bytes)?, &token_count)),
            &media_available,
            purpose,
        )?;
        ensure!(
            view.turns.last().is_some_and(|turn| turn == &request),
            ReceivingRefusal::InvalidHistory
        );
        view.turns.pop();
        if let Some(source_record) = association.source_record() {
            if let Record::ArchivedNormalizedSource(archive) = source_record {
                if !view
                    .archived_sources
                    .iter()
                    .any(|source| source.id == archive.id)
                {
                    view.archived_sources.push((**archive).clone());
                }
            }
            for media in source_media(source_record)? {
                if !media_available(&media) && !view.missing_media.contains(&media) {
                    view.missing_media.push(media);
                }
            }
        }
        // Preserve origins from the pinned history before moving its turns
        // into the frame and discarding the independent media view.
        #[cfg(all(target_os = "linux", feature = "installed-resident-output"))]
        let handwritten = binding
            .map(|_| std::mem::take(&mut view.handwritten))
            .unwrap_or_default();
        let mut frame = Frame {
            schema: 1,
            scope: scope.into(),
            conversation,
            request,
            history: if keep_media {
                view.turns.clone()
            } else {
                std::mem::take(&mut view.turns)
            },
            selection,
            source: association,
            retrieval: None,
            missing_media: if keep_media {
                view.missing_media.clone()
            } else {
                std::mem::take(&mut view.missing_media)
            },
        };
        let base = encoded(&frame, budget.max_encoded_bytes)?;
        let serialized = if let SourceAssociation::Original {
            expected,
            source_record,
            ..
        } = &frame.source
        {
            let room = budget
                .max_encoded_bytes
                .checked_sub(base.len())
                .and_then(|room| room.checked_add(4))
                .ok_or(ReceivingRefusal::EncodedLimit)?;
            let room = room.min(budget.max_passage_bytes);
            ensure!(room >= 512, ReceivingRefusal::EncodedLimit);
            let result = retrieval
                .ok_or(ReceivingRefusal::RetrievalUnavailable)?
                .query(
                    expected,
                    frame
                        .request
                        .text
                        .as_deref()
                        .ok_or(ReceivingRefusal::InvalidRequest)?,
                    budget.max_passages,
                    room,
                    budget.neighbors,
                )
                .map_err(|_| ReceivingRefusal::RetrievalUnavailable)?;
            validate_retrieval(&result, expected, budget.max_passages, room)?;
            validate_notebook_locators(source_record, &result)?;
            frame.retrieval = Some(result);
            encoded(&frame, budget.max_encoded_bytes)?
        } else {
            base
        };
        let tokens = count(&serialized, &token_count)?;
        ensure!(
            tokens <= token_limit,
            ReceivingRefusal::TokenLimit {
                tokens,
                limit: token_limit
            }
        );
        Ok(FrozenRequestContext {
            frame,
            media_view: keep_media.then_some(view),
            #[cfg(all(target_os = "linux", feature = "installed-resident-output"))]
            handwritten,
            encoded: serialized,
            tokens,
        })
    }
}
