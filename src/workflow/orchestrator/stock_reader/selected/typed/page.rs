//! Guarded keyboard output on the original typed submission's cleared page.
use super::*;
use crate::{
    conversation::{selected_reader_output::reader_scene_operation, SelectedReaderAcknowledgment},
    storage::selection::{SelectedEffectPin, SelectedReadBudget},
    workflow::resident_source::SelectedFirstOutputTarget,
};

pub(super) struct Question<'a> {
    target: &'a StockOutputTarget<'a>,
    output: StockWrite,
    prefix: String,
    revision: String,
    save_budget: Duration,
}

impl<'a> Question<'a> {
    pub(super) fn show(
        scope: &SharedStockReader,
        workflow: &mut Workflow,
        target: &'a StockOutputTarget<'a>,
        input: &mut RequestInput,
    ) -> Result<(Self, SelectionToken)> {
        confirm_stock(target.notebook, target.opened, input)?;
        let origin = scope.submitted.visit();
        ensure!(
            target.opened.document() == origin.document
                && target.opened.page() == origin.page
                && target.opened.session == origin.session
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
        let (mut output, prefix, baseline) = StockWrite::prepare_result(
            target,
            workflow,
            input,
            Some(&scope.previous),
            None,
            ResidentOutputText::ReaderQuestion {
                question,
                about: None,
            },
            deadline,
        )?;
        let proof = SelectedFirstOutputTarget::for_reused_stock(
            &scope.binding,
            target.opened,
            baseline
                .as_deref()
                .context("Cleared scene revision absent")?,
        )?;
        let (pin, token) = claim_question(scope, &proof)?;
        confirm_stock(target.notebook, target.opened, input)?;
        let written = output.write(workflow, target, input, &prefix, baseline.as_deref());
        drop(pin);
        written?;
        let mut save_budget = SAVE_BUDGET;
        let revision = wait_for_question(
            workflow,
            target,
            input,
            &mut output,
            Some(&scope.previous),
            &prefix,
            (deadline, &mut save_budget),
        )?;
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
    ) -> Result<()> {
        let target = self.target;
        confirm_stock(target.notebook, target.opened, input)?;
        ensure!(
            generated.user == *scope.user(),
            "Shared Reader answer belongs to another submission"
        );
        let answer = generated
            .written
            .text
            .as_deref()
            .context("Typed answer absent")?;
        let tail = format_answer_after_question(answer);
        self.output.check_text(&tail)?;
        let proof = SelectedFirstOutputTarget::for_reused_stock(
            &scope.binding,
            target.opened,
            &self.revision,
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
        let (pin, pending) = claim_answer(scope, &proof, token, generated)?;
        confirm_stock(target.notebook, target.opened, input)?;
        self.output
            .write(workflow, target, input, &tail, Some(&self.revision))?;
        let expected = format!("{}{tail}", self.prefix);
        let end = scope
            .policy
            .deadline()
            .min(Instant::now() + self.save_budget);
        let (saved, _) = self.output.wait_for_submitted_answer(
            target,
            Some(&scope.previous),
            &expected,
            end,
            &mut || {
                workflow.check_request_progress()?;
                target.notebook.check_session(&target.opened.session)
            },
        )?;
        drop(pin);
        pending.complete(saved)
    }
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
) -> Result<(
    SelectedEffectPin<'a>,
    crate::conversation::selected_reader_output::Pending,
)> {
    let operation = Uuid::new_v4();
    pin_output(scope, token, operation, |store, reads| {
        scope.reader.start_installed_reader_output(
            store,
            token,
            generated,
            &scope.binding,
            operation,
            proof,
            reads,
        )
    })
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
