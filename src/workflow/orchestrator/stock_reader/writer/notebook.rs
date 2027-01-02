//! Use the saved notebook only when the handwritten request explicitly asks for it.
use super::*;
use crate::{
    workflow::{
        conversation_dispatch::RequestScope,
        orchestrator::{
            current_page_writer::{DraftSave, NoteExport, NoteScope},
            whole_notebook_writer::{read_saved_source, NotebookPages},
        },
        Workflow,
    },
    writer_flow::Phase,
};
use remarkable_open_sdk::native_adapter::ReaderFacts;

#[cfg(test)]
mod tests;

#[derive(Debug)]
struct DraftRetained;

impl std::fmt::Display for DraftRetained {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Notebook draft retained after generation")
    }
}

pub(in crate::workflow::orchestrator::stock_reader) fn failure_message(
    error: &anyhow::Error,
) -> &'static str {
    if error.is::<DraftRetained>() {
        "Your draft is saved. Check the note destination before trying to save it again."
    } else {
        super::draft_failure_message()
    }
}

pub(in crate::workflow::orchestrator::stock_reader) fn run<M: LLMEngine>(
    owner: &mut Orchestrator<M>,
    dispatch: &Dispatch<'_>,
    input: DraftInput<'_>,
    export: Option<NoteExport>,
    facts: &ReaderFacts,
    deadline: Instant,
    check_visit: &mut dyn FnMut() -> Result<()>,
) -> Result<(WriterSelection, Option<&'static str>)> {
    let ledger = &owner.ledger;
    dispatch.require_ledger(ledger)?;
    let (_, profile) = dispatch.regional_writer_settings()?;
    writer::validate_request(&input.request)?;
    ensure!(
        facts.page().document.as_bytes() == input.source.document.as_bytes()
            && facts.page().page.as_bytes() == input.source.page.as_bytes()
            && facts.order().windows(2).any(|pair| {
                pair[0] == facts.page().page && pair[1].as_bytes() == input.answer_page.as_bytes()
            }),
        "Stock Writer notebook differs from the captured source"
    );
    ensure!(Instant::now() < deadline, "Stock Writer request expired");
    owner.workflow.check_request_progress()?;
    check_visit()?;
    let binding = Ledger::binding_id(input.source.document, input.answer_page);
    let binding_head = ledger.expected(Namespace::Conversation, binding)?;
    let expected = input.retain_source(ledger)?;
    drop(input.png);

    let generated = (|| {
        let mut source = input.source.clone();
        let pages = NotebookPages::acquire(owner, facts, &mut source, profile, deadline)?;
        pages.generate(
            owner,
            dispatch,
            (&input.request, input.guidance.as_deref()),
            RequestScope {
                conversation: input.conversation,
                operation: input.operation,
                root: expected.clone(),
                source,
            },
            deadline,
            |_| check_visit(),
        )
    })();
    let (pending, saved) = match generated {
        Ok(result) => result,
        Err(error) => {
            // After publication the notebook runner owns the outcome. Only settle
            // an early failure if this capture is still the last conversation edit.
            if owner
                .ledger
                .expected(Namespace::Conversation, input.conversation)?
                == expected
            {
                owner.ledger.settle_stock_writer_capture(
                    input.conversation,
                    input.operation,
                    expected,
                    &input.request,
                    None,
                    clock_ms()?,
                )?;
            }
            return Err(error);
        }
    };
    let mut verify = |workflow: &mut Workflow, ledger: &Ledger| -> Result<()> {
        ensure!(
            ledger.expected(Namespace::Conversation, binding)? == binding_head
                && read_saved_source(workflow, ledger, facts, deadline)? == saved,
            "Stock Writer notebook changed after generation"
        );
        check_visit()
    };
    let selected = pending
        .notebook_selection(&owner.ledger)
        .context(DraftRetained)?;
    let (selected, status) = if let Some(export) = export {
        let save = DraftSave::new(
            NoteScope::Notebook,
            input.source.document,
            input.source.page,
            input.operation,
            export,
        );
        let (selected, status) = owner
            .export_scoped_draft(dispatch, save, selected, |workflow, ledger, phase| {
                if phase != Phase::Complete {
                    ensure!(Instant::now() < deadline, "Stock Writer request expired");
                    workflow.check_request_progress()?;
                    if matches!(phase, Phase::BeforeExportAdmission | Phase::BeforeWritePoll) {
                        verify(workflow, ledger)?;
                    }
                }
                Ok(())
            })
            .context(DraftRetained)?;
        (selected, Some(status))
    } else {
        (selected, None)
    };
    verify(&mut owner.workflow, &owner.ledger).context(DraftRetained)?;
    Ok((selected, status))
}
