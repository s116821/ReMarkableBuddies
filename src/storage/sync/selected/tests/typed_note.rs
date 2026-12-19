//! One shared Reader conversation, using scripted model replies and page observations.
use super::*;
use crate::{
    conversation::{
        selected_note_export::SelectedNoteExport,
        selected_reviewed_save::{
            submit_native_after_writer, submit_native_reader, submit_native_save, WriterDisplay,
        },
        BindingReceipt, Mode, Record, SelectedBindingInspection, SelectedDomainProjection,
        SourceObservation, Turn,
    },
    storage::selection::SelectionToken,
    workflow::{resident_source::SelectedFirstOutputTarget, SharedStockReader},
};
use remarkable_open_sdk::{native_adapter::ReaderFacts, PageKey, Uuid as PageUuid};

const GENERATE: &str = "Make a note from that explanation";
const REVISE: &str = "Shorten that note";
const ASK: &str = "What operation did you use?";
const DRAFT: &str = "# Division\n\nTwenty-four divided by six is four.";
const SHORT: &str = "# Division\n\n24 / 6 = 4";

#[derive(Default)]
struct NoteModel {
    calls: usize,
    parts: Vec<String>,
    images: Vec<String>,
    original: Vec<String>,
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
        handoff(&mut || {
            self.calls += 1;
            if index == 0 {
                assert!(!self.images.is_empty());
                self.original.clone_from(&self.images);
            }
            assert_eq!(self.images, self.original);
            let part = self
                .parts
                .iter()
                .find_map(|part| {
                    serde_json::from_str::<serde_json::Value>(part)
                        .ok()
                        .filter(|p| p.get("request").is_some())
                })
                .context("missing verbatim request")?;
            if index == 4 {
                assert_eq!(part["request"], ASK);
                return Ok(());
            }
            assert_eq!(part["request"], if index < 2 { GENERATE } else { REVISE });
            assert_eq!(part["history"][0]["text"], "24 / 6");
            assert_eq!(part["history"][1]["text"], "About: arithmetic\n4");
            if index >= 2 {
                assert_eq!(part["history"][2]["text"], GENERATE);
                assert_eq!(part["history"][3]["text"], DRAFT);
            }
            if index == 3 {
                assert_eq!(part["selected_draft"], DRAFT);
            }
            Ok(())
        })?;
        Ok(match index {
            0 => r#"{"kind":"conversation-draft"}"#,
            1 => DRAFT,
            2 => r#"{"kind":"conversation-refinement"}"#,
            3 => SHORT,
            4 => anyhow::bail!("sensitive provider detail"),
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
    let mut revision = None;
    for (text, markdown) in [(GENERATE, DRAFT), (REVISE, SHORT)] {
        let (policy, token) = open()?;
        let binding = bound(&token)?;
        let message = user(text);
        let submitted = match revision {
            Some(prior) => submit_native_after_writer(
                reader,
                &policy,
                &binding,
                &observed,
                message.clone(),
                text,
                WriterDisplay::Draft(prior),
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
        let draft = SharedStockReader::check_typed_note(
            reader,
            policy,
            binding,
            submitted,
            &proof,
            &mut model,
            revision.is_some(),
        )?;
        assert_eq!(draft.written.text.as_deref(), Some(markdown));
        assert_eq!(draft.written.sequence, sequence + 1);
        revision = Some(draft.turn.revision_id);
        observed.content_revision = Some(digest(markdown.as_bytes()));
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
    }
    assert_eq!(model.calls, 4);

    let (policy, token) = open()?;
    let binding = bound(&token)?;
    let command = "save that note";
    let revision = revision.context("revision absent")?;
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
    let ask = ASK;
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
    let (scope, prepared, claimed) =
        SharedStockReader::claimed_editor_question(reader, policy, binding, followup, &proof)?;
    assert_eq!(prepared.images.attachments, model.original);
    assert!(prepared
        .context
        .history()
        .iter()
        .any(|turn| turn.text.as_deref() == Some(SHORT)));

    let failed = scope.check_failed_followup(&claimed, &prepared, &mut model)?;
    assert_eq!(model.calls, 5);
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
    observed.content_revision = Some(digest(message.as_bytes()));
    let (policy, token) = open()?;
    let binding = bound(&token)?;
    let next = "Give another example";
    let submit = |revision| {
        submit_native_after_writer(
            reader,
            &policy,
            &binding,
            &observed,
            user(next),
            next,
            WriterDisplay::Notice(revision),
        )
    };
    assert!(submit(revision).is_err());
    let following = submit(failed)?.context(reader, &policy, &binding)?;
    assert_eq!(following.context.request().text.as_deref(), Some(next));
    assert_eq!(following.images.attachments, model.original);
    assert!(following
        .context
        .history()
        .iter()
        .all(|turn| turn.exchange != question.exchange));
    assert!(following
        .context
        .history()
        .iter()
        .any(|turn| turn.text.as_deref() == Some(SHORT)));
    Ok(())
}
