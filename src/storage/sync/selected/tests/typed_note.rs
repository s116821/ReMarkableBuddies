//! One shared Reader conversation, using scripted model replies and page observations.
use super::*;
use crate::{
    conversation::{
        selected_note_export::SelectedNoteExport,
        selected_reviewed_save::{
            submit_native_after_writer, submit_native_reader, submit_native_save, WriterDisplay,
        },
        BindingReceipt, Mode, Outcome, Record, SelectedBindingInspection, SelectedDomainProjection,
        SourceObservation, Turn,
    },
    storage::selection::SelectionToken,
    workflow::{resident_source::SelectedFirstOutputTarget, SharedStockReader},
};
use remarkable_open_sdk::{native_adapter::ReaderFacts, PageKey, Uuid as PageUuid};

const GENERATE: &str = "Make a note from that explanation";
const MARKED: &str = "Make a note from just the circled part.";
const TRANSCRIBED: &str = "Divide 24 by 6.";
const OCR: &str = r#"{"pages":[{"page":1,"status":"transcribed","text":"Divide 24 by 6."}]}"#;
const REVISE: &str = "Shorten that note";
const SAVE: &str = "save that note";
const ABOUT_REVISION: &str = "Which symbol did the shorter note use for division?";
const READER_REPLY: &str = "A slash (/).";
const ASK: &str = "What operation did you use?";
const DRAFT: &str = concat!(
    "# Division\n\n",
    "Twenty-four divided by six is four. Split 24 counters into six equal groups. Give each ",
    "group one counter per round. After the first round there are 18 left. After the second ",
    "there are 12 left. After the third there are six left. In the fourth round each group ",
    "gets one more and there are none left. Each group now has four counters. To check, ",
    "count the six groups of four. Their total is 24. In symbols, 24 ÷ 6 = 4 and 6 × 4 = ",
    "24. If one counter were left over, it would mean the groups did not account for every ",
    "counter. Here the remainder is zero.",
);
const SHORT: &str = "# Division\n\n24 / 6 = 4";

fn marked_draft() -> String {
    // Larger than one editor insertion and the surrounding history budget.
    format!("{DRAFT}\n\n{}", "24 / 6 = 4. ".repeat(1400).trim_end())
}

#[derive(Default)]
struct NoteModel {
    calls: usize,
    parts: Vec<String>,
    images: Vec<String>,
    original: Vec<String>,
    mark: Option<image::RgbImage>,
    masked_sha256: Option<String>,
}

impl NoteModel {
    fn payload(&self) -> Result<serde_json::Value> {
        self.parts
            .iter()
            .find_map(|part| {
                serde_json::from_str::<serde_json::Value>(part)
                    .ok()
                    .filter(|p| p.get("request").is_some())
            })
            .context("missing verbatim request")
    }

    fn marked_response(&mut self, index: usize) -> Result<String> {
        if index == 1 {
            let [masked] = self.images.as_slice() else {
                anyhow::bail!("OCR must receive only the masked selection");
            };
            let encoded = base64::Engine::decode(&STANDARD, masked)?;
            let original = self
                .mark
                .as_ref()
                .context("original marked image missing")?;
            let masked = image::load_from_memory(&encoded)?.to_rgb8();
            assert_eq!(masked.dimensions(), original.dimensions());
            assert_eq!(masked.get_pixel(32, 25), original.get_pixel(32, 25));
            assert_ne!(original.get_pixel(150, 90).0, [255, 255, 255]);
            assert_eq!(masked.get_pixel(150, 90).0, [255, 255, 255]);
            self.masked_sha256 = Some(digest(&encoded));
            return Ok(OCR.into());
        }
        let payload = self.payload()?;
        Ok(match index {
            0 | 3 => {
                assert_eq!(self.images, self.original);
                assert_eq!(payload["request"], if index == 0 { MARKED } else { REVISE });
                if index == 0 {
                    r#"{"kind":"marked-draft"}"#
                } else {
                    r#"{"kind":"conversation-refinement"}"#
                }
            }
            2 | 4 => {
                assert_eq!(payload["request"], if index == 2 { MARKED } else { REVISE });
                let [unit] = payload["source_units"]
                    .as_array()
                    .context("regional source units absent")?
                    .as_slice()
                else {
                    anyhow::bail!("expected only the regional transcription");
                };
                assert_eq!(unit["text"], TRANSCRIBED);
                assert!(self.images.is_empty());
                assert!(payload.get("historical_images").is_none());
                if index == 2 {
                    return Ok(marked_draft());
                }
                assert_eq!(payload["selected_draft"], marked_draft());
                SHORT
            }
            5 => {
                assert_eq!(payload["request"], ASK);
                assert!(self
                    .parts
                    .iter()
                    .any(|part| part.contains("Do not generate a Reader answer.")));
                r#"{"kind":"reader-request"}"#
            }
            _ => panic!("repeated marked Writer call"),
        }
        .into())
    }
}

impl LLMEngine for NoteModel {
    fn guarded_timeout(&self) -> Option<Duration> {
        Some(Duration::from_secs(1))
    }
    fn add_text_content(&mut self, text: &str) {
        self.parts.push(text.to_owned());
    }
    fn add_image_content(&mut self, image: &str) {
        self.images.push(image.to_owned());
    }
    fn clear_content(&mut self) {
        self.parts.clear();
        self.images.clear();
    }
    fn execute(&mut self) -> Result<String> {
        panic!("unguarded Writer call")
    }
    fn execute_with_handoff(
        &mut self,
        progress: &mut dyn FnMut() -> Result<()>,
        handoff: &mut ModelHandoff<'_>,
    ) -> Result<String> {
        progress()?;
        let index = self.calls;
        let mut marked_reply = None;
        handoff(&mut || {
            self.calls += 1;
            if index == 0 {
                assert!(!self.images.is_empty());
                self.original.clone_from(&self.images);
            }
            if self.mark.is_some() {
                marked_reply = Some(self.marked_response(index)?);
                return Ok(());
            }
            assert_eq!(self.images, self.original);
            let part = self.payload()?;
            if index >= 4 {
                let history = part["history"]
                    .as_array()
                    .context("missing Reader history")?
                    .iter()
                    .map(|turn| turn["text"].as_str().expect("missing turn text"))
                    .collect::<Vec<_>>();
                if index == 4 {
                    assert_eq!(part["request"], ABOUT_REVISION);
                    assert_eq!(part["history"][0]["input"], "handwriting");
                    assert_eq!(
                        history,
                        [
                            "24 / 6",
                            "About: arithmetic\n4",
                            GENERATE,
                            REVISE,
                            SHORT,
                            SAVE
                        ]
                    );
                } else {
                    assert_eq!(part["request"], ASK);
                    assert!(history.ends_with(&[ABOUT_REVISION, READER_REPLY]));
                }
                return Ok(());
            }
            assert_eq!(part["request"], if index < 2 { GENERATE } else { REVISE });
            assert_eq!(part["history"][0]["text"], "24 / 6");
            assert_eq!(part["history"][0]["input"], "handwriting");
            assert!(part["history"][1].get("input").is_none());
            assert_eq!(part["history"][1]["text"], "About: arithmetic\n4");
            if index >= 2 {
                assert_eq!(part["history"][2]["text"], GENERATE);
                assert!(part["history"][2].get("input").is_none());
                assert_eq!(part["history"][3]["text"], DRAFT);
            }
            if index == 3 {
                assert_eq!(part["selected_draft"], DRAFT);
            }
            Ok(())
        })?;
        if let Some(reply) = marked_reply {
            return Ok(reply);
        }
        Ok(match index {
            0 => r#"{"kind":"conversation-draft"}"#,
            1 => DRAFT,
            2 => r#"{"kind":"conversation-refinement"}"#,
            3 => SHORT,
            4 => READER_REPLY,
            5 => anyhow::bail!("sensitive provider detail"),
            _ => panic!("repeated model call"),
        }
        .into())
    }
}

pub(super) fn exercise(
    reader: &SelectedAdmission,
    receipt: &BindingReceipt,
    original: &SourceObservation,
    user: &dyn Fn(&str) -> Turn,
    marked: bool,
    open: impl Fn() -> Result<(ReaderPreferences, SelectionToken)>,
) -> Result<()> {
    let bound = |token: &SelectionToken| -> Result<_> {
        let SelectedBindingInspection::HistoricalCandidate(bound) = reader.inspect_buddy_binding(
            token,
            receipt.conversation,
            original.document,
            original.page,
        )?
        else {
            anyhow::bail!("typed Writer binding missing")
        };
        Ok(*bound)
    };
    let id = |value: Uuid| PageUuid::parse(&value.to_string()).context("invalid page ID");
    let opened = crate::device::stock_reader::Selection {
        facts: ReaderFacts::new(
            PageKey {
                document: id(original.document)?,
                page: id(original.page)?,
            },
            vec![id(receipt.source.page)?, id(original.page)?],
        )
        .map_err(|error| anyhow::anyhow!("typed Writer page: {error:?}"))?,
        session: original
            .session
            .split_once(':')
            .context("missing native session")?
            .1
            .into(),
        visit: original.visit.clone(),
        template: "Blank".into(),
        pdf: None,
    };
    let mut observed = original.clone();
    let mut model = NoteModel::default();
    let original_mark = if marked {
        let store = reader.writer_store();
        let snapshot = store
            .selected_snapshot(reader.scope(), MAX_ITEMS)?
            .context("first Reader publication missing")?;
        let records =
            SelectedDomainProjection::from_snapshot(&snapshot)?.inspect(receipt.conversation)?;
        let capture = records
            .iter()
            .find_map(|record| match record {
                Record::ResidentCapture(capture)
                    if capture.before.document == receipt.source.document
                        && capture.before.page == receipt.source.page =>
                {
                    Some(capture)
                }
                _ => None,
            })
            .context("bound Reader capture missing")?;
        let target = records
            .iter()
            .find_map(|record| match record {
                Record::TargetUse(used) if used.turn == capture.turn => used.target.as_ref(),
                _ => None,
            })
            .context("first Reader question did not retain its target")?;
        let media = &capture.original_png;
        let png = store.read_object(&crate::storage::ObjectRef {
            sha256: media.sha256.clone(),
            bytes: media.bytes,
        })?;
        model.mark = Some(image::load_from_memory(&png)?.to_rgb8());
        Some((target.clone(), media.clone()))
    } else {
        None
    };
    let mut display = None;
    let mut marked_source = None;
    let first = if marked { MARKED } else { GENERATE };
    let mut history = String::from("About: arithmetic\nQ: 24 / 6\n\nA: 4\n");
    let first_markdown = if marked {
        marked_draft()
    } else {
        DRAFT.to_owned()
    };
    for (index, (text, markdown)) in [(first, first_markdown.as_str()), (REVISE, SHORT)]
        .into_iter()
        .enumerate()
    {
        let (policy, token) = open()?;
        let binding = bound(&token)?;
        let message = user(text);
        let submitted = match display {
            Some(prior) => submit_native_after_writer(
                reader,
                &policy,
                &binding,
                &observed,
                message.clone(),
                text,
                prior,
            )?,
            None => {
                submit_native_reader(reader, &policy, &binding, &observed, message.clone(), text)?
            }
        };
        let sequence = submitted.user().sequence;
        observed.evidence_procedure = "installed-saved-draft-v1".into();
        observed.order_revision = None;
        let proof = SelectedFirstOutputTarget::for_reused_native_fixture(
            &binding,
            &opened,
            observed
                .content_revision
                .as_deref()
                .context("cleared revision missing")?,
            &observed,
        )?;
        let (draft, saved_revision, result) = SharedStockReader::check_typed_note(
            reader,
            policy,
            binding,
            submitted,
            (&proof, &opened, &mut history),
            &mut model,
            display.is_some(),
        )?;
        let expected = if marked {
            markdown.replacen("\n\n", "\n\nAbout: arithmetic\n\n", 1)
        } else {
            markdown.to_owned()
        };
        assert_eq!(draft.written.text.as_deref(), Some(expected.as_str()));
        assert_eq!(draft.written.sequence, sequence + 1);
        display = Some(result);
        observed.content_revision = Some(saved_revision);
        let current = reader
            .writer_store()
            .selected_snapshot(reader.scope(), MAX_ITEMS)?
            .context("typed Writer publication missing")?;
        let state = SelectedDomainProjection::from_snapshot(&current)?;
        let records = state.inspect(receipt.conversation)?;
        let authored: Vec<_> = records
            .iter()
            .filter_map(|r| match r {
                Record::Turn(t) if t.exchange == message.exchange => Some(t),
                _ => None,
            })
            .collect();
        let [request, answer] = authored.as_slice() else {
            anyhow::bail!("expected one message and one note")
        };
        assert_eq!(request.id, message.id);
        assert_eq!(request.text, message.text);
        assert_eq!(request.sequence, sequence);
        assert_eq!(request.mode, Mode::Writer);
        assert_eq!(**answer, draft.written);
        if let Some((target, media)) = &original_mark {
            assert!(!records
                .iter()
                .any(|record| matches!(record, Record::Export(_))));
            assert_eq!(
                records
                    .iter()
                    .filter(|record| matches!(record, Record::Turn(_)))
                    .count(),
                2 + 2 * (index + 1),
                "normalization must not add another conversation turn"
            );
            let [source] = request.sources.as_slice() else {
                anyhow::bail!("marked note requires one regional source");
            };
            assert_eq!(draft.written.sources.as_slice(), [*source]);
            let reference = state.current_reference(Namespace::Source, *source)?;
            let Record::RegionSource(region) = state.exact_reference(&reference)? else {
                anyhow::bail!("marked draft used a nonregional source");
            };
            assert_eq!(&region.target, target);
            assert_eq!(&region.original, media);
            assert_eq!(region.normalization_profile, "fixture");
            assert_eq!(Some(&region.derived.sha256), model.masked_sha256.as_ref());
            if let Some(first) = &marked_source {
                assert_eq!(&reference, first);
            } else {
                assert_eq!(region.turn, request.id);
                marked_source = Some(reference);
            }
        }
    }
    let revision = display
        .and_then(WriterDisplay::draft)
        .context("short draft should be visible")?;
    let command = SAVE;
    if marked {
        let (policy, token) = open()?;
        let binding = bound(&token)?;
        let submitted = submit_native_after_writer(
            reader,
            &policy,
            &binding,
            &observed,
            user(ASK),
            ASK,
            WriterDisplay::Draft(revision),
        )?;
        let proof = SelectedFirstOutputTarget::for_reused_native_fixture(
            &binding,
            &opened,
            observed
                .content_revision
                .as_deref()
                .context("missing saved text")?,
            &observed,
        )?;
        let (scope, prepared, claimed) =
            SharedStockReader::claimed_editor_question(reader, policy, binding, submitted, &proof)?;
        let (visit, notice, draft) =
            scope.check_disabled_reader_notice(&claimed, &prepared, &mut model)?;
        assert_eq!(model.calls, 6);
        let current = reader
            .writer_store()
            .selected_snapshot(reader.scope(), MAX_ITEMS)?
            .context("disabled Reader question missing")?;
        assert_eq!(current.token, claimed);
        let records =
            SelectedDomainProjection::from_snapshot(&current)?.inspect(receipt.conversation)?;
        let mut turns = records.iter().filter_map(|record| match record {
            Record::Turn(turn) if turn.exchange == scope.user().exchange => Some(turn),
            _ => None,
        });
        let question = turns
            .next()
            .context("disabled Reader question was not retained")?;
        assert_eq!(question, scope.user());
        assert_eq!(question.text.as_deref(), Some(ASK));
        assert_eq!(question.outcome, Outcome::Interpreted);
        assert!(
            turns.next().is_none(),
            "disabled Reader published an answer"
        );
        // Reopening the notice restores input, not permission to save
        // the older note. A fresh Submit consumes this exact boundary.
        assert!(notice.draft().is_none());
        let (policy, token) = open()?;
        let binding = bound(&token)?;
        assert!(submit_native_save(
            reader,
            &policy,
            &binding,
            &visit,
            user(command),
            command,
            revision,
        )
        .is_err());
        let next = submit_native_after_writer(
            reader,
            &policy,
            &binding,
            &visit,
            user(&draft),
            &draft,
            notice,
        )?;
        assert_eq!(next.user().text.as_deref(), Some(draft.as_str()));
        assert!(reader
            .reopened_native_display(&visit, &receipt.observed_order, Some(notice))?
            .is_none());
        return Ok(());
    }
    assert_eq!(model.calls, 4);

    let (policy, token) = open()?;
    let binding = bound(&token)?;
    // Only a verified draft can authorize Save. A generated turn is never a failure notice.
    assert!(submit_native_after_writer(
        reader,
        &policy,
        &binding,
        &observed,
        user(REVISE),
        REVISE,
        WriterDisplay::Notice(revision),
    )
    .is_err());
    assert!(
        crate::conversation::selected_reviewed_save::submit_native_save_clarification(
            reader,
            &policy,
            &binding,
            &observed,
            user(command),
            command,
            Some(WriterDisplay::Draft(revision)),
        )
        .is_err()
    );
    let save = submit_native_save(
        reader,
        &policy,
        &binding,
        &observed,
        user(command),
        command,
        revision,
    )?;
    let journal = SelectedNoteExport::from_reviewed(reader, &policy, &binding, &save)?;
    assert_eq!(journal.note().markdown, "24 / 6 = 4");
    let (policy, token) = open()?;
    let binding = bound(&token)?;
    let ask = ABOUT_REVISION;
    let followup = submit_native_after_writer(
        reader,
        &policy,
        &binding,
        &observed,
        user(ask),
        ask,
        WriterDisplay::Draft(revision),
    )?;
    let proof = SelectedFirstOutputTarget::for_reused_native_fixture(
        &binding,
        &opened,
        observed
            .content_revision
            .as_deref()
            .context("missing saved text")?,
        &observed,
    )?;
    let (mut scope, prepared, claimed) =
        SharedStockReader::claimed_editor_question(reader, policy, binding, followup, &proof)?;
    let mut observed = scope.check_reader_after_note(
        (&claimed, &prepared),
        &opened,
        &history,
        &mut model,
        READER_REPLY,
    )?;
    assert_eq!(model.calls, 5);

    // Submit again from the saved Reader answer before exercising failure recovery.
    let (policy, token) = open()?;
    let binding = bound(&token)?;
    let next = submit_native_reader(reader, &policy, &binding, &observed, user(ASK), ASK)?;
    observed.evidence_procedure = "installed-saved-draft-v1".into();
    observed.order_revision = None;
    let proof = SelectedFirstOutputTarget::for_reused_native_fixture(
        &binding,
        &opened,
        observed
            .content_revision
            .as_deref()
            .context("missing saved answer")?,
        &observed,
    )?;
    let (scope, prepared, claimed) =
        SharedStockReader::claimed_editor_question(reader, policy, binding, next, &proof)?;
    assert_eq!(prepared.images.attachments, model.original);
    let (mut saved, mut notice, mut draft) = scope.check_failed_followup(
        &claimed,
        Some(&prepared),
        &mut model,
        crate::conversation::AttemptReason::ProviderFailure,
        false,
    )?;
    assert_eq!(model.calls, 6);
    let current = reader
        .writer_store()
        .selected_snapshot(reader.scope(), MAX_ITEMS)?
        .context("missing failed exchange")?;
    let records =
        SelectedDomainProjection::from_snapshot(&current)?.inspect(receipt.conversation)?;
    let pair: Vec<_> = records
        .iter()
        .filter_map(|record| match record {
            Record::Turn(turn) if turn.exchange == scope.user().exchange => Some(turn),
            _ => None,
        })
        .collect();
    let [question, reply] = pair.as_slice() else {
        anyhow::bail!("expected one failed request and one safe reply")
    };
    assert_eq!(question.text.as_deref(), Some(ASK));
    assert_eq!(question.outcome, crate::conversation::Outcome::Failed);
    let message = "The response service could not complete this request.";
    assert_eq!(reply.text.as_deref(), Some(message));
    assert_eq!(reply.sequence, question.sequence + 1);
    assert!(notice.draft().is_none());
    let mut failed = vec![question.exchange];
    let mut reopened = opened;
    let mut claim_page = |policy, binding, submitted, saved: &SourceObservation| {
        reopened.visit = saved.visit.clone();
        let proof = SelectedFirstOutputTarget::for_reused_native_fixture(
            &binding,
            &reopened,
            saved
                .content_revision
                .as_deref()
                .context("missing saved notice")?,
            saved,
        )?;
        SharedStockReader::claim_editor(reader, policy, binding, submitted, &proof)
    };
    // The next two requests fail at different points, first during encoding,
    // then while reading the selected context. Both keep the saved question.
    for oversized in [true, false] {
        let (policy, token) = open()?;
        let binding = bound(&token)?;
        let submit = |display| {
            submit_native_after_writer(
                reader,
                &policy,
                &binding,
                &saved,
                user(&draft),
                &draft,
                display,
            )
        };
        assert!(submit(WriterDisplay::Notice(revision)).is_err());
        let submitted = submit(notice)?;
        let (scope, token) = claim_page(policy, binding, submitted, &saved)?;
        let following = if oversized {
            assert!(
                scope.editor_context(&claimed).is_err(),
                "accepted an older page write"
            );
            let mut following = scope.editor_context(&token)?;
            assert_eq!(
                following.context.request().text.as_deref(),
                Some(draft.as_str())
            );
            assert_eq!(following.images.attachments, model.original);
            assert!(following
                .context
                .history()
                .iter()
                .all(|turn| !failed.contains(&turn.exchange)));
            assert!(following
                .context
                .history()
                .iter()
                .any(|turn| turn.text.as_deref() == Some(SHORT)));
            let first = following
                .images
                .associations
                .first()
                .context("missing image association")?
                .clone();
            following.images.associations.resize(1024, first);
            Some(following)
        } else {
            None
        };
        (saved, notice, draft) = scope.check_failed_followup(
            &token,
            following.as_ref(),
            &mut model,
            crate::conversation::AttemptReason::RequestFailed,
            false,
        )?;
        failed.push(scope.user().exchange);
        assert_eq!(model.calls, 6, "preparation must not send a request");
    }
    let (policy, token) = open()?;
    let binding = bound(&token)?;
    let resumed = submit_native_after_writer(
        reader,
        &policy,
        &binding,
        &saved,
        user(&draft),
        &draft,
        notice,
    )?;
    let prepared = resumed.context(reader, &policy, &binding)?;
    assert!(prepared
        .context
        .history()
        .iter()
        .all(|turn| !failed.contains(&turn.exchange)));

    // Retain a real answer that cannot be displayed and fills the next
    // request's history budget. The saved-answer notice still accepts Submit.
    let (scope, claim) = claim_page(policy, binding, resumed, &saved)?;
    let long_answer = "x".repeat(24 * 1024);
    let (saved, notice, draft) = scope.check_saved_answer_notice(&claim, &long_answer)?;
    let (policy, token) = open()?;
    let binding = bound(&token)?;
    let submitted = submit_native_after_writer(
        reader,
        &policy,
        &binding,
        &saved,
        user(&draft),
        &draft,
        notice,
    )?;
    let (scope, claim) = claim_page(policy, binding, submitted, &saved)?;
    let (saved, notice, next_draft) = scope.check_failed_followup(
        &claim,
        None,
        &mut model,
        crate::conversation::AttemptReason::RequestFailed,
        true,
    )?;
    assert_eq!(model.calls, 6, "history limit must not send a request");
    let (policy, token) = open()?;
    let binding = bound(&token)?;
    let records = SelectedDomainProjection::from_snapshot(
        &reader
            .writer_store()
            .selected_snapshot(reader.scope(), MAX_ITEMS)?
            .context("missing history-limit exchange")?,
    )?
    .inspect(receipt.conversation)?;
    assert!(records
        .iter()
        .any(|record| matches!(record, Record::Turn(turn)
        if turn.outcome == Outcome::Generated && turn.text.as_deref() == Some(long_answer.as_str())
            && turn.completion.is_none())));
    let mut pair = records.iter().filter_map(|record| match record {
        Record::Turn(turn) if turn.exchange == scope.user().exchange => Some(turn),
        _ => None,
    });
    let question = pair.next().context("missing limited question")?;
    let reply = pair.next().context("missing history-limit notice")?;
    assert!(pair.next().is_none());
    assert_eq!(question.text.as_deref(), Some(draft.as_str()));
    assert_eq!(question.outcome, Outcome::Failed);
    assert!(records
        .iter()
        .any(|record| matches!(record, Record::OutcomeFact(fact)
        if fact.turn == question.id
            && fact.reason == crate::conversation::AttemptReason::RequestFailed)));
    assert_eq!(
        reply.text.as_deref(),
        Some(crate::conversation_feedback::HISTORY_LIMIT)
    );
    let next = submit_native_after_writer(
        reader,
        &policy,
        &binding,
        &saved,
        user(&next_draft),
        &next_draft,
        notice,
    )?;
    assert_eq!(next.user().text.as_deref(), Some(next_draft.as_str()));
    Ok(())
}
