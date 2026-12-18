//! Send the committed follow-up once and keep its answer before typing it.
use super::*;
use crate::{
    conversation::{
        receiving::answer::{followup_payload, send_followup, FollowupAnswer},
        SelectedReaderAcknowledgment,
    },
    memory::{Provider, QueryResult},
    workflow::resident_source::editor::{EditorReply, Offer},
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
        let mut engine = scope.engine()?;
        let notebook = Notebook::installed()?.for_typed_reply();
        let opened = notebook.select_in(&cleared.session)?;
        let target = StockOutputTarget {
            notebook: &notebook,
            opened: &opened,
            baseline: Some(scene),
            inserted: false,
        };
        let (question, token) = page::Question::show(&scope, self, &target, &mut input, None)?;
        let (accepted, generated) = scope.respond(&token, request, &mut engine, &mut || {
            self.check_request_progress()
        })?;
        Ok(
            match question.finish(&scope, self, &mut input, &accepted, &generated, None) {
                Ok(Some(_)) => TypedReplyDelivery::Confirmed,
                Ok(None) => TypedReplyDelivery::AwaitingPage,
                Err(error) => {
                    log::info!(
                        "Shared Reader retained the answer without confirmed display: {error:#}"
                    );
                    TypedReplyDelivery::AwaitingPage
                }
            },
        )
    }

    /// Retain the editor's exact offer in the selected conversation before
    /// acknowledging its clear. Only a verified save can arm another wait.
    pub(in crate::workflow) fn submit_selected_native_reader(
        &mut self,
        config_path: &Path,
        conversation: Uuid,
        offer: Offer,
    ) -> Result<EditorReply> {
        let Offer {
            armed,
            draft,
            text,
            input,
            retained,
        } = offer;
        ensure!(
            retained.is_none(),
            "Shared Reader requires an unretained Submit"
        );
        let operation = Uuid::from_bytes(*draft.0.as_bytes());
        let expected = armed.observation();
        let (reader, policy, token) = self.shared_composer(config_path)?;
        let binding = bound_page(&reader, &token, conversation, expected)?;
        ensure!(
            binding.binding_revision() == armed.binding_revision
                && armed.root_revision == Some(binding.root_revision()),
            "Shared Reader conversation changed after the editor was armed"
        );
        let notebook = Notebook::installed()?.for_typed_reply();
        self.with_native_reply_input(expected, input, |workflow, input, identity, keyboard| {
            let opened = StockTypedBaseline::submitted_page(&notebook, identity, expected)?;
            confirm_stock(&notebook, &opened, input)?;
            use crate::workflow::resident_output::development::saved_reader::{
                draft_scene, stock_typed_insertion,
            };
            let (current, current_scene) = draft_scene(identity, &opened.facts)?;
            ensure!(
                current.document == expected.document && current.page == expected.page
                    && current.visit == expected.visit && current.session == expected.session
                    && current.capability_revision == expected.capability_revision,
                "Shared Reader editor visit changed"
            );
            ensure!(
                binding.receipt().matches_resident_placement(expected.page, opened.order().into_iter()),
                "Shared Reader page is no longer adjacent to its source"
            );
            if let Some(order) = expected.order_revision.as_deref() {
                ensure!(
                    order == digest(&serde_json::to_vec(&opened.order())?),
                    "Shared Reader page order changed"
                );
            }
            let page = native_text::read(&current_scene)?;
            if page != armed.page {
                let edited = stock_typed_insertion(&armed.page, &page)?;
                ensure!(edited == text, "Shared Reader scene differs from the submitted draft");
            }
            input.require_quiet()?;
            let mut user = turn(
                conversation, operation, Role::User, Outcome::Interpreted, Some(text.clone()),
            )?;
            user.id = crate::writer::stage(operation, "composer-user");
            let submitted = crate::conversation::selected_reviewed_save::submit_native_reader(
                &reader, &policy, &binding, expected, user, &text,
            )?;
            let scope = SharedStockReader { reader, policy, binding, submitted, previous: armed.page.clone() };
            let (cleared, scene) = workflow.confirm_native_clear(
                &notebook, &opened, identity, input, &current, &scope.previous, &text,
                Some(scope.policy.deadline()),
                |workflow, input| workflow.clear_editor_draft(input, conversation, draft),
            )?;
            let request = scope.submitted.context(&scope.reader, &scope.policy, &scope.binding)?;
            let target = StockOutputTarget {
                notebook: &notebook, opened: &opened, baseline: Some(&scene), inserted: false,
            };
            let mut engine = scope.engine()?;
            let (question, token) = page::Question::show(&scope, workflow, &target, input, Some((&cleared, keyboard)))?;
            let (accepted, generated) = {
                let observer = RefCell::new(&mut *input);
                scope.respond_with_handoff(
                    &token, request, &mut engine,
                    &mut || {
                        workflow.check_request_progress()?;
                        // Keep observing loss during generation. A later edit vetoes
                        // more keys, but does not invalidate an answer in progress.
                        observer.borrow_mut().poll()?;
                        Ok(())
                    },
                    &mut || {
                        observer.borrow_mut().require_quiet()?;
                        question.require_native_current(identity)?;
                        observer.borrow_mut().require_quiet()
                    },
                )?
            };
            match question.finish(&scope, workflow, input, &accepted, &generated, Some(identity)) {
                Ok(Some((observation, page, root_revision))) => {
                    let next = StockTypedBaseline::saved_selected_reply(
                        observation,
                        scope.binding.binding_revision(),
                        root_revision,
                        page,
                    ).inspect_err(|error| log::warn!("Shared Reader next draft unavailable: {error:#}")).ok();
                    Ok(EditorReply { delivery: Ok(TypedReplyDelivery::Confirmed), next })
                }
                Ok(None) => Ok(EditorReply { delivery: Ok(TypedReplyDelivery::AwaitingPage), next: None }),
                Err(error) => {
                    log::info!("Shared Reader retained the answer without confirmed native display: {error:#}");
                    Ok(EditorReply { delivery: Ok(TypedReplyDelivery::AwaitingPage), next: None })
                }
            }
        })
    }
}

impl SharedStockReader {
    fn engine(&self) -> Result<OpenAI> {
        let effective = config::resolve(
            self.policy.config(),
            Overrides::default(),
            Environment::current(),
        )?;
        Ok(OpenAI::new(
            effective.model,
            effective.key.into_string(),
            effective.base_url,
        )
        .with_single_request())
    }

    pub(super) fn respond(
        &self,
        token: &SelectionToken,
        request: SelectedReaderRequest,
        engine: &mut dyn LLMEngine,
        progress: &mut dyn FnMut() -> Result<()>,
    ) -> Result<(SelectionToken, SelectedReaderAcknowledgment)> {
        self.respond_with_handoff(token, request, engine, progress, &mut || Ok(()))
    }

    fn respond_with_handoff(
        &self,
        token: &SelectionToken,
        request: SelectedReaderRequest,
        engine: &mut dyn LLMEngine,
        progress: &mut dyn FnMut() -> Result<()>,
        require_handoff: &mut dyn FnMut() -> Result<()>,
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
            |engine, progress| self.send(token, joined, engine, progress, require_handoff),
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
        require_handoff: &mut dyn FnMut() -> Result<()>,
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
                    require_handoff()?;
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
