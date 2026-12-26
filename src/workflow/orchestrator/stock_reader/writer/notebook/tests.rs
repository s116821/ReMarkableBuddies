use super::super::super::submission::{parse, NoteAction, Routed};
use super::*;
use crate::{
    conversation::{target_source::tests::Fixture, BindingReceipt, Outcome, Record},
    retrieval::notebook::saved_render::{render_stock_notebook_page, tests::scene},
    storage::{Namespace, Store, StorePaths, Uuid},
    workflow::{saved_notebook::with_fixture_paths, selected_backend::RefusingBackend, Workflow},
    writer_flow::tests::Destination,
};
use remarkable_open_sdk::{native_adapter::ReaderFacts, PageKey, Uuid as NativeUuid};
use serde_json::{json, Value};
use std::{
    collections::VecDeque,
    fs::{DirBuilder, OpenOptions},
    io::Write,
    os::unix::fs::{DirBuilderExt, OpenOptionsExt},
    path::Path,
    sync::Arc,
    time::Duration,
};

const INK: &[u8] = include_bytes!("../../../../../../tests/fixtures/notebook-ink/pens-small.rm");
const REQUEST: &str = "Make and save one study note from the whole notebook.";
const DRAFT: &str = "# Notebook study note\n\nThe last page covers the closing example.";

#[derive(Default)]
struct Model {
    text: Vec<String>,
    images: usize,
    seen: Vec<(Vec<String>, usize)>,
    replies: VecDeque<String>,
}

impl LLMEngine for Model {
    fn guarded_timeout(&self) -> Option<Duration> {
        Some(Duration::from_secs(2))
    }

    fn execute_with_handoff(
        &mut self,
        progress: &mut dyn FnMut() -> Result<()>,
        handoff: &mut crate::llm::ModelHandoff<'_>,
    ) -> Result<String> {
        progress()?;
        let mut result = None;
        handoff(&mut || {
            result = Some(self.execute());
            Ok(())
        })?;
        result.context("stock notebook request never reached the model")?
    }
    fn clear_content(&mut self) {
        self.text.clear();
        self.images = 0;
    }

    fn add_text_content(&mut self, text: &str) {
        self.text.push(text.into());
    }

    fn add_image_content(&mut self, _: &str) {
        self.images += 1;
    }

    fn execute(&mut self) -> Result<String> {
        self.seen.push((self.text.clone(), self.images));
        self.replies.pop_front().context("unexpected model call")
    }
}

fn private_write(path: &Path, bytes: &[u8]) -> Result<()> {
    OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(path)?
        .write_all(bytes)?;
    Ok(())
}

#[test]
fn stock_whole_notebook_batches_saved_originals_and_refuses_unreadable_tail() -> Result<()> {
    for unreadable_tail in [false, true] {
        exercise(unreadable_tail)?;
    }
    Ok(())
}

fn exercise(unreadable_tail: bool) -> Result<()> {
    let files = Fixture(std::env::temp_dir().join(format!("stock-notebook-{}", Uuid::new_v4())));
    let config: crate::config::Config = serde_json::from_value(json!({
        "paths": StorePaths {
            data: files.0.join("data"),
            cache: files.0.join("cache"),
            credentials: files.0.join("credentials"),
        },
        "product_settings": {
            "reader_enabled": false,
            "writer_enabled": true,
            "export_destination": "mem",
        },
    }))?;
    let ledger = Ledger::new(Arc::new(Store::open_source_target_startup(&config)?));
    let conversation = Uuid::new_v4();
    let operation = Uuid::new_v4();
    ledger.create(conversation, Uuid::new_v4(), 1)?;
    let mut receipt: BindingReceipt = serde_json::from_slice(include_bytes!(
        "../../../../../../tests/fixtures/binding-v1.json"
    ))?;
    let pages = [
        receipt.source.page,
        receipt.observed_page,
        Uuid::new_v4(),
        Uuid::new_v4(),
        Uuid::new_v4(),
        Uuid::new_v4(),
    ];
    receipt.conversation = conversation;
    receipt.evidence_origin = super::super::PROCEDURE.into();
    receipt.source.evidence_procedure = receipt.evidence_origin.clone();
    receipt.source.capability_revision = receipt.evidence_origin.clone();
    receipt.expected_order = [pages[0], pages[2], pages[3], pages[4], pages[5]].into();
    receipt.observed_order = pages.into();
    let source = receipt.source.clone();
    ledger.bind(
        receipt.operation,
        ledger.expected(Namespace::Conversation, conversation)?,
        Default::default(),
        receipt,
    )?;
    let root = files.0.join("xochitl");
    let templates = files.0.join("templates");
    let scenes = root.join(source.document.to_string());
    for dir in [&root, &templates, &scenes] {
        DirBuilder::new().mode(0o700).create(dir)?;
    }
    let rows: Vec<_> = pages
        .iter()
        .zip(["a", "b", "c", "d", "e", "f"])
        .map(|(page, idx)| {
            let paper = if idx == "d" {
                "P Lines medium"
            } else {
                "Blank"
            };
            json!({"id": page, "idx": {"value": idx}, "template": {"value": paper}})
        })
        .collect();
    private_write(
        &root.join(format!("{}.content", source.document)),
        &serde_json::to_vec(&json!({
            "fileType": "notebook", "formatVersion": 2, "pageCount": pages.len(),
            "orientation": "portrait", "cPages": {"pages": rows, "lastOpened": {"value": pages[1]}},
        }))?,
    )?;
    private_write(
        &templates.join("templates.json"),
        br#"{"templates":[{"filename":"Blank"},{"filename":"P Lines medium"}]}"#,
    )?;
    // RM2 3.29 registers Blank without a background file.
    private_write(
        &templates.join("P Lines medium.template"),
        br#"{"formatVersion":1,"orientation":"portrait","items":[{"type":"group","boundingBox":{"height":70}}]}"#,
    )?;
    let blank = scene(None);
    for (index, page) in pages.iter().enumerate() {
        let bytes = match index {
            1 => continue, // A ledger-confirmed Buddy page supplies no OCR input.
            2 => blank.as_slice(),
            _ => INK,
        };
        private_write(&scenes.join(format!("{page}.rm")), bytes)?;
    }
    let native_id = |id: Uuid| NativeUuid::parse(&id.to_string()).expect("fixture UUID");
    let facts = ReaderFacts::new(
        PageKey {
            document: native_id(source.document),
            page: native_id(source.page),
        },
        pages.map(native_id).to_vec(),
    )
    .map_err(|error| anyhow::anyhow!("fixture page facts: {error:?}"))?;

    let leading = "Opening example. ".repeat(1_200);
    let trailing = "Closing example. ".repeat(1_200);
    let first = json!({"pages": [
        {"page": 1, "status": "readable", "writing": leading, "visual_observation": ""},
        {"page": 3, "status": "blank", "writing": "", "visual_observation": ""},
        {"page": 4, "status": "readable", "writing": "Middle example.", "visual_observation": ""},
        {"page": 5, "status": "readable", "writing": "Another example.", "visual_observation": ""}
    ]});
    let last = if unreadable_tail {
        json!({"pages": [{"page": 6, "status": "unreadable", "writing": "", "visual_observation": ""}]})
    } else {
        json!({"pages": [{"page": 6, "status": "readable", "writing": trailing, "visual_observation": ""}]})
    };
    let mut model = Model {
        replies: [first.to_string(), last.to_string()].into(),
        ..Model::default()
    };
    if !unreadable_tail {
        model
            .replies
            .extend(["Opening summary.", "Closing summary.", DRAFT].map(str::to_owned));
    }
    let destination = Arc::new(Destination::default());
    let mut dispatch =
        Dispatch::local(&config, &ledger)?.with_regional_writer_model("fixture".into());
    dispatch.test_note_destination = Some(destination.clone());
    let Routed::Note {
        request,
        guidance,
        action: NoteAction::Notebook {
            export: Some(export),
        },
    } = parse(
        &json!({
            "intent": "writer-export-whole-notebook",
            "request": REQUEST,
            "separate_note": false,
        })
        .to_string(),
    )?
    else {
        anyhow::bail!("expected a routed whole-notebook save");
    };
    assert_eq!(request, REQUEST);
    let input = DraftInput {
        conversation,
        operation,
        answer_page: pages[1],
        expected_root: ledger.expected(Namespace::Conversation, conversation)?,
        source: &source,
        page_number: 1,
        png: render_stock_notebook_page(INK, None, None)?,
        request,
        guidance,
        handwriting: None,
    };
    let workflow = Workflow::with_device(Box::new(RefusingBackend::with_owned_fixture()), false);
    let mut orchestrator = Orchestrator::new(workflow, model, ledger);
    let result = with_fixture_paths(&root, &templates, || {
        run(
            &mut orchestrator,
            &dispatch,
            input,
            Some(export),
            &facts,
            Instant::now() + Duration::from_secs(90),
            &mut || Ok(()),
        )
    });
    let seen = &orchestrator.llm.seen;
    assert_eq!(
        seen.iter().map(|(_, images)| *images).collect::<Vec<_>>(),
        if unreadable_tail {
            &[4, 1][..]
        } else {
            &[4, 1, 0, 0, 0][..]
        },
    );
    assert!(orchestrator.llm.replies.is_empty());
    for ((text, _), expected) in seen.iter().zip([json!([1, 3, 4, 5]), json!([6])]) {
        let manifest: Value = serde_json::from_str(&text[1])?;
        assert_eq!(manifest["protocol"], "writer-notebook-page-evidence-v1");
        assert_eq!(manifest["pages"], expected);
    }

    let draft_id = if unreadable_tail {
        let error = result
            .err()
            .context("unreadable final batch published a draft")?;
        assert!(
            format!("{error:#}").contains("notebook page unreadable"),
            "{error:#}"
        );
        assert_eq!(destination.counts(), (0, 0, 0));
        None
    } else {
        let (selected, status) = result?;
        assert_eq!(status, Some("Saved to your configured note destination."));
        assert!(seen[2..4]
            .iter()
            .any(|(text, _)| text.join("\n").contains("Closing example.")));
        assert_eq!(destination.counts(), (1, 1, 1));
        Some(selected.draft_value()?.id)
    };
    drop((orchestrator, dispatch));

    let reopened = Ledger::new(Arc::new(Store::open_source_target_startup(&config)?));
    let records = reopened.inspect(conversation, false)?;
    if let Some(draft_id) = draft_id {
        let draft = reopened.writer_turn(draft_id, conversation)?;
        assert_eq!(draft.text.as_deref(), Some(DRAFT));
        let archived = reopened
            .store()
            .value(Namespace::Source, draft.sources[0])?
            .context("missing complete notebook source")?;
        let Record::ArchivedNormalizedSource(archived) = Ledger::decode(&archived)? else {
            anyhow::bail!("expected the archived notebook source");
        };
        let normalized = archived.load(reopened.store())?;
        let units = &normalized.document().units;
        assert_eq!(
            units.iter().map(|unit| unit.page).collect::<Vec<_>>(),
            [Some(1), Some(3), Some(4), Some(5), Some(6)],
        );
        assert!(units[1].text.is_empty());
        assert_eq!(units[4].text, trailing);
        let exports: Vec<_> = records
            .iter()
            .filter_map(|record| match record {
                Record::Export(association) => Some(association),
                _ => None,
            })
            .collect();
        let [association] = exports.as_slice() else {
            anyhow::bail!("expected exactly one retained notebook export");
        };
        assert_eq!(association.outcome, Outcome::Completed);
        let title = DRAFT.replacen('\n', &format!(" {}\n", association.title_marker()), 1);
        let note = association
            .native_note
            .as_deref()
            .context("missing destination note ID")?;
        assert_eq!(destination.remote_note_content(note), Some(title));
        assert_eq!(destination.remote_note_count(), 1);
    } else {
        assert!(!records.iter().any(|record| matches!(
            record,
            Record::NotebookPlan(_)
                | Record::Export(_)
                | Record::Turn(crate::conversation::Turn {
                    outcome: Outcome::Generated,
                    ..
                })
        )));
        assert_eq!(destination.remote_note_count(), 0);
    }
    Ok(())
}
