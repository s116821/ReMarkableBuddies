//! Submit and present a typed turn on its existing stock conversation page.
use super::*;
use remarkable_open_sdk::{
    native_adapter::{Reply, TextInsertion},
    PageKey,
};
mod boundary;
#[cfg(test)]
mod return_tests;
use crate::{
    conversation::{CompletionEvidence, SubmittedUser},
    device::request_input::InputProgress,
    workflow::{
        conversation_dispatch::{AcceptedTyped, Dispatch, TypedReplyDelivery},
        exchange_history::{
            Content, Edit, EditAction, Effect, PageBackend, PageOwner, PageState,
            PresentationReceipt, SubmittedReaderPage, TypedPageEdit,
        },
        resident_output::development::saved_reader::{draft_scene, TopInsertion},
        resident_output::{format_question, ReaderAbout},
        resident_source::editor::EditorReply,
    },
};

pub(super) fn return_question_position(
    previous: &native_text::NativeText,
    question: &str,
    about: Option<&str>,
) -> Result<(usize, usize)> {
    let heading = history_heading_steps(previous)?;
    let text = previous.text();
    let (_, body) = text.split_once("\n\n").context("Saved heading absent")?;
    // The initial write can omit an About line the keyboard cannot render.
    // Reuse the same formatter and match the exact prefix on the saved page.
    let question = unified_stock_reader_text(
        false,
        ResidentOutputText::ReaderQuestion {
            question,
            about: about.map(ReaderAbout::PreparedLine),
        },
        |described| body.starts_with(described),
    );
    ensure!(
        question.is_ascii() && question.len() <= KEYBOARD_MAX_CHARACTERS,
        "Saved question exceeds stock keyboard positioning"
    );
    ensure!(
        body.starts_with(&question),
        "Saved question is no longer first on the page"
    );
    Ok((
        heading + question.len(),
        2 + question.bytes().filter(|byte| *byte == b'\n').count(),
    ))
}

impl StockTypedBaseline {
    // An input event can precede the editor's save. Only the exact original
    // transcript (possibly with a new top edit) can keep accepting Return.
    pub(in crate::workflow) fn protects_next_draft(
        &self,
        current: &SourceObservation,
        scene: &[u8],
        interrupted: bool,
    ) -> Result<bool> {
        let saved = self.observation();
        ensure!(
            self.matches_visit(self.binding_revision, current)
                && current.capability_revision == saved.capability_revision,
            "Draft left the submitted question"
        );
        if current.content_revision == saved.content_revision {
            return Ok(interrupted);
        }
        let page = native_text::read(scene)?;
        let draft = TopInsertion::Draft.read(&self.page, &page)?;
        Ok(interrupted || !draft.is_empty())
    }

    pub(in crate::workflow) fn saved_selected_reply(
        observation: SourceObservation,
        binding_revision: Uuid,
        root_revision: Uuid,
        page: native_text::NativeText,
    ) -> Result<Self> {
        history_heading_steps(&page)?;
        Ok(Self {
            observation,
            binding_revision,
            root_revision: Some(root_revision),
            writer_display: None,
            retained_draft: None,
            shared_history: None,
            page,
        })
    }

    pub(in crate::workflow) fn saved_selected_notice(
        observation: SourceObservation,
        binding_revision: Uuid,
        root_revision: Uuid,
        page: native_text::NativeText,
        revision: Uuid,
    ) -> Result<Self> {
        let mut armed =
            Self::saved_selected_reply(observation, binding_revision, root_revision, page)?;
        armed.writer_display =
            Some(crate::conversation::selected_reviewed_save::WriterDisplay::Notice(revision));
        Ok(armed)
    }

    #[cfg(test)]
    pub(in crate::workflow) fn saved_notice_revision(&self) -> Option<Uuid> {
        match &self.writer_display {
            Some(crate::conversation::selected_reviewed_save::WriterDisplay::Notice(id)) => {
                Some(*id)
            }
            _ => None,
        }
    }

    pub(in crate::workflow) fn saved_selected_writer(
        observation: SourceObservation,
        binding_revision: Uuid,
        root_revision: Uuid,
        page: native_text::NativeText,
        draft_revision: Uuid,
    ) -> Result<Self> {
        let mut armed =
            Self::saved_selected_reply(observation, binding_revision, root_revision, page)?;
        armed.writer_display =
            Some(crate::conversation::selected_reviewed_save::WriterDisplay::Draft(draft_revision));
        Ok(armed)
    }

    pub(in crate::workflow) fn selected_native(
        ledger: &Ledger,
        identity: &remarkable_open_sdk::native_adapter::RuntimeIdentity,
    ) -> Result<Option<(Self, Vec<u8>)>> {
        let editor = format!("{}:{}", identity.pid, identity.start_ticks);
        let selected = Notebook::installed()?
            .for_typed_reply()
            .select_in(&editor)?;
        Self::reopen_native(ledger, selected.document(), selected.page(), || {
            let (current, scene) = draft_scene(identity, &selected.facts)?;
            ensure!(
                current.visit == selected.visit,
                "Native draft visit changed"
            );
            Ok((current, scene))
        })
    }

    pub(in crate::workflow) fn observation(&self) -> &SourceObservation {
        &self.observation
    }

    pub(in crate::workflow) fn draft_boundary(&self) -> Result<(String, String)> {
        history_heading_steps(&self.page)?;
        Self::composer_boundary(&self.page.text()).context("Saved composer absent")
    }

    pub(in crate::workflow) fn composer_boundary(text: &str) -> Option<(String, String)> {
        let before = format!("{}\n", crate::conversation_layout::CONVERSATION_TITLE);
        let after = text
            .strip_prefix(&before)
            .filter(|rest| rest.starts_with('\n'))?;
        Some((before, after.to_owned()))
    }

    pub(in crate::workflow) fn editor_question_fits(&self, question: &str) -> bool {
        self.history_boundary().is_ok_and(|(before, history)| {
            crate::workflow::resident_source::reader_edit_fits(
                &before,
                &format_question(question),
                &history,
            )
        })
    }

    pub(super) fn history_boundary(&self) -> Result<(String, String)> {
        history_heading_steps(&self.page)?;
        let text = self.page.text();
        let (_, after) = text.split_once("\n\n").context("Saved heading absent")?;
        Ok((
            text[..text.len() - after.len()].to_owned(),
            after.to_owned(),
        ))
    }

    fn matches_visit(&self, binding_revision: Uuid, current: &SourceObservation) -> bool {
        let saved = &self.observation;
        self.binding_revision == binding_revision
            && saved.document == current.document
            && saved.page == current.page
            && saved.session == current.session
            && saved.visit == current.visit
    }

    pub(in crate::workflow) fn already_retained(&self, text: &str) -> bool {
        self.retained_draft
            .as_ref()
            .is_some_and(|(_, saved)| saved == text)
    }

    pub(in crate::workflow) fn advance_question(
        &mut self,
        binding_revision: Uuid,
        question_root: Uuid,
        generated_root: Uuid,
    ) -> Result<()> {
        ensure!(
            self.binding_revision == binding_revision && self.root_revision == Some(question_root),
            "Queued Submit belongs to a different question"
        );
        // Only the ledger advanced. retain_live still requires this exact
        // revision and the editor must still confirm the original draft.
        self.root_revision = Some(generated_root);
        Ok(())
    }

    pub(in crate::workflow) fn retain_live(
        &self,
        ledger: &Ledger,
        operation: Uuid,
        text: &str,
    ) -> Result<SubmittedUser> {
        ensure!(!operation.is_nil(), "Live Submit operation is absent");
        let binding = self.current_native_binding(ledger)?;
        let conversation = binding.receipt().conversation;
        crate::workflow::resident_client::check_draft_available(
            ledger.store(),
            conversation,
            self.retained_draft.as_ref().map(|(id, _)| *id),
        )?;
        if let Some((previous, retained)) = &self.retained_draft {
            ensure!(
                *previous != operation && text != retained && !text.trim().is_empty(),
                "Draft already retained"
            );
            self.stage_replacement(ledger, &binding, *previous, operation)?;
        }
        let submitted = Self::retain_draft(ledger, &binding, operation, self.observation(), text)?;
        if let Some((previous, _)) = &self.retained_draft {
            submitted.check_current(ledger)?;
            crate::workflow::resident_client::supersede_draft_clear(
                ledger.store(),
                conversation,
                *previous,
                operation,
            )?;
        }
        Ok(submitted)
    }

    fn retain_draft(
        ledger: &Ledger,
        binding: &HistoricalPageAssociation,
        operation: Uuid,
        current: &SourceObservation,
        draft: &str,
    ) -> Result<SubmittedUser> {
        let mut user = turn(
            binding.receipt().conversation,
            operation,
            Role::User,
            Outcome::Interpreted,
            Some(draft.to_owned()),
        )?;
        user.id = crate::writer::stage(operation, "composer-user");
        ledger.submit_composer_draft_at(
            ExpectedHeads([binding.root_revision()].into()),
            user,
            draft,
            current.document,
            current.page,
            &current.visit,
        )
    }

    pub(super) fn draft(
        &self,
        binding_revision: Uuid,
        current: &SourceObservation,
        scene: &[u8],
    ) -> Result<Option<String>> {
        if !self.matches_visit(binding_revision, current) {
            return Ok(None);
        }
        // The first observed save can already include the next draft. Compare
        // the actual edit with the verified conversation even at that revision.
        let text = TopInsertion::Draft.read(&self.page, &native_text::read(scene)?)?;
        if self.already_retained(&text) {
            return Ok(None);
        }
        Ok((!text.trim().is_empty()).then_some(text))
    }

    pub(super) fn submit(
        active: &mut Option<Self>,
        ledger: &Ledger,
        operation: Uuid,
        expected: &SourceObservation,
        mut read: impl FnMut() -> Result<(Selection, Vec<u8>)>,
        clear_if_current: impl FnOnce(&SourceObservation) -> Result<()>,
    ) -> Result<(SubmittedUser, SourceObservation, Vec<u8>)> {
        Self::submit_bound(
            active,
            ledger,
            operation,
            expected,
            PROCEDURE,
            || {
                let (selected, scene) = read()?;
                Ok((stock_observation(&selected, digest(&scene))?, scene))
            },
            |current, _| clear_if_current(current),
        )
    }

    pub(in crate::workflow) fn submit_native(
        ledger: &Ledger,
        operation: Uuid,
        expected: &SourceObservation,
        read: impl FnMut() -> Result<(SourceObservation, Vec<u8>)>,
        clear_if_current: impl FnOnce(&SourceObservation, &str) -> Result<()>,
    ) -> Result<(SubmittedUser, SourceObservation, Vec<u8>)> {
        Self::submit_bound(
            &mut None,
            ledger,
            operation,
            expected,
            "installed-native-guarded-v1",
            read,
            clear_if_current,
        )
    }

    fn submit_bound(
        active: &mut Option<Self>,
        ledger: &Ledger,
        operation: Uuid,
        expected: &SourceObservation,
        origin: &str,
        mut read: impl FnMut() -> Result<(SourceObservation, Vec<u8>)>,
        clear_if_current: impl FnOnce(&SourceObservation, &str) -> Result<()>,
    ) -> Result<(SubmittedUser, SourceObservation, Vec<u8>)> {
        let (current, scene) = read()?;
        ensure!(
            !operation.is_nil() && &current == expected,
            "Submit no longer matches this edit"
        );
        let binding = stock_binding(ledger, current.document, current.page)?
            .context("Submitted page has no local binding")?;
        ensure!(
            binding.receipt().evidence_origin == origin,
            "Draft binding changed"
        );
        let baseline = Self::for_visit(active.as_ref(), ledger, &binding, &current, &scene)?
            .context("Draft baseline absent")?;
        let draft = baseline
            .draft(binding.binding_revision(), &current, &scene)?
            .context("No current draft to submit")?;
        let submitted = Self::retain_draft(ledger, &binding, operation, &current, &draft)?;

        // Once retained, the same visible draft cannot become another turn,
        // even if the editor loses its acknowledgement and Submit gets a new ID.
        let original = match baseline {
            std::borrow::Cow::Borrowed(_) => {
                active.take().context("Stock draft baseline absent")?
            }
            std::borrow::Cow::Owned(recovered) => recovered,
        };
        let confirm_clear = || -> Result<_> {
            submitted.check_current(ledger)?;
            clear_if_current(&current, &draft)?;
            let (cleared, cleared_scene) = read()?;
            ensure!(
                cleared.document == current.document
                    && cleared.page == current.page
                    && cleared.session == current.session
                    && cleared.visit == current.visit
                    && cleared.capability_revision == current.capability_revision
                    && cleared.evidence_procedure == current.evidence_procedure
                    && native_text::read(&cleared_scene)? == original.page,
                "Editor did not restore the original conversation"
            );
            Ok((submitted, cleared, cleared_scene))
        };
        confirm_clear().context("Typed turn saved but draft clearing unconfirmed")
    }
}

impl Workflow {
    #[allow(clippy::too_many_arguments)]
    pub(in crate::workflow) fn confirm_native_clear(
        &mut self,
        notebook: &Notebook,
        selected: &Selection,
        identity: &remarkable_open_sdk::native_adapter::RuntimeIdentity,
        input: &mut RequestInput,
        expected: &SourceObservation,
        previous: &native_text::NativeText,
        text: &str,
        request_deadline: Option<Instant>,
        clear: impl FnOnce(&mut Workflow, &mut RequestInput) -> Result<()>,
    ) -> Result<(SourceObservation, Vec<u8>)> {
        input.require_quiet()?;
        // Start observing before the editor can save the clear.
        let watch = notebook
            .scene_path(selected)
            .and_then(SceneEvents::new)
            .ok();
        if let Some(end) = request_deadline {
            ensure!(
                Instant::now() < end,
                "Reader Submit expired before clearing"
            );
        }
        clear(self, input)?;
        let save_limit = Instant::now() + SAVE_BUDGET;
        let deadline = request_deadline.map_or(save_limit, |end| end.min(save_limit));
        confirm_cleared_draft(
            watch,
            deadline,
            expected,
            previous,
            text,
            || draft_scene(identity, &selected.facts),
            || {
                self.check_request_progress()?;
                input.require_quiet()
            },
        )
    }
}

fn confirm_cleared_draft(
    mut watch: Option<SceneEvents>,
    deadline: Instant,
    expected: &SourceObservation,
    previous: &native_text::NativeText,
    text: &str,
    mut read: impl FnMut() -> Result<(SourceObservation, Vec<u8>)>,
    mut progress: impl FnMut() -> Result<()>,
) -> Result<(SourceObservation, Vec<u8>)> {
    loop {
        progress()?;
        let (cleared, scene) = match &mut watch {
            Some(events) => {
                let Some(sample) = events.sample_after_input(&mut read)? else {
                    events.wait_for_save(deadline, &mut progress)?;
                    continue;
                };
                sample
            }
            None => read()?,
        };
        ensure!(
            crate::workflow::conversation_dispatch::same_page_visit(expected, &cleared),
            "Editor visit changed after clearing the draft"
        );
        let page = native_text::read(&scene)?;
        if &page == previous {
            return Ok((cleared, scene));
        }
        // A saved copy of this draft can precede the clear save.
        ensure!(
            TopInsertion::Draft.read(previous, &page)? == text,
            "Editor changed more than the submitted draft"
        );
        watch
            .as_mut()
            .context("Editor clear save is pending without a scene watch")?
            .wait_for_save(deadline, &mut progress)?;
    }
}

impl<M: LLMEngine> Orchestrator<M> {
    /// Inspect only the open, bound conversation after the previous request
    /// finishes. A save by itself never submits or clears the draft.
    pub fn native_typed_draft(&self) -> Result<Option<(SourceObservation, String)>> {
        let Some(owner) = self.workflow.resident_source.as_ref() else {
            return Ok(None);
        };
        let Some(identity) = owner.native_reply_identity() else {
            return Ok(None);
        };
        let Some((armed, scene)) = StockTypedBaseline::selected_native(&self.ledger, &identity)?
        else {
            return Ok(None);
        };
        armed.saved_draft(&scene)
    }

    /// Receive one deliberate editor Submit. The editor must compare the
    /// supplied revision and text at the point of clearing the draft.
    pub fn submit_native_typed_followup(
        &mut self,
        dispatch: &mut Dispatch<'_>,
        operation: Uuid,
        expected: &SourceObservation,
        input: RequestInput,
        clear_if_current: impl FnOnce(&SourceObservation, &str) -> Result<()>,
    ) -> Result<TypedReplyDelivery> {
        self.deliver_native_typed_followup(
            dispatch,
            operation,
            expected,
            input,
            None,
            |_, _, _, current, draft| clear_if_current(current, draft),
        )?
        .delivery
    }

    /// Retain the deliberate live editor submission before asking it to clear.
    pub(in crate::workflow) fn submit_live_typed_followup(
        &mut self,
        dispatch: &mut Dispatch<'_>,
        offer: crate::workflow::resident_source::editor::Offer,
    ) -> Result<EditorReply> {
        let draft = offer.draft;
        let expected = offer.armed.observation().clone();
        self.deliver_native_typed_followup(
            dispatch,
            Uuid::from_bytes(*draft.0.as_bytes()),
            &expected,
            offer.input,
            Some((offer.armed, offer.text, offer.retained)),
            |workflow, input, conversation, _, _| {
                workflow.clear_editor_draft(input, conversation, draft)
            },
        )
    }

    fn deliver_native_typed_followup(
        &mut self,
        dispatch: &mut Dispatch<'_>,
        operation: Uuid,
        expected: &SourceObservation,
        input: RequestInput,
        live: Option<(StockTypedBaseline, String, Option<AcceptedTyped>)>,
        clear_if_current: impl FnOnce(
            &mut Workflow,
            &mut RequestInput,
            Uuid,
            &SourceObservation,
            &str,
        ) -> Result<()>,
    ) -> Result<EditorReply> {
        dispatch.require_ledger(&self.ledger)?;
        ensure!(
            dispatch.admits(Mode::Reader, false) || dispatch.admits(Mode::Writer, false),
            "No enabled Buddy for native Submit"
        );
        // Check the installed writer and its target before accepting a turn.
        // A valid Reader binding alone does not guarantee keyboard support.
        let notebook = Notebook::installed()?.for_typed_reply();
        let (conversation, delivery, readback, reply_id) = self.workflow.with_native_reply_input(
            expected,
            input,
            |workflow, input, identity, keyboard| {
                let editor = format!("{}:{}", identity.pid, identity.start_ticks);
                let selected = StockTypedBaseline::submitted_page(&notebook, identity, expected)?;
                input.require_quiet()?;
                let (accepted, cleared, saved) = if let Some((armed, text, retained)) = live {
                    let accepted = match retained {
                        Some(turn) => turn,
                        None => AcceptedTyped {
                            preference: dispatch.config.request_personalization()?,
                            user: armed.retain_live(&self.ledger, operation, &text)?,
                        },
                    };
                    let conversation = accepted.user.turn().conversation;
                    accepted.user.check_current(&self.ledger)?;
                    let (cleared, scene) = workflow
                        .confirm_native_clear(
                            &notebook,
                            &selected,
                            identity,
                            input,
                            expected,
                            &armed.page,
                            &text,
                            None,
                            |workflow, input| {
                                clear_if_current(workflow, input, conversation, expected, &text)
                            },
                        )
                        .context("Typed turn saved but draft clearing unconfirmed")?;
                    // The stable clear read just matched the entire armed page.
                    // Keep the actual saved bytes for later edit checks.
                    (accepted, cleared, (scene, armed.page))
                } else {
                    let preference = dispatch.config.request_personalization()?;
                    let (user, cleared, scene) = StockTypedBaseline::submit_native(
                        &self.ledger,
                        operation,
                        expected,
                        || draft_scene(identity, &selected.facts),
                        |current, draft| {
                            input.require_quiet()?;
                            let conversation =
                                stock_binding(&self.ledger, current.document, current.page)?
                                    .context("Submitted page has no local binding")?
                                    .receipt()
                                    .conversation;
                            clear_if_current(workflow, input, conversation, current, draft)
                        },
                    )?;
                    let accepted = AcceptedTyped { preference, user };
                    let previous = native_text::read(&scene)?;
                    (accepted, cleared, (scene, previous))
                };
                let (scene, previous) = saved;
                let conversation = accepted.user.turn().conversation;
                let mut page = StockTypedPage::new(
                    notebook,
                    workflow,
                    input,
                    &cleared,
                    (&scene, previous),
                    operation,
                    TypedVisit::Native {
                        edit_target: crate::workflow::resident_source::editor::matches_preview(
                            identity,
                        )
                        .then_some((conversation, selected.facts.page())),
                        config: dispatch.config,
                        editor,
                        keyboard,
                        source: &cleared,
                    },
                )?;
                let delivery = dispatch.answer_accepted_followup(
                    &self.ledger,
                    &mut self.llm,
                    accepted,
                    cleared.clone(),
                    &mut page,
                );
                let reply_id = page
                    .state
                    .content
                    .exchanges
                    .first()
                    .and_then(|exchange| exchange.turns.get(1))
                    .map(|turn| turn.id);
                let readback = page.settled_readback(&delivery);
                Ok((conversation, delivery, readback, reply_id))
            },
        )?;
        // A failed cache update cannot turn a delivered reply into a retry.
        let next = if matches!(readback, TypedReadback::None) {
            None
        } else {
            let next = StockTypedBaseline::remember_typed_reply(
                &self.ledger,
                conversation,
                operation,
                expected,
                readback,
                reply_id,
            )
            .unwrap_or(None);
            if next.is_none() {
                log::warn!("Could not cache the visible native reply for the next edit");
            }
            next
        };
        Ok(EditorReply { delivery, next })
    }

    /// Read an edit above the last verified content on the same bound page.
    pub fn stock_typed_draft(&self) -> Result<Option<(SourceObservation, String)>> {
        let notebook = Notebook::installed()?.for_typed_reply();
        let visit = notebook.select()?;
        let Some(binding) = stock_binding(&self.ledger, visit.document(), visit.page())?
            .filter(|binding| binding.receipt().evidence_origin == PROCEDURE)
        else {
            return Ok(None);
        };
        let Some((selected, scene)) = notebook.submitted_scene(
            visit.document(),
            visit.page(),
            &visit.session,
            &visit.visit,
        )?
        else {
            return Ok(None);
        };
        let current = stock_observation(&selected, digest(&scene))?;
        let Some(baseline) = StockTypedBaseline::for_visit(
            self.stock_typed_baseline.as_ref(),
            &self.ledger,
            &binding,
            &current,
            &scene,
        )?
        else {
            return Ok(None);
        };
        Ok(baseline
            .draft(binding.binding_revision(), &current, &scene)?
            .map(|draft| (current, draft)))
    }

    /// Called only for an explicit Submit. Reuse its operation ID on redelivery.
    /// The editor clears just this revision and acknowledges its saved change.
    pub fn submit_stock_typed_followup(
        &mut self,
        dispatch: &mut Dispatch<'_>,
        operation: Uuid,
        expected: &SourceObservation,
        mut input: RequestInput,
        clear_if_current: impl FnOnce(&SourceObservation, &mut RequestInput) -> Result<()>,
    ) -> Result<TypedReplyDelivery> {
        dispatch.require_ledger(&self.ledger)?;
        ensure!(
            dispatch.admits(Mode::Reader, false) || dispatch.admits(Mode::Writer, false),
            "No enabled Buddy for stock Submit"
        );
        let notebook = Notebook::installed()?.for_typed_reply();
        let preference = dispatch.config.request_personalization()?;
        let (user, cleared, scene) = StockTypedBaseline::submit(
            &mut self.stock_typed_baseline,
            &self.ledger,
            operation,
            expected,
            || {
                notebook
                    .submitted_scene(
                        expected.document,
                        expected.page,
                        &expected.session,
                        &expected.visit,
                    )?
                    .context("Stock draft visit ended")
            },
            |current| clear_if_current(current, &mut input),
        )?;
        self.answer_accepted_stock(
            dispatch,
            AcceptedTyped { preference, user },
            cleared,
            &scene,
            input,
        )
    }

    pub(super) fn resume_stock_reader_answer(
        &mut self,
        notebook: &Notebook,
        selected: &Selection,
        scene: &[u8],
        binding: &HistoricalPageAssociation,
        input: &mut RequestInput,
        deadline: Instant,
    ) -> Result<()> {
        let seal = digest(scene);
        let Some(reply) = self.ledger.unwritten_reader_reply(binding, &seal)? else {
            return Ok(());
        };
        self.stock_typed_baseline = None;
        let previous = native_text::read(scene)?;
        let (about, body) = reply.display_parts()?;
        let (cursor, before_paragraphs) =
            return_question_position(&previous, &reply.question, about)?;
        let target = StockOutputTarget {
            notebook,
            opened: selected,
            baseline: Some(scene),
            inserted: false,
        };
        // Bind the actual keyboard before selecting the answer or its short notice.
        // Passing the full reply into prepare_reader would reject it before that choice.
        let (mut output, _) =
            StockWrite::prepare_reader(&target, input, false, ResidentOutputText::Plain(""))?;
        let (tail, notice) = stock_answer_tail(body, |text| output.supports_text(text));
        output.cursor = StockCursor::AfterHeading(cursor);
        output.scene.before_paragraphs = before_paragraphs;
        let completion = self.ledger.write_reader_return(reply, notice, |start| {
            output.write_with_start(
                &mut self.workflow,
                &target,
                input,
                &tail,
                Some(&seal),
                |recheck| {
                    ensure!(
                        Instant::now() < deadline,
                        "Reader answer return expired before writing"
                    );
                    recheck()?;
                    start()
                },
            )
        })?;
        self.stock_reply_saves.track(output.submitted(
            &target,
            Some(previous),
            tail,
            binding.binding_revision(),
            completion,
        ));
        Ok(())
    }

    /// The editor owns Submit and conditional clearing. Its verified post-clear
    /// observation and scene are the baseline for this one exchange.
    pub fn answer_stock_typed_followup(
        &mut self,
        dispatch: &mut Dispatch<'_>,
        submitted: SubmittedUser,
        cleared: SourceObservation,
        cleared_scene: &[u8],
        input: RequestInput,
    ) -> Result<TypedReplyDelivery> {
        let accepted = AcceptedTyped {
            preference: dispatch.config.request_personalization()?,
            user: submitted,
        };
        self.answer_accepted_stock(dispatch, accepted, cleared, cleared_scene, input)
    }

    fn answer_accepted_stock(
        &mut self,
        dispatch: &mut Dispatch<'_>,
        accepted: AcceptedTyped,
        cleared: SourceObservation,
        cleared_scene: &[u8],
        mut input: RequestInput,
    ) -> Result<TypedReplyDelivery> {
        let submitted = &accepted.user;
        ensure!(
            submitted.composer_visit()
                == Some((cleared.document, cleared.page, cleared.visit.as_str()))
                && cleared.capability_revision == PROCEDURE
                && cleared.evidence_procedure == PROCEDURE
                && cleared.content_revision.as_deref() == Some(digest(cleared_scene).as_str()),
            "Submitted stock visit or cleared scene differs"
        );
        let bound = stock_binding(&self.ledger, cleared.document, cleared.page)?
            .context("Submitted stock page has no local binding")?;
        ensure!(
            bound.receipt().conversation == submitted.turn().conversation
                && bound.receipt().evidence_origin == PROCEDURE,
            "Submitted stock conversation binding differs"
        );

        self.stock_typed_baseline = None;
        let mut page = StockTypedPage::new(
            Notebook::installed()?.for_typed_reply(),
            &mut self.workflow,
            &mut input,
            &cleared,
            (cleared_scene, native_text::read(cleared_scene)?),
            submitted.turn().exchange,
            TypedVisit::Stock,
        )?;
        let delivery = dispatch.answer_accepted_followup(
            &self.ledger,
            &mut self.llm,
            accepted,
            cleared,
            &mut page,
        );
        self.stock_typed_baseline = page
            .settled_readback(&delivery)
            .into_baseline(bound.binding_revision())
            .and_then(|baseline| baseline.remember(&self.ledger));
        delivery
    }
}

struct StockTypedPage<'a> {
    notebook: Notebook,
    workflow: &'a mut Workflow,
    input: &'a mut RequestInput,
    visit: TypedVisit<'a>,
    baseline: &'a [u8],
    previous: native_text::NativeText,
    state: PageState,
    exchange: Uuid,
    output: Option<StockWrite>,
    native_reply: Option<(Uuid, TextInsertion)>,
    prefix: String,
    readback: TypedReadback,
    question: Option<native_text::NativeText>,
    listener_started: bool,
    waiting_question: Option<StockTypedBaseline>,
}

enum TypedReadback {
    None,
    ProtectedDraft(Box<StockTypedBaseline>),
    Answer(Box<Selection>, SourceObservation, native_text::NativeText),
    Feedback(Box<Selection>, SourceObservation, native_text::NativeText),
}

impl TypedReadback {
    fn after_save(
        visit: &TypedVisit<'_>,
        action: EditAction,
        selected: &Selection,
        seal: &str,
        page: native_text::NativeText,
    ) -> Result<Self> {
        Ok(match action {
            EditAction::PresentAnswer => Self::Answer(
                Box::new(selected.clone()),
                visit.observation(selected, seal.to_owned(), true)?,
                page,
            ),
            EditAction::PresentFeedback => Self::Feedback(
                Box::new(selected.clone()),
                visit.observation(selected, seal.to_owned(), false)?,
                page,
            ),
            _ => Self::None,
        })
    }

    // The final verification is read-only. The current foreground page may
    // already be different from the one that received the keys.
    fn recheck(
        &self,
        notebook: &Notebook,
        baseline: &[u8],
        previous: &native_text::NativeText,
        output: &mut StockWrite,
        prefix: &str,
        check_session: impl Fn(&str) -> Result<()>,
    ) -> Result<&SourceObservation> {
        let (selected, original) = match self {
            Self::Answer(selected, original, _) | Self::Feedback(selected, original, _) => {
                (selected, original)
            }
            Self::None | Self::ProtectedDraft(_) => anyhow::bail!("No terminal stock presentation"),
        };
        let target = StockOutputTarget {
            notebook,
            opened: selected,
            baseline: Some(baseline),
            inserted: false,
        };
        check_session(&selected.session)?;
        let revision = output.observe_submitted_text(
            &target,
            Some(previous),
            SavedText::SubmittedReply(prefix),
        )?;
        ensure!(
            revision
                .as_ref()
                .is_some_and(|(seal, _)| original.content_revision.as_ref() == Some(seal)),
            "Typed stock save changed before settlement"
        );
        check_session(&selected.session)?;
        Ok(original)
    }

    fn into_baseline(self, binding_revision: Uuid) -> Option<StockTypedBaseline> {
        let (observation, page) = match self {
            Self::Answer(_, observation, page) | Self::Feedback(_, observation, page) => {
                (observation, page)
            }
            Self::None | Self::ProtectedDraft(_) => return None,
        };
        Some(StockTypedBaseline {
            observation,
            binding_revision,
            root_revision: None,
            writer_display: None,
            retained_draft: None,
            shared_history: None,
            page,
        })
    }
}

pub(super) fn stock_observation(selected: &Selection, seal: String) -> Result<SourceObservation> {
    Ok(SourceObservation {
        document: selected.document(),
        page: selected.page(),
        visit: selected.visit.clone(),
        session: selected.session.clone(),
        order_revision: Some(digest(&serde_json::to_vec(&selected.order())?)),
        content_revision: Some(seal),
        capability_revision: PROCEDURE.into(),
        evidence_procedure: PROCEDURE.into(),
    })
}

// The physical keyboard addresses pid:start_ticks. Preserve the native
// boot-qualified session and profile when recording the resulting save.
enum TypedVisit<'a> {
    Stock,
    Native {
        edit_target: Option<(Uuid, PageKey)>,
        config: &'a crate::config::Config,
        editor: String,
        keyboard: ReplyKeyboard,
        source: &'a SourceObservation,
    },
}

impl TypedVisit<'_> {
    fn editor<'a>(&'a self, owner: &'a PageOwner) -> &'a str {
        match self {
            Self::Stock => &owner.session,
            Self::Native { editor, .. } => editor,
        }
    }

    fn observation(
        &self,
        selected: &Selection,
        seal: String,
        answer: bool,
    ) -> Result<SourceObservation> {
        match self {
            Self::Stock if answer => submitted_observation(selected, seal),
            Self::Stock => stock_observation(selected, seal),
            Self::Native { editor, source, .. } => {
                ensure!(
                    selected.document() == source.document
                        && selected.page() == source.page
                        && selected.session == *editor
                        && selected.visit == source.visit,
                    "Native typed save belongs to another visit"
                );
                let mut current = (*source).clone();
                current.content_revision = Some(seal);
                if answer {
                    current.evidence_procedure =
                        crate::conversation::INSTALLED_SUBMITTED_READBACK.into();
                }
                Ok(current)
            }
        }
    }
}

impl<'a> StockTypedPage<'a> {
    fn new(
        notebook: Notebook,
        workflow: &'a mut Workflow,
        input: &'a mut RequestInput,
        cleared: &SourceObservation,
        (cleared_scene, previous): (&'a [u8], native_text::NativeText),
        exchange: Uuid,
        visit: TypedVisit<'a>,
    ) -> Result<Self> {
        history_heading_steps(&previous)?;
        let text = previous.text();
        let (header, history) = text
            .split_once("\n\n")
            .context("Cleared stock heading absent")?;
        let state = PageState {
            owner: PageOwner {
                document: cleared.document,
                page: cleared.page,
                session: cleared.session.clone(),
                visit: cleared.visit.clone(),
            },
            content: Content {
                header: header.to_owned(),
                composer: String::new(),
                status: String::new(),
                // Earlier text stays opaque. Its formatting, ink and layout
                // are verified against the original scene on both saves.
                unrelated: history.to_owned(),
                exchanges: Vec::new(),
            },
            // draft_scene computes this from the saved bytes. The stock
            // entry point checks the supplied revision against its bytes.
            seal: cleared
                .content_revision
                .clone()
                .context("Cleared scene revision absent")?,
        };
        Ok(Self {
            notebook,
            workflow,
            input,
            visit,
            baseline: cleared_scene,
            previous,
            state,
            exchange,
            output: None,
            native_reply: None,
            prefix: String::new(),
            readback: TypedReadback::None,
            question: None,
            listener_started: false,
            waiting_question: None,
        })
    }

    // An edit or departure prevents further keystrokes, but we can still
    // confirm a reply already saved on the submitted page. Keep observing
    // input so loss of the device and new activity are never forgotten.
    fn read_progress(workflow: &mut Workflow, input: &mut RequestInput) -> Result<InputProgress> {
        workflow.check_request_progress()?;
        input.poll()
    }

    fn observe_source_scene(&mut self) -> Result<(SourceObservation, Vec<u8>, InputProgress)> {
        let progress = Self::read_progress(self.workflow, self.input)?;
        let owner = &self.state.owner;
        let editor = self.visit.editor(owner);
        let active =
            self.notebook
                .submitted_scene(owner.document, owner.page, editor, &owner.visit);
        let left = || crate::workflow::conversation_dispatch::LeftSubmittedPage(owner.clone());
        let (selected, scene) = match active {
            Err(error)
                if error
                    .downcast_ref::<crate::device::native_page::NoOpenDocument>()
                    .is_some_and(|closed| closed.session == editor) =>
            {
                return Err(anyhow::Error::msg(left()))
            }
            result => result?.with_context(left)?,
        };
        let observation = self.visit.observation(&selected, digest(&scene), false)?;
        Ok((observation, scene, progress))
    }

    fn settled_readback(mut self, delivery: &Result<TypedReplyDelivery>) -> TypedReadback {
        // Dispatch can report a provider failure even after it successfully
        // showed a notice. Recheck that save without masking the original error.
        let keep = match self.readback {
            TypedReadback::Feedback(..) => delivery.is_ok() || self.recheck_display().is_ok(),
            // A protected question can also be followed by a saved provider
            // failure. Keep its input boundary while reporting the error.
            TypedReadback::ProtectedDraft(_) => {
                !matches!(delivery, Ok(TypedReplyDelivery::Confirmed))
            }
            TypedReadback::Answer(..) => matches!(delivery, Ok(TypedReplyDelivery::Confirmed)),
            TypedReadback::None => false,
        };
        if keep {
            self.readback
        } else {
            TypedReadback::None
        }
    }

    fn recheck_display(&mut self) -> Result<SourceObservation> {
        Self::read_progress(self.workflow, self.input)?;
        let original = self.readback.recheck(
            &self.notebook,
            self.baseline,
            &self.previous,
            self.output.as_mut().context("Typed stock output absent")?,
            &self.prefix,
            |session| self.notebook.check_session(session),
        )?;
        ensure!(
            self.state.matches_source(original),
            "Typed stock page changed"
        );
        Ok(original.clone())
    }

    fn delta(state: &PageState, exchange_id: Uuid, edit: &Edit) -> Result<String> {
        ensure!(edit.before == *state, "Typed stock edit baseline differs");
        let [exchange] = edit.expected.exchanges.as_slice() else {
            anyhow::bail!("Typed stock edit changed earlier exchanges")
        };
        ensure!(
            exchange.id == exchange_id
                && state.content.header == edit.expected.header
                && state.content.composer == edit.expected.composer
                && state.content.unrelated == edit.expected.unrelated,
            "Typed stock edit exceeded its exchange"
        );
        let notice = match (&edit.action, edit.expected.status.as_str()) {
            (
                EditAction::PresentFeedback,
                crate::conversation_feedback::SAVED_ANSWER_UNDISPLAYABLE,
            ) if edit.operation
                == crate::writer::stage(exchange_id, "composer-saved-answer-notice") =>
            {
                Some(crate::conversation_feedback::SAVED_ANSWER_UNDISPLAYABLE)
            }
            (EditAction::PresentFeedback, crate::conversation_feedback::SAVED_DRAFT_NOTICE)
                if edit.operation
                    == crate::writer::stage(exchange_id, "composer-saved-draft-notice") =>
            {
                Some(crate::conversation_feedback::SAVED_DRAFT_NOTICE)
            }
            (EditAction::PresentFeedback, status)
                if !status.is_empty()
                    && edit.operation
                        == crate::writer::stage(exchange_id, "composer-export-status") =>
            {
                Some(status)
            }
            _ => None,
        };
        if let Some(notice) = notice {
            ensure!(
                edit.expected.status == notice
                    && state.content.status != notice
                    && state.content.exchanges == edit.expected.exchanges
                    && exchange.turns.len() == 1,
                "Typed stock saved reply notice changed the exchange"
            );
            return Ok(format_answer_after_question(notice));
        }
        ensure!(
            state.content.status == edit.expected.status,
            "Typed stock status changed"
        );
        match (&edit.action, exchange.turns.as_slice()) {
            (EditAction::PresentUser, [question]) if state.content.exchanges.is_empty() => {
                Ok(format_question(&question.text))
            }
            (EditAction::PresentAnswer | EditAction::PresentFeedback, [question, reply]) => {
                let [shown] = state.content.exchanges.as_slice() else {
                    anyhow::bail!("Typed stock question was not shown")
                };
                let [original] = shown.turns.as_slice() else {
                    anyhow::bail!("Typed stock answer was already shown")
                };
                ensure!(
                    original.id == question.id
                        && original.text == question.text
                        && original.about == question.about
                        && (edit.action == EditAction::PresentFeedback
                            || original.revision == question.revision),
                    "Typed stock edit replaced the question"
                );
                Ok(format_answer_after_question(&reply.text))
            }
            _ => anyhow::bail!("Unsupported typed stock edit"),
        }
    }

    fn selected_page(&self) -> Result<Selection> {
        let selected = self
            .notebook
            .select_in(self.visit.editor(&self.state.owner))?;
        ensure!(
            selected.document() == self.state.owner.document
                && selected.page() == self.state.owner.page
                && selected.visit == self.state.owner.visit,
            "Typed stock destination changed"
        );
        Ok(selected)
    }

    fn send_native_edit(
        &mut self,
        edit: &Edit,
        conversation: Uuid,
        insertion: TextInsertion,
        current: &mut dyn FnMut() -> Result<()>,
        started: &mut bool,
    ) -> Result<Effect> {
        let selected = self.selected_page()?;
        ensure!(
            selected.facts.page() == insertion.page
                && Self::delta(&self.state, self.exchange, edit)? == insertion.text,
            "Prepared typed edit changed"
        );
        let mut output = match (&self.visit, edit.action) {
            (TypedVisit::Native { keyboard, .. }, EditAction::PresentUser) => {
                let mut output = StockWrite::watch_keyboard(
                    self.notebook.scene_path(&selected)?,
                    keyboard.clone(),
                )?;
                // The editor confirms text, not the caret. A later keyboard
                // reply must start after the exact question we verify below.
                output.cursor = keyboard_after_question(&insertion);
                output
            }
            (_, EditAction::PresentAnswer | EditAction::PresentFeedback) => {
                self.output.take().context("Saved typed question absent")?
            }
            _ => anyhow::bail!("Unexpected native typed edit"),
        };
        let expected = format!("{}{}", self.prefix, insertion.text);
        let target = StockOutputTarget {
            notebook: &self.notebook,
            opened: &selected,
            baseline: Some(self.baseline),
            inserted: false,
        };
        let reply = self.workflow.insert_typed_text(
            &self.state.owner.session,
            conversation,
            insertion,
            &mut || {
                self.input.require_quiet()?;
                selected.require_same_visit(&self.notebook.select_in(&selected.session)?)?;
                output
                    .scene
                    .require_revision(&target, Some(&self.state.seal))?;
                self.input.require_quiet()?;
                current()?;
                *started = true;
                Ok(())
            },
        )?;
        match reply {
            Reply::TextInserted => {}
            Reply::Rejected(_) => return Ok(Effect::RejectedByEditor),
            _ => anyhow::bail!("Typed insertion unconfirmed"),
        }
        self.confirm(edit, selected, output, expected)
    }

    fn start(
        &mut self,
        edit: &Edit,
        started: &mut bool,
    ) -> Result<(Selection, StockWrite, String)> {
        let delta = Self::delta(&self.state, self.exchange, edit)?;
        let selected = self.selected_page()?;
        let target = StockOutputTarget {
            notebook: &self.notebook,
            opened: &selected,
            baseline: Some(self.baseline),
            inserted: false,
        };
        let mut output = match self.output.take() {
            Some(output) => output,
            None => {
                ensure!(
                    edit.action == EditAction::PresentUser,
                    "Typed stock prefix absent"
                );
                let mut output = match &self.visit {
                    TypedVisit::Native { keyboard, .. } => StockWrite::watch_keyboard(
                        self.notebook.scene_path(&selected)?,
                        keyboard.clone(),
                    )?,
                    TypedVisit::Stock => {
                        StockWrite::prepare_reader(
                            &target,
                            self.input,
                            false,
                            ResidentOutputText::Plain(&delta),
                        )?
                        .0
                    }
                };
                output.cursor = StockCursor::AfterHeading(history_heading_steps(&self.previous)?);
                output
            }
        };
        output.check_text(&delta)?;
        // Both renderers start with a single ASCII byte. Start a real edit
        // while its Store heads are held; the rest belongs to this same keyboard.
        let first = delta.get(..1).context("Typed stock output prefix absent")?;
        output.write_with_start(
            self.workflow,
            &target,
            self.input,
            first,
            Some(&self.state.seal),
            |_| {
                *started = true;
                Ok(())
            },
        )?;
        Ok((selected, output, delta))
    }

    fn finish(
        &mut self,
        edit: &Edit,
        selected: Selection,
        mut output: StockWrite,
        delta: String,
    ) -> Result<Effect> {
        let expected = format!("{}{delta}", self.prefix);
        // A normal save may already include the first character. Validate any
        // observed update against just the character this keyboard emitted.
        let until = Instant::now() + SAVE_BUDGET;
        loop {
            require_target(self.workflow, &self.notebook, &selected, self.input)?;
            let scene = output.scene.watch.sample_after_input(|| {
                self.notebook
                    .scene(&selected)?
                    .context("Typed stock scene disappeared")
            })?;
            if let Some(scene) = scene {
                if digest(&scene) != self.state.seal {
                    confirm_started_prefix(
                        &self.previous,
                        &native_text::read(&scene)?,
                        &expected[..self.prefix.len() + 1],
                    )?;
                }
                break;
            }
            output.scene.watch.wait_for_save(until, &mut || {
                require_target(self.workflow, &self.notebook, &selected, self.input)
            })?;
        }
        let mut metadata = StockMetadataCache::default();
        let mut guard = || {
            require_target_with(self.workflow, &selected, self.input, || {
                self.notebook
                    .select_in_for_write(&selected.session, &mut metadata)
            })
        };
        {
            let mut keyboard = output.keyboard.try_borrow_mut()?;
            let rest = write_stock_characters(&mut keyboard, &delta[1..], &mut guard);
            let released = keyboard.release_all();
            rest.and(released)?;
        }
        self.confirm(edit, selected, output, expected)
    }

    fn confirm(
        &mut self,
        edit: &Edit,
        selected: Selection,
        mut output: StockWrite,
        expected: String,
    ) -> Result<Effect> {
        let target = StockOutputTarget {
            notebook: &self.notebook,
            opened: &selected,
            baseline: Some(self.baseline),
            inserted: false,
        };
        let end = Instant::now() + SAVE_BUDGET;
        let (seal, saved_page) = if matches!(
            edit.action,
            EditAction::PresentAnswer | EditAction::PresentFeedback
        ) {
            if matches!(self.visit, TypedVisit::Native { .. }) {
                self.workflow
                    .listen_for_typed_save(&selected, &self.previous, &expected);
            }
            output.wait_for_submitted_text(
                &target,
                Some(&self.previous),
                &expected,
                end,
                &mut || {
                    Self::read_progress(self.workflow, self.input)?;
                    self.notebook.check_session(&selected.session)
                },
            )?
        } else {
            let mut guard = || require_target(self.workflow, &self.notebook, &selected, self.input);
            let saved = output.wait_for_observation(end, &mut guard, |output| {
                output.observe_text(&target, Some(&self.previous), SavedText::Exact(&expected))
            })?;
            guard()?;
            saved
        };
        if edit.action == EditAction::PresentUser && matches!(self.visit, TypedVisit::Native { .. })
        {
            self.question = Some(saved_page);
        } else {
            self.readback =
                TypedReadback::after_save(&self.visit, edit.action, &selected, &seal, saved_page)?;
        }
        self.state.content = edit.expected.clone();
        self.state.seal = seal;
        self.prefix = expected;
        self.output = Some(output);
        let page = Box::new(self.state.clone());
        if let TypedReadback::Answer(_, observation, _) = &self.readback {
            let answer = &edit.expected.exchanges[0].turns[1];
            Ok(Effect::VerifiedPair {
                page,
                evidence: Box::new(CompletionEvidence {
                    native_operation: edit.operation,
                    exact_text: answer.text.clone(),
                    observation: observation.clone(),
                    procedure: match self.visit {
                        TypedVisit::Stock => SAVE_PROCEDURE,
                        TypedVisit::Native { .. } => {
                            crate::conversation::INSTALLED_SUBMITTED_READBACK
                        }
                    }
                    .into(),
                }),
            })
        } else {
            Ok(Effect::Verified {
                operation: edit.operation,
                page,
            })
        }
    }
}

pub(super) fn keyboard_after_question(insertion: &TextInsertion) -> StockCursor {
    // Right-arrow counts cannot reliably position within Unicode text.
    if insertion.text.is_ascii() && insertion.text.len() <= KEYBOARD_MAX_CHARACTERS {
        StockCursor::AfterHeading(insertion.before.chars().count() + insertion.text.len())
    } else {
        StockCursor::EditorOnly
    }
}

pub(super) fn typed_insertion(
    page: PageKey,
    header: &str,
    history: &str,
    prefix: &str,
    text: String,
) -> Option<TextInsertion> {
    let before = format!("{header}\n\n{prefix}");
    if !crate::workflow::resident_source::reader_edit_fits(&before, &text, history) {
        return None;
    }
    Some(TextInsertion {
        page,
        before,
        after: history.to_owned(),
        text,
    })
}

fn confirm_started_prefix(
    previous: &native_text::NativeText,
    saved: &native_text::NativeText,
    emitted: &str,
) -> Result<()> {
    ensure!(
        TopInsertion::Exchange.read(previous, saved)? == emitted,
        "Typed stock prefix changed"
    );
    Ok(())
}

impl PageBackend for StockTypedPage<'_> {
    fn take_presentation(&mut self) -> Option<PresentationReceipt> {
        None
    }

    fn observe(&mut self) -> Result<PageState> {
        if matches!(self.readback, TypedReadback::Feedback(..)) {
            self.recheck_display()?;
        } else {
            let current = self.observe_source()?;
            ensure!(
                self.state.matches_source(&current),
                "Typed stock page changed"
            );
        }
        Ok(self.state.clone())
    }

    fn apply(&mut self, _: &Edit) -> Effect {
        // This owner implements only the two-phase typed presentation contract.
        Effect::Refused
    }

    fn observe_verified_pair(&mut self, evidence: &CompletionEvidence) -> Result<PageState> {
        self.observe_typed_answer(evidence)?;
        Ok(self.state.clone())
    }

    fn bind_completed_answer(
        &mut self,
        operation: Uuid,
        verified: &PageState,
        draft: Uuid,
        completed: Uuid,
    ) -> bool {
        if operation != self.exchange || verified != &self.state {
            return false;
        }
        let Some(answer) = self
            .state
            .content
            .exchanges
            .first_mut()
            .and_then(|e| e.turns.get_mut(1))
        else {
            return false;
        };
        if answer.revision != draft {
            return false;
        }
        answer.revision = completed;
        true
    }
}

impl SubmittedReaderPage for StockTypedPage<'_> {
    fn cleared_page(&self) -> Option<&PageState> {
        self.state
            .content
            .exchanges
            .is_empty()
            .then_some(&self.state)
    }

    fn defer_reader_notice(
        &mut self,
        binding: &HistoricalPageAssociation,
        generation: Uuid,
        root: Uuid,
        shown: &PageState,
        failure: &crate::conversation_feedback::ReaderFailure,
    ) {
        if !matches!(self.visit, TypedVisit::Native { .. }) {
            return;
        }
        if let Some(owner) = self.workflow.resident_source.as_mut() {
            owner.keep_notice(
                binding.receipt().conversation,
                revisit::Notice {
                    generation,
                    root,
                    binding: binding.binding_revision(),
                    scene: shown.seal.clone(),
                    question: shown.content.exchanges[0].turns[0].text.clone(),
                    handwritten: false,
                    message: failure.message,
                },
            );
        }
    }

    fn observe_answer_progress(
        &mut self,
        ledger: &Ledger,
        binding: &HistoricalPageAssociation,
    ) -> Result<SourceObservation> {
        let (current, scene, _) = self.observe_source_scene()?;
        if let TypedVisit::Native { config, .. } = self.visit {
            let question = self
                .question
                .as_ref()
                .filter(|_| !self.listener_started)
                .filter(|confirmed| {
                    self.state.matches_source(&current)
                        || (self.state.owner.matches_source(&current)
                            && native_text::read(&scene)
                                .and_then(|saved| TopInsertion::Draft.read(confirmed, &saved))
                                .is_ok_and(|draft| !draft.is_empty()))
                })
                .map(|page| StockTypedBaseline {
                    // Arm against the confirmed history, while the reply keeps
                    // its original write seal. Only Submit can accept the draft.
                    observation: current.clone(),
                    binding_revision: binding.binding_revision(),
                    root_revision: Some(binding.root_revision()),
                    writer_display: None,
                    retained_draft: None,
                    shared_history: None,
                    // The listener can retire before the service reports a
                    // cancellation. Keep the verified save with this request.
                    page: page.clone(),
                });
            self.listener_started = true;
            self.workflow
                .next_editor_message(ledger, &self.notebook, config, question, None)?;
        }
        Ok(current)
    }

    fn check_queued_submit(
        &mut self,
        ledger: &Ledger,
        binding: &HistoricalPageAssociation,
        generated_root: Uuid,
    ) -> Result<()> {
        let TypedVisit::Native { config, .. } = self.visit else {
            return Ok(());
        };
        self.workflow.next_editor_message(
            ledger,
            &self.notebook,
            config,
            None,
            Some((binding, generated_root)),
        )?;
        if let Some(mut armed) = self.workflow.take_waiting_question() {
            armed.advance_question(
                binding.binding_revision(),
                binding.root_revision(),
                generated_root,
            )?;
            // The first progress check may have already seen the next draft.
            // Compare against the saved question, never against that later edit.
            armed.observation.content_revision = Some(self.state.seal.clone());
            self.waiting_question = Some(armed);
        }
        Ok(())
    }

    fn remember_canceled_question(
        &mut self,
        ledger: &Ledger,
        binding: &HistoricalPageAssociation,
        canceled_root: Uuid,
    ) {
        let TypedVisit::Native { source, .. } = self.visit else {
            return;
        };
        if let Some(page) = self.question.take() {
            let mut saved = source.clone();
            saved.content_revision = Some(self.state.seal.clone());
            if !StockTypedBaseline::remember_native_reply(
                ledger,
                saved,
                binding.binding_revision(),
                canceled_root,
                page,
            ) {
                log::warn!("Could not cache the canceled question for a later visit");
            }
        }
    }

    fn finish_answer_progress(&mut self) {
        if matches!(self.visit, TypedVisit::Native { .. }) {
            self.workflow.end_next_message_wait();
        }
    }

    fn observe_answer_target(&mut self) -> Result<Option<SourceObservation>> {
        let (current, scene, progress) = self.observe_source_scene()?;
        match self.waiting_question.take() {
            Some(armed)
                if armed.protects_next_draft(
                    &current,
                    &scene,
                    progress == InputProgress::Canceled,
                )? =>
            {
                self.readback = TypedReadback::ProtectedDraft(Box::new(armed));
                Ok(None)
            }
            _ => Ok(Some(current)),
        }
    }

    fn observe_typed_answer(&mut self, evidence: &CompletionEvidence) -> Result<SourceObservation> {
        ensure!(
            matches!(&self.readback, TypedReadback::Answer(_, original, _)
                if original == &evidence.observation),
            "Typed stock answer evidence changed"
        );
        self.recheck_display()
    }

    fn prepare_typed_reply(&mut self, action: EditAction, text: &str) -> bool {
        let tail = format_answer_after_question(text);
        self.native_reply = match (action, &self.visit) {
            (
                EditAction::PresentAnswer | EditAction::PresentFeedback,
                TypedVisit::Native {
                    edit_target: Some((conversation, page)),
                    ..
                },
            ) => {
                let content = &self.state.content;
                typed_insertion(
                    *page,
                    &content.header,
                    &content.unrelated,
                    &self.prefix,
                    tail.clone(),
                )
                .map(|edit| (*conversation, edit))
            }
            _ => None,
        };
        self.native_reply.is_some()
            || self
                .output
                .as_ref()
                .is_some_and(|output| output.check_text(&tail).is_ok())
    }

    fn observe_source(&mut self) -> Result<SourceObservation> {
        self.observe_source_scene()
            .map(|(observation, _, _)| observation)
    }

    fn begin_typed_edit<'a>(&'a mut self, edit: &'a Edit) -> TypedPageEdit<'a> {
        let mut started = false;
        let native = match (&self.visit, edit.action) {
            (_, EditAction::PresentAnswer) => self.native_reply.take(),
            (_, EditAction::PresentFeedback) if self.native_reply.is_some() => {
                self.native_reply.take()
            }
            // A provider failure or saved-answer notice can arrive without
            // preparing a generated reply. Use its actual, validated delta.
            (
                TypedVisit::Native {
                    edit_target: Some((conversation, page)),
                    ..
                },
                EditAction::PresentUser | EditAction::PresentFeedback,
            ) => {
                let text = match Self::delta(&self.state, self.exchange, edit) {
                    Ok(text) => text,
                    Err(_) => return TypedPageEdit::Immediate(Effect::Refused),
                };
                let content = &self.state.content;
                typed_insertion(
                    *page,
                    &content.header,
                    &content.unrelated,
                    &self.prefix,
                    text,
                )
                .map(|edit| (*conversation, edit))
            }
            _ => None,
        };
        if let Some((conversation, insertion)) = native {
            return TypedPageEdit::Journaled(Box::new(move |current| {
                self.send_native_edit(edit, conversation, insertion, current, &mut started)
                    .unwrap_or_else(|error| {
                        log::debug!("Typed edit not confirmed: {error:#}");
                        if started {
                            Effect::Unknown
                        } else {
                            Effect::Refused
                        }
                    })
            }));
        }
        match self.start(edit, &mut started) {
            Ok((selected, output, delta)) => TypedPageEdit::Pending(Box::new(move || {
                self.finish(edit, selected, output, delta)
                    .unwrap_or_else(|error| {
                        log::debug!("Typed stock save unconfirmed: {error:#}");
                        Effect::Unknown
                    })
            })),
            Err(error) => {
                log::debug!("Typed stock edit did not finish starting: {error:#}");
                TypedPageEdit::Immediate(if started {
                    Effect::Unknown
                } else {
                    Effect::Refused
                })
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stock_saved_writer_notice_edits_only_the_current_exchange_status() -> Result<()> {
        use crate::workflow::exchange_history::{PresentedExchange, PresentedTurn};
        let exchange = Uuid::new_v4();
        let before = PageState {
            owner: PageOwner {
                document: Uuid::new_v4(),
                page: Uuid::new_v4(),
                session: "fixture-session".into(),
                visit: "fixture-visit".into(),
            },
            content: Content {
                header: "ReMarkableBuddies".into(),
                composer: String::new(),
                status: String::new(),
                unrelated: "earlier turns and edits".into(),
                exchanges: vec![PresentedExchange {
                    id: exchange,
                    turns: vec![PresentedTurn {
                        id: Uuid::new_v4(),
                        revision: Uuid::new_v4(),
                        text: "Make a note based on this conversation.".into(),
                        about: None,
                    }],
                }],
            },
            seal: "question-save".into(),
        };
        let mut expected = before.content.clone();
        expected.status = crate::conversation_feedback::SAVED_DRAFT_NOTICE.into();
        let mut edit = Edit {
            operation: crate::writer::stage(exchange, "composer-saved-draft-notice"),
            action: EditAction::PresentFeedback,
            before: before.clone(),
            expected,
        };
        assert_eq!(
            StockTypedPage::delta(&before, exchange, &edit)?,
            "\nA: Full draft saved in Buddy history.\n"
        );
        edit.expected.exchanges[0].turns[0].text.push('!');
        assert!(StockTypedPage::delta(&before, exchange, &edit).is_err());
        Ok(())
    }

    #[test]
    fn stock_typed_insertion_keeps_exact_new_text_and_rejects_other_edits() -> Result<()> {
        use super::TopInsertion::Draft;

        let previous = native_text::read(include_bytes!(
            "../../../../tests/fixtures/native-history/ink-before.rm"
        ))?;
        let appended = native_text::read(include_bytes!(
            "../../../../tests/fixtures/native-history/ink-applied.rm"
        ))?;
        assert!(Draft.read(&previous, &appended).is_err());

        let text = "  déjà vu  ";
        let characters = || {
            text.chars().map(|value| native_text::Character {
                value,
                bold: false,
                italic: false,
            })
        };
        let mut history_edit = previous.clone();
        history_edit.paragraphs[2]
            .characters
            .splice(0..0, characters());
        assert!(Draft.read(&previous, &history_edit).is_err());
        let mut inline = previous.clone();
        inline.paragraphs[1].characters.splice(0..0, characters());
        assert_eq!(Draft.read(&previous, &inline)?, text);

        let mut separated = previous.clone();
        separated.paragraphs.insert(
            1,
            native_text::Paragraph {
                style: 0,
                characters: characters().collect(),
            },
        );
        assert_eq!(Draft.read(&previous, &separated)?, format!("{text}\n"));
        let mut changed_ink = separated.clone();
        changed_ink.scene_records.push(vec![0]);
        assert!(Draft.read(&previous, &changed_ink).is_err());

        let mut stale = inline.clone();
        let old_character = stale.paragraphs[3..]
            .iter_mut()
            .flat_map(|paragraph| &mut paragraph.characters)
            .next()
            .context("prior text absent")?;
        old_character.value = if old_character.value == '!' { '?' } else { '!' };
        assert!(Draft.read(&previous, &stale).is_err());
        inline.root_layout.push(0);
        assert!(Draft.read(&previous, &inline).is_err());
        Ok(())
    }

    #[test]
    fn typed_stock_partial_save_preserves_old_history_and_ink() -> Result<()> {
        let previous = native_text::read(include_bytes!(
            "../../../../tests/fixtures/native-history/ink-before.rm"
        ))?;
        let mut partial = previous.clone();
        // Stock can save the first character in the same paragraph as the
        // previous exchange before the new question's newline is sent.
        partial.paragraphs[2].characters.insert(
            0,
            native_text::Character {
                value: 'Q',
                bold: false,
                italic: false,
            },
        );
        confirm_started_prefix(&previous, &partial, "Q")?;
        assert!(confirm_started_prefix(&previous, &partial, "Q:").is_err());

        let mut edited = partial.clone();
        let older = edited
            .paragraphs
            .iter_mut()
            .skip(2)
            .flat_map(|p| &mut p.characters)
            .nth(1)
            .context("missing earlier text in stock fixture")?;
        older.bold = !older.bold;
        assert!(confirm_started_prefix(&previous, &edited, "Q").is_err());
        partial
            .scene_records
            .pop()
            .context("missing scene data in stock ink fixture")?;
        assert!(confirm_started_prefix(&previous, &partial, "Q").is_err());
        Ok(())
    }
}
