use super::*;
use crate::{
    conversation::{
        notebook::{NotebookFailure, NotebookStage, NotebookStageKind, NotebookStageOutcome},
        selected_reviewed_save::{
            submit_native_after_writer, WriterDisplay, INSTALLED_SAVED_DRAFT,
        },
        Ledger, Mode, Outcome, Record, Role, SelectedBindingInspection, SelectedDomainProjection,
        Turn,
    },
    workflow::{
        resident_source::{
            tests::{bound_writer_fixture_in_session, BoundFixtureSession},
            SelectedFirstOutputTarget,
        },
        saved_notebook::with_fixture_paths,
        FirstAnswerFixture, SharedStockReader,
    },
    writer::notebook::selected::AcquiredOutcome,
};
use serde_json::Value;
use std::{
    cell::{Cell, RefCell},
    rc::Rc,
};

const REQUEST: &str = "Make a note from this whole notebook.";
const SAVE: &str = "Save a note from this whole notebook.";
const SEPARATE: &str = "Save a separate note from this whole notebook.";
const DRAFT: &str = "# Study note\n\nThe first and last examples agree.";
const SHORT: &str = "# Summary\n\nBoth agree.";
const INVALID: &str = "No title or body separator.";

enum NotebookInput<'a> {
    Handwriting(PathBuf, &'a dyn Fn(Uuid) -> Result<()>, Value),
    Revision(Uuid, &'a str, &'a str),
}

struct NotebookModel<'a> {
    source: NotebookInput<'a>,
    calls: &'a Cell<usize>,
    failure: Option<NotebookStageKind>,
    markdown: &'a str,
    payload: Value,
    images: usize,
}

impl LLMEngine for NotebookModel<'_> {
    fn guarded_timeout(&self) -> Option<Duration> {
        Some(Duration::from_secs(1))
    }
    fn add_text_content(&mut self, text: &str) {
        if let Ok(value) = serde_json::from_str::<Value>(text) {
            self.payload = value;
        }
    }
    fn add_image_content(&mut self, _: &str) {
        self.images += 1;
    }
    fn clear_content(&mut self) {
        self.payload = Value::Null;
        self.images = 0;
    }
    fn execute(&mut self) -> Result<String> {
        panic!("unguarded notebook submission")
    }
    fn execute_with_handoff(
        &mut self,
        progress: &mut dyn FnMut() -> Result<()>,
        handoff: &mut ModelHandoff<'_>,
    ) -> Result<String> {
        progress()?;
        let call = self.calls.get();
        handoff(&mut || {
            self.calls.set(call + 1);
            Ok(())
        })?;
        let input = &self.payload;
        match &self.source {
            NotebookInput::Handwriting(observed, opened, route) => {
                if call == 0 {
                    opened(std::fs::read_to_string(observed)?.parse()?)?;
                    return Ok(route.to_string());
                }
                if call == 2 {
                    assert_eq!(input["request"], route["request"]);
                }
            }
            NotebookInput::Revision(archive, prior, request) => {
                assert_eq!(self.images, 0);
                assert_eq!(input["request"], *request);
                if matches!(call, 4 | 7) {
                    return Ok(r#"{"kind":"conversation-refinement"}"#.into());
                }
                assert_eq!(input["source_provenance"]["archive_id"], json!(archive));
                assert_eq!(input["selected_draft"], *prior);
            }
        }
        match call {
            1 => {
                assert_eq!(input["protocol"], "writer-notebook-page-evidence-v1");
                assert_eq!(input["pages"], json!([1, 3]));
                assert_eq!(self.images, 2);
                Ok(json!({"pages":[
                    {"page":1,"status":"readable","writing":"First example","visual_observation":""},
                    {"page":3,"status":"readable","writing":"Last example","visual_observation":""}
                ]}).to_string())
            }
            2 | 5 | 8 => {
                let parts = &input["chunk"]["authoritative"];
                assert_eq!(parts[0]["text"], "First example");
                assert_eq!(parts[1]["text"], "Last example");
                if self.failure == Some(NotebookStageKind::Map) {
                    anyhow::bail!("map provider unavailable");
                }
                Ok("Both examples agree.".into())
            }
            3 | 6 | 9 => {
                assert_eq!(
                    input["ordered_map_results"][0]["text"],
                    "Both examples agree."
                );
                let reply = if self.failure == Some(NotebookStageKind::Reduce) {
                    INVALID
                } else {
                    self.markdown
                };
                Ok(reply.into())
            }
            _ => panic!("unexpected notebook submission"),
        }
    }
}

fn notebook_turns(records: &[Record]) -> Vec<&Turn> {
    records
        .iter()
        .filter_map(|record| match record {
            Record::Turn(turn) => Some(turn),
            Record::Export(_) => panic!("notebook draft triggered an export"),
            _ => None,
        })
        .collect()
}

#[test]
fn shared_whole_notebook_drafts_only_from_complete_saved_originals() -> Result<()> {
    // Valid notebook Markdown can exceed the editor's 16 KiB insertion limit.
    let large = format!("{DRAFT}\n\n{}", "x".repeat(16_384));
    let visible = format!("{DRAFT}\n\n{}", long_note_body());
    for (prompt, complete, failure, markdown) in [
        (REQUEST, true, None, visible.as_str()),
        (REQUEST, true, None, large.as_str()),
        (REQUEST, false, None, DRAFT),
        (SAVE, true, None, DRAFT),
        (SEPARATE, true, None, DRAFT),
        (SAVE, true, Some(NotebookStageKind::Map), DRAFT),
        (SEPARATE, true, Some(NotebookStageKind::Reduce), DRAFT),
    ] {
        let oversized = markdown == large;
        let editing = markdown == visible;
        let export = prompt != REQUEST;
        let route = if export {
            json!({"intent":"writer-export-whole-notebook","request":prompt,"separate_note":prompt == SEPARATE})
        } else {
            json!({"intent":"writer-whole-notebook","request":prompt})
        };
        let SharedReaderFixture {
            store,
            document,
            scope,
            path,
            group_binding,
            storage,
            ..
        } = if export {
            shared_reader_fixture_with_settings(
                json!({"reader_enabled":true,"writer_enabled":true,"export_destination":"capacities"}),
                false,
            )?
        } else {
            shared_reader_fixture_with_writer(true)?
        };
        let [first, last] = [Uuid::new_v4(), Uuid::new_v4()];
        let root = storage.0.join("xochitl");
        let scenes = root.join(document.to_string());
        let templates = storage.0.join("templates");
        files::directory(&scenes)?;
        files::directory(&templates)?;
        files::atomic_json(
            &templates.join("templates.json"),
            &json!({"templates":[{"filename":"Blank"}]}),
        )?;
        files::atomic(&scenes.join(format!("{first}.rm")), STOCK_INK)?;
        if complete {
            files::atomic(
                &scenes.join(format!("{last}.rm")),
                include_bytes!(concat!(
                    env!("CARGO_MANIFEST_DIR"),
                    "/tests/fixtures/notebook-ink/edits.rm"
                )),
            )?;
        }
        let reader = Arc::new(SelectedAdmission::new(store.clone(), scope.clone())?);
        let (policy, token) = ReaderPreferences::from_binding(
            store.clone(),
            path.clone(),
            &reader,
            Instant::now(),
            group_binding.clone(),
            |_| panic!("unexpected transport"),
        )?;
        if export {
            assert_eq!(
                policy.config().export_destination(),
                crate::config::product::ExportDestination::Capacities
            );
            assert!(policy.config().capacities_export.is_none());
        }
        let writes = Rc::new(RefCell::new(Vec::new()));
        let saved = Rc::new(RefCell::new(Vec::new()));
        let notice = Rc::new(RefCell::new(None));
        let output = FirstAnswerFixture {
            writes: writes.clone(),
            saved: Some(saved.clone()),
            notice: (failure.is_some() || oversized).then(|| notice.clone()),
            early_draft: editing.then_some(UNSENT_WRITER_REVISION),
            depart_during_question: false,
            save_question_on_departure: false,
            progress_events: None,
        };
        let target = Cell::new(None);
        let calls = Cell::new(0);
        let opened = |buddy| {
            assert_eq!(writes.borrow().as_slice(), [FIRST_PAGE_HEADING]);
            target.set(Some(buddy));
            // The editor has inserted Buddy in the middle. Only the originals have saved ink.
            let rows: Vec<_> = [first, buddy, last]
                .into_iter()
                .zip(["a", "b", "c"])
                .map(|(id, idx)| json!({"id":id,"idx":{"value":idx},"template":{"value":"Blank"}}))
                .collect();
            files::atomic_json(
                &root.join(format!("{document}.content")),
                &json!({
                    "fileType":"notebook","formatVersion":2,"pageCount":3,"orientation":"portrait",
                    "cPages":{"pages":rows,"lastOpened":{"value":buddy}}
                }),
            )
        };
        let model = |source, markdown| NotebookModel {
            source,
            calls: &calls,
            failure,
            markdown,
            payload: Value::Null,
            images: 0,
        };
        let result = with_fixture_paths(&root, &templates, || {
            bound_writer_fixture_in_session(
                reader,
                policy,
                token,
                document,
                &[first, last],
                output,
                &mut BoundFixtureSession::default(),
                |observed| {
                    model(
                        NotebookInput::Handwriting(observed, &opened, route),
                        markdown,
                    )
                },
            )
        });
        let answer = if let Some(kind) = failure {
            result?;
            assert_eq!(
                calls.get(),
                if kind == NotebookStageKind::Map { 3 } else { 4 }
            );
            assert_eq!(writes.borrow().len(), 2);
            crate::conversation_feedback::draft_failure_message().to_owned()
        } else if complete {
            result?;
            assert_eq!(calls.get(), 4);
            let mut body = markdown.strip_prefix("# ").unwrap().to_owned();
            if export {
                // This status is reached only after preparing the selected notebook journal.
                body.push_str("\n\nDraft saved. The configured note destination is unavailable.");
            }
            body
        } else {
            let error = result.expect_err("partial notebook produced a draft");
            assert!(
                format!("{error:#}").contains("complete ordered coverage"),
                "{error:#}"
            );
            assert_eq!(calls.get(), 1);
            String::from("I couldn't read the entire notebook. No note was made.")
        };
        let expected = if oversized {
            format!("{FIRST_PAGE_HEADING}Full draft saved in Buddy history.\n")
        } else {
            format!("{FIRST_PAGE_HEADING}Q: {prompt}\n\nA: {answer}\n")
        };
        assert_eq!(writes.borrow().concat(), expected);
        let first_save = saved.borrow().concat();
        if editing {
            assert_eq!(
                first_save,
                expected.replacen("\n\n", &format!("\n{UNSENT_WRITER_REVISION}\n"), 1)
            );
        } else {
            assert_eq!(first_save, expected);
        }
        let paths = store.paths.clone();
        drop(store);
        let reopened = Store::open(paths)?;
        let selected = reopened.selected_snapshot(&scope, MAX_ITEMS)?.unwrap();
        let projection = SelectedDomainProjection::from_snapshot(&selected)?;
        let buddy = target.get().context("conversation was never opened")?;
        let Some((_, Some(Record::Binding(binding)))) =
            projection.head(Namespace::Conversation, Ledger::binding_id(document, buddy))
        else {
            anyhow::bail!("missing notebook binding")
        };
        assert_eq!(binding.receipt.observed_order, [first, buddy, last]);
        let records = projection.inspect(binding.conversation)?;
        let turns = notebook_turns(&records);
        if !complete {
            assert!(turns.is_empty());
            continue;
        }
        let request = turns.first().context("missing Writer request")?;
        assert_eq!(request.role, Role::User);
        assert_eq!(request.text.as_deref(), Some(prompt));
        if let Some(kind) = failure {
            assert_eq!(turns.len(), 1);
            assert_eq!(request.mode, Mode::Writer);
            assert_eq!(request.outcome, Outcome::Interpreted);
            let (reason, output) = match kind {
                NotebookStageKind::Map => (NotebookFailure::Provider, None),
                NotebookStageKind::Reduce => (NotebookFailure::InvalidOutput, Some(INVALID)),
            };
            let id = NotebookStage::identity(request.exchange, kind, 0);
            let Some((head, Some(Record::NotebookStage(stage)))) =
                projection.head(Namespace::Conversation, id)
            else {
                anyhow::bail!("missing failed notebook stage")
            };
            assert_eq!(stage.outcome, Some(NotebookStageOutcome::Failed));
            assert_eq!(stage.failure, Some(reason));
            assert_eq!(stage.output.as_deref(), output);
            let armed = notice
                .take()
                .context("notebook failure did not arm input")?;
            let reader = SelectedAdmission::new(Arc::new(reopened), scope)?;
            check_shared_writer_notice_return(
                &reader,
                path,
                group_binding,
                &binding.receipt,
                (WriterDisplay::Notice(head.revision_id), None),
                &armed,
                &expected,
            )?;
            continue;
        }
        let [_, draft] = turns.as_slice() else {
            anyhow::bail!("expected one Writer exchange")
        };
        assert_eq!(draft.exchange, request.exchange);
        assert_eq!(draft.mode, Mode::Writer);
        assert_eq!(draft.role, Role::Assistant);
        assert_eq!(draft.outcome, Outcome::Generated);
        assert_eq!(draft.text.as_deref(), Some(markdown));
        let [id] = draft.sources.as_slice() else {
            anyhow::bail!("expected a single notebook source")
        };
        let Some((_, Some(Record::ArchivedNormalizedSource(archive)))) =
            projection.head(Namespace::Source, *id)
        else {
            anyhow::bail!("missing complete notebook source")
        };
        assert_eq!(archive.turn, request.id);
        assert_eq!(request.sources, draft.sources);
        let source = archive.load(&reopened)?;
        let units = &source.document().units;
        assert_eq!(
            units
                .iter()
                .map(|u| (u.page, u.text.as_str()))
                .collect::<Vec<_>>(),
            [(Some(1), "First example"), (Some(3), "Last example")]
        );
        if export {
            continue;
        }
        let head = projection.current_reference(Namespace::Conversation, draft.id)?;
        let archived = projection.current_reference(Namespace::Source, *id)?;
        let reader = SelectedAdmission::new(Arc::new(reopened), scope)?;
        let history = expected.strip_prefix(FIRST_PAGE_HEADING).unwrap();
        let mut transcript = history.to_owned();
        let mut failure_notice = None;
        let (user, revised) = loop {
            let (policy, token) = ReaderPreferences::from_editor_binding(
                reader.writer_store().clone(),
                path.clone(),
                &reader,
                Instant::now(),
                group_binding.clone(),
                |_| panic!("unexpected transport"),
            )?;
            let SelectedBindingInspection::HistoricalCandidate(binding) =
                reader.inspect_buddy_binding(&token, draft.conversation, document, buddy)?
            else {
                anyhow::bail!("missing selected notebook binding")
            };
            let (mut visit, display, text, reply) =
                if let Some((visit, revision)) = failure_notice.take() {
                    (
                        visit,
                        WriterDisplay::Notice(revision),
                        "Try again, keep only the conclusion.",
                        SHORT,
                    )
                } else if oversized {
                    let (saved, armed) = notice
                        .take()
                        .context("saved notebook notice did not arm input")?;
                    let (visit, revision) = SharedStockReader::check_shared_notice_return(
                        &reader,
                        &binding,
                        saved,
                        history,
                        UNSENT_WRITER_REVISION,
                    )?;
                    assert_eq!(armed, revision);
                    let display = WriterDisplay::saved_writer_notice(head.revision_id);
                    assert!(display == WriterDisplay::Notice(revision));
                    (visit, display, UNSENT_WRITER_REVISION, INVALID)
                } else {
                    let visit = SharedStockReader::check_shared_writer_return(
                        &reader,
                        &binding,
                        head.revision_id,
                        &first_save,
                        UNSENT_WRITER_REVISION,
                    )?;
                    (
                        visit,
                        WriterDisplay::Draft(head.revision_id),
                        UNSENT_WRITER_REVISION,
                        SHORT,
                    )
                };
            let user = writer_followup(draft.conversation, draft.updated_ms, text);
            let submit = |display| {
                submit_native_after_writer(
                    &reader,
                    &policy,
                    &binding,
                    &visit,
                    user.clone(),
                    text,
                    display,
                )
            };
            assert!(submit(WriterDisplay::Notice(Uuid::new_v4())).is_err());
            let submitted = submit(display)?;
            let retained = submitted.draft().context("lost notebook draft")?;
            assert_eq!(retained.turn, head);
            assert_eq!(retained.source, archived);
            let cleared = digest(format!("{FIRST_PAGE_HEADING}{transcript}").as_bytes());
            visit.evidence_procedure = INSTALLED_SAVED_DRAFT.into();
            visit.content_revision = Some(cleared.clone());
            let opened = editor_selection(&binding, &visit)?;
            let proof = SelectedFirstOutputTarget::for_editor_submit(
                &binding, &opened, &cleared, &visit, &submitted,
            )?;
            let previous = transcript.clone();
            let (result, armed) = SharedStockReader::check_notebook_refinement(
                &reader,
                policy,
                *binding,
                submitted,
                (&proof, &opened, &mut transcript),
                &mut model(NotebookInput::Revision(*id, markdown, text), reply),
            )?;
            match result {
                AcquiredOutcome::Failed(stage) => {
                    assert_eq!(reply, INVALID);
                    assert_eq!(calls.get(), 7);
                    let message = crate::conversation_feedback::draft_failure_message();
                    assert_eq!(transcript, format!("Q: {text}\n\nA: {message}\n{history}"));
                    failure_notice = Some((
                        armed.context("failed revision did not arm input")?,
                        stage.revision,
                    ));
                }
                AcquiredOutcome::Draft(revised) => {
                    assert_eq!(reply, SHORT);
                    assert_eq!(
                        transcript,
                        format!("Q: {text}\n\nA: Summary\n\nBoth agree.\n{previous}")
                    );
                    break (user, revised);
                }
            }
        };
        assert_eq!(calls.get(), if oversized { 10 } else { 7 });

        let current = reader
            .writer_store()
            .selected_snapshot(reader.scope(), MAX_ITEMS)?
            .unwrap();
        assert_eq!(current.token, revised.token);
        let projection = SelectedDomainProjection::from_snapshot(&current)?;
        let records = projection.inspect(draft.conversation)?;
        let after = notebook_turns(&records);
        let [original, prior, failed @ .., revision, answer] = after.as_slice() else {
            anyhow::bail!("expected one new notebook exchange")
        };
        assert_eq!((original, prior), (request, draft));
        assert_eq!(failed.len(), usize::from(oversized));
        if let [attempt] = failed {
            assert_eq!(attempt.text.as_deref(), Some(UNSENT_WRITER_REVISION));
            assert_eq!(attempt.correction_of, Some(draft.id));
            assert_ne!(attempt.exchange, user.exchange);
        }
        assert_eq!(revision.id, user.id);
        assert_eq!(revision.mode, Mode::Writer);
        assert_eq!(revision.text, user.text);
        assert_eq!(revision.correction_of, Some(draft.id));
        assert_eq!(revision.sources, draft.sources);
        assert_eq!(*answer, &revised.written);
        assert_eq!(revised.written.exchange, user.exchange);
        assert_eq!(revised.written.text.as_deref(), Some(SHORT));
        assert_eq!(revised.written.sources, draft.sources);
    }
    Ok(())
}
