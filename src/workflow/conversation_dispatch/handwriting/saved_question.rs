//! Bind one explicit edit to the handwritten question in a saved Reader exchange.
use super::{ConfirmIntent, ImagePart, ImageRef, RequestScope};
use crate::{
    conversation::{ExpectedHeads, Ledger, Mode, Outcome, Record, Role, SourceObservation},
    storage::{Namespace, Uuid},
    workflow::orchestrator::stock_reader::{exchange, StockTypedBaseline},
};
use anyhow::{ensure, Context, Result};
use remarkable_open_sdk::native_adapter::Reply;
use std::ops::Range;

pub(in crate::workflow) struct SavedQuestion {
    conversation: Uuid,
    root: Uuid,
    source: SourceObservation,
    image: ImageRef,
    original: String,
    span: Range<u16>,
}

impl StockTypedBaseline {
    /// Use the completed exchange's exact user turn. A more recent image of the
    /// same page or a second occurrence of the same words is not evidence.
    pub(in crate::workflow) fn saved_question(&self, ledger: &Ledger) -> Result<SavedQuestion> {
        let shown = exchange::presented(ledger, self)?;
        let pair = shown
            .receipt
            .page
            .content
            .exchanges
            .first()
            .context("Missing saved exchange")?;
        let question = pair.turns.first().context("Missing saved question")?;
        let stored = ledger
            .store()
            .value(Namespace::Conversation, question.id)?
            .context("Question absent")?;
        let Record::Turn(turn) = Ledger::decode(&stored)? else {
            anyhow::bail!("Question turn absent");
        };
        let [source] = turn.sources.as_slice() else {
            anyhow::bail!("No single handwritten source");
        };
        ensure!(
            stored.revision_id == question.revision
                && turn.conversation == shown.conversation
                && turn.exchange == pair.id
                && turn.mode == Mode::Reader
                && turn.role == Role::User
                && turn.outcome == Outcome::Interpreted
                && turn.text.as_ref() == Some(&question.text),
            "Handwritten question changed"
        );
        let record = ledger
            .store()
            .value(Namespace::Source, *source)?
            .context("Original question image absent")?;
        let Record::ResidentCapture(capture) = Ledger::decode(&record)? else {
            anyhow::bail!("Question has no original Reader capture");
        };
        ensure!(
            capture.turn == question.id
                && capture.conversation == shown.conversation
                && capture.before.document == self.observation().document,
            "Original capture belongs to another question"
        );
        let index = capture
            .before
            .order
            .iter()
            .position(|id| *id == capture.before.page)
            .context("Original page not in captured notebook")?;

        // The verified Q line ends in a single newline before the answer.
        let end = shown
            .question
            .strip_suffix('\n')
            .context("Missing question line ending")?
            .len();
        let start = end
            .checked_sub(question.text.len())
            .context("Invalid question boundary")?;
        ensure!(
            shown.question.get(start..end) == Some(question.text.as_str()),
            "Displayed question differs from the saved turn"
        );
        Ok(SavedQuestion {
            conversation: shown.conversation,
            root: shown.receipt.root_revision,
            source: self.observation().clone(),
            image: ImageRef {
                source: *source,
                revision: record.revision_id,
                turn: question.id,
                turn_revision: question.revision,
                part: ImagePart::ResidentOriginal {
                    binding_revision: shown.receipt.binding_revision,
                },
                page: u32::try_from(index + 1)?,
            },
            original: question.text.clone(),
            // The editor counts bytes from the end of the draft. Its
            // suffix includes the newline just before the exchange.
            span: u16::try_from(start + 1)?..u16::try_from(end + 1)?,
        })
    }
}

impl SavedQuestion {
    pub(in crate::workflow) fn span(&self) -> Range<u16> {
        self.span.clone()
    }

    /// Consume the SDK's correlated replacement result, never a draft or save.
    /// Confirmation rechecks the visit and all four retained revisions.
    pub(in crate::workflow) fn submitted(
        &self,
        reply: Reply,
    ) -> Result<(RequestScope, ConfirmIntent)> {
        let Reply::ReplacementSubmitted {
            submission, text, ..
        } = reply
        else {
            anyhow::bail!("No explicit question replacement");
        };
        ensure!(
            !text.trim().is_empty() && text != self.original,
            "Question unchanged"
        );
        Ok((
            RequestScope {
                operation: Uuid::from_bytes(*submission.0.as_bytes()),
                conversation: self.conversation,
                root: ExpectedHeads([self.root].into()),
                source: self.source.clone(),
            },
            ConfirmIntent {
                image: self.image.clone(),
                corrected_text: text,
                normalized_source: None,
            },
        ))
    }
}
