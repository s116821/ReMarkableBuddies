use super::*;
use crate::{
    conversation::{
        notebook::{NotebookFailure, NotebookStage, NotebookStageKind, NotebookStageOutcome},
        selected_reviewed_save::WriterDisplay,
        Ledger, Mode, Outcome, Record, Role, SelectedDomainProjection,
    },
    workflow::{
        resident_source::tests::{bound_writer_fixture_in_session, BoundFixtureSession},
        saved_notebook::with_fixture_paths,
        FirstAnswerFixture,
    },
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
const INVALID: &str = "No title or body separator.";

struct NotebookModel<'a> {
    observed: PathBuf,
    opened: &'a dyn Fn(Uuid) -> Result<()>,
    calls: &'a Cell<usize>,
    failure: Option<NotebookStageKind>,
    markdown: &'a str,
    route: Value,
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
        match call {
            0 => {
                (self.opened)(std::fs::read_to_string(&self.observed)?.parse()?)?;
                Ok(self.route.to_string())
            }
            1 => {
                assert_eq!(input["protocol"], "writer-notebook-page-evidence-v1");
                assert_eq!(input["pages"], json!([1, 3]));
                assert_eq!(self.images, 2);
                Ok(json!({"pages":[
                    {"page":1,"status":"readable","writing":"First example","visual_observation":""},
                    {"page":3,"status":"readable","writing":"Last example","visual_observation":""}
                ]}).to_string())
            }
            2 => {
                assert_eq!(input["request"], self.route["request"]);
                let parts = &input["chunk"]["authoritative"];
                assert_eq!(parts[0]["text"], "First example");
                assert_eq!(parts[1]["text"], "Last example");
                if self.failure == Some(NotebookStageKind::Map) {
                    anyhow::bail!("map provider unavailable");
                }
                Ok("Both examples agree.".into())
            }
            3 => {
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

#[test]
fn shared_whole_notebook_drafts_only_from_complete_saved_originals() -> Result<()> {
    // Valid notebook Markdown can exceed the editor's 16 KiB insertion limit.
    let large = format!("{DRAFT}\n\n{}", "x".repeat(16_384));
    for (prompt, complete, failure, markdown) in [
        (REQUEST, true, None, DRAFT),
        (REQUEST, true, None, large.as_str()),
        (REQUEST, false, None, DRAFT),
        (SAVE, true, None, DRAFT),
        (SEPARATE, true, None, DRAFT),
        (SAVE, true, Some(NotebookStageKind::Map), DRAFT),
        (SEPARATE, true, Some(NotebookStageKind::Reduce), DRAFT),
    ] {
        let oversized = markdown == large;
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
            early_draft: None,
            depart_during_question: false,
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
        let result = with_fixture_paths(&root, &templates, || {
            bound_writer_fixture_in_session(
                reader,
                policy,
                token,
                document,
                &[first, last],
                output,
                &mut BoundFixtureSession::default(),
                |observed| NotebookModel {
                    observed,
                    opened: &opened,
                    calls: &calls,
                    failure,
                    markdown,
                    route,
                    payload: Value::Null,
                    images: 0,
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
            let mut body = String::from("Study note\n\nThe first and last examples agree.");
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
        assert_eq!(saved.borrow().concat(), expected);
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
        assert!(!records
            .iter()
            .any(|record| matches!(record, Record::Export(_))));
        let turns: Vec<_> = records
            .iter()
            .filter_map(|record| match record {
                Record::Turn(turn) => Some(turn),
                _ => None,
            })
            .collect();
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
        if oversized {
            let armed = notice
                .take()
                .context("saved notebook notice did not arm input")?;
            let head = projection.current_reference(Namespace::Conversation, draft.id)?;
            let reader = SelectedAdmission::new(Arc::new(reopened), scope)?;
            check_shared_writer_notice_return(
                &reader,
                path,
                group_binding,
                &binding.receipt,
                (WriterDisplay::saved_writer_notice(head.revision_id), None),
                &armed,
                &expected,
            )?;
        }
    }
    Ok(())
}
