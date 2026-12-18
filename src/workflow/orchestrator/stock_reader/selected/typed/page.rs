//! Guarded keyboard output on the original typed submission's cleared page.
use super::*;
use crate::{
    conversation::{selected_reader_output::reader_scene_operation, SelectedReaderAcknowledgment},
    storage::selection::{SelectedEffectPin, SelectedReadBudget},
    workflow::resident_source::SelectedFirstOutputTarget,
};
use remarkable_open_sdk::native_adapter::RuntimeIdentity;

pub(super) struct Question<'a> {
    target: &'a StockOutputTarget<'a>,
    output: StockWrite,
    prefix: String,
    revision: String,
    save_budget: Duration,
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
            crate::workflow::resident_output::ReplyKeyboard,
        )>,
    ) -> Result<(Self, SelectionToken)> {
        confirm_stock(target.notebook, target.opened, input)?;
        let origin = scope.submitted.visit();
        let session = native
            .as_ref()
            .map_or(target.opened.session.as_str(), |(observation, _)| {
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
        let (mut output, prefix, baseline) = if let Some((_, keyboard)) = &native {
            ensure!(
                Instant::now() < deadline,
                "Shared Reader question expired before publication"
            );
            let mut output = StockWrite::watch_keyboard(
                target.notebook.scene_path(target.opened)?,
                keyboard.clone(),
            )?;
            output.cursor = StockCursor::AfterHeading(history_heading_steps(&scope.previous)?);
            let prefix =
                unified_stock_reader_text(false, content, |text| output.check_text(text).is_ok());
            output.check_text(&prefix)?;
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
            &scope.binding,
            target.opened,
            baseline
                .as_deref()
                .context("Cleared scene revision absent")?,
            native.as_ref().map(|(observation, _)| *observation),
        )?;
        let (pin, token) = claim_question(scope, &proof)?;
        confirm_stock(target.notebook, target.opened, input)?;
        let written = output.write(workflow, target, input, &prefix, baseline.as_deref());
        drop(pin);
        written?;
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
        if let Some((cleared, _)) = native {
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
                !workflow.poll_next_submit(Some(armed))?,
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
        native: Option<&RuntimeIdentity>,
    ) -> Result<Option<(SourceObservation, native_text::NativeText, Uuid)>> {
        let target = self.target;
        confirm_stock(target.notebook, target.opened, input)?;
        let current = native
            .map(|identity| native_observation(identity, target, &self.revision))
            .transpose()?;
        let proof = prewrite(
            &scope.binding,
            target.opened,
            &self.revision,
            current.as_ref(),
        )?;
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
        let (pin, pending, tail) = claim_answer(scope, &proof, token, generated, |text| {
            self.output.supports_text(text)
        })?;
        confirm_stock(target.notebook, target.opened, input)?;
        self.output
            .write(workflow, target, input, &tail, Some(&self.revision))?;
        let expected = format!("{}{tail}", self.prefix);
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
        let Some(pending) = pending else {
            // Only the notice was saved. The full answer still has no display receipt.
            return Ok(None);
        };
        let saved = if let Some(identity) = native {
            // The last key has already been released. A new edit can share
            // the save, so keep checking the original visit and input health
            // without treating the next draft as a failed write.
            ensure!(
                target.notebook.select_in(&target.opened.session)? == *target.opened,
                "Shared Reader destination changed during save"
            );
            let mut saved = native_observation(identity, target, &revision)?;
            input.poll()?;
            saved.order_revision = proof.source().order_revision.clone();
            saved.evidence_procedure = crate::conversation::INSTALLED_REUSED_READBACK.into();
            saved
        } else {
            submitted_observation(target.opened, revision)?
        };
        let root_revision = pending.complete_with_root(saved.clone())?;
        Ok(Some((saved, page, root_revision)))
    }
}

fn prewrite(
    binding: &SelectedBindingCandidate,
    opened: &Selection,
    revision: &str,
    native: Option<&SourceObservation>,
) -> Result<SelectedFirstOutputTarget> {
    match native {
        Some(observation) => {
            SelectedFirstOutputTarget::for_reused_native(binding, opened, revision, observation)
        }
        None => SelectedFirstOutputTarget::for_reused_stock(binding, opened, revision),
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
    pin_output(scope, token, operation, |store, reads| {
        scope.reader.claim_first_reader_scene(
            store,
            &scope.binding,
            token,
            (scope.submitted.root(), scope.submitted.user_ref()),
            proof,
            reads,
        )
    })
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
    let operation = Uuid::new_v4();
    let (pin, pending) = pin_output(scope, token, operation, |store, reads| {
        scope.reader.start_installed_reader_output(
            store,
            token,
            generated,
            &scope.binding,
            operation,
            proof,
            reads,
        )
    })?;
    Ok((pin, Some(pending), tail))
}

fn pin_output<'a, T>(
    scope: &'a SharedStockReader,
    token: &SelectionToken,
    operation: Uuid,
    claim: impl FnOnce(&Store, &mut SelectedReadBudget) -> Result<T>,
) -> Result<(SelectedEffectPin<'a>, T)> {
    let mut reads = scope.policy.reads(ReaderPhase::Result)?;
    let [catalog, preference] = scope.policy.gates();
    SelectedAdmission::with_gates(&[scope.reader.as_ref(), catalog, preference], |store| {
        scope
            .policy
            .verify_locked(store, &scope.reader, token, &mut reads)?;
        scope.policy.require_result_time()?;
        let pin = scope.reader.writer_store().pin_selected_effect(
            token,
            operation,
            &[catalog.scope(), preference.scope()],
            &mut reads,
        )?;
        Ok((pin, claim(store, &mut reads)?))
    })
}
