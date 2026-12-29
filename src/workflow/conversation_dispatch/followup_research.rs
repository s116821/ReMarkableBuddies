//! Research composition for an admitted ordinary follow-up.
use super::RequestScope;
use crate::{
    config::{researched_reader::OrdinarySearch, Config},
    conversation::{
        receiving::{
            answer::{self, FollowupAttachments},
            memory::{research::FrozenResearchContext, FrozenSourceMemoryContext},
            memory::{
                research::{
                    openai::{OpenAIWebResearch, TransportOptions},
                    ResearchDirective, ResearchInput, ResearchOptions, ResearchPolicy,
                    ResearchRefusal,
                },
                CombinedBudget,
            },
            FrozenRequestContext,
        },
        Ledger, SourceObservation,
    },
    llm::{LLMEngine, ModelHandoff},
    memory::LocalMemory,
    storage::{digest, Uuid},
};
use anyhow::{ensure, Context, Result};
use std::time::Instant;

/// The trusted current input owner supplies this decision. Matching bytes
/// verify correspondence and do not classify the question.
pub(crate) struct FollowupResearch<'a> {
    operation: Uuid,
    visit: &'a SourceObservation,
    question_sha256: String,
    pub(super) answer: ResearchRequest<'a>,
}

pub(in crate::workflow) struct ResearchRequest<'a> {
    pub(in crate::workflow) directive: ResearchDirective,
    pub(in crate::workflow) search: Option<OrdinarySearch<'a>>,
    pub(in crate::workflow) deadline: Instant,
    pub(in crate::workflow) images: answer::AnswerImages,
    pub(in crate::workflow) display_answer_space: Option<usize>,
}

impl<'a> FollowupResearch<'a> {
    #[allow(dead_code)]
    pub(crate) fn new(
        scope: &'a RequestScope,
        question: &str,
        directive: ResearchDirective,
        search: Option<OrdinarySearch<'a>>,
        deadline: Instant,
    ) -> Self {
        Self {
            operation: scope.operation,
            visit: &scope.source,
            question_sha256: digest(question.as_bytes()),
            answer: ResearchRequest {
                directive,
                search,
                deadline,
                images: answer::AnswerImages::History,
                display_answer_space: None,
            },
        }
    }

    pub(super) fn check(&self, scope: &RequestScope, question: &str) -> Result<()> {
        ensure!(
            self.operation == scope.operation
                && self.visit == &scope.source
                && self.question_sha256 == digest(question.as_bytes()),
            "Reader research intent does not match the current question"
        );
        ensure!(
            Instant::now() < self.answer.deadline,
            "Reader follow-up deadline expired"
        );
        Ok(())
    }
}

pub(in crate::workflow) fn budget() -> CombinedBudget {
    CombinedBudget {
        max_encoded_bytes: 512 * 1024,
        max_tokens: 512 * 1024,
    }
}

pub(in crate::workflow) fn once<T>(
    submit: &impl Fn(&mut dyn FnMut() -> Result<()>) -> Result<()>,
    stage: impl FnOnce(&mut ModelHandoff<'_>) -> Result<T>,
) -> Result<T> {
    let mut attempted = false;
    let mut accepted = false;
    let mut refused = None;
    let result = stage(&mut |execute| {
        if std::mem::replace(&mut attempted, true) {
            accepted = false;
            anyhow::bail!("Reader follow-up stage already attempted");
        }
        if let Err(error) = submit(execute) {
            refused = Some(error);
            anyhow::bail!("Reader follow-up handoff refused");
        }
        accepted = true;
        Ok(())
    });
    if let Some(error) = refused {
        return Err(error);
    }
    if result
        .as_ref()
        .is_err_and(|error| error.is::<crate::llm::ProviderRefused>())
    {
        ensure!(
            accepted,
            "Reader follow-up refusal without admitted submission"
        );
    }
    let result = result?;
    ensure!(
        accepted,
        "Reader follow-up stage bypassed guarded submission"
    );
    Ok(result)
}

pub(in crate::workflow) fn lookup_required(
    context: FrozenSourceMemoryContext,
    config: &Config,
    search: &OrdinarySearch<'_>,
    options: ResearchOptions,
    deadline: Instant,
    progress: &mut dyn FnMut() -> Result<()>,
    handoff: &mut ModelHandoff<'_>,
) -> Result<FrozenResearchContext> {
    let models = search.resolve(config).map_err(|error| {
        let refused = anyhow::Error::new(ResearchRefusal::Unavailable);
        if error.is::<crate::config::researched_reader::ResearchKeyUnavailable>() {
            refused.context(crate::config::researched_reader::ResearchKeyUnavailable)
        } else {
            refused
        }
    })?;
    let (model, endpoint, credential) = models
        .required_search()
        .map_err(|_| ResearchRefusal::Unavailable)?;
    let endpoint = search.endpoint(endpoint);
    #[cfg(all(test, target_os = "linux", feature = "development-resident-bootstrap"))]
    let endpoint = crate::workflow::orchestrator::researched_fixture::endpoint(endpoint)?;
    #[cfg(not(all(test, target_os = "linux", feature = "development-resident-bootstrap")))]
    let endpoint = endpoint.to_owned();
    progress()?;
    let mut progress = |_| progress();
    let provider = OpenAIWebResearch::new(
        model.into(),
        endpoint,
        credential.into(),
        TransportOptions::default(),
        &mut progress,
    )?
    .with_guarded_dispatch(handoff, deadline);
    context.with_research(
        ResearchInput {
            policy: ResearchPolicy::Required,
            directive: ResearchDirective::UsePolicy,
            provider: Some(&provider),
            options,
        },
        budget(),
        |text| Ok(text.len()),
    )
}

#[allow(clippy::too_many_arguments)]
pub(in crate::workflow) fn answer(
    ledger: &Ledger,
    engine: &mut dyn LLMEngine,
    context: FrozenRequestContext,
    config: &Config,
    preference: &crate::config::PersonalizationSnapshot,
    memory: Option<&LocalMemory>,
    timestamp: u64,
    policy: ResearchPolicy,
    research: &ResearchRequest<'_>,
    check: &impl Fn() -> Result<()>,
    submit: impl Fn(&mut dyn FnMut() -> Result<()>) -> Result<()>,
) -> Result<String> {
    let count = |text: &str| Ok(text.len());
    check()?;
    let images = FollowupAttachments::acquire(
        ledger,
        &context,
        &research.images,
        research.display_answer_space,
    )?;
    let memory = memory
        .map(|provider| {
            Ok::<_, anyhow::Error>((
                provider,
                config.memory.profile.context("memory profile absent")?,
            ))
        })
        .transpose()?;
    let context =
        context.with_followup_memory(memory, ledger.store(), timestamp, budget(), count)?;
    check()?;
    let options = ResearchOptions {
        now_ms: timestamp,
        max_queries: 4,
        max_sources: 8,
        max_evidence_bytes: 16 * 1024,
    };
    let directive = research.directive;
    let deadline = research.deadline;
    let context =
        if directive == ResearchDirective::NoInternet || policy != ResearchPolicy::Required {
            context.with_research(
                ResearchInput {
                    policy,
                    directive,
                    provider: None,
                    options,
                },
                budget(),
                count,
            )?
        } else {
            let search = research
                .search
                .as_ref()
                .ok_or(ResearchRefusal::Unavailable)?;
            check()?;
            once(&submit, |handoff| {
                lookup_required(
                    context,
                    config,
                    search,
                    options,
                    deadline,
                    &mut || check(),
                    handoff,
                )
            })?
        };
    check()?;
    let draft = once(&submit, |handoff| {
        answer::answer_followup_guarded(
            &context,
            engine,
            &images,
            preference,
            count,
            &mut |_| check(),
            handoff,
            deadline,
        )
    })?;
    check()?;
    answer::render_references(&draft)
}
