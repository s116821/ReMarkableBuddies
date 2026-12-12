//! A fresh composer command can export the current Writer draft without regenerating it.
use super::*;
use crate::{
    conversation::WriterSelection,
    conversation_feedback::SAVED_DRAFT_NOTICE,
    workflow::{
        conversation_dispatch::CHOOSE_DRAFT,
        orchestrator::current_page_writer::export_reviewed_draft,
    },
};

/// A complete command, never a substring of quoted text, an old turn or an edit request.
pub(super) fn is_save_command(text: &str) -> bool {
    let normalized = text
        .trim()
        .trim_end_matches(['.', '!'])
        .to_ascii_lowercase();
    let words: Vec<_> = normalized.split_ascii_whitespace().collect();
    let words = words.strip_prefix(&["please"]).unwrap_or(&words);
    let words = words.strip_suffix(&["please"]).unwrap_or(words);
    matches!(
        words,
        [
            "save" | "export",
            "the" | "this" | "that" | "my",
            "note" | "draft"
        ] | [
            "save" | "export",
            "the" | "this" | "my",
            "current" | "latest",
            "note" | "draft"
        ]
    )
}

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
    let status = if !dispatch.admits(Mode::Writer, false) {
        crate::conversation_feedback::disabled_buddy_reply(&Mode::Writer)
    } else if let Some(selected) = select(ledger, submission, shown.as_ref())? {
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
    shown: Option<&PageState>,
) -> Result<Option<WriterSelection>> {
    let user = submission.turn();
    let records = ledger.inspect(user.conversation, false)?;
    let Some(draft) = writer::latest_draft(&records, Some(user.sequence)) else {
        return Ok(None);
    };
    let selected =
        ledger.select_writer_for_flow(user.conversation, draft.id, submission.heads().0)?;
    if let Some(shown) = shown {
        let (_, _, about) = selected.presentation()?;
        let markdown = draft
            .text
            .as_deref()
            .context("Saved Writer draft has no text")?;
        let rendered = crate::conversation_layout::writer_draft_text(markdown, about.as_deref())?;
        let plain = crate::conversation_layout::writer_draft_text(markdown, None)?;
        if let Some(turn) = shown
            .content
            .exchanges
            .iter()
            .flat_map(|exchange| &exchange.turns)
            .find(|turn| turn.id == draft.id)
        {
            if turn.revision != selected.draft_revision()
                || ![&rendered[..], &plain[..], markdown, SAVED_DRAFT_NOTICE]
                    .contains(&turn.text.as_str())
            {
                return Ok(None);
            }
        } else if let Some(request) = records.iter().find_map(|record| match record {
            Record::Turn(turn)
                if turn.role == Role::User
                    && turn.exchange == draft.exchange
                    && turn.outcome == Outcome::Interpreted =>
            {
                turn.text.as_deref()
            }
            _ => None,
        }) {
            // The stock page preserves older turns as text. Only compare a positively
            // identifiable exchange. Other turns and compact draft notices can follow it.
            let question = format!("Q: {request}\n\nA: ");
            let history = &shown.content.unrelated;
            let answer = history.strip_prefix(&question).or_else(|| {
                history
                    .split_once(&format!("\n{question}"))
                    .map(|(_, answer)| answer)
            });
            if let Some(answer) = answer {
                // Source-page saves place the receipt above the rendered note.
                let answer = answer
                    .strip_prefix("Saved to your configured note destination.\n\n")
                    .unwrap_or(answer);
                let unchanged = [rendered.as_str(), plain.as_str(), SAVED_DRAFT_NOTICE]
                    .iter()
                    .any(|text| {
                        answer
                            .strip_prefix(*text)
                            .is_some_and(|suffix| suffix == "\n" || suffix.starts_with("\nQ: "))
                    });
                if !unchanged {
                    return Ok(None);
                }
            }
        }
    }
    Ok(Some(selected))
}
