//! Guarded output on the original typed submission's cleared page.
use super::*;
use crate::workflow::orchestrator::stock_reader::typed::{
    keyboard_after_question, typed_insertion,
};
use crate::{
    conversation::{
        notebook::{selected::AcquiredDraft, NotebookPlan},
        selected_reader_output::reader_scene_operation,
        selected_reviewed_save::WriterDisplay,
        IntentRecordRef, SelectedDomainProjection, SelectedReaderAcknowledgment,
        SelectedWriterAcknowledgment,
    },
    storage::selection::SelectedEffectPin,
    workflow::resident_source::{editor::EditorReply, SelectedFirstOutputTarget},
};
use remarkable_open_sdk::native_adapter::{Reply, RuntimeIdentity, TextInsertion};

#[derive(Clone, Copy)]
pub(super) enum WriterOutput<'a> {
    Inline(&'a SelectedWriterAcknowledgment),
    Notebook(&'a AcquiredDraft),
}

impl<'a> WriterOutput<'a> {
    fn parts(self) -> (&'a Turn, &'a IntentRecordRef, &'a IntentRecordRef) {
        match self {
            Self::Inline(draft) => (&draft.written, &draft.root, &draft.turn),
            Self::Notebook(draft) => (&draft.written, &draft.root, &draft.turn),
        }
    }
}

pub(super) struct Question<'a> {
    target: &'a StockOutputTarget<'a>,
    output: StockWrite,
    prefix: String,
    revision: String,
    save_budget: Duration,
}

impl StockWrite {
    // Claim only after the editor has reserved its journal entry. Neither
    // a rejected edit nor a lost reply permits a second write.
    fn insert_shared<T>(
        &mut self,
        workflow: &mut Workflow,
        target: &StockOutputTarget<'_>,
        input: &mut RequestInput,
        proof: &SelectedFirstOutputTarget,
        edit: TextInsertion,
        mut claim: impl FnMut() -> Result<T>,
    ) -> Result<T> {
        let source = proof.source();
        let revision = source
            .content_revision
            .as_deref()
            .context("Shared typed revision absent")?;
        let mut claimed = None;
        let reply =
            workflow.insert_typed_text(&source.session, proof.conversation(), edit, &mut || {
                ensure!(claimed.is_none(), "Shared typed edit already claimed");
                confirm_stock(target.notebook, target.opened, input)?;
                self.scene.require_revision(target, Some(revision))?;
                input.require_quiet()?;
                claimed = Some(claim()?);
                Ok(())
            })?;
        ensure!(
            matches!(reply, Reply::TextInserted),
            "Shared typed edit unconfirmed"
        );
        claimed.context("Shared typed edit claim absent")
    }
}

impl<'a> Question<'a> {
    pub(super) fn require_native_current(&self, identity: &RuntimeIdentity) -> Result<()> {
        ensure!(
            self.target
                .notebook
                .select_in(&self.target.opened.session)?
                == *self.target.opened,
            "Shared Reader native destination changed before provider submission"
        );
        native_observation(identity, self.target, &self.revision)?;
        Ok(())
    }

    pub(super) fn show(
        scope: &SharedStockReader,
        workflow: &mut Workflow,
        target: &'a StockOutputTarget<'a>,
        input: &mut RequestInput,
        native: Option<(
            &SourceObservation,
            &RuntimeIdentity,
            crate::workflow::resident_output::ReplyKeyboard,
        )>,
    ) -> Result<(Self, SelectionToken)> {
        confirm_stock(target.notebook, target.opened, input)?;
        let origin = scope.submitted.visit();
        let session = native
            .as_ref()
            .map_or(target.opened.session.as_str(), |(observation, ..)| {
                observation.session.as_str()
            });
        ensure!(
            target.opened.document() == origin.document
                && target.opened.page() == origin.page
                && session == origin.session
                && target.opened.visit == origin.visit
                && target.previous()?.as_ref() == Some(&scope.previous),
            "Shared Reader target differs from the cleared submission"
        );
        let question = scope
            .user()
            .text
            .as_deref()
            .context("Typed question absent")?;
        let deadline = scope.policy.deadline();
        let content = ResidentOutputText::ReaderQuestion {
            question,
            about: None,
        };
        let (mut output, prefix, baseline) = if let Some((_, _, keyboard)) = &native {
            ensure!(
                Instant::now() < deadline,
                "Shared Reader question expired before publication"
            );
            let mut output = StockWrite::watch_keyboard(
                target.notebook.scene_path(target.opened)?,
                keyboard.clone(),
            )?;
            output.cursor = StockCursor::AfterHeading(history_heading_steps(&scope.previous)?);
            let prefix = crate::workflow::resident_output::format_question(question);
            (output, prefix, target.revision())
        } else {
            StockWrite::prepare_result(
                target,
                workflow,
                input,
                Some(&scope.previous),
                None,
                content,
                deadline,
            )?
        };
        let proof = prewrite(
            scope,
            target.opened,
            baseline
                .as_deref()
                .context("Cleared scene revision absent")?,
            native.as_ref().map(|(observation, ..)| *observation),
        )?;
        let edit = match &native {
            Some((_, identity, _))
                if crate::workflow::resident_source::editor::matches_preview(identity) =>
            {
                editor_question(&scope.previous, target.opened, &prefix)?
            }
            _ => None,
        };
        let token = if let Some((edit, cursor)) = edit {
            let (pin, token) =
                output.insert_shared(workflow, target, input, &proof, edit, || {
                    claim_question(scope, &proof)
                })?;
            drop(pin);
            output.cursor = cursor;
            token
        } else {
            output.check_text(&prefix)?;
            let (pin, token) = claim_question(scope, &proof)?;
            confirm_stock(target.notebook, target.opened, input)?;
            output.write(workflow, target, input, &prefix, baseline.as_deref())?;
            drop(pin);
            token
        };
        let mut save_budget = SAVE_BUDGET;
        let (revision, page) = wait_for_question(
            workflow,
            target,
            input,
            &mut output,
            Some(&scope.previous),
            &prefix,
            (deadline, &mut save_budget),
        )?;
        if let Some((cleared, ..)) = native {
            // Listen before dispatch, even when the reply beats the first provider tick.
            // The save already verified this exact question on the cleared visit.
            let mut observation = cleared.clone();
            observation.content_revision = Some(revision.clone());
            let armed = StockTypedBaseline::saved_selected_reply(
                observation,
                scope.binding.binding_revision(),
                scope.submitted.root().revision_id,
                page,
            )?;
            ensure!(
                !workflow.poll_next_submit(Some(armed), false)?,
                "Unexpected pending Submit"
            );
        }
        Ok((
            Self {
                target,
                output,
                prefix,
                revision,
                save_budget,
            },
            token,
        ))
    }

    pub(super) fn finish(
        mut self,
        scope: &SharedStockReader,
        workflow: &mut Workflow,
        input: &mut RequestInput,
        token: &SelectionToken,
        generated: &SelectedReaderAcknowledgment,
        destination: Option<(&RuntimeIdentity, &mut Option<StockTypedBaseline>)>,
    ) -> Result<Option<StockTypedBaseline>> {
        let (native, mut waiting) = destination.unzip();
        // Even a late edit can veto output at the editor journal. Retire
        // the input boundary just before a claim, never after trying a write.
        let mut begin_output = || {
            if let Some(slot) = waiting.as_mut() {
                **slot = None;
            }
        };
        let target = self.target;
        if let Err(error) = confirm_stock(target.notebook, target.opened, input) {
            // Only a departure before any answer claim or keystroke may
            // offer this verified question to a later editor visit.
            if native.is_some() {
                input.poll()?;
                if target
                    .notebook
                    .select_in(&target.opened.session)
                    .as_ref()
                    .ok()
                    != Some(target.opened)
                {
                    workflow.defer_shared_answer(revisit::SharedReturn::new(
                        &scope.policy,
                        &scope.binding,
                        token,
                        generated,
                        scope.submitted.visit(),
                        &self.revision,
                        None,
                    ));
                    return Ok(None);
                }
            }
            return Err(error);
        }
        let current = native
            .map(|identity| native_observation(identity, target, &self.revision))
            .transpose()?;
        let proof = prewrite(scope, target.opened, &self.revision, current.as_ref())?;
        ensure!(
            target
                .notebook
                .scene(target.opened)?
                .as_deref()
                .map(digest)
                .as_deref()
                == Some(self.revision.as_str()),
            "Staged shared Reader question changed before the answer"
        );
        let edit = if native.is_some_and(crate::workflow::resident_source::editor::matches_preview)
        {
            editor_answer(scope, target.opened, &self.prefix, generated)?
        } else {
            None
        };
        let (pin, pending, tail) = if let Some(edit) = edit {
            let tail = edit.text.clone();
            let (pin, pending) =
                self.output
                    .insert_shared(workflow, target, input, &proof, edit, || {
                        begin_output();
                        claim_generation(scope, &proof, token, generated)
                    })?;
            (pin, Some(pending), tail)
        } else if matches!(self.output.cursor, StockCursor::EditorOnly) {
            ensure!(
                generated.user == *scope.user(),
                "Shared Reader answer belongs to another submission"
            );
            let tail = format_answer_after_question(
                crate::conversation_feedback::SAVED_ANSWER_UNDISPLAYABLE,
            );
            let edit = self.feedback_edit(scope, &tail)?;
            let pin = self
                .output
                .insert_shared(workflow, target, input, &proof, edit, || {
                    begin_output();
                    pin_stock_feedback(&scope.policy, &scope.reader, token)
                })?;
            (pin, None, tail)
        } else {
            begin_output();
            let claimed = claim_answer(scope, &proof, token, generated, |text| {
                self.output.supports_text(text)
            })?;
            confirm_stock(target.notebook, target.opened, input)?;
            self.output
                .write(workflow, target, input, &claimed.2, Some(&self.revision))?;
            claimed
        };
        let expected = format!("{}{tail}", self.prefix);
        if native.is_some() {
            workflow.listen_for_typed_save(target.opened, &scope.previous, &expected);
        }
        let end = scope
            .policy
            .deadline()
            .min(Instant::now() + self.save_budget);
        let (revision, page) = self.output.wait_for_submitted_text(
            target,
            Some(&scope.previous),
            &expected,
            end,
            &mut || {
                workflow.check_request_progress()?;
                if native.is_some() {
                    input.poll()?;
                }
                target.notebook.check_session(&target.opened.session)
            },
        )?;
        drop(pin);
        if let Some(mut original) = current {
            input.poll()?;
            // After output, wait_for_submitted_text verifies the original
            // file, page order, session and exact reply even if the user left.
            if let Some(pending) = pending {
                return saved_native_answer(&proof, &pending, revision, page).map(Some);
            }
            // Only the notice was typed. Cache its draft boundary on the
            // original page without giving the full answer a display receipt.
            original.content_revision = Some(revision);
            return arm_notice(
                scope,
                token,
                (
                    generated.turn.revision_id,
                    crate::conversation_feedback::SAVED_ANSWER_UNDISPLAYABLE,
                ),
                original,
                page,
            );
        }
        let Some(pending) = pending else {
            return Ok(None);
        };
        let saved = submitted_observation(target.opened, revision)?;
        let (root_revision, _) = pending.complete_with_root(saved.clone())?;
        StockTypedBaseline::saved_selected_reply(
            saved,
            scope.binding.binding_revision(),
            root_revision,
            page,
        )
        .map(Some)
    }

    pub(super) fn finish_writer(
        mut self,
        scope: &SharedStockReader,
        workflow: &mut Workflow,
        input: &mut RequestInput,
        token: &SelectionToken,
        (draft, about): (WriterOutput<'_>, Option<&str>),
        identity: &RuntimeIdentity,
    ) -> Result<Option<StockTypedBaseline>> {
        let editor = crate::workflow::resident_source::editor::matches_preview(identity)
            .then_some((&scope.previous, self.target.opened, self.prefix.as_str()));
        let (tail, edit, display) = writer_tail(draft, about, editor, |text| {
            self.output.check_text(text).is_ok()
        })?;
        let (saved, page) = if let Some(edit) = edit {
            let proof = self.confirm_tail(scope, input, identity)?;
            let _pin =
                self.output
                    .insert_shared(workflow, self.target, input, &proof, edit, || {
                        pin_writer_output(scope, token, draft)
                    })?;
            self.wait_for_tail(scope, workflow, input, &tail, identity)?
        } else {
            let _pin = pin_writer_output(scope, token, draft)?;
            let proof = self.confirm_tail(scope, input, identity)?;
            self.write_confirmed_tail(scope, workflow, input, &tail, identity, &proof)?
        };
        Ok(Some(StockTypedBaseline::remember_shared_writer_result(
            &scope.reader,
            saved,
            &scope.binding,
            draft.parts().1.revision_id,
            page,
            display,
        )?))
    }

    pub(super) fn finish_failure(
        self,
        scope: &SharedStockReader,
        workflow: &mut Workflow,
        input: &mut RequestInput,
        (reply, revision): (FailureReply, Uuid),
        identity: &RuntimeIdentity,
        waiting: Option<StockTypedBaseline>,
    ) -> Result<EditorReply> {
        let target = self.target;
        let mut interrupted = None;
        let message = reply.message;
        let result = save_notice(scope, &reply.selection, (revision, message), |tail| {
            let proof = match self.confirm_tail(scope, input, identity) {
                Ok(proof) => proof,
                Err(error) => {
                    // Only this pre-write interruption is eligible. A failed send
                    // or an uncertain editor save can never offer a second edit.
                    interrupted = Some(self.revision);
                    return Err(error);
                }
            };
            self.write_confirmed_tail(scope, workflow, input, tail, identity, &proof)
        });
        let Some(scene) = interrupted else {
            return Ok(reply::displayed(result));
        };
        workflow.check_request_progress()?;
        let interrupted = input.poll()? == crate::device::request_input::InputProgress::Canceled;
        let opened = target.opened;
        let left = match target.notebook.submitted_scene(
            opened.document(),
            opened.page(),
            &opened.session,
            &opened.visit,
        ) {
            Ok(Some((current, bytes))) if current == *opened => {
                if let Some(armed) = waiting {
                    // submitted_scene checked the original editor and visit on
                    // both sides of this read. Only the scene may have changed.
                    let mut live = scope.submitted.visit().clone();
                    live.content_revision = Some(digest(&bytes));
                    return scope.keep_failed_draft(
                        armed,
                        (&reply, revision),
                        &live,
                        &bytes,
                        interrupted,
                    );
                }
                false
            }
            Ok(current) => current.is_none(),
            Err(err) => err
                .downcast_ref::<crate::device::native_page::NoOpenDocument>()
                .is_some_and(|closed| closed.session == opened.session),
        };
        if !left {
            return Ok(reply::displayed(result));
        }
        if let Some(notice) = scope.failed_return(scene, reply, revision)? {
            workflow.defer_shared_answer(notice);
        }
        Ok(reply::displayed(Ok(None)))
    }

    pub(super) fn finish_notice(
        self,
        scope: &SharedStockReader,
        workflow: &mut Workflow,
        input: &mut RequestInput,
        token: &SelectionToken,
        (revision, message): (Uuid, &str),
        identity: &RuntimeIdentity,
    ) -> Result<Option<StockTypedBaseline>> {
        save_notice(scope, token, (revision, message), |tail| {
            let proof = self.confirm_tail(scope, input, identity)?;
            self.write_confirmed_tail(scope, workflow, input, tail, identity, &proof)
        })
    }

    fn confirm_tail(
        &self,
        scope: &SharedStockReader,
        input: &mut RequestInput,
        identity: &RuntimeIdentity,
    ) -> Result<SelectedFirstOutputTarget> {
        let target = self.target;
        confirm_stock(target.notebook, target.opened, input)?;
        let current = native_observation(identity, target, &self.revision)?;
        prewrite(scope, target.opened, &self.revision, Some(&current))
    }

    fn write_confirmed_tail(
        mut self,
        scope: &SharedStockReader,
        workflow: &mut Workflow,
        input: &mut RequestInput,
        tail: &str,
        identity: &RuntimeIdentity,
        proof: &SelectedFirstOutputTarget,
    ) -> Result<(SourceObservation, native_text::NativeText)> {
        let target = self.target;
        if matches!(self.output.cursor, StockCursor::EditorOnly) {
            let edit = self.feedback_edit(scope, tail)?;
            // The caller holds the selected feedback or Writer publication pin.
            self.output
                .insert_shared(workflow, target, input, proof, edit, || Ok(()))?;
        } else {
            self.output
                .write(workflow, target, input, tail, Some(&self.revision))?;
        }
        self.wait_for_tail(scope, workflow, input, tail, identity)
    }

    fn feedback_edit(&self, scope: &SharedStockReader, tail: &str) -> Result<TextInsertion> {
        editor_insertion(
            &scope.previous,
            self.target.opened,
            &self.prefix,
            tail.to_owned(),
        )?
        .context("Shared feedback does not fit the verified editor boundary")
    }

    fn wait_for_tail(
        mut self,
        scope: &SharedStockReader,
        workflow: &mut Workflow,
        input: &mut RequestInput,
        tail: &str,
        identity: &RuntimeIdentity,
    ) -> Result<(SourceObservation, native_text::NativeText)> {
        let target = self.target;
        let expected = format!("{}{tail}", self.prefix);
        workflow.listen_for_typed_save(target.opened, &scope.previous, &expected);
        let end = scope
            .policy
            .deadline()
            .min(Instant::now() + self.save_budget);
        let (revision, page) = self.output.wait_for_submitted_text(
            target,
            Some(&scope.previous),
            &expected,
            end,
            &mut || {
                workflow.check_request_progress()?;
                input.poll()?;
                target.notebook.check_session(&target.opened.session)
            },
        )?;
        ensure!(
            target.notebook.select_in(&target.opened.session)? == *target.opened,
            "Shared editor destination changed during response save"
        );
        let saved = native_observation(identity, target, &revision)?;
        input.poll()?;
        Ok((saved, page))
    }
}

impl SharedStockReader {
    pub(super) fn failed_return(
        &self,
        scene: String,
        reply: FailureReply,
        revision: Uuid,
    ) -> Result<Option<revisit::SharedReturn>> {
        let mut saved = self.submitted.visit().clone();
        saved.content_revision = Some(scene);
        let binding = bound_page(
            &self.reader,
            &reply.selection,
            self.user().conversation,
            &saved,
        )?;
        ensure!(
            binding.binding_revision() == self.binding.binding_revision(),
            "Shared Reader binding changed after request failure"
        );
        Ok(revisit::SharedReturn::failure_notice(
            &self.policy,
            binding,
            saved,
            reply,
            Some(revision),
        ))
    }
}

pub(super) fn save_notice(
    scope: &SharedStockReader,
    token: &SelectionToken,
    (revision, message): (Uuid, &str),
    write: impl FnOnce(&str) -> Result<(SourceObservation, native_text::NativeText)>,
) -> Result<Option<StockTypedBaseline>> {
    let pin = pin_stock_feedback(&scope.policy, &scope.reader, token)?;
    let tail = format_answer_after_question(message);
    let (saved, page) = write(&tail)?;
    drop(pin);
    arm_notice(scope, token, (revision, message), saved, page)
}

pub(super) fn saved_native_answer(
    proof: &SelectedFirstOutputTarget,
    pending: &crate::conversation::selected_reader_output::Pending,
    revision: String,
    page: native_text::NativeText,
) -> Result<StockTypedBaseline> {
    let mut saved = proof.source().clone();
    saved.content_revision = Some(revision);
    saved.evidence_procedure = crate::conversation::INSTALLED_REUSED_READBACK.into();
    let (root, token) = pending.complete_editor_answer(&saved, Some(&page))?;
    let mut armed =
        StockTypedBaseline::saved_selected_reply(saved, pending.binding_revision(), root, page)?;
    armed.shared_history = token;
    Ok(armed)
}

fn arm_notice(
    scope: &SharedStockReader,
    token: &SelectionToken,
    (revision, message): (Uuid, &str),
    saved: SourceObservation,
    page: native_text::NativeText,
) -> Result<Option<StockTypedBaseline>> {
    let current = bound_page(&scope.reader, token, scope.user().conversation, &saved)?;
    ensure!(
        current.binding_revision() == scope.binding.binding_revision(),
        "Conversation binding changed during notice"
    );
    let cache = revision == scope.user_revision()
        || message == crate::conversation_feedback::SAVED_ANSWER_UNDISPLAYABLE
        || message == crate::conversation_feedback::HISTORY_LIMIT
        || [AttemptReason::ProviderFailure, AttemptReason::RequestFailed]
            .iter()
            .any(|reason| {
                message == crate::conversation_feedback::describe_reason(reason, false).2
            });
    Ok(Some(arm_unconfirmed(
        scope, &current, saved, page, revision, cache,
    )?))
}

// Preserve only the verified transcript as input. This carries a turn
// reference without granting a display receipt or a Writer Save.
pub(super) fn arm_unconfirmed(
    scope: &SharedStockReader,
    current: &SelectedBindingCandidate,
    mut saved: SourceObservation,
    page: native_text::NativeText,
    revision: Uuid,
    cache: bool,
) -> Result<StockTypedBaseline> {
    if saved.session != current.receipt().source.session {
        saved.evidence_procedure =
            crate::conversation::selected_reviewed_save::REOPENED_READER_DRAFT.into();
    }
    let armed = StockTypedBaseline::saved_selected_notice(
        saved,
        current.binding_revision(),
        current.root_revision(),
        page,
        revision,
    )?;
    if cache {
        scope.reader.remember_shared_input(
            armed.observation(),
            current.binding_revision(),
            current.root_revision(),
            &armed.page,
            armed.writer_display,
        );
    }
    Ok(armed)
}

pub(super) fn pin_writer_output<'a>(
    scope: &'a SharedStockReader,
    token: &SelectionToken,
    draft: WriterOutput<'_>,
) -> Result<SelectedEffectPin<'a>> {
    let user = scope.user();
    let (written, root, turn) = draft.parts();
    let binding = scope.binding.receipt();
    let binding_id = Ledger::binding_id(binding.observed_document, binding.observed_page);
    let finish = match draft {
        WriterOutput::Inline(draft) => {
            let operation = crate::writer::stage(user.exchange, "finish");
            ensure!(
                draft.receipt.acknowledgment.operation == operation,
                "Shared Writer output receipt changed"
            );
            operation
        }
        WriterOutput::Notebook(draft) => {
            ensure!(
                &draft.token == token,
                "Shared notebook output token changed"
            );
            NotebookPlan::finalization(NotebookPlan::identity(user.exchange))
        }
    };
    let operation = crate::writer::stage(turn.revision_id, "selected-typed-writer-output");
    ensure!(
        scope.policy.config().admits_writer(false)
            && written.id == crate::writer::stage(user.exchange, "draft")
            && written.conversation == user.conversation
            && written.exchange == user.exchange
            && written.mode == Mode::Writer
            && written.role == Role::Assistant
            && written.outcome == Outcome::Generated,
        "Shared Writer draft differs from the submitted question"
    );
    let mut reads = scope.policy.reads(ReaderPhase::Result)?;
    let [catalog, preference] = scope.policy.gates();
    SelectedAdmission::with_gates(&[scope.reader.as_ref(), catalog, preference], |store| {
        let snapshot =
            scope
                .policy
                .verify_snapshot_locked(store, &scope.reader, token, &mut reads)?;
        let projection = SelectedDomainProjection::from_snapshot(&snapshot)?;
        ensure!(
            snapshot.transaction.operation == finish
                && projection.current_reference(Namespace::Conversation, user.conversation)?
                    == *root
                && projection.current_reference(Namespace::Conversation, written.id)? == *turn
                && matches!(projection.exact_reference(turn)?, Record::Turn(current) if current == written)
                && projection
                    .current_reference(Namespace::Conversation, binding_id)?
                    .revision_id
                    == scope.binding.binding_revision(),
            "Shared Writer publication or binding changed before output"
        );
        scope.policy.require_result_time()?;
        scope.reader.writer_store().pin_selected_effect(
            token,
            operation,
            &[catalog.scope(), preference.scope()],
            &mut reads,
        )
    })
}

fn prewrite(
    scope: &SharedStockReader,
    opened: &Selection,
    revision: &str,
    native: Option<&SourceObservation>,
) -> Result<SelectedFirstOutputTarget> {
    match native {
        Some(observation) => SelectedFirstOutputTarget::for_editor_submit(
            &scope.binding,
            opened,
            revision,
            observation,
            &scope.submitted,
        ),
        None => SelectedFirstOutputTarget::for_reused_stock(&scope.binding, opened, revision),
    }
}

pub(super) fn native_observation(
    identity: &RuntimeIdentity,
    target: &StockOutputTarget<'_>,
    revision: &str,
) -> Result<SourceObservation> {
    let (observation, _) =
        crate::workflow::resident_output::development::saved_reader::draft_scene(
            identity,
            &target.opened.facts,
        )?;
    ensure!(
        observation.session == crate::workflow::resident_output::runtime_session(identity)
            && observation.visit == target.opened.visit
            && observation.content_revision.as_deref() == Some(revision),
        "Shared Reader native readback changed",
    );
    Ok(observation)
}

pub(super) fn claim_question<'a>(
    scope: &'a SharedStockReader,
    proof: &SelectedFirstOutputTarget,
) -> Result<(SelectedEffectPin<'a>, SelectionToken)> {
    let operation = reader_scene_operation(&scope.binding, scope.submitted.user_ref(), proof);
    let token = scope.submitted.token();
    pin_output(
        &scope.reader,
        &scope.policy,
        token,
        operation,
        |store, reads| {
            scope.reader.claim_first_reader_scene(
                store,
                &scope.binding,
                token,
                (scope.submitted.root(), scope.submitted.user_ref()),
                proof,
                reads,
            )
        },
    )
}

pub(super) fn writer_tail(
    draft: WriterOutput<'_>,
    about: Option<&str>,
    editor: Option<(&native_text::NativeText, &Selection, &str)>,
    can_type: impl FnOnce(&str) -> bool,
) -> Result<(String, Option<TextInsertion>, WriterDisplay)> {
    let (written, _, turn) = draft.parts();
    let markdown = written.text.as_deref().context("Missing Writer draft")?;
    let full = format_answer_after_question(&writer_draft_text(markdown, about)?);
    let insertion = |text: &str| match editor {
        Some((previous, opened, prefix)) => {
            editor_insertion(previous, opened, prefix, text.to_owned())
        }
        None => Ok(None),
    };
    let edit = insertion(&full)?;
    let revision = turn.revision_id;
    if edit.is_some() || can_type(&full) {
        return Ok((full, edit, WriterDisplay::Draft(revision)));
    }
    // Only the short notice will be visible. Keep Return available without
    // granting a reviewed Save for the full Markdown in the conversation.
    let notice = format_answer_after_question(crate::conversation_feedback::SAVED_DRAFT_NOTICE);
    let edit = insertion(&notice)?;
    Ok((notice, edit, WriterDisplay::saved_writer_notice(revision)))
}

fn editor_insertion(
    cleared: &native_text::NativeText,
    opened: &Selection,
    prefix: &str,
    text: String,
) -> Result<Option<TextInsertion>> {
    let previous = cleared.text();
    let (header, history) = previous
        .split_once("\n\n")
        .context("Missing cleared Shared heading")?;
    Ok(typed_insertion(
        opened.facts.page(),
        header,
        history,
        prefix,
        text,
    ))
}

pub(super) fn editor_question(
    cleared: &native_text::NativeText,
    opened: &Selection,
    question: &str,
) -> Result<Option<(TextInsertion, StockCursor)>> {
    // A later Writer draft, notice or keyboard answer must select the end
    // of this question even if the editor left the caret in older history.
    Ok(
        editor_insertion(cleared, opened, "", question.to_owned())?.map(|edit| {
            let cursor = keyboard_after_question(&edit);
            (edit, cursor)
        }),
    )
}

pub(super) fn editor_answer(
    scope: &SharedStockReader,
    opened: &Selection,
    prefix: &str,
    generated: &SelectedReaderAcknowledgment,
) -> Result<Option<TextInsertion>> {
    let answer = generated
        .written
        .text
        .as_deref()
        .context("Typed answer absent")?;
    editor_insertion(
        &scope.previous,
        opened,
        prefix,
        format_answer_after_question(answer),
    )
}

pub(super) fn claim_answer<'a>(
    scope: &'a SharedStockReader,
    proof: &SelectedFirstOutputTarget,
    token: &SelectionToken,
    generated: &SelectedReaderAcknowledgment,
    supports: impl FnOnce(&str) -> bool,
) -> Result<(
    SelectedEffectPin<'a>,
    Option<crate::conversation::selected_reader_output::Pending>,
    String,
)> {
    ensure!(
        generated.user == *scope.user(),
        "Shared Reader answer belongs to another submission"
    );
    let answer = generated
        .written
        .text
        .as_deref()
        .context("Typed answer absent")?;
    let (tail, notice) = stock_answer_tail(answer, supports);
    if notice {
        let pin = pin_stock_feedback(&scope.policy, &scope.reader, token)?;
        return Ok((pin, None, tail));
    }
    let (pin, pending) = claim_generation(scope, proof, token, generated)?;
    Ok((pin, Some(pending), tail))
}

pub(super) fn claim_generation<'a>(
    scope: &'a SharedStockReader,
    proof: &SelectedFirstOutputTarget,
    token: &SelectionToken,
    generated: &SelectedReaderAcknowledgment,
) -> Result<(
    SelectedEffectPin<'a>,
    crate::conversation::selected_reader_output::Pending,
)> {
    ensure!(
        generated.user == *scope.user(),
        "Shared Reader answer belongs to another submission"
    );
    let operation = Uuid::new_v4();
    pin_output(
        &scope.reader,
        &scope.policy,
        token,
        operation,
        |store, reads| {
            scope.reader.start_installed_reader_output(
                store,
                token,
                generated,
                &scope.binding,
                operation,
                proof,
                reads,
            )
        },
    )
}
