//! Static descriptions of historical facts, never rendering or cancellation authority.
use crate::conversation::{AttemptReason, Mode, Outcome, OutcomeFact, Role, Turn};
use crate::storage::Uuid;
use anyhow::{ensure, Result};
use serde::Serialize;
const CANCELED_REQUEST: &str = "This request was canceled.";
pub(crate) const SAVED_ANSWER_UNDISPLAYABLE: &str =
    "I saved the answer, but couldn't display it on this page.";
pub(crate) const SAVED_DRAFT_NOTICE: &str = "Full draft saved in Buddy history.";
pub(crate) const RESEARCH_KEY_UNAVAILABLE: &str =
    "I couldn't access the web research key. Check the API key in Manager.";
pub(crate) const HISTORY_LIMIT: &str =
    "This conversation is too long. Start a new conversation to continue.";

/// Keep the exact display text with the failure through publication and return.
/// The stored fact still uses the existing request failure category.
#[derive(Debug)]
pub struct ReaderFailure {
    pub(crate) reason: AttemptReason,
    pub(crate) message: &'static str,
}

impl From<AttemptReason> for ReaderFailure {
    fn from(reason: AttemptReason) -> Self {
        Self {
            message: describe_reason(&reason, false).2,
            reason,
        }
    }
}

impl ReaderFailure {
    pub(crate) fn preparation(error: &anyhow::Error) -> Self {
        if matches!(
            error.downcast_ref::<crate::conversation::ContextRefusal>(),
            Some(crate::conversation::ContextRefusal::SelectionRequired { .. })
        ) {
            Self {
                reason: AttemptReason::RequestFailed,
                message: HISTORY_LIMIT,
            }
        } else {
            AttemptReason::RequestFailed.into()
        }
    }
}

pub(crate) const MISSING_DRAFT: &str = "There is no saved draft to refine in this conversation.";
pub(crate) const MISSING_MARK: &str = "I couldn't make a note from the saved selection.";
const RETIRED_NOTEBOOK_NOTICE: &str =
    "This is a whole-notebook draft. Use Writer's notebook refinement to update it.";

pub(crate) fn draft_failure_message() -> &'static str {
    describe_reason(&AttemptReason::RequestFailed, false).2
}

pub(crate) fn disabled_buddy_reply(mode: &Mode) -> &'static str {
    match mode {
        Mode::Reader => "Reader is turned off.",
        Mode::Writer => "Writer is turned off.",
    }
}

pub(crate) fn disabled_reply_id(exchange: Uuid) -> Uuid {
    crate::writer::stage(exchange, "composer-module-unavailable")
}

pub(crate) fn refinement_notice_id(exchange: Uuid) -> Uuid {
    crate::writer::stage(exchange, "composer-refinement-notice")
}

pub(crate) fn is_refinement_notice(text: &str) -> bool {
    matches!(text, MISSING_DRAFT | MISSING_MARK | RETIRED_NOTEBOOK_NOTICE)
}

pub(crate) fn is_composer_notice(turn: &Turn) -> bool {
    turn.role == Role::Assistant
        && turn.outcome == Outcome::Failed
        && turn.sources.is_empty()
        && turn.correction_of.is_none()
        && turn.completion.is_none()
        && ((turn.id == disabled_reply_id(turn.exchange)
            && turn.text.as_deref() == Some(disabled_buddy_reply(&turn.mode)))
            || (turn.id == refinement_notice_id(turn.exchange)
                && turn.mode == Mode::Writer
                && turn.text.as_deref().is_some_and(is_refinement_notice)))
}

pub(crate) fn opened_reply_id(exchange: Uuid) -> Uuid {
    crate::writer::stage(exchange, "installed-submission-feedback")
}

#[cfg(all(target_os = "linux", feature = "installed-resident-output"))]
pub(crate) fn routing_failure_operation(exchange: Uuid) -> Uuid {
    crate::writer::stage(exchange, "reader-routing-failure")
}

#[cfg(all(target_os = "linux", feature = "installed-resident-output"))]
pub(crate) fn is_routing_failure(reason: &AttemptReason, message: Option<&str>) -> bool {
    matches!(
        reason,
        AttemptReason::UnclearRequest
            | AttemptReason::RequestFailed
            | AttemptReason::ProviderFailure
    ) && message == Some(describe_reason(reason, false).2)
}

/// Keep the typed question and its friendly failure reply in the same commit.
pub(crate) fn composer_failure_reply(
    operation: Uuid,
    previous: &Outcome,
    turn: &Turn,
    reason: Option<&AttemptReason>,
    preparation: Option<&'static str>,
) -> Option<Turn> {
    let reason = reason?;
    if !(reason == &AttemptReason::ProviderFailure
        || (preparation.is_some() && reason == &AttemptReason::RequestFailed))
        || previous != &Outcome::Interpreted
        || turn.outcome != Outcome::Failed
        || turn.role != Role::User
        || turn.mode != crate::conversation::Mode::Reader
        || turn.id != crate::writer::stage(turn.exchange, "composer-user")
        || operation != crate::writer::stage(turn.exchange, "reader-failure")
    {
        return None;
    }
    Some(opened_reply(
        turn,
        preparation.unwrap_or_else(|| describe_reason(reason, false).2),
    ))
}

pub(crate) fn opened_failure_reply(turn: &Turn, reason: &AttemptReason) -> Turn {
    opened_reply(turn, describe_reason(reason, false).2)
}

pub(crate) fn opened_reply(turn: &Turn, message: &'static str) -> Turn {
    Turn {
        id: opened_reply_id(turn.exchange),
        sequence: 0,
        role: Role::Assistant,
        text: Some(message.to_owned()),
        created_ms: turn.updated_ms,
        sources: vec![],
        correction_of: None,
        completion: None,
        ..turn.clone()
    }
}

/// A canned reply belongs to displayable history, outside model context.
pub(crate) fn typed_reply_operation(turn: &Turn) -> Option<Uuid> {
    if turn.role == Role::Assistant
        && turn.outcome == Outcome::Failed
        && turn.correction_of.is_none()
        && turn.completion.is_none()
        && turn.mode == Mode::Writer
        && turn.id == crate::writer::stage(turn.exchange, "draft")
        && turn.sources.len() == 1
        && turn.text.as_deref() == Some(draft_failure_message())
    {
        return Some(crate::writer::stage(turn.exchange, "finish"));
    }
    if is_composer_notice(turn) {
        let stage = if turn.id == refinement_notice_id(turn.exchange) {
            "composer-refinement-unavailable"
        } else {
            "composer-module-outcome"
        };
        return Some(crate::writer::stage(turn.exchange, stage));
    }
    None
}

pub(crate) fn is_presented_reply(turn: &Turn) -> bool {
    is_opened_reply(turn) || typed_reply_operation(turn).is_some()
}

pub(crate) fn is_opened_reply(turn: &Turn) -> bool {
    if turn.role != Role::Assistant
        || turn.id != opened_reply_id(turn.exchange)
        || !turn.sources.is_empty()
        || turn.correction_of.is_some()
    {
        return false;
    }
    if turn.outcome == Outcome::Canceled {
        return turn.text.as_deref() == Some(CANCELED_REQUEST);
    }
    turn.outcome == Outcome::Failed
        && (turn.text.as_deref() == Some(SAVED_ANSWER_UNDISPLAYABLE)
            || [
                AttemptReason::NoSelection,
                AttemptReason::UnclearRequest,
                AttemptReason::ReaderDisabled,
                AttemptReason::TranscriptionDisagreement,
                AttemptReason::ProviderFailure,
                AttemptReason::NativeOutputUnavailable,
                AttemptReason::NoSuccessor,
                AttemptReason::InvalidSuccessor,
                AttemptReason::RequestFailed,
                AttemptReason::DeviceUncertain,
            ]
            .iter()
            .any(|reason| matches_saved_reason(turn, reason)))
}

// Previously saved notices keep their exact wording in history and backups.
pub(crate) fn matches_saved_reason(turn: &Turn, reason: &AttemptReason) -> bool {
    turn.text.as_deref() == Some(describe_reason(reason, false).2)
        || (*reason == AttemptReason::RequestFailed
            && turn.mode == Mode::Reader
            && turn.text.as_deref() == Some(HISTORY_LIMIT))
        || (*reason == AttemptReason::ProviderFailure
            && turn.mode == Mode::Reader
            && turn.text.as_deref() == Some(RESEARCH_KEY_UNAVAILABLE))
        || (*reason == AttemptReason::UnclearRequest
            && turn.text.as_deref() == Some("I couldn't tell what you wanted. Clarify your request on the source page and try again."))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum FeedbackKind {
    Error,
    Canceled,
    Reconciliation,
}
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct FeedbackDescription {
    pub fact: Uuid,
    pub conversation: Uuid,
    pub turn: Uuid,
    pub kind: FeedbackKind,
    pub code: &'static str,
    pub text: &'static str,
}
/// Describe already validated owned facts. No logs, request/answer text, current
/// page identity, provider access or native action is consumed or authorized.
/// Completed history produces no new error or success receipt. The caller must
/// separately admit any later presentation and persist a pending message when no
/// usable Buddy page exists. Responsive cancellation remains a runtime concern.
pub fn describe(fact: &OutcomeFact) -> Result<Option<FeedbackDescription>> {
    ensure!(
        !fact.id.is_nil() && !fact.conversation.is_nil() && !fact.turn.is_nil(),
        "feedback identity unavailable"
    );
    if fact.outcome == Outcome::Completed {
        return Ok(None);
    }
    ensure!(
        matches!(
            fact.outcome,
            Outcome::Failed | Outcome::Canceled | Outcome::ReconcileRequired
        ),
        "unsupported feedback state"
    );
    let uncertain = fact.outcome == Outcome::ReconcileRequired
        || matches!(
            fact.reason,
            AttemptReason::OutputPending
                | AttemptReason::SubmittedUnverified
                | AttemptReason::DeviceUncertain
        );
    let (kind, code, text) = if uncertain {
        (
            FeedbackKind::Reconciliation,
            "RMB-ACTION-UNCERTAIN",
            "The previous action needs checking.",
        )
    } else if fact.outcome == Outcome::Canceled {
        describe_reason(&AttemptReason::Canceled, false)
    } else {
        let (_, code, text) = describe_reason(&fact.reason, false);
        (FeedbackKind::Error, code, text)
    };
    Ok(Some(FeedbackDescription {
        fact: fact.id,
        conversation: fact.conversation,
        turn: fact.turn,
        kind,
        code,
        text,
    }))
}

/// Shared static catalog; does not create a fact or any association.
pub(crate) fn describe_reason(
    reason: &AttemptReason,
    reconciliation: bool,
) -> (FeedbackKind, &'static str, &'static str) {
    if reconciliation {
        return (
            FeedbackKind::Reconciliation,
            "RMB-ACTION-UNCERTAIN",
            "The previous action needs checking.",
        );
    }
    let (code, text) = match reason {
        AttemptReason::ReaderDisabled => (
            "RMB-READER-DISABLED",
            "Reader is turned off. Enable it in Manager to ask a reading question.",
        ),
        AttemptReason::NoSelection => ("RMB-NO-SELECTION", "No usable source selection was found."),
        AttemptReason::UnclearRequest => (
            "RMB-REQUEST-UNCLEAR",
            "I'm not sure what you meant. Could you rephrase that?",
        ),
        AttemptReason::TranscriptionDisagreement => (
            "RMB-READ-UNCERTAIN",
            "The selected text could not be read reliably.",
        ),
        AttemptReason::ProviderFailure => (
            "RMB-RESPONSE-UNAVAILABLE",
            "The response service could not complete this request.",
        ),
        AttemptReason::NativeOutputUnavailable => (
            "RMB-OUTPUT-UNAVAILABLE",
            "Output is not available for this request.",
        ),
        AttemptReason::NoSuccessor => (
            "RMB-PAGE-UNAVAILABLE",
            "A usable Buddy page is unavailable.",
        ),
        AttemptReason::InvalidSuccessor => (
            "RMB-PAGE-UNCONFIRMED",
            "The Buddy page could not be confirmed.",
        ),
        AttemptReason::Canceled => {
            return (
                FeedbackKind::Canceled,
                "RMB-REQUEST-CANCELED",
                CANCELED_REQUEST,
            )
        }
        AttemptReason::RequestFailed => {
            ("RMB-REQUEST-FAILED", "This request could not be completed.")
        }
        AttemptReason::OutputPending
        | AttemptReason::SubmittedUnverified
        | AttemptReason::DeviceUncertain => {
            return (
                FeedbackKind::Reconciliation,
                "RMB-ACTION-UNCERTAIN",
                "The previous action needs checking.",
            )
        }
    };
    (FeedbackKind::Error, code, text)
}
