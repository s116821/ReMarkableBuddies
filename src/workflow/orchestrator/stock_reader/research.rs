//! Research for an already opened ordinary stock Reader exchange.
use super::*;
use crate::workflow::conversation_dispatch::Dispatch;
use crate::{
    config::{researched_reader::OrdinarySearch, PersonalizationSnapshot},
    conversation::{
        evidence::{FollowupEvidence, FollowupRequestHead},
        receiving::{
            answer::AnswerRefusal,
            memory::research::{ResearchDirective, ResearchPolicy, ResearchRefusal},
            FollowupMedia, FrozenRequestContext, ReceivingBudget, RequestSource,
        },
        resolution::SourceDirective,
    },
    workflow::conversation_dispatch::followup_research::{self, ResearchRequest},
};
use std::cell::{Cell, RefCell};

#[cfg(test)]
pub(crate) use crate::workflow::reader_intent::Intent as FixtureIntent;

pub(crate) fn if_required<T>(
    local: Option<&Dispatch<'_>>,
    policy: ResearchPolicy,
    intent: Option<Intent>,
    run: impl FnOnce(&Dispatch<'_>) -> Result<T>,
) -> Result<Option<T>> {
    let Some(dispatch) = local else {
        return Ok(None);
    };
    if policy == ResearchPolicy::Disabled {
        return Ok(None);
    }
    match intent {
        Some(Intent::NoRestriction) => run(dispatch).map(Some),
        Some(Intent::NoInternet) => Ok(None),
        Some(Intent::Unclear) | None => Err(RequestFailure(AttemptReason::UnclearRequest).into()),
    }
}

pub(crate) fn prepare(
    ledger: &Ledger,
    question: &Turn,
    source: Uuid,
    (document, page): (Uuid, Uuid),
    expected_root: &ExpectedHeads,
    expected_turn: &ExpectedHeads,
) -> Result<(FrozenRequestContext, FollowupEvidence)> {
    let HistoricalPageAssociationInspection::HistoricalCandidate(binding) =
        ledger.inspect_page_association(question.conversation, document, page)?
    else {
        anyhow::bail!("Stock Reader research binding changed");
    };
    let head = FollowupRequestHead::from_stock_interpretation(
        ledger,
        question,
        expected_root,
        expected_turn,
    )?;
    let context_budget = ContextBudget {
        max_text_bytes: 24 * 1024,
        max_turns: 7,
        provider_token_limit: Some(96 * 1024),
    };
    let records = ledger.inspect(question.conversation, false)?;
    let turns = Ledger::recent_bound_reader_turns(
        &records,
        binding.receipt(),
        true,
        &context_budget,
        |turns| {
            Ok(turns
                .iter()
                .filter_map(|turn| turn.text.as_deref())
                .map(str::len)
                .sum())
        },
    )?;
    ensure!(
        turns.last() == Some(question),
        "Stock Reader research turn changed"
    );
    let start = turns
        .first()
        .context("Stock Reader research history absent")?
        .sequence;
    let end_exclusive = question
        .sequence
        .checked_add(1)
        .context("Stock Reader history overflow")?;
    let prepared = ledger.prepare_declared_evidence(
        question.conversation,
        question.id,
        Some(crate::conversation::TurnRange {
            start,
            end_exclusive,
        }),
        SourceDirective::Explicit(RequestSource::CapturedPage {
            origin_turn: question.id,
            source_record: source,
        }),
        ReceivingBudget {
            context: context_budget,
            max_encoded_bytes: 96 * 1024,
            max_passages: 8,
            max_passage_bytes: 16 * 1024,
            neighbors: false,
        },
        None,
        |text| Ok(text.len()),
        Some(head),
        None,
        FollowupMedia::BoundPage,
        Some(&binding),
    )?;
    ensure!(
        prepared.context().request() == question,
        "Stock Reader research request changed"
    );
    ledger.persist_followup_evidence(Uuid::new_v4(), clock_ms()?, prepared)
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn answer(
    ledger: &Ledger,
    engine: &mut dyn LLMEngine,
    dispatch: &Dispatch<'_>,
    preference: &PersonalizationSnapshot,
    check_owner: &mut dyn FnMut() -> Result<()>,
    policy: ResearchPolicy,
    deadline: Instant,
    (context, evidence): (FrozenRequestContext, FollowupEvidence),
) -> Result<(String, FollowupEvidence)> {
    dispatch.require_ledger(ledger)?;
    let research = ResearchRequest {
        directive: ResearchDirective::UsePolicy,
        search: Some(OrdinarySearch::for_installed_page()),
        deadline,
        original_image_only: true,
        display_answer_space: Some(
            KEYBOARD_MAX_CHARACTERS - format_answer_after_question("").len(),
        ),
    };
    let check_owner = RefCell::new(check_owner);
    let progress = || {
        ensure!(
            Instant::now() < deadline,
            "Stock Reader research request expired"
        );
        (check_owner.borrow_mut())()
    };
    let check = || {
        progress()?;
        evidence.with_current(ledger, || Ok(()))
    };
    let handoffs = Cell::new(0);
    let submit = |call: &mut dyn FnMut() -> Result<()>| {
        progress()?;
        evidence.with_current(ledger, call)?;
        handoffs.set(handoffs.get() + 1);
        Ok(())
    };
    match followup_research::answer(
        ledger,
        engine,
        context,
        dispatch.config,
        preference,
        dispatch.local_memory().as_deref(),
        clock_ms()?,
        policy,
        &research,
        &check,
        submit,
    ) {
        Err(error)
            if error.is::<crate::llm::ProviderRefused>()
                || matches!(
                    error.downcast_ref::<ResearchRefusal>(),
                    Some(ResearchRefusal::Unavailable)
                ) =>
        {
            check()?;
            Err(RequestFailure(AttemptReason::ProviderFailure).into())
        }
        Err(error)
            if handoffs.get() == 2
                && matches!(
                    error.downcast_ref::<AnswerRefusal>(),
                    Some(AnswerRefusal::EngineFailed | AnswerRefusal::InvalidOutput)
                ) =>
        {
            check()?;
            Err(RequestFailure(AttemptReason::RequestFailed).into())
        }
        outcome => outcome.map(|answer| (answer, evidence)),
    }
}
