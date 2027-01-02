//! Recognize the displayed Writer draft for questions and explicit Save commands.
use super::*;
#[cfg(all(target_os = "linux", feature = "installed-resident-output"))]
use crate::{
    conversation::WriterSelection,
    workflow::{
        conversation_dispatch::CHOOSE_DRAFT,
        orchestrator::current_page_writer::export_reviewed_draft,
    },
};

#[cfg(all(target_os = "linux", feature = "installed-resident-output"))]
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

#[cfg(all(target_os = "linux", feature = "installed-resident-output"))]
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
    let matches = displayed(
        shown,
        &records,
        draft,
        about.as_deref(),
        Purpose::Save(selected.draft_revision()),
    )?;
    Ok(matches.then_some(selected))
}

/// Read from the same conversation snapshot as the other messages. This
/// supplies text only, without selecting any source or preparing an export.
pub(in crate::workflow::conversation_dispatch) fn for_reader(
    ledger: &Ledger,
    records: &[Record],
    user: &Turn,
    shown: &PageState,
) -> Result<Option<Turn>> {
    let Some(draft) = writer::latest_draft(records, Some(user.sequence)) else {
        return Ok(None);
    };
    let about = records.iter().find_map(|record| match record {
        Record::RegionSource(region) if draft.sources == [region.id] => Some(region.about.as_str()),
        _ => None,
    });
    let matches = displayed(shown, records, draft, about, Purpose::Read(ledger))?;
    Ok(matches.then(|| draft.clone()))
}

enum Purpose<'a> {
    Read(&'a Ledger),
    #[cfg(all(target_os = "linux", feature = "installed-resident-output"))]
    Save(Uuid),
}

fn displayed(
    shown: &PageState,
    records: &[Record],
    draft: &Turn,
    about: Option<&str>,
    purpose: Purpose<'_>,
) -> Result<bool> {
    let markdown = draft
        .text
        .as_deref()
        .context("Saved Writer draft has no text")?;
    let plain = crate::conversation_layout::writer_draft_text(markdown, None)?;
    let rendered = about
        .map(|about| crate::conversation_layout::writer_draft_text(markdown, Some(about)))
        .transpose()?;
    let rendered = rendered.as_deref().unwrap_or(&plain);
    if let Some(turn) = shown
        .content
        .exchanges
        .iter()
        .flat_map(|exchange| &exchange.turns)
        .find(|turn| turn.id == draft.id)
    {
        let current = match purpose {
            Purpose::Read(ledger) => {
                let heads = ledger.expected(Namespace::Conversation, draft.id)?;
                heads.0.len() == 1 && heads.0.contains(&turn.revision)
            }
            #[cfg(all(target_os = "linux", feature = "installed-resident-output"))]
            Purpose::Save(revision) => turn.revision == revision,
        };
        return Ok(current && [rendered, plain.as_str(), markdown].contains(&turn.text.as_str()));
    }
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
    Ok(request.is_some_and(|request| {
        crate::conversation_layout::writer_draft::matches_transcript(
            &shown.content.unrelated,
            request,
            rendered,
            &plain,
            matches!(purpose, Purpose::Read(_)),
        )
    }))
}
