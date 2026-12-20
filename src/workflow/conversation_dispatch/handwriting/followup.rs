//! Bind an explicitly confirmed reading to the original handwriting. The
//! clarification itself remains a normal, independently committed message.
use super::{ConfirmIntent, ImagePart, ImageRef, RequestScope};
use crate::{
    conversation::{
        HistoricalPageAssociationInspection, Ledger, Record, SourceObservation, SubmittedUser,
    },
    storage::{Namespace, Uuid},
};
use anyhow::{ensure, Context, Result};

/// The caller supplies the confirmed turn and words. A model suggestion,
/// inherited page image or ordinary Submit alone is not confirmation.
pub(in crate::workflow) fn confirmed_question(
    ledger: &Ledger,
    submitted: &SubmittedUser,
    visit: &SourceObservation,
    original: Uuid,
    misread: &str,
    intended: &str,
) -> Result<(RequestScope, ConfirmIntent)> {
    let message = submitted.turn();
    submitted.check_current(ledger)?;
    ensure!(
        submitted.composer_visit() == Some((visit.document, visit.page, visit.visit.as_str())),
        "Correction belongs to a different conversation page"
    );
    let stored = ledger
        .store()
        .value(Namespace::Conversation, original)?
        .context("Original question absent")?;
    let Record::Turn(question) = Ledger::decode(&stored)? else {
        anyhow::bail!("Original question absent");
    };
    let [source] = question.sources.as_slice() else {
        anyhow::bail!("No single handwritten source");
    };
    let record = ledger
        .store()
        .value(Namespace::Source, *source)?
        .context("Original question image absent")?;
    let Record::ResidentCapture(capture) = Ledger::decode(&record)? else {
        anyhow::bail!("Missing original Reader capture");
    };
    ensure!(
        capture.before.document == visit.document,
        "Question belongs to a different document"
    );
    let corrected_text = capture.corrected_question(&question, message, misread, intended)?;
    let HistoricalPageAssociationInspection::HistoricalCandidate(binding) =
        ledger.inspect_page_association(message.conversation, visit.document, visit.page)?
    else {
        anyhow::bail!("No matching conversation page");
    };
    let (root, _) = submitted.heads();
    ensure!(
        root.0.contains(&binding.root_revision())
            && binding.receipt().source.page == capture.before.page,
        "Original page binding changed"
    );
    let index = capture
        .before
        .order
        .iter()
        .position(|id| *id == capture.before.page)
        .context("Original page not in captured notebook")?;
    Ok((
        RequestScope {
            operation: crate::writer::stage(message.exchange, "reader-handwriting-correction"),
            conversation: message.conversation,
            root,
            source: visit.clone(),
        },
        ConfirmIntent {
            image: ImageRef {
                source: *source,
                revision: record.revision_id,
                turn: original,
                turn_revision: stored.revision_id,
                part: ImagePart::ResidentOriginal {
                    binding_revision: binding.binding_revision(),
                },
                page: u32::try_from(index + 1)?,
            },
            corrected_text,
            normalized_source: None,
        },
    ))
}
