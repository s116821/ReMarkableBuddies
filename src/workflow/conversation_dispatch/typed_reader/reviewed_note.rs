//! A fresh composer command can export the current Writer draft without regenerating it.
use super::*;
use crate::{
    conversation::WriterSelection,
    workflow::{
        conversation_dispatch::CHOOSE_DRAFT,
        orchestrator::current_page_writer::export_reviewed_draft,
    },
};

pub(super) fn save(
    dispatch: &Dispatch<'_>,
    ledger: &Ledger,
    scope: &RequestScope,
    submission: &SubmittedUser,
    binding: (Uuid, Uuid),
    shown: Option<PageState>,
    page: &mut impl SubmittedReaderPage,
) -> Result<TypedReplyDelivery> {
    submission.check_current(ledger)?;
    let user = submission.turn();
    let check_heads = || {
        ledger.store().with_current_heads(
            submission.generation(),
            Namespace::Conversation,
            [binding, (user.id, submission.turn_revision())],
            || (),
        )
    };
    let Some(reviewed) = shown.as_ref().or_else(|| {
        page.cleared_page()
            .filter(|cleared| cleared.matches_source(&scope.source))
    }) else {
        return Ok(TypedReplyDelivery::AwaitingPage);
    };
    let status = if !dispatch.admits(Mode::Writer, false) {
        crate::conversation_feedback::disabled_buddy_reply(&Mode::Writer)
    } else if let Some(selected) = select(ledger, submission, reviewed)? {
        let (_, status) =
            export_reviewed_draft(dispatch, ledger, selected, user.exchange, |_| check_heads())?;
        status
    } else {
        CHOOSE_DRAFT
    };

    let Some(before) = shown else {
        return Ok(TypedReplyDelivery::AwaitingPage);
    };
    if scope.submitted_page_changed(submission, page.observe_source())? {
        return Ok(TypedReplyDelivery::AwaitingPage);
    }
    let root = ledger.expected(Namespace::Conversation, user.conversation)?;
    ensure!(root.0.len() == 1, "Export result conversation changed");
    let revision = *root
        .0
        .first()
        .context("Export result conversation absent")?;
    let mut expected = before.content.clone();
    expected.status = status.into();
    let edit = Edit {
        operation: writer::stage(user.exchange, "composer-export-status"),
        action: EditAction::PresentFeedback,
        before,
        expected,
    };
    let result = apply_edit(
        ledger,
        submission.generation(),
        [
            (user.conversation, revision),
            binding,
            (user.id, submission.turn_revision()),
        ],
        page,
        &edit,
    )?;
    Ok(if result.is_ok() {
        TypedReplyDelivery::Confirmed
    } else {
        TypedReplyDelivery::AwaitingPage
    })
}

fn select(
    ledger: &Ledger,
    submission: &SubmittedUser,
    shown: &PageState,
) -> Result<Option<WriterSelection>> {
    let user = submission.turn();
    let records = ledger.inspect(user.conversation, false)?;
    let Some(draft) = writer::latest_draft(&records, Some(user.sequence)) else {
        return Ok(None);
    };
    let selected =
        ledger.select_writer_for_flow(user.conversation, draft.id, submission.heads().0)?;
    let (_, _, about) = selected.presentation()?;
    let markdown = draft
        .text
        .as_deref()
        .context("Saved Writer draft has no text")?;
    let rendered = crate::conversation_layout::writer_draft_text(markdown, about.as_deref())?;
    let plain = crate::conversation_layout::writer_draft_text(markdown, None)?;
    let matches = if let Some(turn) = shown
        .content
        .exchanges
        .iter()
        .flat_map(|exchange| &exchange.turns)
        .find(|turn| turn.id == draft.id)
    {
        turn.revision == selected.draft_revision()
            && [&rendered[..], &plain[..], markdown].contains(&turn.text.as_str())
    } else {
        let request = records.iter().find_map(|record| match record {
            Record::Turn(turn)
                if turn.role == Role::User
                    && turn.exchange == draft.exchange
                    && turn.outcome == Outcome::Interpreted =>
            {
                turn.text.as_deref()
            }
            _ => None,
        });
        request.is_some_and(|request| {
            crate::conversation_layout::stock_draft_matches(
                &shown.content.unrelated,
                request,
                &rendered,
                &plain,
            )
        })
    };
    Ok(matches.then_some(selected))
}
