use super::super::source_recognition::{parse_source_submission, SourceIntent};
use super::{AttemptReason, RequestFailure};
use anyhow::Result;

pub(super) enum Routed {
    Reader(String),
    Note {
        request: String,
        guidance: Option<String>,
        draft_current_page: bool,
    },
}

/// Interpret the one recognition response on the shared stock entry.
/// An explicit export or region selection must never become a whole-page draft.
pub(super) fn parse(reply: &str) -> Result<Routed> {
    let unclear = || RequestFailure(AttemptReason::UnclearRequest);
    if reply.len() > 8192 {
        return Err(unclear().into());
    }
    let (intent, guidance) = parse_source_submission(reply).map_err(|_| unclear())?;
    match intent {
        SourceIntent::Reader {
            reading: Some(reading),
        } if !reading.trim().is_empty() => Ok(Routed::Reader(reading)),
        SourceIntent::WriterCurrentPage { request } => {
            crate::writer::validate_request(&request).map_err(|_| unclear())?;
            Ok(Routed::Note {
                request,
                guidance,
                draft_current_page: true,
            })
        }
        other => match other.writer_exchange() {
            Some((request, _)) => {
                crate::writer::validate_request(request).map_err(|_| unclear())?;
                Ok(Routed::Note {
                    request: request.to_owned(),
                    guidance: None,
                    draft_current_page: false,
                })
            }
            None => Err(unclear().into()),
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shared_stock_hold_respects_the_written_note_scope() -> Result<()> {
        let draft = parse(
            r#"{"intent":"writer-current-page","request":"Make a note from this page.","guidance":{"marker":"inscribed-triangle","origin":"handwriting","text":"Keep the equations."}}"#,
        )?;
        assert!(
            matches!(draft, Routed::Note { request, guidance: Some(guidance), draft_current_page: true }
            if request == "Make a note from this page." && guidance == "Keep the equations.")
        );
        assert!(matches!(
            parse(
                r#"{"intent":"writer-export-current-page","request":"Save a note from this page.","separate_note":false}"#
            )?,
            Routed::Note {
                draft_current_page: false,
                ..
            }
        ));
        assert!(matches!(
            parse(r#"{"intent":"writer-whole-notebook","request":"Summarize all pages."}"#)?,
            Routed::Note {
                draft_current_page: false,
                ..
            }
        ));
        assert!(
            matches!(parse(r#"{"intent":"reader","reading":"handwritten question"}"#)?, Routed::Reader(reading) if reading == "handwritten question")
        );
        assert!(parse(r#"{"intent":"reader"}"#).is_err());
        Ok(())
    }
}
