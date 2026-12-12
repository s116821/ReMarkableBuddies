use super::{
    format_exchange, history_heading_steps, require_target, stock_page_text,
    HistoricalPageAssociationInspection, Ledger, RequestInput, ResidentOutputText, StockCursor,
    StockOutputTarget, StockWrite, Workflow, PROCEDURE, SAVE_BUDGET,
};
use crate::{conversation::WriterSelection, conversation_layout::writer_draft_text};
use anyhow::{ensure, Context, Result};
use std::time::Instant;

const SAVED_NOTICE: &str = "Full draft saved in Buddy history.\n";

pub(super) fn present(
    ledger: &Ledger,
    workflow: &mut Workflow,
    target: &StockOutputTarget<'_>,
    input: &mut RequestInput,
    selection: &WriterSelection,
    request: &str,
    deadline: Instant,
) -> Result<()> {
    let (draft, document, about) = selection.presentation()?;
    ensure!(
        document == target.opened.document(),
        "Writer draft belongs to another notebook"
    );
    require_target(workflow, target.notebook, target.opened, input)?;
    let previous = target.previous()?;
    let first = previous.is_none();
    let (mut output, notice) = StockWrite::prepare_reader(
        target,
        input,
        first,
        ResidentOutputText::WriterSourceDraft(SAVED_NOTICE),
    )?;
    let text = display_text(
        first,
        request,
        draft.text.as_deref().context("Writer draft text missing")?,
        about.as_deref(),
        notice,
        |text| output.check_text(text).is_ok(),
    )?;
    if let Some(previous) = previous.as_ref() {
        output.cursor = StockCursor::AfterHeading(history_heading_steps(previous)?);
    }
    let current =
        ledger.select_writer_for_flow(draft.conversation, draft.id, selection.root.clone())?;
    ensure!(
        selection.same_draft_and_source(&current),
        "Writer draft or source changed"
    );
    let HistoricalPageAssociationInspection::HistoricalCandidate(binding) =
        ledger.inspect_page_association(draft.conversation, document, target.opened.page())?
    else {
        anyhow::bail!("Writer conversation page binding changed")
    };
    ensure!(
        binding.receipt().evidence_origin == PROCEDURE
            && selection.root.0.contains(&binding.root_revision()),
        "Writer conversation page changed before display"
    );
    ensure!(Instant::now() < deadline, "Stock Writer request expired");
    output.write(workflow, target, input, &text, target.revision().as_deref())?;
    output.wait_for_text(
        target,
        previous.as_ref(),
        &text,
        deadline.min(Instant::now() + SAVE_BUDGET),
        &mut || require_target(workflow, target.notebook, target.opened, input),
    )?;
    Ok(())
}

fn display_text(
    first: bool,
    request: &str,
    markdown: &str,
    about: Option<&str>,
    notice: String,
    can_type: impl Fn(&str) -> bool,
) -> Result<String> {
    let draft = writer_draft_text(markdown, about)?;
    let exchange = stock_page_text(first, &format_exchange(request, draft));
    if can_type(&exchange) {
        return Ok(exchange);
    }
    if let Some(about) = about {
        let label = crate::conversation::target::about_display_text(about);
        let short = stock_page_text(first, &format!("{label}\n\n{SAVED_NOTICE}"));
        if can_type(&short) {
            return Ok(short);
        }
    }
    Ok(notice)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::workflow::resident_output::development::KEYBOARD_MAX_CHARACTERS;

    #[test]
    fn first_and_reused_pages_display_the_exact_saved_draft_or_the_short_notice() -> Result<()> {
        let request = "Make a note from this page";
        let markdown = "# Measurements\n\nPressure: ~~10~~ 12 psi";
        let body = "Q: Make a note from this page\n\nA: Measurements\n\nPressure: [crossed out: 10] 12 psi\n";
        let fits = |text: &str| text.is_ascii() && text.chars().count() <= KEYBOARD_MAX_CHARACTERS;
        for (first, prefix) in [(true, "ReMarkableBuddies\n\n"), (false, "")] {
            let show = |request: &str, markdown: &str| {
                display_text(
                    first,
                    request,
                    markdown,
                    None,
                    stock_page_text(first, SAVED_NOTICE),
                    fits,
                )
            };
            assert_eq!(show(request, markdown)?, format!("{prefix}{body}"));
            let long = format!("# Measurements\n\n{}", "x".repeat(KEYBOARD_MAX_CHARACTERS));
            let about = "About: pressure gauge";
            assert_eq!(
                display_text(
                    first,
                    request,
                    &long,
                    Some(about),
                    stock_page_text(first, SAVED_NOTICE),
                    fits
                )?,
                format!("{prefix}{about}\n\n{SAVED_NOTICE}")
            );
            for (question, note) in [
                (request, long.as_str()),
                (request, "# Note\n\n2 × 3"),
                (&long, markdown),
            ] {
                assert_eq!(show(question, note)?, format!("{prefix}{SAVED_NOTICE}"));
            }
        }
        Ok(())
    }
}
