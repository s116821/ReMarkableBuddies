//! Durable resident effect attempts, distinct from qualified page bindings.
//! Native replies remain historical. No runtime activation or Reader write path
//! is installed by this module; Supervisor and acquisition qualification remain
//! separate. Stored attempts never refresh synthetic Platform observations.
use crate::storage::{files, Store, Uuid};
use anyhow::{bail, ensure, Context, Result};
use base64::{engine::general_purpose::STANDARD, Engine};
use remarkable_open_sdk::native_adapter::{
    Command, Frame, HistoricalFrame, Message, Reply, MAX_FRAME,
};
use serde::{Deserialize, Serialize};
use std::path::Path;

#[cfg(feature = "development-native-close")]
pub(crate) mod ordinary_close;
#[cfg(feature = "development-native-close")]
pub(crate) mod ordinary_reopen;

const JOURNAL_FILE: &str = "native-insertion-attempts-v1.json";
const MAX_JOURNAL: usize = 8 * 1024 * 1024;
const MAX_ATTEMPTS: usize = 1024;

#[cfg(test)]
#[derive(Clone, Copy, PartialEq)]
enum PublicationPoint {
    Reservation,
    Outcome,
    AfterOutcome,
}
#[cfg(test)]
thread_local! {
    static PUBLICATION_FAULT: std::cell::Cell<Option<PublicationPoint>> = const { std::cell::Cell::new(None) };
    static AFTER_OUTCOME: std::cell::RefCell<Option<Box<dyn FnOnce()>>> = const { std::cell::RefCell::new(None) };
    static ATTEMPT_DECODES: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}
#[cfg(all(test, target_os = "linux"))]
pub(super) fn after_next_outcome(action: impl FnOnce() + 'static) {
    AFTER_OUTCOME.with(|slot| {
        assert!(slot.borrow().is_none());
        *slot.borrow_mut() = Some(Box::new(action));
    });
}
#[cfg(test)]
fn publication_fault(point: PublicationPoint) -> Result<()> {
    PUBLICATION_FAULT.with(|fault| {
        if fault.get() == Some(point) {
            fault.set(None);
            bail!("owned journal publication fault");
        }
        Ok(())
    })
}

#[cfg(all(test, target_os = "linux"))]
pub(super) fn fail_next_outcome_publication(after: bool) {
    PUBLICATION_FAULT.with(|fault| {
        fault.set(Some(if after {
            PublicationPoint::AfterOutcome
        } else {
            PublicationPoint::Outcome
        }))
    });
}

#[derive(Clone, Debug)]
pub struct HistoricalAttempt {
    pub conversation: Uuid,
    /// Original wire request, or a scene comparison projection when
    /// `composer_omitted()` is true. Projection bytes are not wire evidence.
    pub request: HistoricalFrame,
    /// A local client proof, never reconstructed from lack of a native reply.
    pub known_not_dispatched: bool,
    pub reply: Option<Reply>,
    draft_superseded: bool,
    history: Option<HistorySave>,
}

// The SDK receipt and the independent save are different facts. Earlier
// journals (and non-history effects) do not carry a comparison baseline.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct HistorySave {
    original_sha256: String,
    shorter_sha256: String,
    // Equality with original_sha256 records an unchanged disk image after
    // editor replacement. It makes no claim about dispatch or the live reply.
    saved_sha256: Option<String>,
    // Present only when the stored frame omits a nonempty composer. The
    // response identifies the transmitted request by this original digest.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    composer_omitted_request_sha256: Option<[u8; 32]>,
}

#[cfg(any(all(target_os = "linux", feature = "installed-resident-output"), test))]
impl HistorySave {
    pub(super) fn new(original_sha256: String, shorter_sha256: String) -> Self {
        Self {
            original_sha256,
            shorter_sha256,
            saved_sha256: None,
            composer_omitted_request_sha256: None,
        }
    }
}

#[derive(Clone, Serialize, Deserialize, PartialEq)]
#[serde(tag = "state", rename_all = "kebab-case", deny_unknown_fields)]
enum Outcome {
    Reserved {},
    NotDispatched {},
    HistoricalReply { frame: String },
    // A later explicit edit replaces this draft, without claiming that its
    // original clear succeeded. Preserve an indeterminate wire reply verbatim.
    SupersededDraft { by: Uuid, frame: Option<String> },
}
#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Attempt {
    conversation: Uuid,
    frame: String,
    sha256: String,
    outcome: Outcome,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    history: Option<HistorySave>,
}
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct State {
    format: u32,
    actor: Uuid,
    attempts: Vec<Attempt>,
}
fn decode(encoded: &str) -> Result<HistoricalFrame> {
    ensure!(
        encoded.len() <= (MAX_FRAME + 4).div_ceil(3) * 4,
        "native frame exceeds bound"
    );
    let bytes = STANDARD
        .decode(encoded)
        .context("invalid native frame encoding")?;
    ensure!(
        bytes.len() >= 4 && bytes.len() <= MAX_FRAME + 4,
        "invalid native frame length"
    );
    ensure!(
        u32::from_be_bytes(bytes[..4].try_into().unwrap()) as usize == bytes.len() - 4,
        "native frame prefix mismatch"
    );
    let frame =
        HistoricalFrame::decode(&bytes).map_err(|_| anyhow::anyhow!("invalid native frame"))?;
    ensure!(
        STANDARD.encode(frame.encoded()) == encoded,
        "noncanonical native frame"
    );
    Ok(frame)
}
#[cfg(any(target_os = "linux", test, feature = "development-native-close"))]
fn encode(frame: &Frame) -> Result<String> {
    Ok(STANDARD.encode(
        frame
            .encode()
            .map_err(|_| anyhow::anyhow!("invalid native frame"))?,
    ))
}
#[cfg(any(target_os = "linux", test, feature = "development-native-close"))]
fn digest(frame: &Frame) -> Result<String> {
    Ok(crate::storage::digest(
        &frame
            .encode()
            .map_err(|_| anyhow::anyhow!("invalid native frame"))?,
    ))
}
fn validate_reply(
    original: &HistoricalFrame,
    transmitted_sha256: [u8; 32],
    response: &HistoricalFrame,
) -> Result<Reply> {
    ensure!(
        original.wire_revision() == response.wire_revision(),
        "native reply revision mismatch"
    );
    let request = original.frame();
    let reply = response.frame();
    ensure!(
        request.scope == reply.scope
            && request.sequence == reply.sequence
            && request.operation == reply.operation,
        "native reply scope mismatch"
    );
    let Message::Response {
        request_sha256,
        reply,
    } = &reply.message
    else {
        bail!("expected native response")
    };
    ensure!(
        transmitted_sha256 == *request_sha256,
        "native reply digest mismatch"
    );
    let Message::Request(command) = &request.message else {
        bail!("expected native effect")
    };
    match (command, reply) {
        (_, Reply::Rejected(_) | Reply::Indeterminate) => {}
        (
            Command::InsertAfter(insertion),
            Reply::InsertionObserved {
                target,
                after_order,
            },
        ) => {
            ensure!(
                target.document == insertion.source.page().document
                    && target.page == insertion.target
                    && *after_order == insertion.expected_after_order(),
                "native insertion reply mismatch"
            );
        }
        (Command::SelectAdjacent(selection), Reply::TargetObserved(actual)) => {
            ensure!(
                actual.page().document == selection.expected.page().document
                    && actual.page().page == selection.target
                    && actual.order() == selection.expected.order(),
                "native selection reply mismatch"
            );
        }
        (
            Command::AcknowledgeDraft { retained: true, .. },
            Reply::DraftPreserved | Reply::DraftCleared,
        ) => {}
        (Command::InsertText(_), Reply::TextInserted)
        | (Command::RemoveText(_), Reply::TextRemoved) => {}
        _ => bail!("wrong native effect response"),
    }
    Ok(reply.clone())
}
impl Attempt {
    fn historical(&self) -> Result<HistoricalAttempt> {
        #[cfg(test)]
        ATTEMPT_DECODES.set(ATTEMPT_DECODES.get() + 1);
        ensure!(!self.conversation.is_nil(), "nil native conversation");
        let request = decode(&self.frame)?;
        ensure!(
            matches!(
                request.frame().message,
                Message::Request(
                    Command::InsertAfter(_)
                        | Command::SelectAdjacent(_)
                        | Command::InsertText(_)
                        | Command::RemoveText(_)
                )
            ) || is_retained_ack(request.frame()),
            "journal contains unsupported effect"
        );
        ensure!(
            crate::storage::digest(request.encoded()) == self.sha256,
            "native attempt digest mismatch"
        );
        let transmitted_sha256 = self
            .history
            .as_ref()
            .and_then(|proof| proof.composer_omitted_request_sha256);
        if let Some(transmitted_sha256) = transmitted_sha256 {
            let span = match &request.frame().message {
                Message::Request(Command::RemoveText(span) | Command::InsertText(span)) => span,
                _ => bail!("composer projection requires a history text edit"),
            };
            ensure!(
                span.before == format!("{}\n\n", crate::conversation_layout::CONVERSATION_TITLE)
                    && transmitted_sha256 != request.fingerprint(),
                "invalid history composer projection"
            );
        }
        let reply = match &self.outcome {
            Outcome::HistoricalReply { frame }
            | Outcome::SupersededDraft {
                frame: Some(frame), ..
            } => Some(validate_reply(
                &request,
                transmitted_sha256.unwrap_or_else(|| request.fingerprint()),
                &decode(frame)?,
            )?),
            _ => None,
        };
        if let Outcome::SupersededDraft { by, .. } = &self.outcome {
            ensure!(
                is_retained_ack(request.frame())
                    && !by.is_nil()
                    && by.as_bytes() != request.frame().operation.0.as_bytes()
                    && matches!(reply, None | Some(Reply::Indeterminate)),
                "Invalid superseded draft"
            );
        }
        let attempt = HistoricalAttempt {
            conversation: self.conversation,
            request,
            known_not_dispatched: matches!(self.outcome, Outcome::NotDispatched {}),
            draft_superseded: matches!(self.outcome, Outcome::SupersededDraft { .. }),
            reply,
            history: self.history.clone(),
        };
        if let Some(proof) = &attempt.history {
            let valid = |s: &str| s.len() == 64 && s.bytes().all(|b| b.is_ascii_hexdigit());
            ensure!(
                matches!(
                    attempt.request.frame().message,
                    Message::Request(Command::RemoveText(_) | Command::InsertText(_))
                ) && valid(&proof.original_sha256)
                    && valid(&proof.shorter_sha256)
                    && proof
                        .saved_sha256
                        .as_deref()
                        .is_none_or(|s| !attempt.known_no_effect() && valid(s)),
                "invalid history save evidence"
            );
        }
        Ok(attempt)
    }
}
fn is_retained_ack(frame: &Frame) -> bool {
    matches!(&frame.message, Message::Request(Command::AcknowledgeDraft { draft, retained: true })
        if *draft == frame.operation)
}

fn is_editor_effect(frame: &Frame) -> bool {
    is_retained_ack(frame)
        || matches!(
            &frame.message,
            Message::Request(Command::InsertText(_) | Command::RemoveText(_))
        )
}

impl HistoricalAttempt {
    pub fn composer_omitted(&self) -> bool {
        self.history
            .as_ref()
            .is_some_and(|proof| proof.composer_omitted_request_sha256.is_some())
    }

    fn known_no_effect(&self) -> bool {
        self.known_not_dispatched || matches!(self.reply, Some(Reply::Rejected(_)))
    }
    #[cfg(target_os = "linux")]
    pub(super) fn possible_insertion(
        &self,
    ) -> Option<&remarkable_open_sdk::native_adapter::InsertAfter> {
        match &self.request.frame().message {
            Message::Request(Command::InsertAfter(insertion)) if !self.known_no_effect() => {
                Some(insertion)
            }
            _ => None,
        }
    }

    fn editor_effect_resolved(&self) -> bool {
        if let Some(history) = &self.history {
            return self.known_no_effect() || history.saved_sha256.is_some();
        }
        self.draft_superseded
            || self.known_no_effect()
            || matches!(
                self.reply,
                Some(
                    Reply::DraftCleared
                        | Reply::DraftPreserved
                        | Reply::TextInserted
                        | Reply::TextRemoved
                )
            )
    }

    fn permits_followup(&self, next: &Frame) -> bool {
        if is_editor_effect(self.request.frame()) {
            return self.editor_effect_resolved();
        }
        if self.known_no_effect() {
            return true;
        }
        let target = match &self.reply {
            Some(Reply::InsertionObserved { target, .. }) => *target,
            Some(Reply::TargetObserved(facts)) => facts.page(),
            _ => return false,
        };
        matches!(&next.message,
            Message::Request(Command::SelectAdjacent(selection))
            if selection.expected.page().document == target.document && selection.target == target.page)
    }
}
impl State {
    fn validate(&self, actor: Uuid) -> Result<Vec<HistoricalAttempt>> {
        ensure!(
            matches!(self.format, 1..=4) && self.actor == actor && !actor.is_nil(),
            "native journal owner/schema mismatch"
        );
        ensure!(
            self.attempts.len() <= MAX_ATTEMPTS,
            "native journal capacity exceeded"
        );
        let history = self
            .attempts
            .iter()
            .map(Attempt::historical)
            .collect::<Result<Vec<_>>>()?;
        self.check_reservations(&history)?;
        Ok(history)
    }

    fn check_reservations(&self, history: &[HistoricalAttempt]) -> Result<()> {
        let mut operations = std::collections::HashSet::new();
        // Editor edits and navigation have independent effect reservations.
        let mut reserved = std::collections::HashMap::<(Uuid, bool), &HistoricalAttempt>::new();
        for value in history {
            ensure!(
                !value.composer_omitted() || self.format >= 4,
                "History composer projection requires journal format 4"
            );
            ensure!(
                !value.draft_superseded || self.format >= 3,
                "Superseded draft requires journal format 3"
            );
            ensure!(
                self.format >= 2
                    || matches!(
                        value.request.frame().message,
                        Message::Request(Command::InsertAfter(_))
                    ),
                "native effect requires journal format 2"
            );
            ensure!(
                operations.insert(value.request.frame().operation),
                "duplicate native operation"
            );
            let reservation = (value.conversation, is_editor_effect(value.request.frame()));
            if let Some(prior) = reserved.get(&reservation) {
                ensure!(
                    prior.permits_followup(value.request.frame()),
                    "native attempt violates prior conversation reservation"
                );
            }
            if !value.known_no_effect() {
                reserved.insert(reservation, value);
            }
        }
        Ok(())
    }
}
fn load_validated(path: &Path, actor: Uuid) -> Result<(State, Vec<HistoricalAttempt>)> {
    files::safe_path(path)?;
    let state = match std::fs::symlink_metadata(path) {
        Ok(_) => files::json(path, MAX_JOURNAL as u64)?,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => State {
            format: 2,
            actor,
            attempts: Vec::new(),
        },
        Err(error) => return Err(error.into()),
    };
    let history = state.validate(actor)?;
    Ok((state, history))
}
#[cfg(any(all(target_os = "linux", feature = "installed-resident-output"), test))]
fn persist(path: &Path, state: &State) -> Result<()> {
    state.validate(state.actor)?;
    write_validated(path, state)
}
#[cfg(any(target_os = "linux", test))]
fn write_validated(path: &Path, state: &State) -> Result<()> {
    let bytes = serde_json::to_vec(state)?;
    ensure!(
        bytes.len() <= MAX_JOURNAL,
        "native journal byte capacity exceeded"
    );
    if path.try_exists()? {
        files::atomic(path, &bytes)
    } else {
        files::create_identity(path, state)
    }
}

#[cfg(all(target_os = "linux", feature = "installed-resident-output"))]
pub(super) fn require_draft_available(store: &Store, conversation: Uuid) -> Result<()> {
    check_draft_available(store, conversation, None)
}

#[cfg(all(target_os = "linux", feature = "installed-resident-output"))]
pub(super) fn check_draft_available(
    store: &Store,
    conversation: Uuid,
    replacing: Option<Uuid>,
) -> Result<()> {
    let history = attempts(store)?;
    ensure!(history.len() < MAX_ATTEMPTS, "Native journal is full");
    for prior in history {
        if prior.conversation == conversation && is_editor_effect(prior.request.frame()) {
            ensure!(
                prior.editor_effect_resolved()
                    || (is_retained_ack(prior.request.frame())
                        && replacing.is_some_and(
                            |op| op.as_bytes() == prior.request.frame().operation.0.as_bytes()
                        )),
                "An earlier editor effect is unresolved"
            );
        }
    }
    Ok(())
}

/// Only a new, different Submit in the same verified editor can replace the
/// prior draft. Leave both navigation and all other editor operations alone.
#[cfg(any(all(target_os = "linux", feature = "installed-resident-output"), test))]
pub(super) fn supersede_draft_clear(
    store: &Store,
    conversation: Uuid,
    previous: Uuid,
    next: Uuid,
) -> Result<()> {
    store.with_owned_local_io(|root, actor| {
        let path = root.join(JOURNAL_FILE);
        let (mut state, history) = load_validated(&path, actor)?;
        let Some(index) = history.iter().position(|entry| {
            entry.conversation == conversation
                && is_retained_ack(entry.request.frame())
                && entry.request.frame().operation.0.as_bytes() == previous.as_bytes()
                && !entry.editor_effect_resolved()
        }) else {
            return Ok(());
        };
        let frame = match &state.attempts[index].outcome {
            Outcome::Reserved {} => None,
            Outcome::HistoricalReply { frame } => Some(frame.clone()),
            _ => bail!("Draft clear already resolved"),
        };
        state.format = state.format.max(3);
        state.attempts[index].outcome = Outcome::SupersededDraft { by: next, frame };
        persist(&path, &state)
    })
}

/// Verify a later disk image outside the store lock, then attach evidence
/// only to the original outstanding edit. Never synthesize an SDK reply.
#[cfg(any(all(target_os = "linux", feature = "installed-resident-output"), test))]
pub(super) fn settle_history(
    store: &Store,
    conversation: Uuid,
    expected: Option<remarkable_open_sdk::OperationId>,
    verify: impl FnOnce(&Frame, &str, &str, bool) -> Result<String>,
) -> Result<()> {
    let Some(prior) = attempts(store)?.into_iter().find(|entry| {
        entry.conversation == conversation
            && entry.history.is_some()
            && !entry.editor_effect_resolved()
    }) else {
        ensure!(expected.is_none(), "History edit reservation missing");
        return Ok(());
    };
    let frame = prior.request.frame();
    ensure!(
        expected.is_none_or(|op| op == frame.operation),
        "History edit operation changed"
    );
    let baseline = prior
        .history
        .as_ref()
        .context("Missing history comparison")?;
    let saved = verify(
        frame,
        &baseline.original_sha256,
        &baseline.shorter_sha256,
        prior.composer_omitted(),
    )?;
    store.with_owned_local_io(|root, actor| {
        let path = root.join(JOURNAL_FILE);
        let (mut state, history) = load_validated(&path, actor)?;
        let index = history
            .iter()
            .position(|entry| {
                entry.conversation == conversation
                    && entry.request.encoded() == prior.request.encoded()
                    && !entry.editor_effect_resolved()
            })
            .context("History reservation changed during save")?;
        let proof = state.attempts[index]
            .history
            .as_mut()
            .context("History baseline absent")?;
        ensure!(proof == baseline, "History baseline changed");
        proof.saved_sha256 = Some(saved);
        persist(&path, &state)
    })
}

/// Read-only historical inspection. Missing evidence grants no effect authority.
pub fn attempts(store: &Store) -> Result<Vec<HistoricalAttempt>> {
    store.with_owned_local_io(|root, actor| {
        let (_, history) = load_validated(&root.join(JOURNAL_FILE), actor)?;
        Ok(history)
    })
}

#[cfg(any(target_os = "linux", test))]
fn reserve(
    store: &Store,
    conversation: Uuid,
    request: &Frame,
    expected: [u8; 32],
    mut history: Option<HistorySave>,
) -> Result<()> {
    ensure!(
        request.fingerprint().ok() == Some(expected),
        "journal callback digest mismatch"
    );
    let mut projection = std::borrow::Cow::Borrowed(request);
    if let Some(proof) = &mut history {
        let span = match &mut projection.to_mut().message {
            Message::Request(Command::RemoveText(span) | Command::InsertText(span)) => span,
            _ => bail!("history save requires a history text edit"),
        };
        let title_line = format!("{}\n", crate::conversation_layout::CONVERSATION_TITLE);
        let composer = span
            .before
            .strip_prefix(&title_line)
            .and_then(|rest| rest.strip_suffix('\n'))
            .context("history text edit requires a composer boundary")?;
        if !composer.is_empty() {
            span.before = format!("{title_line}\n");
            proof.composer_omitted_request_sha256 = Some(expected);
        }
    }
    let attempt = Attempt {
        conversation,
        frame: encode(&projection)?,
        sha256: digest(&projection)?,
        outcome: Outcome::Reserved {},
        history,
    };
    let next = attempt.historical()?;
    store.with_owned_local_io(|root, actor| {
        let path = root.join(JOURNAL_FILE);
        let (mut state, history) = load_validated(&path, actor)?;
        ensure!(state.attempts.len() < MAX_ATTEMPTS, "native journal full");
        // The locked history is valid. Check the one new reservation against
        // every prior operation without decoding the unchanged frames again.
        let request = next.request.frame();
        for prior in history {
            ensure!(
                prior.request.frame().operation != request.operation,
                "native operation already consumed"
            );
            ensure!(
                prior.conversation != conversation
                    || is_editor_effect(prior.request.frame()) != is_editor_effect(request)
                    || prior.permits_followup(request),
                "native conversation requires original-target reconciliation"
            );
        }
        state.format = state
            .format
            .max(if next.composer_omitted() { 4 } else { 2 });
        state.attempts.push(attempt);
        #[cfg(test)]
        publication_fault(PublicationPoint::Reservation)?;
        write_validated(&path, &state)
    })
}
#[cfg(any(target_os = "linux", test))]
fn finish(store: &Store, request: &Frame, outcome: Outcome) -> Result<()> {
    store.with_owned_local_io(|root, actor| {
        let path = root.join(JOURNAL_FILE);
        let (mut state, mut history) = load_validated(&path, actor)?;
        let original = encode(request)?;
        let transmitted_sha256 = std::cell::LazyCell::new(|| request.fingerprint().ok());
        let index = history
            .iter()
            .zip(&state.attempts)
            .position(|(prior, attempt)| {
                match prior
                    .history
                    .as_ref()
                    .and_then(|proof| proof.composer_omitted_request_sha256)
                {
                    Some(digest) => {
                        let projection = prior.request.frame();
                        projection.operation == request.operation
                            && projection.scope == request.scope
                            && projection.sequence == request.sequence
                            && Some(digest) == *transmitted_sha256
                    }
                    None => attempt.frame == original,
                }
            })
            .context("native reservation missing")?;
        let attempt = &mut state.attempts[index];
        ensure!(
            matches!(attempt.outcome, Outcome::Reserved {}) || attempt.outcome == outcome,
            "native outcome already recorded"
        );
        attempt.outcome = outcome;
        state.format = state.format.max(2);
        #[cfg(test)]
        publication_fault(PublicationPoint::Outcome)?;
        // Only this row changed under the same store lock. Its reply can
        // affect later reservations, so check the entire sequence again.
        history[index] = attempt.historical()?;
        state.check_reservations(&history)?;
        write_validated(&path, &state)?;
        #[cfg(test)]
        if let Some(action) = AFTER_OUTCOME.with(|slot| slot.borrow_mut().take()) {
            action();
        }
        #[cfg(test)]
        publication_fault(PublicationPoint::AfterOutcome)?;
        Ok(())
    })
}

#[cfg(all(test, target_os = "linux"))]
pub(super) fn seed_unresolved_insertion(
    store: &Store,
    conversation: Uuid,
    request: &Frame,
    reply_received: bool,
) -> Result<()> {
    seed_insertion(
        store,
        conversation,
        request,
        reply_received.then_some(Reply::Indeterminate),
    )
}

#[cfg(all(test, target_os = "linux"))]
pub(super) fn seed_insertion(
    store: &Store,
    conversation: Uuid,
    request: &Frame,
    reply_received: Option<Reply>,
) -> Result<()> {
    let request_sha256 = request
        .fingerprint()
        .map_err(|_| anyhow::anyhow!("invalid fixture insertion frame"))?;
    reserve(store, conversation, request, request_sha256, None)?;
    let Some(reply) = reply_received else {
        return Ok(());
    };
    let response = Frame {
        message: Message::Response {
            request_sha256,
            reply,
        },
        ..request.clone()
    };
    let frame = encode(&response)?;
    finish(store, request, Outcome::HistoricalReply { frame })
}

#[cfg(target_os = "linux")]
mod linux {
    use super::*;
    use remarkable_open_sdk::{
        native_adapter::{
            transport::{Client, Failure, TransportError},
            ConnectionIdentity, DraftBinding, InsertAfter, LostRequest, ReaderFacts,
            SelectAdjacent, TextInsertion, TextSpan,
        },
        OperationId,
    };
    use std::{fs::File, sync::Arc, time::Instant};

    struct EditorClaim<'a> {
        start: &'a mut dyn FnMut() -> Result<()>,
        history: Option<HistorySave>,
    }

    #[derive(Debug)]
    struct ProgressFailure(anyhow::Error);
    impl std::fmt::Display for ProgressFailure {
        fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            write!(f, "{:#}", self.0)
        }
    }
    impl std::error::Error for ProgressFailure {
        fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
            Some(self.0.as_ref())
        }
    }
    // Boxing anyhow directly can erase its root marker from standard Error
    // traversal. Keep an explicit source link for the Session classifier.
    pub(in crate::workflow) fn progress_error(error: anyhow::Error) -> std::io::Error {
        std::io::Error::other(ProgressFailure(error))
    }

    /// Structured transport evidence survives anyhow context at the product boundary.
    #[derive(Debug)]
    pub struct ConnectionFailure {
        pub cause: Failure,
        pub lost: LostRequest,
    }
    impl From<TransportError> for ConnectionFailure {
        fn from(error: TransportError) -> Self {
            Self {
                cause: error.cause,
                lost: error.lost,
            }
        }
    }
    impl std::fmt::Display for ConnectionFailure {
        fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            write!(
                f,
                "resident transport failed: {:?}; {:?}",
                self.cause, self.lost
            )
        }
    }
    impl std::error::Error for ConnectionFailure {
        fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
            failure_source(&self.cause)
        }
    }
    fn failure_source(cause: &Failure) -> Option<&(dyn std::error::Error + 'static)> {
        match cause {
            Failure::Io(error) | Failure::Journal(error) | Failure::Progress(error) => {
                // Keep the callback's root marker even when it has no source.
                Some(match error.get_ref() {
                    Some(inner) => inner,
                    None => error,
                })
            }
            _ => None,
        }
    }

    #[derive(Debug)]
    pub enum EffectCause {
        Transport(Failure),
        Retention,
        Unresolved,
    }
    #[derive(Debug)]
    pub struct EffectFailure {
        pub operation: OperationId,
        pub lost: LostRequest,
        pub detail: String,
        pub cause: EffectCause,
    }
    pub type InsertionFailure = EffectFailure;
    impl std::fmt::Display for EffectFailure {
        fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            f.write_str(&self.detail)
        }
    }
    impl std::error::Error for EffectFailure {
        fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
            match &self.cause {
                EffectCause::Transport(cause) => failure_source(cause),
                _ => None,
            }
        }
    }
    pub struct ResidentConnection {
        client: Client,
        store: Arc<Store>,
        // A reply-retention failure happens after SDK response correlation has
        // retired its pending request. Keep that original uncertainty here too.
        retention_loss: Option<LostRequest>,
    }
    impl ResidentConnection {
        /// Supervisor must independently verify artifacts/runtime and supply a
        /// fresh scope. This does not activate a runtime or qualify its behavior.
        pub fn connect(
            store: Arc<Store>,
            directory: File,
            uid: u32,
            scope: ConnectionIdentity,
            handshake: OperationId,
            deadline: Instant,
        ) -> Result<Self> {
            Self::connect_with_progress(
                store,
                directory,
                uid,
                scope,
                handshake,
                deadline,
                &mut || Ok(()),
            )
        }
        pub fn connect_with_progress(
            store: Arc<Store>,
            directory: File,
            uid: u32,
            scope: ConnectionIdentity,
            handshake: OperationId,
            deadline: Instant,
            progress: &mut dyn FnMut() -> Result<()>,
        ) -> Result<Self> {
            // Refuse malformed prior evidence before contacting the endpoint.
            attempts(&store)?;
            let client = Client::connect_with_progress(
                directory,
                uid,
                scope,
                handshake,
                deadline,
                &mut || progress().map_err(progress_error),
            )
            .map_err(|cause| ConnectionFailure {
                cause,
                lost: LostRequest::NoPendingMutation,
            })?;
            Ok(Self {
                client,
                store,
                retention_loss: None,
            })
        }
        pub fn observe(&mut self, operation: OperationId, deadline: Instant) -> Result<Reply> {
            self.observe_with_progress(operation, deadline, &mut || Ok(()))
        }
        /// Caller-thread input/health checks; returned facts remain historical.
        pub fn observe_with_progress(
            &mut self,
            operation: OperationId,
            deadline: Instant,
            progress: &mut dyn FnMut() -> Result<()>,
        ) -> Result<Reply> {
            self.client
                .execute_with_progress(
                    operation,
                    Command::Observe,
                    deadline,
                    |_, _| Ok(()),
                    &mut || progress().map_err(progress_error),
                )
                .map_err(|error| self.transport_failure(error).into())
        }
        /// Arm one wait on the authenticated connection. The deadline bounds
        /// setup. Neither binding text nor the submitted draft enters the journal.
        pub fn start_wait_for_draft(
            &mut self,
            operation: OperationId,
            binding: DraftBinding,
            deadline: Instant,
            progress: &mut dyn FnMut() -> Result<()>,
        ) -> Result<()> {
            self.client
                .start_wait_for_draft(operation, binding, deadline, &mut || {
                    progress().map_err(progress_error)
                })
                .map_err(|error| self.transport_failure(error).into())
        }

        /// One subscription owns the heading while the Return trial is active.
        #[cfg(feature = "installed-resident-output")]
        pub(in crate::workflow) fn start_wait_for_draft_with_feedback(
            &mut self,
            operation: OperationId,
            binding: DraftBinding,
            show_progress: bool,
            deadline: Instant,
            progress: &mut dyn FnMut() -> Result<()>,
        ) -> Result<()> {
            let subscribe = if show_progress {
                Client::start_wait_for_draft_with_progress
            } else {
                Client::start_wait_for_draft_with_hint
            };
            subscribe(&mut self.client, operation, binding, deadline, &mut || {
                progress().map_err(progress_error)
            })
            .map_err(|error| self.transport_failure(error).into())
        }

        pub fn draft_ready(&mut self) -> Result<bool> {
            self.client
                .draft_ready()
                .map_err(|error| self.transport_failure(error).into())
        }

        pub fn finish_wait_for_draft(
            &mut self,
            deadline: Instant,
            progress: &mut dyn FnMut() -> Result<()>,
        ) -> Result<Option<Reply>> {
            self.client
                .finish_wait_for_draft(deadline, &mut || progress().map_err(progress_error))
                .map_err(|error| self.transport_failure(error).into())
        }

        /// A retained acknowledgment can clear the offered editor draft.
        /// The draft UUID is its durable operation ID. A canceled
        /// acknowledgment preserves the draft and requires no journal entry.
        pub fn acknowledge_draft_with_progress(
            &mut self,
            conversation: Uuid,
            operation: OperationId,
            draft: OperationId,
            retained: bool,
            deadline: Instant,
            progress: &mut dyn FnMut() -> Result<()>,
        ) -> Result<Reply> {
            let command = Command::AcknowledgeDraft { draft, retained };
            if retained {
                ensure!(
                    operation == draft,
                    "retained native draft operation must match its UUID"
                );
                return self
                    .execute_effect(conversation, operation, command, deadline, None, progress)
                    .map_err(Into::into);
            }
            self.client
                .execute_with_progress(operation, command, deadline, |_, _| Ok(()), &mut || {
                    progress().map_err(progress_error)
                })
                .map_err(|error| self.transport_failure(error).into())
        }

        /// Historical raw units only: no current-draft or edit authority, journal,
        /// renewed deadline, automatic reconnect or replay.
        #[cfg(buddy_development_native_pre_enter)]
        pub fn capture_pre_enter_with_progress(
            &mut self,
            operation: OperationId,
            offset: u32,
            count: u16,
            deadline: Instant,
            progress: &mut dyn FnMut() -> Result<()>,
        ) -> Result<Reply> {
            self.client
                .execute_with_progress(
                    operation,
                    Command::CapturePreEnter { offset, count },
                    deadline,
                    |_, _| Ok(()),
                    &mut || progress().map_err(progress_error),
                )
                .map_err(|error| self.transport_failure(error).into())
        }
        #[cfg(feature = "installed-resident-output")]
        pub fn show_pending(
            &mut self,
            operation: OperationId,
            selected: remarkable_open_sdk::PageKey,
            deadline: Instant,
            progress: &mut dyn FnMut() -> Result<()>,
        ) -> Result<()> {
            self.client
                .try_show_pending(operation, selected, deadline, &mut || {
                    progress().map_err(progress_error)
                })
                .map_err(|error| self.transport_failure(error).into())
        }
        #[cfg(feature = "installed-resident-output")]
        pub fn inspect_previous_ink_with_progress(
            &mut self,
            operation: OperationId,
            selected: remarkable_open_sdk::PageKey,
            previous: remarkable_open_sdk::Uuid,
            region: remarkable_open_sdk::native_adapter::InkRect,
            deadline: Instant,
            progress: &mut dyn FnMut() -> Result<()>,
        ) -> Result<Reply> {
            self.client
                .execute_with_progress(
                    operation,
                    Command::InspectPreviousInk {
                        selected,
                        previous,
                        region,
                    },
                    deadline,
                    |_, _| Ok(()),
                    &mut || progress().map_err(progress_error),
                )
                .map_err(|error| self.transport_failure(error).into())
        }
        /// Visual-only evidence cannot enter the mutation journal or establish
        /// Reader identity. Earlier unresolved effects remain untouched.
        pub fn capture_visual_with_progress(
            &mut self,
            operation: OperationId,
            deadline: Instant,
            progress: &mut dyn FnMut() -> Result<()>,
        ) -> Result<Reply> {
            self.client
                .execute_with_progress(
                    operation,
                    Command::CaptureVisual,
                    deadline,
                    |_, _| Ok(()),
                    &mut || progress().map_err(progress_error),
                )
                .map_err(|error| self.transport_failure(error).into())
        }
        #[cfg(feature = "development-native-close")]
        pub fn observe_closed_with_progress(
            &mut self,
            operation: OperationId,
            deadline: Instant,
            progress: &mut dyn FnMut() -> Result<()>,
        ) -> Result<Reply> {
            self.client
                .execute_with_progress(
                    operation,
                    Command::ObserveClosed,
                    deadline,
                    |_, _| Ok(()),
                    &mut || progress().map_err(progress_error),
                )
                .map_err(|error| self.transport_failure(error).into())
        }
        /// A separate close journal is reserved/unknown durably before any byte.
        /// Close dispatch and closed observation are historical, never a save fence.
        #[cfg(feature = "development-native-close")]
        pub fn close_ordinary_with_progress(
            &mut self,
            conversation: Uuid,
            operation: OperationId,
            expected: ReaderFacts,
            deadline: Instant,
            progress: &mut dyn FnMut() -> Result<()>,
        ) -> Result<Reply> {
            ensure!(
                self.retention_loss.is_none(),
                "close refused after unresolved transport retention"
            );
            ordinary_close::require_unused(&self.store)?;
            ensure!(
                attempts(&self.store)?.is_empty(),
                "development close requires no prior insertion/selection attempt in this packet"
            );
            let mut original = None;
            let result = self.client.execute_with_progress(
                operation,
                Command::CloseOrdinary(expected),
                deadline,
                |frame, hash| {
                    ordinary_close::reserve(&self.store, conversation, frame, hash)
                        .map_err(std::io::Error::other)?;
                    original = Some(frame.clone());
                    Ok(())
                },
                &mut || progress().map_err(progress_error),
            );
            match result {
                Ok(reply) => {
                    let request =
                        original.context("SDK replied before close journal reservation")?;
                    let response = Frame {
                        message: Message::Response {
                            request_sha256: request.fingerprint().unwrap(),
                            reply: reply.clone(),
                        },
                        ..request.clone()
                    };
                    if let Err(error) =
                        ordinary_close::finish(&self.store, &request, Some(&response), false)
                    {
                        self.client.close();
                        self.retention_loss = Some(LostRequest::Indeterminate {
                            operation,
                            request_sha256: request.fingerprint().unwrap(),
                        });
                        return Err(error.context(
                            "close reply retention failed; original close remains uncertain",
                        ));
                    }
                    Ok(reply)
                }
                Err(error) => {
                    if error.lost == LostRequest::NoPendingMutation {
                        if let Some(request) = &original {
                            ordinary_close::finish(&self.store, request, None, true)?;
                        }
                    }
                    Err(self.transport_failure(error).into())
                }
            }
        }
        /// A separate fixture reopen journal is reserved/unknown durably before any byte.
        /// Close dispatch and closed observation are historical, never a save fence.
        #[cfg(feature = "development-native-close")]
        pub fn reopen_fixture_with_progress(
            &mut self,
            conversation: Uuid,
            operation: OperationId,
            expected: ReaderFacts,
            deadline: Instant,
            progress: &mut dyn FnMut() -> Result<()>,
        ) -> Result<Reply> {
            ensure!(
                self.retention_loss.is_none(),
                "fixture reopen refused after unresolved transport retention"
            );
            ordinary_close::require_dispatched(&self.store)?;
            ordinary_reopen::require_unused(&self.store)?;
            ensure!(attempts(&self.store)?.is_empty(), "development fixture reopen requires no prior insertion/selection attempt in this packet");
            let mut original = None;
            let result = self.client.execute_with_progress(
                operation,
                Command::ReopenFixture(expected),
                deadline,
                |frame, hash| {
                    ordinary_reopen::reserve(&self.store, conversation, frame, hash)
                        .map_err(std::io::Error::other)?;
                    original = Some(frame.clone());
                    Ok(())
                },
                &mut || progress().map_err(progress_error),
            );
            match result {
                Ok(reply) => {
                    let request = original
                        .context("SDK replied before fixture reopen journal reservation")?;
                    let response = Frame {
                        message: Message::Response {
                            request_sha256: request.fingerprint().unwrap(),
                            reply: reply.clone(),
                        },
                        ..request.clone()
                    };
                    if let Err(error) =
                        ordinary_reopen::finish(&self.store, &request, Some(&response), false)
                    {
                        self.client.close();
                        self.retention_loss = Some(LostRequest::Indeterminate {
                            operation,
                            request_sha256: request.fingerprint().unwrap(),
                        });
                        return Err(error.context("fixture reopen reply retention failed; original fixture reopen remains uncertain"));
                    }
                    Ok(reply)
                }
                Err(error) => {
                    if error.lost == LostRequest::NoPendingMutation {
                        if let Some(request) = &original {
                            ordinary_reopen::finish(&self.store, request, None, true)?;
                        }
                    }
                    Err(self.transport_failure(error).into())
                }
            }
        }
        /// Capture preserves expected source and the caller's original admission.
        /// The SDK validates the bounded image and both source samples. This
        /// read-only request neither journals nor reconciles an earlier effect.
        pub fn capture_source_with_progress(
            &mut self,
            operation: OperationId,
            expected: ReaderFacts,
            deadline: Instant,
            progress: &mut dyn FnMut() -> Result<()>,
        ) -> Result<Reply> {
            self.client
                .execute_with_progress(
                    operation,
                    Command::CaptureSource(expected),
                    deadline,
                    |_, _| Ok(()),
                    &mut || progress().map_err(progress_error),
                )
                .map_err(|error| self.transport_failure(error).into())
        }
        /// Requires separately qualified product reuse/placement decisions. This
        /// primitive only journals and dispatches; it grants no rendering lease.
        pub fn insert_after(
            &mut self,
            conversation: Uuid,
            operation: OperationId,
            insertion: InsertAfter,
            deadline: Instant,
        ) -> std::result::Result<Reply, InsertionFailure> {
            self.insert_after_with_progress(
                conversation,
                operation,
                insertion,
                deadline,
                &mut || Ok(()),
            )
        }
        pub fn insert_after_with_progress(
            &mut self,
            conversation: Uuid,
            operation: OperationId,
            insertion: InsertAfter,
            deadline: Instant,
            progress: &mut dyn FnMut() -> Result<()>,
        ) -> std::result::Result<Reply, InsertionFailure> {
            self.execute_effect(
                conversation,
                operation,
                Command::InsertAfter(insertion),
                deadline,
                None,
                progress,
            )
        }

        /// Journal the exact local request before checking that the answer
        /// claim still permits sending it. TextInserted confirms the live edit.
        pub fn insert_text_with_progress(
            &mut self,
            conversation: Uuid,
            operation: OperationId,
            insertion: TextInsertion,
            deadline: Instant,
            start: &mut dyn FnMut() -> Result<()>,
            progress: &mut dyn FnMut() -> Result<()>,
        ) -> Result<Reply> {
            self.execute_effect(
                conversation,
                operation,
                Command::InsertText(insertion),
                deadline,
                Some(EditorClaim {
                    start,
                    history: None,
                }),
                progress,
            )
            .map_err(Into::into)
        }

        /// Remove the exact span after journaling the request and checking the
        /// caller's claim. TextRemoved confirms the live edit.
        pub fn remove_text_with_progress(
            &mut self,
            conversation: Uuid,
            operation: OperationId,
            span: TextSpan,
            deadline: Instant,
            start: &mut dyn FnMut() -> Result<()>,
            progress: &mut dyn FnMut() -> Result<()>,
        ) -> Result<Reply> {
            self.execute_effect(
                conversation,
                operation,
                Command::RemoveText(span),
                deadline,
                Some(EditorClaim {
                    start,
                    history: None,
                }),
                progress,
            )
            .map_err(Into::into)
        }

        /// Selection needs a qualified current/adjacent reuse decision. A stored
        /// success is historical evidence, never a fresh capture or write lease.
        pub fn select_adjacent(
            &mut self,
            conversation: Uuid,
            operation: OperationId,
            selection: SelectAdjacent,
            deadline: Instant,
        ) -> std::result::Result<Reply, EffectFailure> {
            self.select_adjacent_with_progress(
                conversation,
                operation,
                selection,
                deadline,
                &mut || Ok(()),
            )
        }
        pub fn select_adjacent_with_progress(
            &mut self,
            conversation: Uuid,
            operation: OperationId,
            selection: SelectAdjacent,
            deadline: Instant,
            progress: &mut dyn FnMut() -> Result<()>,
        ) -> std::result::Result<Reply, EffectFailure> {
            self.execute_effect(
                conversation,
                operation,
                Command::SelectAdjacent(selection),
                deadline,
                None,
                progress,
            )
        }
        /// Retain the shorter page's binding and structural fingerprint in the
        /// same write that reserves the effect, before any bytes reach the editor.
        #[cfg(feature = "installed-resident-output")]
        pub(in crate::workflow) fn edit_history_with_progress(
            &mut self,
            conversation: Uuid,
            operation: OperationId,
            edit: (Command, HistorySave),
            deadline: Instant,
            start: &mut dyn FnMut() -> Result<()>,
            progress: &mut dyn FnMut() -> Result<()>,
        ) -> Result<Reply> {
            let (command, history) = edit;
            self.execute_effect(
                conversation,
                operation,
                command,
                deadline,
                Some(EditorClaim {
                    start,
                    history: Some(history),
                }),
                progress,
            )
            .map_err(Into::into)
        }

        fn execute_effect(
            &mut self,
            conversation: Uuid,
            operation: OperationId,
            command: Command,
            deadline: Instant,
            claim: Option<EditorClaim<'_>>,
            progress: &mut dyn FnMut() -> Result<()>,
        ) -> std::result::Result<Reply, EffectFailure> {
            #[cfg(feature = "development-native-close")]
            if let Err(error) = ordinary_close::require_unused(&self.store) {
                return Err(EffectFailure {
                    operation,
                    lost: LostRequest::NoPendingMutation,
                    detail: format!("effect refused after consumed close: {error:#}"),
                    cause: EffectCause::Unresolved,
                });
            }
            if let Some(lost) = &self.retention_loss {
                return Err(EffectFailure {
                    operation,
                    lost: lost.clone(),
                    detail: "resident effect requires original uncertainty reconciliation".into(),
                    cause: EffectCause::Unresolved,
                });
            }
            let mut original = None;
            let inserting = matches!(&command, Command::InsertAfter(_));
            let mut transport = None;
            let result = self.client.execute_with_progress(
                operation,
                command,
                deadline,
                |frame, hash| {
                    let history = claim.as_ref().and_then(|guard| guard.history.clone());
                    reserve(&self.store, conversation, frame, hash, history)
                        .map_err(std::io::Error::other)?;
                    original = Some(frame.clone());
                    if let Some(guard) = claim {
                        (guard.start)().map_err(progress_error)?;
                    }
                    if inserting {
                        transport =
                            Some(crate::measurement::Span::new("resident.insert_transport"));
                    }
                    Ok(())
                },
                &mut || progress().map_err(progress_error),
            );
            drop(transport);
            match result {
                Ok(reply) => {
                    let request = original.expect("SDK cannot reply before journal callback");
                    let response = Frame {
                        message: Message::Response {
                            request_sha256: request.fingerprint().unwrap(),
                            reply: reply.clone(),
                        },
                        ..request.clone()
                    };
                    let recorded = encode(&response).and_then(|frame| {
                        finish(&self.store, &request, Outcome::HistoricalReply { frame })
                    });
                    if let Err(error) = recorded {
                        self.client.close();
                        let lost = LostRequest::Indeterminate {
                            operation,
                            request_sha256: request.fingerprint().unwrap(),
                        };
                        self.retention_loss = Some(lost.clone());
                        return Err(EffectFailure {
                            operation,
                            lost,
                            detail: format!("native reply retention failed: {error}"),
                            cause: EffectCause::Retention,
                        });
                    }
                    Ok(reply)
                }
                Err(error) => {
                    let mut detail = format!("resident effect failed: {:?}", error.cause);
                    if error.lost == LostRequest::NoPendingMutation {
                        if let Some(request) = original {
                            if let Err(record_error) =
                                finish(&self.store, &request, Outcome::NotDispatched {})
                            {
                                detail.push_str(&format!(
                                    "; predispatch proof retention failed: {record_error}"
                                ));
                            }
                        }
                    }
                    Err(EffectFailure {
                        operation,
                        lost: self.retention_loss.clone().unwrap_or(error.lost),
                        detail,
                        cause: EffectCause::Transport(error.cause),
                    })
                }
            }
        }
        /// Reuses the most recent stored original source and target. Presence
        /// is historical and never clears the reservation or authorizes replay.
        pub fn reconcile(
            &mut self,
            conversation: Uuid,
            operation: OperationId,
            deadline: Instant,
        ) -> Result<Reply> {
            self.reconcile_with_progress(conversation, operation, deadline, &mut || Ok(()))
        }
        pub fn reconcile_with_progress(
            &mut self,
            conversation: Uuid,
            operation: OperationId,
            deadline: Instant,
            progress: &mut dyn FnMut() -> Result<()>,
        ) -> Result<Reply> {
            let original = attempts(&self.store)?
                .into_iter()
                .rev()
                .find(|a| a.conversation == conversation && !is_editor_effect(a.request.frame()))
                .context("native navigation attempt missing")?;
            self.reconcile_original(original, operation, deadline, progress)
        }
        /// Inspect one specific consumed operation, including an older attempt.
        /// A mismatched conversation or unknown operation refuses before IO.
        pub fn reconcile_attempt(
            &mut self,
            conversation: Uuid,
            original_operation: OperationId,
            operation: OperationId,
            deadline: Instant,
        ) -> Result<Reply> {
            self.reconcile_attempt_with_progress(
                conversation,
                original_operation,
                operation,
                deadline,
                &mut || Ok(()),
            )
        }
        pub fn reconcile_attempt_with_progress(
            &mut self,
            conversation: Uuid,
            original_operation: OperationId,
            operation: OperationId,
            deadline: Instant,
            progress: &mut dyn FnMut() -> Result<()>,
        ) -> Result<Reply> {
            let original = attempts(&self.store)?
                .into_iter()
                .find(|a| {
                    a.conversation == conversation
                        && a.request.frame().operation == original_operation
                })
                .context("native original attempt missing")?;
            self.reconcile_original(original, operation, deadline, progress)
        }
        fn reconcile_original(
            &mut self,
            original: HistoricalAttempt,
            operation: OperationId,
            deadline: Instant,
            progress: &mut dyn FnMut() -> Result<()>,
        ) -> Result<Reply> {
            ensure!(
                operation != original.request.frame().operation,
                "reconciliation requires new operation"
            );
            let command = match original.request.frame().message.clone() {
                Message::Request(Command::InsertAfter(insertion)) => Command::Reconcile(insertion),
                Message::Request(Command::SelectAdjacent(selection)) => {
                    Command::ReconcileSelection(selection)
                }
                _ => bail!("native editor effect has no replay or reconciliation command"),
            };
            self.client
                .execute_with_progress(operation, command, deadline, |_, _| Ok(()), &mut || {
                    progress().map_err(progress_error)
                })
                .map_err(|error| self.transport_failure(error).into())
        }
        fn transport_failure(&self, error: TransportError) -> ConnectionFailure {
            ConnectionFailure {
                cause: error.cause,
                lost: self.retention_loss.clone().unwrap_or(error.lost),
            }
        }
        /// Runtime owner carries uncertainty across explicitly renewed sockets.
        pub(in crate::workflow) fn retain_loss(&mut self, lost: LostRequest) {
            if lost != LostRequest::NoPendingMutation {
                self.retention_loss = Some(lost);
            }
        }
        pub fn close(&mut self) -> LostRequest {
            let lost = self.client.close();
            self.retention_loss.clone().unwrap_or(lost)
        }
    }
}
#[cfg(all(test, target_os = "linux"))]
pub(super) use linux::progress_error;
#[cfg(target_os = "linux")]
pub use linux::{
    ConnectionFailure, EffectCause, EffectFailure, InsertionFailure, ResidentConnection,
};

#[cfg(test)]
mod tests;
#[cfg(all(test, target_os = "linux", feature = "installed-resident-output"))]
pub(super) use tests::sockets::{submit_draft, DraftExchange};
