use super::{same_page_visit, Dispatch, RequestScope};
use crate::{
    conversation::{
        AttemptReason, ExpectedHeads, HistoricalPageAssociationInspection, Ledger, Mode, Outcome,
        Record, SourceObservation, SubmittedUser, Turn,
    },
    storage::{Namespace, Uuid},
    workflow::exchange_history::{
        verify_edit_result, Edit, EditAction, PresentedExchange, PresentedTurn,
        SubmittedReaderPage, VerifiedEdit,
    },
    writer, LLMEngine,
};
use anyhow::{bail, ensure, Context, Result};

impl Dispatch<'_> {
    /// Deliver one freshly saved composer turn on its bound, currently displayed page.
    /// The caller owns the actual Submit event and clearing the input field.
    pub fn answer_typed_followup(
        &mut self,
        ledger: &Ledger,
        engine: &mut dyn LLMEngine,
        submitted: SubmittedUser,
        source: SourceObservation,
        page: &mut impl SubmittedReaderPage,
    ) -> Result<()> {
        self.require_ledger(ledger)?;
        ensure!(self.admits(Mode::Reader, false), "Reader disabled");
        let user = submitted.turn();
        SubmittedUser::require_reader(user)?;
        ensure!(
            user.id == writer::stage(user.exchange, "composer-user"),
            "composer submission required"
        );
        submitted.check_current(ledger)?;
        let mut scope = RequestScope {
            conversation: user.conversation,
            operation: user.exchange,
            root: submitted.prior_root().clone(),
            source,
        };
        scope.check_source(&mut || page.observe_source())?;
        let before = page.observe()?;
        ensure!(
            before.matches_source(&scope.source),
            "composer page changed"
        );
        let HistoricalPageAssociationInspection::HistoricalCandidate(binding) = ledger
            .inspect_page_association(
                user.conversation,
                before.owner.document,
                before.owner.page,
            )?
        else {
            bail!("composer page does not belong to this conversation")
        };
        let (saved_root, saved_user) = submitted.heads();
        ensure!(
            saved_root.0.contains(&binding.root_revision()),
            "submitted conversation changed"
        );
        let binding_head = (
            Ledger::binding_id(before.owner.document, before.owner.page),
            binding.binding_revision(),
        );
        let user_head = (user.id, submitted.turn_revision());
        let generation = submitted.generation();
        let operation = user.exchange;
        let text = user.text.as_deref().context("submitted question missing")?;
        let question = PresentedTurn {
            id: user.id,
            revision: user_head.1,
            text: text.to_owned(),
            about: None,
        };
        let shown = if let Some(index) = before
            .content
            .exchanges
            .iter()
            .position(|exchange| exchange.id == operation)
        {
            ensure!(
                index == 0
                    && before.content.exchanges[0].turns.as_slice() == [question]
                    && !before.content.exchanges[1..]
                        .iter()
                        .any(|exchange| exchange.id == operation),
                "submitted exchange already differs on the page"
            );
            before
        } else {
            let mut expected = before.content.clone();
            expected.exchanges.insert(
                0,
                PresentedExchange {
                    id: operation,
                    turns: vec![question],
                },
            );
            let edit = Edit {
                operation: writer::stage(operation, "composer-present-user"),
                action: EditAction::PresentUser,
                before,
                expected,
            };
            let displayed = apply_edit(
                ledger,
                generation,
                [
                    (user.conversation, binding.root_revision()),
                    binding_head,
                    user_head,
                ],
                page,
                &edit,
            )?;
            let (shown, _) = displayed
                .map_err(|failure| failure.record(ledger, &saved_root, &saved_user, user))?;
            *shown
        };
        let current = page
            .observe_source()
            .and_then(|current| {
                ensure!(
                    same_page_visit(&scope.source, &current) && shown.matches_source(&current),
                    "submitted question left its page"
                );
                Ok(current)
            })
            .map_err(|error| {
                PageFailure::Unconfirmed(error).record(ledger, &saved_root, &saved_user, user)
            })?;
        scope.source = current;

        let pending =
            self.reader_submitted(ledger, engine, submitted, None, &scope, &mut || {
                page.observe_source()
            })?;
        let draft = pending.generated_turn(ledger)?;
        let draft_revision = *pending
            .revision
            .0
            .first()
            .context("answer revision missing")?;
        let root = *pending
            .root
            .0
            .first()
            .context("conversation revision missing")?;
        let reply = PresentedTurn {
            id: draft.id,
            revision: draft_revision,
            text: draft
                .text
                .as_deref()
                .context("generated answer missing")?
                .to_owned(),
            about: None,
        };
        let mut expected = shown.content.clone();
        expected.exchanges[0].turns.push(reply);
        let edit = Edit {
            operation,
            action: EditAction::PresentAnswer,
            before: shown,
            expected,
        };
        let displayed = apply_edit(
            ledger,
            generation,
            [
                (scope.conversation, root),
                binding_head,
                user_head,
                (draft.id, draft_revision),
            ],
            page,
            &edit,
        )?;
        let (saved, evidence) = displayed
            .map_err(|failure| failure.record(ledger, &pending.root, &pending.revision, &draft))?;
        scope.root = pending.root.clone();
        let confirmed = || -> Result<()> {
            let evidence = evidence.context("typed reply readback missing")?;
            ensure!(
                saved.matches_source(&evidence.observation) && !evidence.procedure.is_empty(),
                "typed reply readback differs from the saved page"
            );
            self.record_output(ledger, &scope, &pending, *evidence, &mut || {
                page.observe_source()
            })
        };
        confirmed().map_err(|error| {
            PageFailure::Unconfirmed(error).record(ledger, &pending.root, &pending.revision, &draft)
        })?;

        // Completing the turn changes its ledger revision, without changing visible text.
        let mut bind_revision = || -> Result<bool> {
            let Some(head) = ledger.store().value(Namespace::Conversation, draft.id)? else {
                return Ok(false);
            };
            if !head.parents.contains(&draft_revision)
                || !matches!(Ledger::decode(&head)?, Record::Turn(turn) if turn.outcome == Outcome::Completed
                && turn.completion.as_ref().is_some_and(|receipt| receipt.native_operation == operation && saved.matches_source(&receipt.observation)))
            {
                return Ok(false);
            }
            ledger.store().with_current_heads(
                generation,
                Namespace::Conversation,
                [binding_head, (draft.id, head.revision_id)],
                || page.bind_completed_answer(operation, &saved, draft_revision, head.revision_id),
            )
        };
        if !bind_revision().unwrap_or(false) {
            log::warn!("Typed reply completed without current presentation revision metadata");
        }
        Ok(())
    }
}

enum PageFailure {
    Refused,
    Unconfirmed(anyhow::Error),
}

impl PageFailure {
    fn record(
        self,
        ledger: &Ledger,
        root: &ExpectedHeads,
        head: &ExpectedHeads,
        saved: &Turn,
    ) -> anyhow::Error {
        let (outcome, reason, error) = match self {
            Self::Refused => (
                Outcome::Failed,
                AttemptReason::NativeOutputUnavailable,
                anyhow::anyhow!("typed exchange page edit was refused"),
            ),
            Self::Unconfirmed(error) => (
                Outcome::ReconcileRequired,
                AttemptReason::DeviceUncertain,
                error,
            ),
        };
        let mut turn = saved.clone();
        turn.outcome = outcome;
        match ledger.record_attempt_outcome(
            writer::stage(turn.id, "composer-page-outcome"),
            root.clone(),
            head.clone(),
            turn,
            reason,
        ) {
            Ok(_) => error,
            Err(save_error) => error.context(format!(
                "page outcome could not be recorded against the original turn: {save_error:#}"
            )),
        }
    }
}

fn apply_edit<const N: usize>(
    ledger: &Ledger,
    generation: Uuid,
    heads: [(Uuid, Uuid); N],
    page: &mut impl SubmittedReaderPage,
    edit: &Edit,
) -> Result<Result<VerifiedEdit, PageFailure>> {
    let effect =
        ledger
            .store()
            .with_current_heads(generation, Namespace::Conversation, heads, || {
                page.apply(edit)
            })?;
    Ok(match verify_edit_result(page, edit, effect) {
        Ok(Some(saved)) => Ok(saved),
        Ok(None) => Err(PageFailure::Refused),
        Err(_) => Err(PageFailure::Unconfirmed(anyhow::anyhow!(
            "typed exchange page edit could not be confirmed"
        ))),
    })
}
