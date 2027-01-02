//! Send the committed follow-up once and keep its answer before typing it.
use super::*;
use crate::{
    conversation::{
        receiving::answer::{
            followup_payload, send_answer, send_followup, AnswerRefusal, FollowupAnswer,
            FollowupPolicy,
        },
        selected_reviewed_save::{LiveHandwrittenQuestion, LiveReaderQuestion},
        SelectedReaderAcknowledgment,
    },
    conversation_feedback::ReaderFailure,
    device::request_input::InputProgress,
    memory::{Provider, QueryResult},
    workflow::{
        resident_output::development::saved_reader::draft_scene,
        resident_source::editor::{EditorReply, Offer, Submitted},
        selected_resident_reader::feedback::RequestFailure,
    },
    writer::selected::TypedNote,
};
use remarkable_open_sdk::{native_adapter::RuntimeIdentity, OperationId};
use std::cell::RefCell;

mod reviewed;
mod writer;

struct PreparedFollowup {
    payload: String,
    preference: crate::config::PersonalizationSnapshot,
    memory: Option<(Arc<dyn Provider>, QueryResult)>,
    part: Option<String>,
}

enum Route {
    Answer(Box<(SelectionToken, SelectedReaderAcknowledgment)>),
    Writer(TypedNote),
    Notice(&'static str),
    Failed(Box<(FailureReply, Uuid)>),
    SessionLost(Box<(FailureReply, Uuid)>),
}

enum ActiveQuestion<'a> {
    Typed(LiveReaderQuestion<'a>),
    Handwritten(LiveHandwrittenQuestion<'a>),
}

// A save can still contain the previous edit. Never guess which draft is
// newer. Only a change confined to the input line can keep Return available.
fn matches_saved_draft(armed: &StockTypedBaseline, scene: &[u8], text: &str) -> Result<bool> {
    use crate::workflow::resident_output::development::saved_reader::TopInsertion;

    let page = native_text::read(scene)?;
    Ok(page == armed.page || TopInsertion::Draft.read(&armed.page, &page)? == text)
}

fn keep_input(armed: &StockTypedBaseline) -> EditorReply {
    EditorReply {
        delivery: Ok(TypedReplyDelivery::AwaitingPage),
        next: Some(armed.clone()),
    }
}

impl Workflow {
    pub(in crate::workflow) fn retain_shared_handwritten_submit(
        &self,
        config_path: &Path,
        identity: &RuntimeIdentity,
        offer: &mut Offer,
        active: LiveHandwrittenQuestion<'_>,
    ) -> Result<Option<SharedStockReader>> {
        ensure!(
            offer.retained.is_none(),
            "Shared Reader cannot accept a local turn"
        );
        let notebook = Notebook::installed()?.for_typed_reply();
        let editor = SharedEditor {
            config_path,
            conversation: active.opening.receipt().conversation,
            notebook: &notebook,
            identity,
        };
        editor.retain_successor(self, offer, ActiveQuestion::Handwritten(active))
    }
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
    pub(in crate::workflow) fn submit_selected_native_message(
        &mut self,
        config_path: &Path,
        conversation: Uuid,
        mut offer: Offer,
        mut retained: Option<SharedStockReader>,
    ) -> Result<EditorReply> {
        let notebook = Notebook::installed()?.for_typed_reply();
        loop {
            let Offer {
                armed,
                draft,
                text,
                input,
                retained: local,
            } = offer;
            ensure!(local.is_none(), "Shared Reader cannot accept a local turn");
            let expected = armed.observation();
            let mut replacement = None;
            let reply = self.with_native_reply_input(
                expected,
                input,
                |workflow, input, identity, keyboard| {
                    let editor = SharedEditor {
                        config_path,
                        conversation,
                        notebook: &notebook,
                        identity,
                    };
                    if retained.is_none()
                        && armed
                            .writer_display
                            .and_then(|display| display.draft())
                            .is_some()
                        && crate::writer::is_reviewed_save_command(&text)
                    {
                        return editor.save(workflow, input, keyboard, &armed, draft, &text);
                    }
                    let (scope, opened, current) = match retained.take() {
                        Some(scope) => {
                            // The old worker has joined. Do not commit the next question twice.
                            let operation = Uuid::from_bytes(*draft.0.as_bytes());
                            ensure!(
                                scope.user().id == crate::writer::stage(operation, "composer-user")
                                    && scope.user().text.as_deref() == Some(text.as_str())
                                    && scope.submitted.visit() == expected,
                                "Retained Shared Submit differs from the editor offer"
                            );
                            scope
                                .policy
                                .check_progress(&scope.reader, scope.submitted.token())?;
                            let (opened, current) = editor
                                .checked_edit(&scope.binding, input, &armed, &text)?
                                .context("Retained Shared Submit no longer matches the draft")?;
                            (scope, opened, current)
                        }
                        None => match editor.retain(workflow, input, &armed, draft, &text, None)? {
                            Some(submitted) => submitted,
                            None => return Ok(keep_input(&armed)),
                        },
                    };
                    let (cleared, scene) = workflow.confirm_native_clear(
                        &notebook,
                        &opened,
                        identity,
                        input,
                        &current,
                        &scope.previous,
                        &text,
                        Some(scope.policy.deadline()),
                        |workflow, input| workflow.clear_editor_draft(input, conversation, draft),
                    )?;
                    let target = StockOutputTarget {
                        notebook: &notebook,
                        opened: &opened,
                        baseline: Some(&scene),
                        inserted: false,
                    };
                    let (question, token) = page::Question::show(
                        &scope,
                        workflow,
                        &target,
                        input,
                        Some((&cleared, identity, keyboard)),
                    )?;
                    if crate::writer::is_reviewed_save_command(&text) {
                        workflow.end_next_message_wait();
                        return Ok(displayed(question.finish_notice(
                            &scope,
                            workflow,
                            input,
                            &token,
                            (scope.user_revision(), CHOOSE_DRAFT),
                            identity,
                        )));
                    }
                    // Preserve the question on the page even if its source image or
                    // provider settings are unavailable. Save commands never need either.
                    let request = scope.editor_context(&token);
                    let preparation_failure =
                        request.as_ref().err().map(ReaderFailure::preparation);
                    let mut prepared = request.and_then(|request| Ok((request, scope.engine()?)));
                    let response = {
                        let observer = RefCell::new(&mut *input);
                        let mut progress = || {
                            if let Err(error) = workflow.check_request_progress() {
                                return Err(if workflow.runtime_failed() {
                                    error.context(RequestFailure(AttemptReason::Canceled))
                                } else {
                                    error
                                });
                            }
                            // An edit alone vetoes further keys but lets the answer finish.
                            observer.borrow_mut().poll()?;
                            replacement = editor.next_submit(workflow, &scope, &token, None)?;
                            if replacement.is_some() {
                                return Err(Submitted.into());
                            }
                            Ok(())
                        };
                        match prepared.as_mut() {
                            Ok((request, engine)) => scope.route(
                                &token,
                                request,
                                engine,
                                true,
                                &mut progress,
                                &mut || {
                                    observer.borrow_mut().require_quiet()?;
                                    question.require_native_current(identity)?;
                                    observer.borrow_mut().require_quiet()
                                },
                            ),
                            Err(_) => scope.failed_route(
                                &token,
                                preparation_failure
                                    .unwrap_or_else(|| AttemptReason::RequestFailed.into()),
                                None,
                                &mut progress,
                            ),
                        }
                    };
                    if let Ok(Route::Answer(answer)) = &response {
                        // The previous poll preceded the store commit. Consume
                        // a queued Submit before retiring this question's peer.
                        replacement = editor.next_submit(workflow, &scope, &token, Some(answer))?;
                    }
                    if replacement.is_some() {
                        // Leave the unacknowledged offer on the same editor connection.
                        return Err(Submitted.into());
                    }
                    let mut waiting = workflow.take_waiting_question();
                    workflow.end_next_message_wait();
                    match response? {
                        Route::Answer(reply) => {
                            let (accepted, generated) = *reply;
                            let saved = question.finish(
                                &scope,
                                workflow,
                                input,
                                &accepted,
                                &generated,
                                Some((identity, &mut waiting)),
                            );
                            if let (Err(_), Some(armed)) = (&saved, waiting) {
                                let interrupted = input.poll()? == InputProgress::Canceled;
                                let (live, scene) = draft_scene(identity, &opened.facts)?;
                                return scope.keep_next_draft(
                                    armed,
                                    &accepted,
                                    &generated,
                                    &live,
                                    &scene,
                                    interrupted,
                                );
                            }
                            Ok(displayed_answer(saved, |revision| {
                                notebook.select_in(&opened.session).as_ref().ok() == Some(&opened)
                                    && page::native_observation(identity, &target, revision).is_ok()
                            }))
                        }
                        Route::Writer(note) => {
                            let (request, _) = prepared?;
                            editor.write_note(
                                workflow,
                                input,
                                &scope,
                                question,
                                &token,
                                (&request, note),
                            )
                        }
                        Route::SessionLost(canceled) => {
                            if let Some(armed) = waiting {
                                scope.remember_canceled_input(armed, *canceled)?;
                            }
                            Err(RequestFailure(AttemptReason::Canceled).into())
                        }
                        Route::Failed(failure) => question
                            .finish_failure(&scope, workflow, input, *failure, identity, waiting),
                        Route::Notice(message) => Ok(displayed(question.finish_notice(
                            &scope,
                            workflow,
                            input,
                            &token,
                            (scope.user_revision(), message),
                            identity,
                        ))),
                    }
                },
            );
            // OpenAI cancels and joins before returning from the progress error.
            match replacement {
                Some((next, saved)) if !self.runtime_failed() => {
                    offer = next;
                    retained = Some(saved);
                }
                _ => return reply,
            }
        }
    }
}

// The original save settles delivery. Only the same live visit can accept
// the next Submit. Returning later reopens the saved boundary on a fresh visit.
fn displayed_answer(
    result: Result<Option<StockTypedBaseline>>,
    still_open: impl FnOnce(&str) -> bool,
) -> EditorReply {
    let mut reply = displayed(result);
    reply.next = reply.next.filter(|next| {
        next.observation()
            .content_revision
            .as_deref()
            .is_some_and(still_open)
    });
    reply
}

pub(super) fn displayed(result: Result<Option<StockTypedBaseline>>) -> EditorReply {
    let next = result.unwrap_or_else(|error| {
        log::info!("Shared reply retained without confirmed native display: {error:#}");
        None
    });
    let delivery = if next.is_some() {
        TypedReplyDelivery::Confirmed
    } else {
        TypedReplyDelivery::AwaitingPage
    };
    EditorReply {
        delivery: Ok(delivery),
        next,
    }
}

struct SharedEditor<'a> {
    config_path: &'a Path,
    conversation: Uuid,
    notebook: &'a Notebook,
    identity: &'a RuntimeIdentity,
}

impl SharedEditor<'_> {
    fn next_submit(
        &self,
        workflow: &mut Workflow,
        scope: &SharedStockReader,
        token: &SelectionToken,
        answer: Option<&(SelectionToken, SelectedReaderAcknowledgment)>,
    ) -> Result<Option<(Offer, SharedStockReader)>> {
        if !workflow.poll_next_submit(None, answer.is_some())? {
            return Ok(None);
        }
        let mut next = workflow
            .take_editor_offer()
            .context("Missing shared edit")?;
        match self.retain_successor(
            workflow,
            &mut next,
            ActiveQuestion::Typed(LiveReaderQuestion {
                request: &scope.submitted,
                claim: token,
                answer,
            }),
        ) {
            Ok(Some(saved)) => Ok(Some((next, saved))),
            Ok(None) => {
                workflow.keep_shared_question(next.armed);
                Ok(None)
            }
            Err(error) => {
                workflow.end_next_message_wait();
                log::warn!("Shared Reader follow-up was not accepted: {error:#}");
                Ok(None)
            }
        }
    }

    fn retain_successor(
        &self,
        workflow: &Workflow,
        offer: &mut Offer,
        active: ActiveQuestion<'_>,
    ) -> Result<Option<SharedStockReader>> {
        let (question, answer) = match &active {
            ActiveQuestion::Typed(prior) => (
                prior.request.root().revision_id,
                prior.answer.map(|(_, generated)| generated),
            ),
            ActiveQuestion::Handwritten(prior) => (
                prior.root.revision_id,
                prior.answer.map(|(_, generated)| generated),
            ),
        };
        ensure!(
            offer.armed.root_revision == Some(question),
            "Queued Submit belongs to a different question"
        );
        if let Some(generated) = answer {
            // Only the store advanced. Check the same saved question and visit.
            offer.armed.root_revision = Some(generated.root.revision_id);
        }
        let retained = self.retain(
            workflow,
            &mut offer.input,
            &offer.armed,
            offer.draft,
            &offer.text,
            Some(active),
        )?;
        if retained.is_none() {
            // The original question still owns the pending answer and draft.
            offer.armed.root_revision = Some(question);
        }
        Ok(retained.map(|(scope, _, _)| scope))
    }

    fn user(&self, draft: OperationId, text: &str) -> Result<Turn> {
        let operation = Uuid::from_bytes(*draft.0.as_bytes());
        let mut user = turn(
            self.conversation,
            operation,
            Role::User,
            Outcome::Interpreted,
            Some(text.to_owned()),
        )?;
        user.id = crate::writer::stage(operation, "composer-user");
        Ok(user)
    }

    fn retain(
        &self,
        workflow: &Workflow,
        input: &mut RequestInput,
        armed: &StockTypedBaseline,
        draft: OperationId,
        text: &str,
        active: Option<ActiveQuestion<'_>>,
    ) -> Result<Option<(SharedStockReader, Selection, SourceObservation)>> {
        use crate::conversation::selected_reviewed_save::{
            submit_handwritten_successor, submit_native_after_writer, submit_native_reader,
            submit_native_save_clarification, submit_native_successor, INSTALLED_SAVED_DRAFT,
        };

        let expected = armed.observation();
        let (reader, policy, token) = workflow.shared_composer(self.config_path, true)?;
        let binding = bound_page(&reader, &token, self.conversation, expected)?;
        let Some((opened, current)) = self.checked_edit(&binding, input, armed, text)? else {
            return Ok(None);
        };
        let user = self.user(draft, text)?;
        let submitted = match (active, armed.writer_display) {
            (Some(ActiveQuestion::Typed(prior)), _) => {
                submit_native_successor(&reader, &policy, &binding, expected, user, text, prior)?
            }
            (Some(ActiveQuestion::Handwritten(prior)), _) => {
                ensure!(
                    expected.evidence_procedure == INSTALLED_SAVED_DRAFT
                        && prior.saved.content_revision.is_some()
                        && expected.content_revision == prior.saved.content_revision,
                    "Shared handwritten Submit selection or saved question changed"
                );
                submit_handwritten_successor(
                    &reader, &policy, &binding, expected, user, text, prior,
                )?
            }
            (None, display) if crate::writer::is_reviewed_save_command(text) => {
                submit_native_save_clarification(
                    &reader, &policy, &binding, expected, user, text, display,
                )?
            }
            (None, Some(display)) => submit_native_after_writer(
                &reader, &policy, &binding, expected, user, text, display,
            )?,
            (None, None) => submit_native_reader(&reader, &policy, &binding, expected, user, text)?,
        };
        let scope = SharedStockReader {
            reader,
            policy,
            binding,
            submitted,
            previous: armed.page.clone(),
        };
        Ok(Some((scope, opened, current)))
    }

    fn checked_edit(
        &self,
        binding: &SelectedBindingCandidate,
        input: &mut RequestInput,
        armed: &StockTypedBaseline,
        text: &str,
    ) -> Result<Option<(Selection, SourceObservation)>> {
        let expected = armed.observation();
        let opened = StockTypedBaseline::submitted_page(self.notebook, self.identity, expected)?;
        ensure!(
            binding.binding_revision() == armed.binding_revision
                && armed.root_revision == Some(binding.root_revision())
                && binding
                    .receipt()
                    .matches_resident_placement(expected.page, opened.order().into_iter()),
            "Shared Reader conversation or placement changed after the editor was armed"
        );
        confirm_stock(self.notebook, &opened, input)?;
        let (current, current_scene) = draft_scene(self.identity, &opened.facts)?;
        ensure!(
            current.document == expected.document
                && current.page == expected.page
                && current.visit == expected.visit
                && current.session == expected.session
                && current.capability_revision == expected.capability_revision,
            "Shared Reader editor visit changed"
        );
        if let Some(order) = expected.order_revision.as_deref() {
            ensure!(
                order == digest(&serde_json::to_vec(&opened.order())?),
                "Shared Reader page order changed"
            );
        }
        let matches = matches_saved_draft(armed, &current_scene, text)?;
        input.require_quiet()?;
        Ok(matches.then_some((opened, current)))
    }
}

impl SharedStockReader {
    fn engine(&self) -> Result<OpenAI> {
        self.engine_with_profile().map(|(engine, _)| engine)
    }

    fn engine_with_profile(&self) -> Result<(OpenAI, String)> {
        let effective = config::resolve(
            self.policy.config(),
            Overrides::default(),
            Environment::current(),
        )?;
        let engine = OpenAI::new(
            effective.model.clone(),
            effective.key.into_string(),
            effective.base_url,
        )
        .with_single_request();
        Ok((engine, effective.model))
    }

    // The verified question is still the last text written. Only refresh its
    // local input hint. The lost editor cannot receive a notice or a retry.
    fn remember_canceled_input(
        &self,
        armed: StockTypedBaseline,
        (failure, revision): (FailureReply, Uuid),
    ) -> Result<()> {
        ensure!(
            failure.reason == AttemptReason::Canceled,
            "Expected canceled Submit"
        );
        self.arm_failed_input(armed, &failure, revision)?;
        Ok(())
    }

    pub(super) fn keep_failed_draft(
        &self,
        armed: StockTypedBaseline,
        (failure, revision): (&FailureReply, Uuid),
        live: &SourceObservation,
        scene: &[u8],
        interrupted: bool,
    ) -> Result<EditorReply> {
        ensure!(
            matches!(
                failure.reason,
                AttemptReason::ProviderFailure | AttemptReason::RequestFailed
            ) && armed.protects_next_draft(live, scene, interrupted)?,
            "Unsent draft no longer matches the failed question"
        );
        let next = self.arm_failed_input(armed, failure, revision)?;
        Ok(EditorReply {
            delivery: Ok(TypedReplyDelivery::AwaitingPage),
            next: Some(next),
        })
    }

    fn arm_failed_input(
        &self,
        armed: StockTypedBaseline,
        failure: &FailureReply,
        revision: Uuid,
    ) -> Result<StockTypedBaseline> {
        let saved = armed.observation();
        let visit = self.submitted.visit();
        ensure!(
            failure.locally_owned_binding
                && failure.question == self.user().text
                && armed.binding_revision == self.binding.binding_revision()
                && armed.root_revision == Some(self.submitted.root().revision_id)
                && saved.document == visit.document
                && saved.page == visit.page
                && saved.session == visit.session
                && saved.visit == visit.visit,
            "Failed Submit no longer owns the saved question"
        );
        let current = bound_page(
            &self.reader,
            &failure.selection,
            self.user().conversation,
            saved,
        )?;
        ensure!(
            current.binding_revision() == armed.binding_revision,
            "Shared page changed after request failure"
        );
        page::arm_unconfirmed(
            self,
            &current,
            armed.observation,
            armed.page,
            revision,
            true,
        )
    }

    fn keep_next_draft(
        &self,
        armed: StockTypedBaseline,
        accepted: &SelectionToken,
        generated: &SelectedReaderAcknowledgment,
        live: &SourceObservation,
        scene: &[u8],
        interrupted: bool,
    ) -> Result<EditorReply> {
        ensure!(
            armed.binding_revision == self.binding.binding_revision()
                && armed.root_revision == Some(self.submitted.root().revision_id)
                && generated.user == *self.user()
                && armed.protects_next_draft(live, scene, interrupted)?,
            "Unsent draft no longer matches the typed Reader question"
        );
        let current = bound_page(&self.reader, accepted, self.user().conversation, live)?;
        ensure!(
            current.binding_revision() == armed.binding_revision
                && current.root_revision() == generated.root.revision_id,
            "Shared answer changed before resuming input"
        );
        let next = page::arm_unconfirmed(
            self,
            &current,
            armed.observation,
            armed.page,
            generated.turn.revision_id,
            true,
        )?;
        Ok(EditorReply {
            delivery: Ok(TypedReplyDelivery::AwaitingPage),
            next: Some(next),
        })
    }

    pub(super) fn respond(
        &self,
        token: &SelectionToken,
        request: SelectedReaderRequest,
        engine: &mut dyn LLMEngine,
        progress: &mut dyn FnMut() -> Result<()>,
    ) -> Result<(SelectionToken, SelectedReaderAcknowledgment)> {
        match self.route(token, &request, engine, false, progress, &mut || Ok(()))? {
            Route::Answer(reply) => Ok(*reply),
            _ => anyhow::bail!("Expected a typed Reader reply"),
        }
    }

    pub(crate) fn editor_context(&self, claim: &SelectionToken) -> Result<SelectedReaderRequest> {
        self.submitted
            .context_at(&self.reader, &self.policy, &self.binding, Some(claim))
    }

    fn failed_route(
        &self,
        token: &SelectionToken,
        failure: impl Into<ReaderFailure>,
        memory: Option<&QueryResult>,
        progress: &mut dyn FnMut() -> Result<()>,
    ) -> Result<Route> {
        // A queued Submit can replace this question before any failure is saved.
        progress()?;
        let failed = self.submitted.retain_typed_failure(
            &self.reader,
            &self.policy,
            &self.binding,
            token,
            failure.into(),
            memory,
        )?;
        Ok(Route::Failed(Box::new(failed)))
    }

    fn prepare_followup(
        &self,
        request: &SelectedReaderRequest,
        text: &str,
    ) -> Result<PreparedFollowup> {
        let SelectedReaderRequest {
            context,
            source,
            images,
        } = request;
        let payload = followup_payload(
            context.history(),
            &context.handwritten,
            source,
            text,
            images,
        )?;
        let preference = self.policy.config().personalization_snapshot()?;
        let memory = stock_memory(&self.reader, &self.policy)?
            .map(|provider| {
                use crate::memory::{Query, Status};
                let mut query = Query::new(text.to_owned(), self.user().created_ms);
                query.document = source.bound_memory_document(self.submitted.visit().document);
                let reserved = {
                    let mut reads = self.policy.reads(ReaderPhase::Result)?;
                    crate::memory::selected::reserve_reader_query(&mut reads, false)?
                };
                let view = provider.query_selected_composer(&query, reserved)?;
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
        let part = memory
            .as_ref()
            .map(|(_, view)| view)
            .filter(|view| !view.context.facts.is_empty())
            .map(|view| {
                view.encoded().map(|data| {
                    format!("{}\n{data}", crate::memory::context::LOCAL_SNAPSHOT_POLICY)
                })
            })
            .transpose()?;
        Ok(PreparedFollowup {
            payload,
            preference,
            memory,
            part,
        })
    }

    fn route(
        &self,
        token: &SelectionToken,
        request: &SelectedReaderRequest,
        engine: &mut dyn LLMEngine,
        composer: bool,
        progress: &mut dyn FnMut() -> Result<()>,
        require_handoff: &mut dyn FnMut() -> Result<()>,
    ) -> Result<Route> {
        let SelectedReaderRequest {
            context, images, ..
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

        let PreparedFollowup {
            payload,
            preference,
            memory,
            part,
        } = match self.prepare_followup(request, text) {
            Ok(prepared) => prepared,
            Err(_) if composer => {
                return self.failed_route(token, AttemptReason::RequestFailed, None, progress);
            }
            Err(error) => return Err(error),
        };
        let joined = memory
            .as_ref()
            .map(|(provider, view)| (provider.as_ref(), view));
        let mut dispatched = false;
        // The transport sanitizes progress errors. Keep the actual reason
        // separately from ordinary edits, a new Submit or a stale selection.
        let mut session_lost = false;
        let result = send_followup(
            engine,
            (payload, images),
            &preference,
            FollowupPolicy::for_request(
                composer,
                self.policy.config().reader_enabled(),
                self.policy.config().research_policy_snapshot()?.policy(),
                text,
            ),
            part.as_deref(),
            &mut || {
                progress().inspect_err(|error| {
                    session_lost |= matches!(
                        error.downcast_ref::<RequestFailure>(),
                        Some(RequestFailure(AttemptReason::Canceled))
                    );
                })?;
                self.policy.check_progress(&self.reader, token)
            },
            |engine, progress, web| {
                self.send(
                    token,
                    joined,
                    (engine, web),
                    progress,
                    require_handoff,
                    &mut dispatched,
                )
            },
        );
        if composer && dispatched && session_lost {
            let canceled = self.submitted.retain_typed_failure(
                &self.reader,
                &self.policy,
                &self.binding,
                token,
                AttemptReason::Canceled.into(),
                joined.map(|(_, view)| view),
            )?;
            return Ok(Route::SessionLost(Box::new(canceled)));
        }
        let answer = match result {
            Ok(answer) => answer,
            Err(error) if composer => {
                let reason = match (dispatched, error.downcast_ref::<AnswerRefusal>()) {
                    (false, Some(AnswerRefusal::InputLimit)) => AttemptReason::RequestFailed,
                    (true, Some(AnswerRefusal::EngineFailed | AnswerRefusal::InvalidOutput)) => {
                        AttemptReason::ProviderFailure
                    }
                    // A refused handoff or lost ownership is not a failed answer.
                    _ => return Err(error),
                };
                return self.failed_route(token, reason, joined.map(|(_, view)| view), progress);
            }
            Err(error) => return Err(error),
        };
        use crate::conversation_feedback::{disabled_buddy_reply, MISSING_MARK};
        match answer {
            FollowupAnswer::ReaderAnswer { text } if self.policy.config().reader_enabled() => {
                let reply = self.submitted.retain_answer(
                    &self.reader,
                    &self.policy,
                    &self.binding,
                    token,
                    &text,
                    joined.map(|(_, view)| view),
                )?;
                Ok(Route::Answer(Box::new(reply)))
            }
            FollowupAnswer::ConversationDraft | FollowupAnswer::ConversationRefinement => Ok(self
                .writer_route(
                    matches!(answer, FollowupAnswer::ConversationRefinement),
                    self.policy.config().admits_writer(false),
                )),
            FollowupAnswer::MarkedDraft => Ok(if !self.policy.config().admits_writer(false) {
                Route::Notice(disabled_buddy_reply(&Mode::Writer))
            } else if request.typed_mark().is_some() {
                Route::Writer(TypedNote::Marked)
            } else {
                Route::Notice(MISSING_MARK)
            }),
            FollowupAnswer::ReaderAnswer { .. } | FollowupAnswer::ReaderRequest => {
                Ok(Route::Notice(disabled_buddy_reply(&Mode::Reader)))
            }
        }
    }

    #[cfg(test)]
    pub(crate) fn check_blank_answer(
        &mut self,
        (token, request): (&SelectionToken, &SelectedReaderRequest),
        opened: &Selection,
        live: &SourceObservation,
        directory: &Path,
        lose_session: bool,
        reopen: impl FnOnce() -> Result<(ReaderPreferences, SelectionToken)>,
    ) -> Result<()> {
        use super::super::super::tests::staged_question_scene;
        use crate::conversation::selected_reviewed_save::{
            submit_native_after_writer, submit_native_reader, WriterDisplay,
        };
        use crate::workflow::resident_source::SelectedFirstOutputTarget;
        use std::{
            fs,
            io::Write,
            os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt},
        };

        // Script only the provider and editor. Use the normal composer
        // handoff, answer claim and save on the page opened by Blank Start.
        #[derive(Default)]
        struct BlankChat {
            submitted: bool,
            saw_global: bool,
            payload: serde_json::Value,
        }
        impl LLMEngine for BlankChat {
            fn guarded_timeout(&self) -> Option<Duration> {
                Some(Duration::from_secs(1))
            }
            fn add_text_content(&mut self, text: &str) {
                assert!(!text.contains("notebook arithmetic convention"));
                self.saw_global |= text.contains("global arithmetic convention");
                if let Ok(payload) = serde_json::from_str::<serde_json::Value>(text) {
                    if payload["request"].is_string() {
                        assert!(self.payload.is_null());
                        self.payload = payload;
                    }
                }
            }
            fn add_image_content(&mut self, _: &str) {
                panic!("Blank Start sent an image")
            }
            fn clear_content(&mut self) {}
            fn execute(&mut self) -> Result<String> {
                panic!("unguarded first answer")
            }
            fn execute_with_handoff(
                &mut self,
                progress: &mut dyn FnMut() -> Result<()>,
                handoff: &mut crate::llm::ModelHandoff<'_>,
            ) -> Result<String> {
                progress()?;
                handoff(&mut || {
                    assert!(!self.submitted);
                    self.submitted = true;
                    Ok(())
                })?;
                Ok(match self.payload["request"].as_str() {
                    Some("double that") => "8",
                    Some("double six") => "12",
                    _ => "2 × 2 = 4",
                }
                .into())
            }
        }
        let title = crate::conversation_layout::CONVERSATION_TITLE;
        let question = self
            .user()
            .text
            .as_deref()
            .context("Missing typed question")?
            .to_owned();
        let heading = format!("{title}\n\n");
        let prefix = crate::workflow::resident_output::format_question(&question);
        // The claim fixture has no editor scene. Use the cleared Blank Start
        // page for both the live insertion boundary and the saved readback.
        self.previous = native_text::read(&staged_question_scene(&heading))?;
        history_heading_steps(&self.previous)?;
        let (asked, _) = page::editor_question(&self.previous, opened, &prefix)?
            .context("Missing Shared first question insertion")?;
        assert_eq!(asked.page, opened.facts.page());
        assert_eq!(asked.before, heading);
        assert_eq!(asked.text, prefix);
        assert!(asked.after.is_empty());
        let revision = digest(&staged_question_scene(&format!(
            "{}{}{}",
            asked.before, asked.text, asked.after
        )));
        let mut shown = live.clone();
        shown.content_revision = Some(revision.clone());
        let proof = SelectedFirstOutputTarget::for_typed_editor(
            &self.binding,
            opened,
            &revision,
            &shown,
            &self.submitted.visit().session,
        )?;
        let mut model = BlankChat::default();
        let sent = std::cell::Cell::new(false);
        let response = self.route(
            token,
            request,
            &mut model,
            true,
            &mut || {
                if lose_session && sent.get() {
                    return Err(RequestFailure(AttemptReason::Canceled).into());
                }
                Ok(())
            },
            &mut || {
                sent.set(true);
                Ok(())
            },
        );
        assert!(model.submitted && model.saw_global);
        assert_eq!(question.len(), crate::conversation::MAX_REQUEST_BYTES);
        assert_eq!(model.payload["request"], question);
        assert_eq!(model.payload["history"], serde_json::json!([]));
        let (saved, prior, draft) = if lose_session {
            let Route::SessionLost(canceled) = response? else {
                anyhow::bail!("Lost editor did not cancel the first question");
            };
            // Only the question was written before the editor disappeared.
            let scene = staged_question_scene(&format!("{heading}{prefix}"));
            let armed = StockTypedBaseline::saved_selected_reply(
                shown,
                self.binding.binding_revision(),
                self.submitted.root().revision_id,
                native_text::read(&scene)?,
            )?;
            self.remember_canceled_input(armed, *canceled)?;
            let draft = "double six";
            (
                staged_question_scene(&format!("{title}\n{draft}\n{prefix}")),
                prefix,
                draft.to_owned(),
            )
        } else {
            let Route::Answer(reply) = response? else {
                anyhow::bail!("First typed question did not reach Reader");
            };
            let (accepted, generated) = *reply;
            let edit = page::editor_answer(self, opened, &prefix, &generated)?
                .context("Missing exact Shared answer insertion")?;
            assert_eq!(edit.page, opened.facts.page());
            assert_eq!(edit.before, format!("{heading}{prefix}"));
            assert!(edit.after.is_empty());
            let tail = edit.text;
            assert_eq!(tail, "\nA: 2 × 2 = 4\n");
            let (pin, pending) = page::claim_generation(self, &proof, &accepted, &generated)?;
            fs::DirBuilder::new().mode(0o700).create(directory)?;
            let path = directory.join("answer.rm");
            let saved = staged_question_scene(&format!("{title}\ndouble that\n{prefix}{tail}"));
            fs::OpenOptions::new()
                .create_new(true)
                .write(true)
                .mode(0o600)
                .open(&path)?
                .write_all(&saved)?;
            let meta = fs::metadata(&path)?;
            let (revision, page) = read_revision_at(
                &path,
                (meta.uid(), meta.gid()),
                Some(&revision),
                Some(&self.previous),
                SavedText::SubmittedReply(&format!("{prefix}{tail}")),
                false,
                2,
            )?
            .context("First answer did not pass installed readback")?;
            drop(pin);
            assert_eq!(
                page.text(),
                format!("{heading}Q: {question}\n\nA: 2 × 2 = 4\n")
            );
            let baseline = page::saved_native_answer(&proof, &pending, revision.clone(), page)?;
            let away = displayed_answer(Ok(Some(baseline.clone())), |_| false);
            assert_eq!(away.delivery?, TypedReplyDelivery::Confirmed);
            assert!(away.next.is_none(), "another notebook cannot accept Submit");
            let same = displayed_answer(Ok(Some(baseline)), |seen| seen == revision);
            let next = same.next.context("Original visit lost the listener")?;
            crate::workflow::orchestrator::stock_reader::exchange::check_shared_history(
                &self.reader,
                &self.policy,
                self.user().conversation,
                opened,
                &next,
                &saved,
                &accepted,
            )?;
            crate::workflow::resident_source::editor::check_typed_listener(
                &heading,
                &format!("{prefix}{tail}"),
                &next,
            )?;
            let (_, draft) = next
                .clone()
                .saved_draft(&saved)?
                .context("Missing next draft")?;
            assert_eq!(draft, "double that");
            let math = crate::workflow::resident_output::format_question("24 ÷ 6");
            let (edit, cursor) = page::editor_question(&next.page, opened, &math)?
                .context("Missing Shared math question")?;
            assert!(matches!(cursor, StockCursor::EditorOnly));
            assert_eq!(edit.before, heading);
            assert_eq!(edit.text, math);
            assert_eq!(edit.after, format!("{prefix}{tail}"));
            // The next edit must keep the first exchange intact even if a
            // keyboard notice follows and the editor left the caret elsewhere.
            let followup = crate::workflow::resident_output::format_question(&draft);
            let (edit, cursor) = page::editor_question(&next.page, opened, &followup)?
                .context("Missing Shared follow-up insertion")?;
            assert_eq!(edit.after, format!("{prefix}{tail}"));
            let StockCursor::AfterHeading(steps) = cursor else {
                anyhow::bail!("Keyboard feedback would assume the editor caret");
            };
            let mut transcript = format!("{}{}{}", edit.before, edit.text, edit.after);
            let offset = transcript
                .char_indices()
                .nth(steps)
                .context("Missing history")?
                .0;
            let notice = format_answer_after_question(
                crate::conversation_feedback::SAVED_ANSWER_UNDISPLAYABLE,
            );
            transcript.insert_str(offset, &notice);
            assert_eq!(
                transcript,
                format!("{heading}{followup}{notice}{prefix}{tail}")
            );
            (saved, format!("{prefix}{tail}"), draft)
        };
        let mut returned = live.clone();
        returned.visit = "return-after-first-question".into();
        returned.session = format!("{}:9000:1000", Uuid::new_v4());
        let changed = staged_question_scene(&format!("{title}\n{draft}\nChanged question\n"));
        returned.content_revision = Some(digest(&changed));
        assert!(StockTypedBaseline::reopen_shared(
            &self.reader,
            &returned,
            &opened.order(),
            &changed
        )?
        .is_none());
        returned.content_revision = Some(digest(&saved));
        let (conversation, reopened) =
            StockTypedBaseline::reopen_shared(&self.reader, &returned, &opened.order(), &saved)?
                .context("Missing original input after return")?;
        assert_eq!(conversation, self.user().conversation);
        assert_eq!(reopened.observation().visit, returned.visit);
        assert_eq!(reopened.observation().session, returned.session);
        assert!(reopened.shared_history.is_none());
        // A new editor session must recover the conversation without turning
        // the notebook containing this blank chat into a document source.
        let previous = reopened.page.clone();
        let display = reopened.writer_display;
        let (visit, recovered) = reopened
            .saved_draft(&saved)?
            .context("Lost draft on return")?;
        assert_eq!(recovered, draft);
        let (policy, current) = reopen()?;
        let binding = bound_page(&self.reader, &current, conversation, &visit)?;
        let exchange = Uuid::new_v4();
        let mut user = turn(
            conversation,
            exchange,
            Role::User,
            Outcome::Interpreted,
            Some(recovered.clone()),
        )?;
        user.id = crate::writer::stage(exchange, "composer-user");
        let submitted = match display {
            Some(display @ WriterDisplay::Notice(_)) if lose_session => submit_native_after_writer(
                &self.reader,
                &policy,
                &binding,
                &visit,
                user,
                &recovered,
                display,
            )?,
            None if !lose_session => {
                submit_native_reader(&self.reader, &policy, &binding, &visit, user, &recovered)?
            }
            _ => anyhow::bail!("Reopened chat did not match the stored outcome"),
        };
        let mut opened = opened.clone();
        opened.visit.clone_from(&returned.visit);
        opened.session = "9000:1000".into();
        let proof = |binding: &SelectedBindingCandidate, text: &str| {
            let revision = digest(&staged_question_scene(text));
            let mut scene = returned.clone();
            scene.content_revision = Some(revision.clone());
            SelectedFirstOutputTarget::for_typed_editor(
                binding,
                &opened,
                &revision,
                &scene,
                &visit.session,
            )
        };
        let cleared = proof(&binding, &previous.text())?;
        let (mut next, request, claimed) =
            Self::claimed_editor_question(&self.reader, policy, binding, submitted, &cleared)?;
        next.previous = previous;
        assert_eq!(request.source.bound_memory_document(visit.document), None);
        let followup = crate::workflow::resident_output::format_question(&draft);
        let (asked, _) = page::editor_question(&next.previous, &opened, &followup)?
            .context("Missing reopened question")?;
        assert_eq!(asked.after, prior);
        let shown = proof(
            &next.binding,
            &format!("{}{}{}", asked.before, asked.text, asked.after),
        )?;
        let mut model = BlankChat::default();
        let Route::Answer(reply) = next.route(
            &claimed,
            &request,
            &mut model,
            true,
            &mut || Ok(()),
            &mut || Ok(()),
        )?
        else {
            anyhow::bail!("Reopened chat did not reach Reader");
        };
        assert!(model.submitted && model.saw_global);
        assert_eq!(model.payload["request"], recovered);
        let history = model.payload["history"]
            .as_array()
            .context("Missing chat history")?;
        if lose_session {
            assert!(
                history.is_empty(),
                "Canceled turns cannot supply chat history"
            );
        } else {
            assert_eq!(history.len(), 2);
            assert_eq!(history[0]["text"], question);
            assert_eq!(history[1]["text"], "2 × 2 = 4");
        }
        let (accepted, generated) = *reply;
        let edit = page::editor_answer(&next, &opened, &followup, &generated)?
            .context("Missing reopened answer")?;
        let transcript = format!("{}{}{}", edit.before, edit.text, edit.after);
        let expected = if lose_session { "12" } else { "8" };
        assert_eq!(
            transcript,
            format!("{heading}Q: {draft}\n\nA: {expected}\n{prior}")
        );
        let (pin, pending) = page::claim_generation(&next, &shown, &accepted, &generated)?;
        let saved = staged_question_scene(&transcript);
        drop(pin);
        let fresh = page::saved_native_answer(
            &shown,
            &pending,
            digest(&saved),
            native_text::read(&saved)?,
        )?;
        if !lose_session {
            crate::workflow::orchestrator::stock_reader::exchange::check_shared_history(
                &next.reader,
                &next.policy,
                conversation,
                &opened,
                &fresh,
                &saved,
                &accepted,
            )?;
        }
        Ok(())
    }

    #[cfg(test)]
    pub(crate) fn check_failed_followup(
        &self,
        token: &SelectionToken,
        request: Option<&SelectedReaderRequest>,
        model: &mut impl LLMEngine,
        expected: AttemptReason,
        history_limit: bool,
    ) -> Result<(
        SourceObservation,
        crate::conversation::selected_reviewed_save::WriterDisplay,
        String,
    )> {
        use super::super::super::tests::staged_question_scene;
        self.policy.check_progress(&self.reader, token)?;
        let result = if let Some(request) = request {
            let mut route = |mut allowed: bool| {
                self.route(token, request, model, true, &mut || Ok(()), &mut || {
                    // The user leaves after the one permitted handoff.
                    ensure!(
                        std::mem::take(&mut allowed),
                        "Editor is no longer on the question"
                    );
                    Ok(())
                })
            };
            if expected == AttemptReason::ProviderFailure {
                assert!(route(false).is_err());
                self.policy.check_progress(&self.reader, token)?;
            }
            route(true)?
        } else {
            if !history_limit {
                // Fail the context read, leaving the separate result budget intact.
                let mut reads = self.policy.reads(ReaderPhase::Submission)?;
                assert!(reads.charge(u64::MAX, 0, 0, 0).is_err());
            }
            let error = self
                .editor_context(token)
                .err()
                .context("unexpected context")?;
            if history_limit {
                assert!(matches!(
                    error.downcast_ref::<crate::conversation::ContextRefusal>(),
                    Some(crate::conversation::ContextRefusal::SelectionRequired { .. })
                ));
            } else {
                assert!(error
                    .chain()
                    .any(|cause| cause.to_string() == "selected read budget exhausted"));
            }
            self.failed_route(token, ReaderFailure::preparation(&error), None, &mut || {
                Ok(())
            })?
        };
        let Route::Failed(reply) = result else {
            anyhow::bail!("Shared request did not end in failure feedback");
        };
        let (reply, revision) = *reply;
        assert_eq!(reply.reason, expected);
        assert_eq!(reply.question, self.user().text);
        assert!(pin_stock_feedback(&self.policy, &self.reader, token).is_err());
        let message = reply.message;
        assert_eq!(
            message,
            if history_limit {
                crate::conversation_feedback::HISTORY_LIMIT
            } else {
                crate::conversation_feedback::describe_reason(&expected, false).2
            }
        );
        let question = self.user().text.as_deref().context("Missing question")?;
        let heading = format!(
            "{}\n\n{}",
            crate::conversation_layout::CONVERSATION_TITLE,
            crate::workflow::resident_output::format_question(question),
        );
        let notice = self.check_notice(&reply.selection, revision, message)?;
        let next = if expected == AttemptReason::ProviderFailure {
            // Feed the protected draft into the fixture's next explicit Submit.
            self.check_held_draft(revision, |armed, live, scene, interrupted| {
                self.keep_failed_draft(armed, (&reply, revision), live, scene, interrupted)
            })?
        } else {
            notice
        };
        let deferred = self
            .failed_return(digest(&staged_question_scene(&heading)), reply, revision)?
            .context("Shared typed error was not eligible for return")?;
        deferred.check_tail(&heading, message)?;
        Ok(next)
    }

    #[cfg(test)]
    pub(crate) fn check_saved_answer_notice(
        &self,
        claimed: &SelectionToken,
        answer: &str,
    ) -> Result<(
        SourceObservation,
        crate::conversation::selected_reviewed_save::WriterDisplay,
        String,
    )> {
        let (selected, generated) = self.submitted.retain_answer(
            &self.reader,
            &self.policy,
            &self.binding,
            claimed,
            answer,
            None,
        )?;
        let message = crate::conversation_feedback::SAVED_ANSWER_UNDISPLAYABLE;
        assert_eq!(
            stock_answer_tail(answer, Keyboard::rm2_maps_text),
            (format_answer_after_question(message), true),
        );
        self.check_notice(&selected, generated.turn.revision_id, message)?;
        self.check_held_draft(
            generated.turn.revision_id,
            |armed, live, scene, interrupted| {
                self.keep_next_draft(armed, &selected, &generated, live, scene, interrupted)
            },
        )
    }

    #[cfg(test)]
    fn check_held_draft(
        &self,
        revision: Uuid,
        keep: impl Fn(StockTypedBaseline, &SourceObservation, &[u8], bool) -> Result<EditorReply>,
    ) -> Result<(
        SourceObservation,
        crate::conversation::selected_reviewed_save::WriterDisplay,
        String,
    )> {
        // If the next draft got there first, the page ends at the question.
        // Continue from that boundary instead of the notice in the case above.
        use super::super::super::tests::staged_question_scene;
        let title = crate::conversation_layout::CONVERSATION_TITLE;
        let history = crate::workflow::resident_output::format_question(
            self.user().text.as_deref().context("Missing question")?,
        );
        let original = staged_question_scene(&format!("{title}\n\n{history}"));
        let mut saved = self.submitted.visit().clone();
        saved.content_revision = Some(digest(&original));
        let armed = StockTypedBaseline::saved_selected_reply(
            saved.clone(),
            self.binding.binding_revision(),
            self.submitted.root().revision_id,
            native_text::read(&original)?,
        )?;
        assert!(keep(armed.clone(), &saved, &original, false).is_err());
        assert!(armed.protects_next_draft(&saved, &original, true)?);
        let changed = staged_question_scene(&format!("{title}\nAnother one?\nEdited."));
        saved.content_revision = Some(digest(&changed));
        assert!(matches_saved_draft(&armed, &changed, "Another one?").is_err());
        assert!(keep(armed.clone(), &saved, &changed, true).is_err());
        let scene = staged_question_scene(&format!("{title}\nAnother one?\n{history}"));
        let correction = "Actually, double that";
        assert!(matches_saved_draft(&armed, &original, correction)?);
        assert!(!matches_saved_draft(&armed, &scene, correction)?);
        let armed = crate::workflow::resident_source::editor::check_shared_draft_rearm(
            &self.reader,
            armed,
            correction,
        )?;
        let corrected = staged_question_scene(&format!("{title}\n{correction}\n{history}"));
        assert!(matches_saved_draft(&armed, &corrected, correction)?);
        saved.content_revision = Some(digest(&scene));
        let held = keep(armed, &saved, &scene, false)?;
        assert_eq!(held.delivery?, TypedReplyDelivery::AwaitingPage);
        let next = held.next.context("Next draft lost its input")?;
        assert_eq!(next.history_boundary()?.1, history);
        assert_eq!(next.saved_notice_revision(), Some(revision));
        self.check_reopened_input(next, revision, &history)
    }

    #[cfg(test)]
    fn check_notice(
        &self,
        selected: &SelectionToken,
        revision: Uuid,
        message: &str,
    ) -> Result<(
        SourceObservation,
        crate::conversation::selected_reviewed_save::WriterDisplay,
        String,
    )> {
        use super::super::super::tests::staged_question_scene;
        let question = self.user().text.as_deref().context("Missing question")?;
        let heading = format!(
            "{}\n\n{}",
            crate::conversation_layout::CONVERSATION_TITLE,
            crate::workflow::resident_output::format_question(question),
        );
        let save = |confirmed: bool| {
            displayed(page::save_notice(
                self,
                selected,
                (revision, message),
                |tail| {
                    ensure!(confirmed, "Save unconfirmed");
                    let page = staged_question_scene(&format!("{heading}{tail}"));
                    let mut observed = self.submitted.visit().clone();
                    observed.content_revision = Some(digest(&page));
                    Ok((observed, native_text::read(&page)?))
                },
            ))
        };
        assert!(save(false).next.is_none());
        let saved = save(true);
        assert!(matches!(saved.delivery?, TypedReplyDelivery::Confirmed));
        let armed = saved.next.context("Notice did not arm another edit")?;
        let history = format_exchange(question, message);
        assert_eq!(armed.history_boundary()?.1, history);
        assert_eq!(armed.saved_notice_revision(), Some(revision));
        self.check_reopened_input(armed, revision, &history)
    }

    #[cfg(test)]
    fn check_reopened_input(
        &self,
        armed: StockTypedBaseline,
        revision: Uuid,
        history: &str,
    ) -> Result<(
        SourceObservation,
        crate::conversation::selected_reviewed_save::WriterDisplay,
        String,
    )> {
        use super::super::super::tests::staged_question_scene;
        let title = crate::conversation_layout::CONVERSATION_TITLE;
        let draft = "Another one?";
        let scene = staged_question_scene(&format!("{title}\n{draft}\n{history}"));
        let order = &self.binding.receipt().observed_order;
        // Reopening reads a fresh draft scene, even after a confirmed answer.
        let mut live = SourceObservation {
            visit: Uuid::new_v4().to_string(),
            evidence_procedure: crate::conversation::selected_reviewed_save::INSTALLED_SAVED_DRAFT
                .into(),
            order_revision: None,
            ..armed.observation().clone()
        };
        let edited = staged_question_scene(&format!("{title}\n{draft}\n{history}Edited."));
        live.content_revision = Some(digest(&edited));
        assert!(StockTypedBaseline::reopen_shared(&self.reader, &live, order, &edited)?.is_none());
        live.content_revision = Some(digest(&scene));
        let (conversation, reopened) =
            StockTypedBaseline::reopen_shared(&self.reader, &live, order, &scene)?
                .context("Verified input did not reopen")?;
        assert_eq!(conversation, self.user().conversation);
        assert_eq!(reopened.saved_notice_revision(), Some(revision));
        let display = reopened.writer_display.context("Missing input revision")?;
        let (visit, recovered) = reopened
            .saved_draft(&scene)?
            .context("Missing unsent draft")?;
        assert_eq!(recovered, draft);
        assert_eq!(visit.visit, live.visit);
        Ok((visit, display, recovered))
    }

    fn send(
        &self,
        token: &SelectionToken,
        memory: Option<(&dyn Provider, &QueryResult)>,
        (engine, web): (&mut dyn LLMEngine, bool),
        progress: &mut dyn FnMut() -> Result<()>,
        require_handoff: &mut dyn FnMut() -> Result<()>,
        dispatched: &mut bool,
    ) -> Result<String> {
        let policy = &self.policy;
        let mut attempted = false;
        let mut sent = false;
        let result = send_answer(
            engine,
            progress,
            &mut |submit| {
                *dispatched = false;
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
                let authorized = if let Some((provider, view)) = memory {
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
                };
                *dispatched = sent && authorized.is_ok();
                authorized
            },
            policy.deadline(),
            web,
        );
        if sent {
            policy.finish_model_wait();
        }
        let response = result?;
        ensure!(sent, "Shared Reader result without provider submission");
        Ok(response)
    }
}
