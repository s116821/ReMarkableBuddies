//! Bind an explicitly confirmed reading to the original handwriting. The
//! clarification itself remains a normal, independently committed message.
use super::{ConfirmIntent, ImagePart, ImageRef, RequestScope};
use crate::{
    conversation::{
        receiving, HistoricalPageAssociationInspection, Ledger, Record, SourceObservation,
        SubmittedUser,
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
    let corrected_text = receiving::corrected_request(&question, message, misread, intended)?;
    // Read and pin only the request's own evidence. A normalized Writer
    // source and the image of the instruction have different owners.
    let read = |namespace, id| -> Result<_> {
        let record = ledger
            .store()
            .value(namespace, id)?
            .context("Missing handwriting evidence")?;
        Ok((Ledger::decode(&record)?, (id, record.revision_id)))
    };
    let first = question.sources.first().context("Missing request source")?;
    let (record, first_id) = read(Namespace::Source, *first)?;
    let HistoricalPageAssociationInspection::HistoricalCandidate(binding) =
        ledger.inspect_page_association(message.conversation, visit.document, visit.page)?
    else {
        anyhow::bail!("No matching conversation page");
    };
    let binding_revision = binding.binding_revision();
    let (inputs, (source, revision), part) = match record {
        Record::NormalizedText(_) | Record::ArchivedNormalizedSource(_) => {
            let stage = |name| crate::writer::stage(question.exchange, name);
            let (owner, preparation) = read(Namespace::Conversation, stage("source-capture"))?;
            let (image, image_id) = read(Namespace::Source, stage("source-evidence"))?;
            (
                vec![record, owner, image],
                image_id,
                ImagePart::WriterInstruction {
                    binding_revision,
                    preparation,
                    normalized: first_id,
                },
            )
        }
        _ => (
            vec![record],
            first_id,
            ImagePart::ResidentOriginal { binding_revision },
        ),
    };
    let capture = receiving::original_handwriting(&question, &inputs)?;
    let (root, _) = submitted.heads();
    ensure!(
        root.0.contains(&binding.root_revision())
            && capture.before.document == visit.document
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
            operation: crate::writer::stage(
                message.exchange,
                receiving::correction_stage(&question.mode),
            ),
            conversation: message.conversation,
            root,
            source: visit.clone(),
        },
        ConfirmIntent {
            image: ImageRef {
                source,
                revision,
                turn: original,
                turn_revision: stored.revision_id,
                part,
                page: u32::try_from(index + 1)?,
            },
            corrected_text,
            normalized_source: None,
        },
    ))
}
