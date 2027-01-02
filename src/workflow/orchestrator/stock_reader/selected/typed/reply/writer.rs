//! Turn the already displayed question into a Writer exchange.
use super::*;
use crate::conversation::SelectedWriterPublication;

impl SharedStockReader {
    pub(super) fn writer_route(&self, refine: bool, enabled: bool) -> Route {
        use crate::conversation_feedback::{disabled_buddy_reply, MISSING_DRAFT};
        if !enabled {
            Route::Notice(disabled_buddy_reply(&Mode::Writer))
        } else if refine && self.submitted.draft().is_none() {
            Route::Notice(MISSING_DRAFT)
        } else {
            Route::Writer(if refine {
                TypedNote::Refine
            } else {
                TypedNote::Conversation
            })
        }
    }
}

impl SharedEditor<'_> {
    pub(super) fn write_note(
        &self,
        workflow: &mut Workflow,
        input: &mut RequestInput,
        scope: &SharedStockReader,
        question: page::Question<'_>,
        token: &SelectionToken,
        (request, note): (&SelectedReaderRequest, TypedNote),
    ) -> Result<EditorReply> {
        // Start Writer with an empty request after routing.
        input.require_quiet()?;
        question.require_native_current(self.identity)?;
        let (mut writer, model) = scope.engine_with_profile()?;
        let memory = stock_memory(&scope.reader, &scope.policy)?;
        if note == TypedNote::Refine && scope.submitted.draft().is_some_and(|draft| draft.notebook)
        {
            use crate::writer::notebook::selected::{run_submitted, AcquiredOutcome};
            let outcome = run_submitted(
                &scope.reader,
                &scope.policy,
                &scope.binding,
                token,
                &scope.submitted,
                request,
                &mut writer,
                memory.as_deref(),
                &mut || {
                    workflow.check_request_progress()?;
                    input.require_quiet()
                },
            )?;
            return Ok(displayed(match outcome {
                AcquiredOutcome::Draft(draft) => question.finish_writer(
                    scope,
                    workflow,
                    input,
                    &draft.token,
                    (page::WriterOutput::Notebook(&draft), None),
                    self.identity,
                ),
                AcquiredOutcome::Failed(stage) => question.finish_notice(
                    scope,
                    workflow,
                    input,
                    &stage.token,
                    (
                        stage.revision,
                        crate::conversation_feedback::draft_failure_message(),
                    ),
                    self.identity,
                ),
            }));
        }
        // Recognition commits a receipt before the draft. A failure notice
        // must use that exact successor, never the latest arbitrary selection.
        let mut notice = token.clone();
        let mut interrupted = false;
        let result = crate::writer::selected::run_typed(
            &scope.reader,
            &scope.policy,
            &scope.binding,
            &mut notice,
            &scope.submitted,
            request,
            note,
            &model,
            &mut writer,
            memory.as_deref(),
            &mut || {
                interrupted |= workflow
                    .check_request_progress()
                    .and_then(|()| input.poll())
                    .is_err();
                interrupted
            },
        );
        use crate::writer::Status;
        let refused = match &result {
            Ok(report) => {
                report.publication.is_none()
                    && matches!(report.report.status, Status::Busy | Status::Refused)
            }
            Err(_) => note == TypedNote::Marked,
        };
        if refused && !interrupted {
            workflow.check_request_progress()?;
            input.require_quiet()?;
            return Ok(displayed(question.finish_notice(
                scope,
                workflow,
                input,
                &notice,
                (
                    scope.user_revision(),
                    crate::conversation_feedback::draft_failure_message(),
                ),
                self.identity,
            )));
        }
        let Some(SelectedWriterPublication::Published {
            publication,
            acknowledgment,
        }) = result?.publication
        else {
            anyhow::bail!("Typed Writer has no fresh publication")
        };
        ensure!(
            !publication.replayed,
            "A historical Writer result cannot type again"
        );
        let about = match note {
            TypedNote::Marked => Some(
                request
                    .typed_mark()
                    .context("Typed Writer selection missing")?
                    .target
                    .candidate
                    .about()?,
            ),
            TypedNote::Refine => scope
                .submitted
                .draft()
                .and_then(|draft| draft.about.clone()),
            TypedNote::Conversation => None,
        };
        match acknowledgment.written.outcome {
            Outcome::Generated => Ok(displayed(question.finish_writer(
                scope,
                workflow,
                input,
                &publication.token,
                (
                    page::WriterOutput::Inline(&acknowledgment),
                    about.as_deref(),
                ),
                self.identity,
            ))),
            Outcome::Failed => Ok(displayed(question.finish_notice(
                scope,
                workflow,
                input,
                &publication.token,
                (
                    acknowledgment.turn.revision_id,
                    crate::conversation_feedback::draft_failure_message(),
                ),
                self.identity,
            ))),
            _ => Ok(EditorReply {
                delivery: Ok(TypedReplyDelivery::AwaitingPage),
                next: None,
            }),
        }
    }
}

// The test owns the page observations. Use the installed question claim,
// composer route and selected Writer handoff with the same retained input.
#[cfg(test)]
impl SharedStockReader {
    pub(crate) fn claimed_editor_question(
        reader: &SelectedAdmission,
        policy: ReaderPreferences,
        binding: SelectedBindingCandidate,
        submitted: SelectedSubmittedReader,
        proof: &crate::workflow::resident_source::SelectedFirstOutputTarget,
    ) -> Result<(Self, SelectedReaderRequest, SelectionToken)> {
        let (scope, token) = Self::claim_editor(reader, policy, binding, submitted, proof)?;
        let request = scope.editor_context(&token)?;
        Ok((scope, request, token))
    }

    pub(crate) fn claim_editor(
        reader: &SelectedAdmission,
        policy: ReaderPreferences,
        binding: SelectedBindingCandidate,
        submitted: SelectedSubmittedReader,
        proof: &crate::workflow::resident_source::SelectedFirstOutputTarget,
    ) -> Result<(Self, SelectionToken)> {
        let scope = Self {
            reader: Arc::new(reader.clone()),
            policy,
            binding,
            submitted,
            previous: native_text::NativeText {
                paragraphs: vec![],
                root_layout: vec![],
                scene_records: vec![],
            },
        };
        let (pin, token) = page::claim_question(&scope, proof)?;
        drop(pin);
        Ok((scope, token))
    }

    pub(crate) fn check_reader_after_note(
        &mut self,
        (token, request): (&SelectionToken, &SelectedReaderRequest),
        opened: &Selection,
        history: &str,
        model: &mut impl LLMEngine,
        answer: &str,
    ) -> Result<SourceObservation> {
        use crate::workflow::{
            orchestrator::stock_reader::staged_question_scene,
            resident_source::SelectedFirstOutputTarget,
        };

        let title = crate::conversation_layout::CONVERSATION_TITLE;
        let cleared = staged_question_scene(&format!("{title}\n\n{history}"));
        let mut shown = self.submitted.visit().clone();
        assert_eq!(shown.content_revision, Some(digest(&cleared)));
        self.previous = native_text::read(&cleared)?;
        let question = self
            .user()
            .text
            .as_deref()
            .context("missing Reader question")?;
        let prefix = crate::workflow::resident_output::format_question(question);
        let (asked, _) = page::editor_question(&self.previous, opened, &prefix)?
            .context("Reader question did not fit above the note")?;
        assert_eq!(asked.after, history);
        let revision = digest(&staged_question_scene(&format!(
            "{}{}{}",
            asked.before, asked.text, asked.after
        )));
        shown.content_revision = Some(revision.clone());
        let proof = SelectedFirstOutputTarget::for_editor_submit(
            &self.binding,
            opened,
            &revision,
            &shown,
            &self.submitted,
        )?;
        let Route::Answer(reply) =
            self.route(token, request, model, true, &mut || Ok(()), &mut || Ok(()))?
        else {
            anyhow::bail!("Question about a revised note did not return to Reader");
        };
        let (accepted, generated) = *reply;
        let edit = page::editor_answer(self, opened, &prefix, &generated)?
            .context("Reader answer did not fit above the note")?;
        assert_eq!(edit.page, opened.facts.page());
        let transcript = format!("{}{}{}", edit.before, edit.text, edit.after);
        assert_eq!(
            transcript,
            format!("{title}\n\nQ: {question}\n\nA: {answer}\n{history}")
        );
        let (pin, pending) = page::claim_generation(self, &proof, &accepted, &generated)?;
        let saved = staged_question_scene(&transcript);
        drop(pin);
        let armed = page::saved_native_answer(
            &proof,
            &pending,
            digest(&saved),
            native_text::read(&saved)?,
        )?;
        Ok(armed.observation().clone())
    }

    fn check_writer_output(
        &self,
        opened: &Selection,
        history: &mut String,
        (token, root, publication): (&SelectionToken, Uuid, page::WriterOutput<'_>),
        stale: &SelectionToken,
    ) -> Result<(
        String,
        String,
        crate::conversation::selected_reviewed_save::WriterDisplay,
    )> {
        use crate::workflow::orchestrator::stock_reader::staged_question_scene;

        let title = crate::conversation_layout::CONVERSATION_TITLE;
        let previous = format!("{title}\n\n{history}");
        let cleared = native_text::read(&staged_question_scene(&previous))?;
        let question = self
            .user()
            .text
            .as_deref()
            .context("Missing Writer question")?;
        let prefix = crate::workflow::resident_output::format_question(question);
        let (tail, edit, display) = page::writer_tail(
            publication,
            None,
            Some((&cleared, opened, &prefix)),
            |text| text.chars().count() <= KEYBOARD_MAX_CHARACTERS && Keyboard::rm2_maps_text(text),
        )?;
        let edit = edit.context("Writer reply did not fit the editor")?;
        assert_eq!(edit.page, opened.facts.page());
        assert_eq!(edit.before, format!("{title}\n\n{prefix}"));
        assert_eq!(edit.after, *history);
        assert_eq!(edit.text, tail);
        let pin = page::pin_writer_output(self, token, publication)?;
        let saved = staged_question_scene(&format!("{}{}{}", edit.before, edit.text, edit.after));
        let mut observed = self.submitted.visit().clone();
        let saved_revision = digest(&saved);
        observed.content_revision = Some(saved_revision.clone());
        let armed = StockTypedBaseline::remember_shared_writer_result(
            &self.reader,
            observed,
            &self.binding,
            root,
            native_text::read(&saved)?,
            display,
        )?;
        drop(pin);
        let exchange = format!("{prefix}{tail}");
        crate::workflow::resident_source::editor::check_typed_listener(
            &previous, &exchange, &armed,
        )?;
        assert!(page::pin_writer_output(self, stale, publication).is_err());
        assert!(armed.writer_display == Some(display));
        history.insert_str(0, &exchange);
        Ok((tail, saved_revision, display))
    }

    pub(crate) fn check_notebook_refinement(
        reader: &SelectedAdmission,
        policy: ReaderPreferences,
        binding: SelectedBindingCandidate,
        submitted: SelectedSubmittedReader,
        (proof, opened, history): (
            &crate::workflow::resident_source::SelectedFirstOutputTarget,
            &Selection,
            &mut String,
        ),
        model: &mut impl LLMEngine,
    ) -> Result<(
        crate::writer::notebook::selected::AcquiredOutcome,
        Option<crate::conversation::SourceObservation>,
    )> {
        use crate::writer::notebook::selected::{run_submitted, AcquiredOutcome};
        let (scope, request, token) =
            Self::claimed_editor_question(reader, policy, binding, submitted, proof)?;
        assert!(scope.submitted.draft().is_some_and(|draft| draft.notebook));
        let route = scope.route(
            &token,
            &request,
            model,
            true,
            &mut || Ok(()),
            &mut || Ok(()),
        )?;
        assert!(matches!(route, Route::Writer(TypedNote::Refine)));
        let mut run = |accepted: &SelectionToken| {
            run_submitted(
                reader,
                &scope.policy,
                &scope.binding,
                accepted,
                &scope.submitted,
                &request,
                model,
                None,
                &mut || Ok(()),
            )
        };
        let outcome = run(&token)?;
        let notice = match &outcome {
            AcquiredOutcome::Draft(draft) => {
                let (_, _, display) = scope.check_writer_output(
                    opened,
                    history,
                    (
                        &draft.token,
                        draft.root.revision_id,
                        page::WriterOutput::Notebook(draft),
                    ),
                    &token,
                )?;
                assert_eq!(display.draft(), Some(draft.turn.revision_id));
                None
            }
            AcquiredOutcome::Failed(stage) => Some(scope.check_saved_notice(
                &stage.token,
                stage.revision,
                crate::conversation_feedback::draft_failure_message(),
                history,
            )?),
        };
        assert!(run(&token).is_err());
        Ok((outcome, notice))
    }

    pub(crate) fn check_disabled_reader_notice(
        &self,
        token: &SelectionToken,
        request: &SelectedReaderRequest,
        model: &mut impl LLMEngine,
    ) -> Result<(
        SourceObservation,
        crate::conversation::selected_reviewed_save::WriterDisplay,
        String,
    )> {
        let route = self.route(token, request, model, true, &mut || Ok(()), &mut || Ok(()))?;
        let Route::Notice(message) = route else {
            anyhow::bail!("Disabled Reader request did not produce a notice");
        };
        assert_eq!(message, "Reader is turned off.");
        self.check_notice(token, self.user_revision(), message)
    }

    fn check_saved_notice(
        &self,
        token: &SelectionToken,
        revision: Uuid,
        message: &str,
        history: &mut String,
    ) -> Result<crate::conversation::SourceObservation> {
        use crate::workflow::orchestrator::stock_reader::staged_question_scene;
        let question = self.user().text.as_deref().context("Missing question")?;
        let saved = displayed(page::save_notice(
            self,
            token,
            (revision, message),
            |tail| {
                let page = staged_question_scene(&format!(
                    "{}\n\n{}{tail}{history}",
                    crate::conversation_layout::CONVERSATION_TITLE,
                    crate::workflow::resident_output::format_question(question),
                ));
                let mut observed = self.submitted.visit().clone();
                observed.content_revision = Some(digest(&page));
                Ok((observed, native_text::read(&page)?))
            },
        ));
        assert!(matches!(saved.delivery?, TypedReplyDelivery::Confirmed));
        let armed = saved.next.context("Notice did not arm another edit")?;
        history.insert_str(0, &format_exchange(question, message));
        assert_eq!(armed.history_boundary()?.1, *history);
        assert_eq!(armed.saved_notice_revision(), Some(revision));
        Ok(armed.observation().clone())
    }

    pub(crate) fn check_typed_note(
        reader: &SelectedAdmission,
        policy: ReaderPreferences,
        binding: SelectedBindingCandidate,
        submitted: SelectedSubmittedReader,
        (proof, opened, history): (
            &crate::workflow::resident_source::SelectedFirstOutputTarget,
            &Selection,
            &mut String,
        ),
        model: &mut impl LLMEngine,
        revise: bool,
    ) -> Result<(
        crate::conversation::SelectedWriterAcknowledgment,
        String,
        crate::conversation::selected_reviewed_save::WriterDisplay,
    )> {
        let (scope, request, token) =
            Self::claimed_editor_question(reader, policy, binding, submitted, proof)?;
        assert!(matches!(
            scope.writer_route(revise, false),
            Route::Notice("Writer is turned off.")
        ));
        if !revise {
            assert!(matches!(
                scope.writer_route(true, true),
                Route::Notice(crate::conversation_feedback::MISSING_DRAFT)
            ));
        }
        let route = scope.route(
            &token,
            &request,
            model,
            true,
            &mut || Ok(()),
            &mut || Ok(()),
        )?;
        let Route::Writer(note) = route else {
            anyhow::bail!("Typed message did not reach Writer");
        };
        assert_eq!(note == TypedNote::Refine, revise);
        let mut run = |accepted: &SelectionToken| {
            crate::writer::selected::run_typed(
                reader,
                &scope.policy,
                &scope.binding,
                &mut accepted.clone(),
                &scope.submitted,
                &request,
                note,
                "fixture",
                model,
                None,
                &mut || false,
            )
        };
        let result = run(&token)?;
        let Some(SelectedWriterPublication::Published {
            publication,
            acknowledgment,
        }) = result.publication
        else {
            anyhow::bail!(
                "Expected fresh typed Writer draft, got {:?}",
                result.report.status
            );
        };
        assert!(!publication.replayed);
        assert_eq!(acknowledgment.written.outcome, Outcome::Generated);
        assert_eq!(acknowledgment.written.exchange, scope.user().exchange);
        let (tail, saved_revision, display) = scope.check_writer_output(
            opened,
            history,
            (
                &publication.token,
                acknowledgment.root.revision_id,
                page::WriterOutput::Inline(&acknowledgment),
            ),
            &token,
        )?;
        if note == TypedNote::Marked {
            assert_eq!(
                tail,
                format_answer_after_question(crate::conversation_feedback::SAVED_DRAFT_NOTICE)
            );
            assert!(display.draft().is_none());
        } else if !revise {
            assert!(tail.chars().count() > KEYBOARD_MAX_CHARACTERS);
            assert!(tail.contains("24 ÷ 6 = 4"));
        }
        assert_eq!(
            display.draft(),
            (note != TypedNote::Marked).then_some(acknowledgment.turn.revision_id)
        );
        if let Ok(stale) = run(&token) {
            assert!(stale.publication.is_none());
        }
        Ok((*acknowledgment, saved_revision, display))
    }
}
