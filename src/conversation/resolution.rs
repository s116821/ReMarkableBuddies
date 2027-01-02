//! Read-only declared inheritance. Never active intent or current effect authority.
use super::{evidence::RequestEvidence, receiving::*, Ledger, Mode, Outcome, Record, Role, Turn};
use crate::{retrieval::IndexKey, storage::Uuid};
use anyhow::{ensure, Result};
use std::fmt;

#[derive(Clone, Debug)]
pub enum SourceDirective {
    Explicit(RequestSource),
    /// The caller chooses an operation; the ledger never guesses the active one.
    Inherit {
        request_turn: Uuid,
        operation: Option<Uuid>,
        /// Independently obtained key, not the key saved in historical evidence.
        expected: Option<IndexKey>,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SourceResolutionRefusal {
    InvalidRequest,
    HistoryUnavailable,
    AnchorRequired,
    AnchorUnavailable,
    NotEarlier,
    IndependentKeyRequired,
    UnexpectedKey,
    InvalidSource,
    ChangedSource,
}
impl fmt::Display for SourceResolutionRefusal {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::InvalidRequest => "invalid source-resolution request",
            Self::HistoryUnavailable => "source-resolution history unavailable",
            Self::AnchorRequired => "explicit source inheritance operation required",
            Self::AnchorUnavailable => "source inheritance anchor unavailable",
            Self::NotEarlier => "source inheritance request is not earlier",
            Self::IndependentKeyRequired => "independent source index key required",
            Self::UnexpectedKey => "no-document inheritance cannot carry an index key",
            Self::InvalidSource => "source-resolution association or key invalid",
            Self::ChangedSource => "inherited source content changed",
        })
    }
}
impl std::error::Error for SourceResolutionRefusal {}

fn request(records: &[Record], conversation: Uuid, id: Uuid) -> Result<&Turn> {
    records
        .iter()
        .find_map(|record| match record {
            Record::Turn(t)
                if t.id == id
                    && t.conversation == conversation
                    && t.mode == Mode::Reader
                    && t.role == Role::User
                    && t.outcome == Outcome::Interpreted
                    && t.text
                        .as_ref()
                        .is_some_and(|s| !s.trim().is_empty() && s.len() <= 64 * 1024) =>
            {
                Some(t)
            }
            _ => None,
        })
        .ok_or_else(|| SourceResolutionRefusal::InvalidRequest.into())
}

impl Ledger {
    #[cfg(all(target_os = "linux", feature = "installed-resident-output"))]
    pub(crate) fn bound_resident_reader_capture(
        &self,
        request: &Turn,
        binding: &super::BindingReceipt,
        preferred_capture: Option<Uuid>,
    ) -> Result<Option<Box<super::ResidentCaptureHistory>>> {
        if !resident_source_is_bound(request, binding)? {
            return Ok(None);
        }
        let records = self.inspect(request.conversation, false)?;
        let missed = if request.id == crate::writer::stage(request.exchange, "composer-user") {
            Self::matching_handwritten_notice(&records, request.sequence, NoticeHistory::Local)
                .map(|(question, _, _)| question.id)
        } else {
            None
        };
        Ok(Self::resident_reader_capture_from(
            &records,
            request,
            binding,
            preferred_capture,
            missed,
        )
        .cloned()
        .map(Box::new))
    }

    /// A typed reply to a saved handwritten notice needs its image, not a
    /// guessed transcription or the previous exchange's selected subject.
    #[cfg(all(target_os = "linux", feature = "installed-resident-output"))]
    pub(super) fn handwritten_notice_before(
        records: &[Record],
        before: u64,
    ) -> Option<(&Turn, &Turn, &super::OutcomeFact)> {
        Self::matching_handwritten_notice(records, before, NoticeHistory::Shared)
    }

    #[cfg(all(target_os = "linux", feature = "installed-resident-output"))]
    fn matching_handwritten_notice(
        records: &[Record],
        before: u64,
        history: NoticeHistory,
    ) -> Option<(&Turn, &Turn, &super::OutcomeFact)> {
        // Subsequent typed turns still refer to the same image. A newer
        // handwritten request starts a different chain, even on the same page.
        let mut previous = records.iter().rev().filter_map(|record| match record {
            Record::Turn(turn) if turn.sequence < before => Some(turn),
            _ => None,
        });
        let mut next = None;
        let question = loop {
            let turn = previous.next()?;
            if turn.role == Role::User
                && turn.id != crate::writer::stage(turn.exchange, "composer-user")
            {
                break turn;
            }
            next = Some(turn);
        };
        let notice = next?;
        if question.mode != Mode::Reader
            || question.exchange != notice.exchange
            || question.sequence.checked_add(1) != Some(notice.sequence)
            || notice.outcome != Outcome::Failed
            || notice.mode != Mode::Reader
            || !crate::conversation_feedback::is_opened_reply(notice)
        {
            return None;
        }
        // A clarification is attached to the reply. A request that failed
        // before or after transcription records the failure on the question.
        use super::{evidence::FollowupEvidence, AttemptReason};
        let fact = records.iter().find_map(|record| {
            let Record::OutcomeFact(fact) = record else {
                return None;
            };
            if fact.outcome != Outcome::Failed
                || (fact.turn != question.id && fact.turn != notice.id)
            {
                return None;
            }
            // Local stock writes a fresh operation ID. Shared stock uses
            // the deterministic failure receipt for this exact exchange.
            if matches!(
                history,
                NoticeHistory::LocalStock | NoticeHistory::SharedStock
            ) && question.outcome == Outcome::Failed
            {
                if fact.turn != question.id
                    || question.sources.len() != 1
                    || (matches!(history, NoticeHistory::SharedStock)
                        && fact.id
                            != crate::writer::stage(
                                question.exchange,
                                "selected-reader-request-failure",
                            ))
                {
                    return None;
                }
                return crate::conversation_feedback::recognition_failure_message(&fact.reason)
                    .filter(|message| Some(*message) == notice.text.as_deref())
                    .map(|_| fact);
            }
            if matches!(history, NoticeHistory::Local)
                && fact.turn == question.id
                && question.outcome == Outcome::Failed
                && question.text.is_none()
                && fact.id
                    == Self::attempt_outcome_id(
                        crate::conversation_feedback::routing_failure_operation(question.exchange),
                    )
            {
                return crate::conversation_feedback::recognition_failure_message(&fact.reason)
                    .filter(|message| Some(*message) == notice.text.as_deref())
                    .map(|_| fact);
            }
            // A Local notebook can also contain earlier Shared exchanges.
            // Only Local accepts the ordinary answer operation's receipt.
            if matches!(history, NoticeHistory::Local)
                && fact.reason == AttemptReason::ProviderFailure
                && fact.turn == question.id
                && question.outcome == Outcome::Failed
                && fact.id
                    == Self::attempt_outcome_id(FollowupEvidence::provider_failure_operation(
                        question.exchange,
                    ))
            {
                return crate::conversation_feedback::matches_saved_reason(notice, &fact.reason)
                    .then_some(fact);
            }
            let matches = match fact.reason {
                AttemptReason::NoSelection => {
                    fact.turn == question.id
                        && question.outcome == Outcome::Failed
                        && question.text.is_none()
                }
                AttemptReason::UnclearRequest => {
                    fact.turn == notice.id
                        && question.outcome == Outcome::Interpreted
                        && question
                            .text
                            .as_deref()
                            .is_some_and(|text| !text.trim().is_empty())
                }
                AttemptReason::ProviderFailure | AttemptReason::RequestFailed => {
                    fact.turn == question.id
                        && question.outcome == Outcome::Failed
                        && fact.id
                            == crate::writer::stage(
                                question.exchange,
                                "selected-reader-request-failure",
                            )
                }
                _ => false,
            };
            (matches
                && notice.text.as_deref()
                    == Some(crate::conversation_feedback::describe_reason(&fact.reason, false).2))
            .then_some(fact)
        })?;
        Some((question, notice, fact))
    }

    #[cfg(all(target_os = "linux", feature = "installed-resident-output"))]
    fn resident_reader_capture_from<'a>(
        records: &'a [Record],
        request: &Turn,
        binding: &super::BindingReceipt,
        preferred_capture: Option<Uuid>,
        missed: Option<Uuid>,
    ) -> Option<&'a super::ResidentCaptureHistory> {
        use std::collections::BTreeMap;

        // Scope each turn from the binding and retained captures. An older
        // request may have searched a whole file or used a different page.
        let prior = records
            .iter()
            .filter_map(|record| match record {
                Record::Turn(turn)
                    if turn.role == Role::User
                        && missed
                            .map_or(turn.outcome == Outcome::Interpreted, |id| turn.id == id)
                        && turn.sequence < request.sequence =>
                {
                    Some((turn.id, turn))
                }
                _ => None,
            })
            .collect::<BTreeMap<_, _>>();
        records
            .iter()
            .filter_map(|record| match record {
                Record::ResidentCapture(capture)
                    if capture.before.document == binding.source.document
                        && capture.before.page == binding.source.page =>
                {
                    prior
                        .get(&capture.turn)
                        .filter(|turn| turn.sources.contains(&capture.id))
                        .map(|turn| (turn.sequence, capture.id, capture))
                }
                _ => None,
            })
            .max_by_key(|(sequence, id, _)| (Some(*id) == preferred_capture, *sequence, *id))
            .map(|(_, _, capture)| capture.as_ref())
    }

    #[cfg(all(target_os = "linux", feature = "installed-resident-output"))]
    pub(super) fn selected_native_followup_page(
        records: &[Record],
        request: &Turn,
        binding: &super::BindingReceipt,
        preferred_capture: Option<Uuid>,
        missed: Option<Uuid>,
        started_with_typed_question: bool,
    ) -> Result<(super::ContextView, RequestSource)> {
        ensure!(
            resident_source_is_bound(request, binding)?,
            SourceResolutionRefusal::InvalidSource
        );
        let original = Self::resident_reader_capture_from(
            records,
            request,
            binding,
            preferred_capture,
            missed,
        );
        let Some(original) = original else {
            ensure!(
                started_with_typed_question && preferred_capture.is_none() && missed.is_none(),
                SourceResolutionRefusal::InvalidSource
            );
            return Ok((super::ContextView::default(), RequestSource::NoDocument));
        };
        let source = RequestSource::CapturedPage {
            origin_turn: original.turn,
            source_record: original.id,
        };
        let mut input = request.clone();
        input.sources = vec![original.id];
        Ok((
            super::ContextView {
                turns: vec![input],
                resident_captures: vec![original.clone()],
                ..Default::default()
            },
            source,
        ))
    }

    #[cfg(all(target_os = "linux", feature = "installed-resident-output"))]
    pub(crate) fn bound_reader_followup_context(
        &self,
        request: &Turn,
        binding: &super::BindingReceipt,
    ) -> Result<super::ContextView> {
        use super::target::{Action, TargetUse};
        use crate::storage::Namespace;

        let mut page = super::ContextView::default();
        if let Some(envelope) = self
            .store
            .value(Namespace::Conversation, TargetUse::id(request.id))?
        {
            let Record::TargetUse(used) = Self::decode(&envelope)? else {
                anyhow::bail!("Reader turn target use differs");
            };
            ensure!(
                used.turn == request.id && used.conversation == request.conversation,
                "Reader turn target owner differs"
            );
            if used.action == Action::Inherit {
                page.targets = self.target_views(std::slice::from_ref(&*used))?;
                page.target_uses.push(*used);
            }
        }
        let preferred = page
            .targets
            .first()
            .map(|view| view.target.source.record.record);
        if binding.evidence_origin == super::settlement::STOCK_READER_ORIGIN {
            let records = self.inspect(request.conversation, false)?;
            return Self::stock_followup_page(
                &records,
                request,
                binding,
                page,
                NoticeHistory::LocalStock,
            );
        }
        let Some(capture) = self.bound_resident_reader_capture(request, binding, preferred)? else {
            return Ok(super::ContextView::default());
        };
        let original = match page.targets.first().map(|view| &view.source) {
            Some(Record::ResidentCapture(pinned)) if pinned.id == capture.id => {
                ensure!(
                    pinned.conversation == request.conversation
                        && pinned.turn == capture.turn
                        && pinned.before.page == capture.before.page
                        && pinned.before.document == capture.before.document,
                    "Inherited Reader target source differs"
                );
                (**pinned).clone()
            }
            _ => {
                page.targets.clear();
                page.target_uses.clear();
                *capture
            }
        };
        let mut input = request.clone();
        input.sources = vec![original.id];
        page.resident_captures.push(original);
        page.turns.push(input);
        Ok(page)
    }

    /// Select the bound source separately from the recent text window. Typed
    /// exchanges have no new capture, even when the initial question ages out.
    #[cfg(all(target_os = "linux", feature = "installed-resident-output"))]
    pub(super) fn stock_followup_page(
        records: &[Record],
        request: &Turn,
        binding: &super::BindingReceipt,
        mut page: super::ContextView,
        history: NoticeHistory,
    ) -> Result<super::ContextView> {
        // Stock captures are saved page images, not resident screenshots.
        // A new hold can fail on the same page as a prior successful answer.
        // Never substitute that older image for a clarification of this one.
        let missed = if request.id == crate::writer::stage(request.exchange, "composer-user") {
            Self::matching_handwritten_notice(records, request.sequence, history)
                .map(|(question, _, _)| question.id)
        } else {
            None
        };
        let preferred = page
            .targets
            .first()
            .map(|view| view.target.source.record.record);
        let images: std::collections::BTreeMap<_, _> = records
            .iter()
            .filter_map(|record| match record {
                Record::Source(image) => Some((image.id, image)),
                _ => None,
            })
            .collect();
        let eligible = records.iter().filter_map(|record| match record {
            Record::Turn(turn)
                if turn.sequence < request.sequence
                    && missed.map_or(turn.outcome == Outcome::Interpreted, |id| turn.id == id) =>
            {
                turn.sources.iter().find_map(|id| {
                    let image = *images.get(id)?;
                    stock_captured_page_matches(image, turn, binding)
                        .then_some((turn.sequence, image))
                })
            }
            _ => None,
        });
        let Some((_, image)) = eligible
            .max_by_key(|(sequence, image)| (Some(image.id) == preferred, *sequence, image.id))
        else {
            return Ok(super::ContextView::default());
        };
        match page.targets.first().map(|view| &view.source) {
            Some(Record::Source(pinned)) if pinned.id == image.id => {
                ensure!(pinned == image, "Inherited Reader target source differs");
            }
            _ => {
                page.targets.clear();
                page.target_uses.clear();
            }
        }
        let mut input = request.clone();
        input.sources = vec![image.id];
        page.sources.push(image.clone());
        page.turns.push(input);
        Ok(page)
    }

    /// Resolve the caller's declaration as ordinary historical data only.
    /// A subsequent receiver must validate its own snapshot and Provider key.
    pub fn resolve_request_source(
        &self,
        conversation: Uuid,
        request_turn: Uuid,
        directive: SourceDirective,
    ) -> Result<RequestSource> {
        use SourceResolutionRefusal as Refusal;
        ensure!(
            !conversation.is_nil() && !request_turn.is_nil(),
            Refusal::InvalidRequest
        );
        let anchor = match &directive {
            SourceDirective::Inherit {
                request_turn,
                operation,
                ..
            } => {
                let operation = operation.ok_or(Refusal::AnchorRequired)?;
                ensure!(
                    !request_turn.is_nil() && !operation.is_nil(),
                    Refusal::AnchorUnavailable
                );
                let anchor = self
                    .request_evidence(conversation, *request_turn, operation)
                    .map_err(|_| Refusal::AnchorUnavailable)?
                    .ok_or(Refusal::AnchorUnavailable)?;
                #[cfg(test)]
                AFTER_HISTORY.with(|hook| {
                    let callback = hook.borrow_mut().take();
                    if let Some(callback) = callback {
                        callback();
                    }
                });
                Some(anchor.record)
            }
            SourceDirective::Explicit(_) => None,
        };
        let records = self
            .inspect(conversation, false)
            .map_err(|_| Refusal::HistoryUnavailable)?;
        from_records(
            conversation,
            request_turn,
            directive,
            &records,
            anchor.as_ref(),
            false,
            false,
        )
    }
}

#[cfg(all(target_os = "linux", feature = "installed-resident-output"))]
pub(super) enum NoticeHistory {
    Local,
    Shared,
    LocalStock,
    SharedStock,
}

#[cfg(all(target_os = "linux", feature = "installed-resident-output"))]
fn resident_source_is_bound(request: &Turn, binding: &super::BindingReceipt) -> Result<bool> {
    ensure!(
        binding.conversation == request.conversation,
        SourceResolutionRefusal::InvalidSource
    );
    Ok(binding.source.document == binding.observed_document
        && binding
            .observed_order
            .windows(2)
            .any(|pair| pair == [binding.source.page, binding.observed_page]))
}

/// Only callers that have validated the complete ordinary snapshot may use this.
fn from_records(
    conversation: Uuid,
    request_turn: Uuid,
    directive: SourceDirective,
    records: &[Record],
    historical: Option<&RequestEvidence>,
    exact_original_bytes: bool,
    allow_notebook: bool,
) -> Result<RequestSource> {
    use SourceResolutionRefusal as Refusal;
    ensure!(
        !conversation.is_nil() && !request_turn.is_nil(),
        Refusal::InvalidRequest
    );
    let current = request(records, conversation, request_turn)?;
    match directive {
        SourceDirective::Explicit(choice) => {
            original(records, current, choice, 512 * 1024, allow_notebook)
                .map_err(|_| Refusal::InvalidSource)?
                .request_source()
                .map_err(|_| Refusal::InvalidSource.into())
        }
        SourceDirective::Inherit {
            request_turn: prior_request,
            operation,
            expected,
        } => {
            let operation = operation.ok_or(Refusal::AnchorRequired)?;
            ensure!(
                !prior_request.is_nil() && !operation.is_nil(),
                Refusal::AnchorUnavailable
            );
            let anchor = records
                .iter()
                .find_map(|record| match record {
                    Record::RequestEvidence(fact)
                        if fact.operation == operation
                            && fact.request_turn == prior_request
                            && fact.conversation == conversation
                            && fact.id == RequestEvidence::identity(operation) =>
                    {
                        Some(fact.as_ref())
                    }
                    _ => None,
                })
                .ok_or(Refusal::AnchorUnavailable)?;
            if let Some(historical) = historical {
                // Preserve standalone readback/current-snapshot equality.
                ensure!(anchor == historical, Refusal::AnchorUnavailable);
            }
            let prior = request(records, conversation, anchor.request_turn)?;
            ensure!(prior.sequence < current.sequence, Refusal::NotEarlier);
            match recorded_source(&anchor.frame_json).map_err(|_| Refusal::AnchorUnavailable)? {
                SourceAssociation::NoDocument => {
                    ensure!(expected.is_none(), Refusal::UnexpectedKey);
                    Ok(RequestSource::NoDocument)
                }
                prior @ SourceAssociation::CapturedPage { .. } => {
                    ensure!(expected.is_none(), Refusal::UnexpectedKey);
                    let choice = prior.request_source()?;
                    let source = original(records, current, choice, 512 * 1024, allow_notebook)
                        .map_err(|_| Refusal::InvalidSource)?;
                    ensure!(source == prior, Refusal::ChangedSource);
                    source.request_source()
                }
                SourceAssociation::Original {
                    origin_turn,
                    source_record,
                    expected: original_key,
                } => {
                    let source_identity =
                        source_id(&source_record).ok_or(Refusal::InvalidSource)?;
                    let choice = RequestSource::Original {
                        origin_turn,
                        source_record: source_identity,
                        expected: expected.ok_or(Refusal::IndependentKeyRequired)?,
                    };
                    let SourceAssociation::Original {
                        origin_turn,
                        source_record: current_source,
                        expected,
                    } = original(records, current, choice, 512 * 1024, allow_notebook)
                        .map_err(|_| Refusal::InvalidSource)?
                    else {
                        return Err(Refusal::InvalidSource.into());
                    };
                    ensure!(current_source == source_record, Refusal::ChangedSource);
                    if matches!(source_record.as_ref(), Record::ArchivedNormalizedSource(_)) {
                        ensure!(expected == original_key, Refusal::ChangedSource);
                    } else if exact_original_bytes {
                        ensure!(
                            expected.document == original_key.document
                                && expected.format == original_key.format
                                && expected.source_sha256 == original_key.source_sha256,
                            Refusal::ChangedSource
                        );
                    }
                    Ok(RequestSource::Original {
                        origin_turn,
                        source_record: source_identity,
                        expected,
                    })
                }
            }
        }
    }
}

/// Explicit frames retain their original receiving validation/order/refusals.
pub(super) fn for_frame(
    records: &[Record],
    conversation: Uuid,
    request_turn: Uuid,
    directive: SourceDirective,
    exact_original_bytes: bool,
    allow_notebook: bool,
) -> Result<RequestSource> {
    match directive {
        SourceDirective::Explicit(source) => Ok(source),
        inherited => from_records(
            conversation,
            request_turn,
            inherited,
            records,
            None,
            exact_original_bytes,
            allow_notebook,
        ),
    }
}

#[cfg(test)]
thread_local! {
    static AFTER_HISTORY: std::cell::RefCell<Option<Box<dyn FnOnce()>>> =
        std::cell::RefCell::new(None);
}

#[cfg(test)]
mod tests;
