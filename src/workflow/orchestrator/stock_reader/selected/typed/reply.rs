//! Send the committed follow-up once and keep its answer before typing it.
use super::*;
use crate::{
    conversation::{
        receiving::answer::{followup_payload, send_followup, FollowupAnswer},
        SelectedReaderAcknowledgment,
    },
    memory::{Provider, QueryResult},
};

impl Workflow {
    /// Called on a verified clear event for an explicit shared Reader Submit.
    /// A stale observation leaves the submission pending for the correct event.
    pub fn finish_shared_stock_reader(
        &mut self,
        pending: &mut Option<SharedStockReader>,
        cleared: &SourceObservation,
        scene: &[u8],
        mut input: RequestInput,
    ) -> Result<TypedReplyDelivery> {
        let (scope, request) = self.take_shared_reader(pending, cleared, scene)?;
        let effective = config::resolve(
            scope.policy.config(),
            Overrides::default(),
            Environment::current(),
        )?;
        let mut engine = OpenAI::new(
            effective.model,
            effective.key.into_string(),
            effective.base_url,
        )
        .with_single_request();
        let notebook = Notebook::installed()?.for_typed_reply();
        let opened = notebook.select_in(&cleared.session)?;
        let target = StockOutputTarget {
            notebook: &notebook,
            opened: &opened,
            baseline: Some(scene),
            inserted: false,
        };
        let (question, token) = page::Question::show(&scope, self, &target, &mut input)?;
        let (accepted, generated) = scope.respond(&token, request, &mut engine, &mut || {
            self.check_request_progress()
        })?;
        Ok(
            match question.finish(&scope, self, &mut input, &accepted, &generated) {
                Ok(()) => TypedReplyDelivery::Confirmed,
                Err(error) => {
                    log::info!(
                        "Shared Reader retained the answer without confirmed display: {error:#}"
                    );
                    TypedReplyDelivery::AwaitingPage
                }
            },
        )
    }
}

impl SharedStockReader {
    pub(super) fn respond(
        &self,
        token: &SelectionToken,
        request: SelectedReaderRequest,
        engine: &mut dyn LLMEngine,
        progress: &mut dyn FnMut() -> Result<()>,
    ) -> Result<(SelectionToken, SelectedReaderAcknowledgment)> {
        let SelectedReaderRequest {
            context,
            source,
            images,
        } = request;
        ensure!(
            context.request() == self.user(),
            "Shared Reader request changed"
        );
        let text = self
            .user()
            .text
            .as_deref()
            .context("Missing typed question")?;
        let payload = followup_payload(context.history(), &source, text, &images)?;
        let preference = self.policy.config().personalization_snapshot()?;
        let provider = stock_memory(&self.reader, &self.policy)?;
        let memory = provider
            .as_deref()
            .map(|provider| {
                use crate::memory::{Query, Status};
                let mut query = Query::new(text.to_owned(), self.user().created_ms);
                query.document = Some(self.submitted.visit().document);
                let reserved = {
                    let mut reads = self.policy.reads(ReaderPhase::Result)?;
                    crate::memory::selected::reserve_reader_query(&mut reads, false)?
                };
                let view = provider.query_selected_reader(&query, reserved)?;
                ensure!(
                    view.selected()
                        && match view.status {
                            Status::Complete | Status::CompleteEmpty => true,
                            Status::Partial => !view.context.facts.is_empty(),
                            _ => false,
                        },
                    "Shared Reader memory unavailable"
                );
                Ok::<_, anyhow::Error>((provider, view))
            })
            .transpose()?;
        let joined = memory.as_ref().map(|(provider, view)| (*provider, view));
        let part = joined
            .map(|(_, view)| view)
            .filter(|view| !view.context.facts.is_empty())
            .map(|view| {
                view.encoded().map(|data| {
                    format!("{}\n{data}", crate::memory::context::LOCAL_SNAPSHOT_POLICY)
                })
            })
            .transpose()?;
        let answer = send_followup(
            engine,
            (payload, images),
            &preference,
            (false, true),
            part.as_deref(),
            &mut || {
                progress()?;
                self.policy.check_progress(&self.reader, token)
            },
            |engine, progress| self.send(token, joined, engine, progress),
        )?;
        let FollowupAnswer::ReaderAnswer { text } = answer else {
            anyhow::bail!("Expected a typed Reader reply");
        };
        self.submitted.retain_answer(
            &self.reader,
            &self.policy,
            &self.binding,
            token,
            &text,
            joined.map(|(_, view)| view),
        )
    }

    fn send(
        &self,
        token: &SelectionToken,
        memory: Option<(&dyn Provider, &QueryResult)>,
        engine: &mut dyn LLMEngine,
        progress: &mut dyn FnMut() -> Result<()>,
    ) -> Result<String> {
        let policy = &self.policy;
        let mut attempted = false;
        let mut sent = false;
        let result = engine.execute_with_deadline(
            progress,
            &mut |submit| {
                ensure!(!attempted, "Repeated shared Reader handoff");
                attempted = true;
                let mut reads = policy.reads(ReaderPhase::Submission)?;
                let gates = policy.gates();
                let mut verify =
                    |store: &Store| policy.verify_locked(store, &self.reader, token, &mut reads);
                let mut send = || {
                    ensure!(!sent, "Repeated shared Reader submission");
                    policy.start_model_wait()?;
                    submit()?;
                    sent = true;
                    Ok(())
                };
                if let Some((provider, view)) = memory {
                    provider.with_selected_reader_handoff(
                        view,
                        &self.reader,
                        &gates,
                        &mut verify,
                        &mut send,
                    )
                } else {
                    SelectedAdmission::with_gates(&[&self.reader, gates[0], gates[1]], |store| {
                        verify(store)?;
                        send()
                    })
                }
            },
            policy.deadline(),
        );
        if sent {
            policy.finish_model_wait();
        }
        let response = result?;
        ensure!(sent, "Shared Reader result without provider submission");
        Ok(response)
    }
}
