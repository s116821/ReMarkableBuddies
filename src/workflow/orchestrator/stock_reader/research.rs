//! Research for an already opened notebook Reader exchange.
use super::*;
use crate::workflow::conversation_dispatch::Dispatch;
use crate::{
    config::{researched_reader::OrdinarySearch, PersonalizationSnapshot},
    conversation::{
        evidence::{FollowupEvidence, FollowupRequestHead},
        receiving::{
            answer::{self, AnswerRefusal, FollowupAttachments},
            memory::research::{
                ResearchDirective, ResearchInput, ResearchOptions, ResearchPolicy, ResearchRefusal,
            },
            FollowupMedia, FrozenRequestContext, ReceivingBudget, RequestSource,
        },
        resolution::SourceDirective,
    },
    workflow::{
        conversation_dispatch::followup_research::{self, ResearchRequest},
        reader_attempt::Attempt,
    },
};
use std::cell::{Cell, RefCell};

#[cfg(test)]
pub(crate) use crate::workflow::reader_intent::Intent as FixtureIntent;

pub(crate) fn with_web_policy<T>(
    local: Option<&Dispatch<'_>>,
    policy: ResearchPolicy,
    intent: Option<Intent>,
    run: impl FnOnce(&Dispatch<'_>) -> Result<T>,
) -> Result<Option<T>> {
    let Some(dispatch) = local else {
        return Ok(None);
    };
    if uses_web_policy(policy, intent)? {
        run(dispatch).map(Some)
    } else {
        Ok(None)
    }
}

// Only the permission to search is uncertain. Keep the verified question and
// withhold the tool for this turn unless a required lookup needs clarification.
pub(in crate::workflow::orchestrator) fn notebook_directive(
    policy: ResearchPolicy,
    intent: Intent,
) -> Result<ResearchDirective, RequestFailure> {
    match intent {
        Intent::NoRestriction => Ok(ResearchDirective::UsePolicy),
        Intent::Unclear if policy == ResearchPolicy::Required => {
            Err(RequestFailure(AttemptReason::UnclearRequest))
        }
        Intent::Unclear | Intent::NoInternet => Ok(ResearchDirective::NoInternet),
    }
}

pub(in crate::workflow::orchestrator) fn uses_web_policy(
    policy: ResearchPolicy,
    intent: Option<Intent>,
) -> Result<bool> {
    if policy == ResearchPolicy::Disabled {
        return Ok(false);
    }
    let intent = intent.ok_or(RequestFailure(AttemptReason::UnclearRequest))?;
    Ok(notebook_directive(policy, intent)? == ResearchDirective::UsePolicy)
}

type SelectedMemory<'a> = (
    &'a dyn crate::memory::Provider,
    &'a crate::memory::Query,
    &'a crate::memory::QueryResult,
);

/// Only confirm runs under the store gates. Polling a newly submitted reply
/// may need to write the next turn and must happen outside those gates.
pub(in crate::workflow::orchestrator) struct SelectedProgress<'a> {
    pub poll: &'a mut dyn FnMut() -> Result<()>,
    pub confirm: &'a mut dyn FnMut() -> Result<()>,
    pub started: &'a dyn Fn(Instant),
}

pub(in crate::workflow::orchestrator) fn answer_selected(
    ledger: &Ledger,
    engine: &mut dyn LLMEngine,
    attempt: &Attempt,
    binding: &crate::conversation::SelectedBindingCandidate,
    (question, preference): (&str, &PersonalizationSnapshot),
    memory: Option<SelectedMemory<'_>>,
    SelectedProgress {
        poll,
        confirm,
        started,
    }: SelectedProgress<'_>,
) -> Result<String> {
    let selected = attempt.selected_first_answer()?;
    let (policy, _) = selected.first_output_admission()?;
    let mut check = || {
        attempt.model_progress()?;
        poll()
    };
    check()?;
    let context = selected.notebook_research_context(binding, question)?;
    let images = FollowupAttachments::acquire(
        ledger,
        &context,
        &answer::AnswerImages::Original(None),
        Some(KEYBOARD_MAX_CHARACTERS - format_answer_after_question("").len()),
    )?;
    let input = memory
        .map(|(_, query, view)| {
            let profile = policy
                .config()
                .memory
                .profile
                .context("selected memory profile absent")?;
            Ok::<_, anyhow::Error>((profile, query, view))
        })
        .transpose()?;
    let count = |text: &str| Ok(text.len());
    let context =
        context.with_selected_notebook_memory(input, followup_research::budget(), count)?;
    let joined = memory.map(|(provider, _, view)| (provider, view));
    let options = ResearchOptions {
        now_ms: clock_ms()?,
        max_queries: 4,
        max_sources: 8,
        max_evidence_bytes: 16 * 1024,
    };
    check()?;
    let automatic =
        policy.config().research_policy_snapshot()?.policy() == ResearchPolicy::Automatic;
    let context = if automatic {
        // The caller already checked the current question's web intent. Under
        // Automatic, the answer itself owns the only model handoff.
        context.with_research(
            ResearchInput {
                policy: ResearchPolicy::Automatic,
                directive: ResearchDirective::UsePolicy,
                provider: None,
                options,
            },
            followup_research::budget(),
            count,
        )?
    } else {
        selected
            .run_model_with_guard(
                &mut check,
                joined,
                confirm,
                |progress, handoff, deadline| {
                    followup_research::lookup_required(
                        context,
                        policy.config(),
                        &OrdinarySearch::for_installed_page(),
                        options,
                        deadline,
                        progress,
                        &mut |submit| {
                            handoff(submit)?;
                            started(deadline);
                            Ok(())
                        },
                    )
                },
            )
            .map_err(|error| {
                if matches!(
                    error.downcast_ref::<ResearchRefusal>(),
                    Some(ResearchRefusal::Unavailable)
                ) {
                    RequestFailure(AttemptReason::RequestFailed).into()
                } else {
                    error
                }
            })
            .context("send selected notebook web lookup")?
    };
    check()?;
    let draft = selected
        .run_model_with_guard(
            &mut check,
            joined,
            confirm,
            |progress, handoff, deadline| {
                answer::answer_followup_guarded(
                    &context,
                    engine,
                    &images,
                    preference,
                    count,
                    &mut |_| progress(),
                    &mut |submit| {
                        handoff(submit)?;
                        // Progress and newer-Submit polling start at the first
                        // accepted handoff. Required already started at lookup.
                        if automatic {
                            started(deadline);
                        }
                        Ok(())
                    },
                    deadline,
                )
            },
        )
        .context("send selected notebook researched answer")?;
    check()?;
    answer::render_references(&draft)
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
    let range =
        Ledger::stock_research_range(&records, binding.receipt(), question, &context_budget)?;
    let prepared = ledger.prepare_declared_evidence(
        question.conversation,
        question.id,
        Some(range),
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
        images: answer::AnswerImages::Original(None),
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
            if handoffs.get() == 1 + usize::from(policy == ResearchPolicy::Required)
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
