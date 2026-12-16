use super::{
    format_exchange, require_target, stock_page_text, EarlyStockHeading,
    HistoricalPageAssociationInspection, Ledger, RequestInput, ResidentOutputText,
    StockOutputTarget, StockTypedBaseline, StockWrite, Workflow, PROCEDURE, SAVE_BUDGET,
};
use crate::{
    conversation::WriterSelection, conversation_feedback::SAVED_DRAFT_NOTICE,
    conversation_layout::writer_draft_text,
};
use anyhow::{ensure, Context, Result};
use std::time::Instant;

fn saved_notice() -> String {
    format!("{SAVED_DRAFT_NOTICE}\n")
}

#[allow(clippy::too_many_arguments)]
pub(super) fn present(
    ledger: &Ledger,
    workflow: &mut Workflow,
    target: &StockOutputTarget<'_>,
    input: &mut RequestInput,
    heading: EarlyStockHeading,
    selection: &WriterSelection,
    request: &str,
    export_result: Option<&str>,
    deadline: Instant,
) -> Result<StockTypedBaseline> {
    let (draft, document, about) = selection.presentation()?;
    ensure!(
        document == target.opened.document(),
        "Writer draft belongs to another notebook"
    );
    require_target(workflow, target.notebook, target.opened, input)?;
    let previous = target.previous()?;
    let first = previous.is_none() && heading.is_none();
    let receipt = with_export_result(export_result, &saved_notice());
    let (mut output, notice, revision) = StockWrite::prepare_result(
        target,
        workflow,
        input,
        previous.as_ref(),
        heading,
        ResidentOutputText::WriterSourceDraft(&receipt),
        deadline,
    )?;
    let text = display_text(
        first,
        request,
        draft.text.as_deref().context("Writer draft text missing")?,
        about.as_deref(),
        export_result,
        notice,
        |text| output.check_text(text).is_ok(),
    )?;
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
    output.write(workflow, target, input, &text, revision.as_deref())?;
    output.wait_for_draft_baseline(
        target,
        binding.binding_revision(),
        previous.as_ref(),
        &text,
        deadline.min(Instant::now() + SAVE_BUDGET),
        &mut || require_target(workflow, target.notebook, target.opened, input),
    )
}

fn with_export_result(result: Option<&str>, body: &str) -> String {
    match result {
        Some(status) => format!("{status}\n\n{body}"),
        None => body.to_owned(),
    }
}

fn display_text(
    first: bool,
    request: &str,
    markdown: &str,
    about: Option<&str>,
    export_result: Option<&str>,
    notice: String,
    can_type: impl Fn(&str) -> bool,
) -> Result<String> {
    let draft = writer_draft_text(markdown, about)?;
    let answer = with_export_result(export_result, &draft);
    let exchange = stock_page_text(first, &format_exchange(request, answer));
    if can_type(&exchange) {
        return Ok(exchange);
    }
    if let Some(about) = about {
        let label = crate::conversation::target::about_display_text(about);
        let short_body =
            with_export_result(export_result, &format!("{label}\n\n{}", saved_notice()));
        let short = stock_page_text(first, &short_body);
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

    const SAVED_NOTICE: &str = "Full draft saved in Buddy history.\n";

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
                    None,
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

    #[test]
    fn explicit_export_keeps_its_result_in_the_full_exchange_and_compact_receipt() -> Result<()> {
        let request = "Save a note from this page.";
        let markdown = "# Measurements\n\nPressure: 12 psi";
        let long = format!("# Measurements\n\n{}", "x".repeat(KEYBOARD_MAX_CHARACTERS));
        for status in [
            "Saved to your configured note destination.",
            "The destination may have received the note. Check the destination before retrying.",
            "Your note destination reached a limit. Try exporting again later.",
        ] {
            for (first, prefix) in [(true, "ReMarkableBuddies\n\n"), (false, "")] {
                let show = |markdown| {
                    display_text(
                        first,
                        request,
                        markdown,
                        None,
                        Some(status),
                        stock_page_text(first, &with_export_result(Some(status), SAVED_NOTICE)),
                        |text| text.chars().count() <= KEYBOARD_MAX_CHARACTERS,
                    )
                };
                assert_eq!(
                    show(markdown)?,
                    format!(
                        "{prefix}Q: {request}\n\nA: {status}\n\nMeasurements\n\nPressure: 12 psi\n"
                    )
                );
                assert_eq!(show(&long)?, format!("{prefix}{status}\n\n{SAVED_NOTICE}"));
            }
        }
        Ok(())
    }
}
