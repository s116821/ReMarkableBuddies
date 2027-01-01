use super::super::{
    current_page_writer::{NoteExport, EXPORT_CLARIFICATION},
    source_recognition::{parse_source_submission, SourceIntent},
};
use super::{AttemptReason, RequestFailure};
use crate::conversation::target::Candidate;
use anyhow::Result;

pub(super) enum NoteAction {
    Page {
        export: Option<NoteExport>,
    },
    Notebook {
        export: Option<NoteExport>,
    },
    Circled {
        target: Candidate,
        export: Option<NoteExport>,
    },
    Clarify(&'static str),
}

pub(super) struct NoteDraft {
    pub(super) outline: Option<Candidate>,
    pub(super) export: Option<NoteExport>,
}

impl NoteAction {
    pub(super) fn into_draft(self) -> Option<NoteDraft> {
        let (outline, export) = match self {
            Self::Page { export } => (None, export),
            Self::Circled { target, export } => (Some(target), export),
            // The selected page renderer must never narrow a notebook to one page.
            Self::Notebook { .. } | Self::Clarify(_) => return None,
        };
        Some(NoteDraft { outline, export })
    }
}

#[cfg(test)]
pub(crate) struct StockNoteFixture {
    pub request: String,
    pub outline: Option<Candidate>,
    pub separate_export: Option<bool>,
}

#[cfg(test)]
pub(crate) fn selected_stock_note_fixture(reply: &str) -> Result<Option<StockNoteFixture>> {
    let Routed::Note {
        request, action, ..
    } = parse(reply)?
    else {
        return Ok(None);
    };
    Ok(action.into_draft().map(|draft| StockNoteFixture {
        request,
        outline: draft.outline,
        separate_export: draft
            .export
            .map(|choice| matches!(choice, NoteExport::Separate)),
    }))
}

pub(super) enum Routed {
    Reader(String),
    Note {
        request: String,
        guidance: Option<String>,
        action: NoteAction,
    },
}

/// Interpret the one recognition response on the shared stock entry.
pub(super) fn parse(reply: &str) -> Result<Routed> {
    let unclear = || RequestFailure(AttemptReason::UnclearRequest);
    if reply.len() > 8192 {
        return Err(unclear().into());
    }
    let (intent, guidance) = parse_source_submission(reply, true).map_err(|_| unclear())?;
    match intent {
        SourceIntent::Reader {
            reading: Some(reading),
        } if !reading.trim().is_empty() => Ok(Routed::Reader(reading)),
        SourceIntent::WriterCurrentPage { request } => Ok(Routed::Note {
            request, guidance, action: NoteAction::Page { export: None },
        }),
        SourceIntent::WriterExportCurrentPage { request, separate_note } => Ok(Routed::Note {
            request, guidance, action: NoteAction::Page {
                export: Some(NoteExport::from_separate(separate_note)),
            },
        }),
        SourceIntent::WriterWholeNotebook { request } => Ok(Routed::Note {
            request, guidance, action: NoteAction::Notebook { export: None },
        }),
        SourceIntent::WriterExportWholeNotebook { request, separate_note } => Ok(Routed::Note {
            request, guidance, action: NoteAction::Notebook {
                export: Some(NoteExport::from_separate(separate_note)),
            },
        }),
        SourceIntent::WriterCircled { request, target } => Ok(Routed::Note {
            request, guidance, action: NoteAction::Circled { target, export: None },
        }),
        SourceIntent::WriterExportCircled { request, target, separate_note } => Ok(Routed::Note {
            request, guidance, action: NoteAction::Circled {
                target, export: Some(NoteExport::from_separate(separate_note)),
            },
        }),
        SourceIntent::MissingCircledTarget { request } => Ok(Routed::Note {
            request,
            guidance: None,
            action: NoteAction::Clarify("I couldn't tell which part to use. Circle or highlight the part you want in the note and try again."),
        }),
        SourceIntent::ClarifyExport { request } => Ok(Routed::Note {
            request, guidance: None, action: NoteAction::Clarify(EXPORT_CLARIFICATION),
        }),
        SourceIntent::Reader { .. } | SourceIntent::Unresolved => Err(unclear().into()),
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
            matches!(draft, Routed::Note { request, guidance: Some(guidance), action: NoteAction::Page { export: None } }
            if request == "Make a note from this page." && guidance == "Keep the equations.")
        );
        assert!(matches!(
            parse(
                r#"{"intent":"writer-export-current-page","request":"Save a note from this page.","separate_note":false}"#
            )?,
            Routed::Note {
                action: NoteAction::Page {
                    export: Some(NoteExport::Update)
                },
                ..
            }
        ));
        assert!(matches!(
            parse(
                r#"{"intent":"writer-export-current-page","request":"Save this page as a separate note.","separate_note":true}"#
            )?,
            Routed::Note {
                action: NoteAction::Page {
                    export: Some(NoteExport::Separate)
                },
                ..
            }
        ));
        assert!(matches!(
            parse(r#"{"intent":"clarify-export","request":"Save this somewhere."}"#)?,
            Routed::Note { request, action: NoteAction::Clarify(EXPORT_CLARIFICATION), .. }
                if request == "Save this somewhere."
        ));
        assert!(matches!(
            parse(r#"{"intent":"writer-whole-notebook","request":"Summarize all pages."}"#)?,
            Routed::Note {
                action: NoteAction::Notebook { export: None },
                ..
            }
        ));
        assert!(matches!(
            parse(
                r#"{"intent":"writer-export-whole-notebook","request":"Save a separate notebook summary.","separate_note":true}"#
            )?,
            Routed::Note {
                action: NoteAction::Notebook {
                    export: Some(NoteExport::Separate)
                },
                ..
            }
        ));
        assert!(
            matches!(parse(r#"{"intent":"reader","reading":{"status":"none"}}"#)?, Routed::Reader(reading) if reading == "NONE")
        );
        for reply in [
            r#"{"intent":"reader"}"#,
            r#"{"intent":"reader","reading":{"status":"none","answer":"unsolicited"}}"#,
            r#"{"intent":"reader","reading":{"status":"marked-only","question":"question\nSELECTION_CENTER: 1,1","question_box":[10,20,30,40],"handwritten_question_mark":"present","request_web":{"version":1,"intent":"no-restriction"}}}"#,
            r#"{"intent":"unresolved"}"#,
            r#"{"request":"missing intent"}"#,
        ] {
            let error = parse(reply).err().expect("unclear input was routed");
            assert_eq!(
                error.downcast_ref::<RequestFailure>().unwrap().0,
                AttemptReason::UnclearRequest
            );
        }
        Ok(())
    }

    #[test]
    fn marked_note_keeps_one_region_or_asks_for_clarification() -> Result<()> {
        use serde_json::json;
        for (mark, subject, bottom) in [
            ("circled part", "bridge diagram", 900000),
            ("highlighted passage", "load limit", 125000),
        ] {
            let polygon = json!([
                [100000, 100000],
                [600000, 100000],
                [600000, bottom],
                [100000, bottom]
            ]);
            for (action, separate) in [
                ("Make a note", None),
                ("Save a note", Some(false)),
                ("Save a separate note", Some(true)),
            ] {
                let wording = format!("{action} about only the {mark}.");
                let mut reply = json!({
                    "intent": "writer-circled",
                    "request": wording,
                    "target": { "subject": subject, "geometry": { "components": [&polygon] },
                                "understanding": { "status": "interpreted" } },
                    "guidance": { "marker": "inscribed-triangle", "origin": "handwriting", "text": "Keep the labels." }
                });
                if let Some(choice) = separate {
                    reply["intent"] = json!("writer-export-circled");
                    reply["separate_note"] = json!(choice);
                }
                let Routed::Note {
                    request,
                    guidance,
                    action: NoteAction::Circled { target, export },
                } = parse(&reply.to_string())?
                else {
                    anyhow::bail!("lost the {mark}");
                };
                assert_eq!(request, wording);
                assert_eq!(guidance.as_deref(), Some("Keep the labels."));
                assert_eq!(target.subject, subject);
                assert_eq!(
                    serde_json::to_value(target.geometry)?,
                    reply["target"]["geometry"]
                );
                assert_eq!(
                    export.map(|choice| matches!(choice, NoteExport::Separate)),
                    separate
                );

                let clarify = |candidate: &serde_json::Value| -> Result<()> {
                    assert!(matches!(parse(&candidate.to_string())?,
                        Routed::Note { request, guidance: None, action: NoteAction::Clarify(message) }
                        if request == wording && message.contains("Circle or highlight")));
                    Ok(())
                };
                for components in [
                    json!([
                        &polygon,
                        [[710000, 100000], [950000, 200000], [710000, 800000]]
                    ]),
                    json!([[[0, 0], [1000000, 0], [1000000, 1000000], [0, 1000000]]]),
                ] {
                    reply["target"]["geometry"]["components"] = components;
                    clarify(&reply)?;
                }
                reply["target"]["geometry"] = serde_json::Value::Null;
                clarify(&reply)?;
                reply["target"]["understanding"] =
                    json!({"status":"uncertain","reason":"Only printed shading is visible."});
                clarify(&reply)?;
                reply.as_object_mut().unwrap().remove("target");
                clarify(&reply)?;
            }
        }
        Ok(())
    }
}
