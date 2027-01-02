use super::{writer::Destination, SimulatorLedger};
use crate::{
    config::Config,
    conversation::{ImageUse, Ledger, Mode, Outcome, Record, Role, SourceObservation, Turn},
    retrieval::NormalizedDocument,
    storage::{digest, Media, Namespace, Uuid},
    workflow::conversation_dispatch::{Dispatch, ExportDecision, RequestScope},
    writer, writer_flow, LLMEngine,
};
use anyhow::{ensure, Result};
use base64::{engine::general_purpose::STANDARD, Engine};
use serde::Deserialize;
use serde_json::{json, Value};
use std::{collections::VecDeque, io::Cursor};

pub(super) mod qualification;
mod resident;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Scenario {
    mode: String,
    #[serde(default)]
    notebook: bool,
    requests: [String; 3],
    replies: [String; 3],
    preference: String,
    document: NormalizedDocument,
}

#[derive(Default)]
struct Model {
    text: Vec<String>,
    images: Vec<String>,
    seen: Vec<(Vec<String>, Vec<String>)>,
    replies: VecDeque<String>,
    after_execute: Option<Box<dyn FnOnce() -> Result<()>>>,
}

impl LLMEngine for Model {
    fn clear_content(&mut self) {
        self.text.clear();
        self.images.clear();
    }
    fn add_text_content(&mut self, text: &str) {
        self.text.push(text.into());
    }
    fn add_image_content(&mut self, image: &str) {
        self.images.push(image.into());
    }
    fn execute(&mut self) -> Result<String> {
        self.seen.push((self.text.clone(), self.images.clone()));
        if let Some(action) = self.after_execute.take() {
            action()?;
        }
        self.replies
            .pop_front()
            .ok_or_else(|| anyhow::anyhow!("scripted reply exhausted"))
    }
}

#[cfg(test)]
struct InterruptedNotebookStream<'a> {
    model: Model,
    streaming: &'a std::cell::Cell<bool>,
}

#[cfg(test)]
impl LLMEngine for InterruptedNotebookStream<'_> {
    fn clear_content(&mut self) {
        self.model.clear_content();
    }

    fn add_text_content(&mut self, text: &str) {
        self.model.add_text_content(text);
    }

    fn add_image_content(&mut self, image: &str) {
        self.model.add_image_content(image);
    }

    fn execute(&mut self) -> Result<String> {
        self.model.execute()
    }

    fn execute_with_progress(
        &mut self,
        progress: &mut dyn FnMut() -> Result<()>,
    ) -> Result<String> {
        // The map stream loses its visit only while the provider is in flight.
        self.streaming.set(self.model.seen.len() == 1);
        let current = progress();
        self.streaming.set(false);
        current?;
        self.execute()
    }
}

fn scope(ledger: &Ledger, conversation: Uuid, source: &SourceObservation) -> Result<RequestScope> {
    Ok(RequestScope {
        conversation,
        operation: Uuid::new_v4(),
        root: ledger.expected(Namespace::Conversation, conversation)?,
        source: source.clone(),
    })
}

fn seed_image(
    ledger: &Ledger,
    conversation: Uuid,
    source: &SourceObservation,
    tone: u8,
) -> Result<(Uuid, String)> {
    let png = fixture_png(tone)?;
    seed_image_bytes(
        ledger,
        conversation,
        source,
        png,
        "overview",
        u32::from(tone),
    )
}

fn seed_image_bytes(
    ledger: &Ledger,
    conversation: Uuid,
    source: &SourceObservation,
    png: Vec<u8>,
    purpose: &str,
    ordinal: u32,
) -> Result<(Uuid, String)> {
    use image::GenericImageView;
    let (width, height) = image::load_from_memory(&png)?.dimensions();
    let image = Media {
        sha256: digest(&png),
        bytes: png.len() as u64,
        media_type: "image/png".into(),
    };
    ledger.stage_image(&image, png.as_slice())?;
    let turn = Uuid::new_v4();
    let id = Uuid::new_v4();
    ledger.append(
        Uuid::new_v4(),
        ledger.expected(Namespace::Conversation, conversation)?,
        Turn {
            id: turn,
            conversation,
            exchange: Uuid::new_v4(),
            sequence: 0,
            role: Role::User,
            mode: Mode::Reader,
            outcome: Outcome::Interpreted,
            text: Some("Earlier image question?".into()),
            sources: vec![id],
            correction_of: None,
            created_ms: 1,
            updated_ms: 1,
            completion: None,
        },
        vec![ImageUse {
            id,
            conversation,
            turn,
            image,
            observation: source.clone(),
            stock_page_order: None,
            width,
            height,
            purpose: purpose.into(),
            ordinal,
            parent: None,
            parent_dimensions: None,
            crop: None,
            transform: [1., 0., 0., 1., 0., 0.],
            target: None,
            captured_ms: 1,
        }],
    )?;
    Ok((id, STANDARD.encode(png)))
}

fn fixture_png(tone: u8) -> Result<Vec<u8>> {
    let mut png = Cursor::new(Vec::new());
    image::DynamicImage::ImageLuma8(image::GrayImage::from_pixel(2, 2, image::Luma([tone])))
        .write_to(&mut png, image::ImageFormat::Png)?;
    Ok(png.into_inner())
}

#[cfg(test)]
fn fixture_notebook_drawing(with_letter: bool) -> Result<Vec<u8>> {
    let mut canvas = image::GrayImage::from_pixel(40, 32, image::Luma([255]));
    for (start, end) in [
        ((7., 22.), (17., 8.)),
        ((17., 8.), (27., 22.)),
        ((27., 22.), (7., 22.)),
    ] {
        imageproc::drawing::draw_line_segment_mut(&mut canvas, start, end, image::Luma([0]));
    }
    if with_letter {
        imageproc::drawing::draw_line_segment_mut(
            &mut canvas,
            (32., 7.),
            (32., 12.),
            image::Luma([0]),
        );
        imageproc::drawing::draw_line_segment_mut(
            &mut canvas,
            (32., 12.),
            (35., 12.),
            image::Luma([0]),
        );
    }
    let mut png = Cursor::new(Vec::new());
    image::DynamicImage::ImageLuma8(canvas).write_to(&mut png, image::ImageFormat::Png)?;
    Ok(png.into_inner())
}

fn seed_shared_images(
    ledger: &Ledger,
    conversation: Uuid,
    source: &SourceObservation,
) -> Result<(Vec<String>, Value)> {
    use crate::conversation::{LegacyImage, LegacyImageInput, LegacyImageRole};
    let mut turn = Turn {
        id: Uuid::new_v4(),
        conversation,
        exchange: Uuid::new_v4(),
        sequence: 0,
        role: Role::User,
        mode: Mode::Reader,
        outcome: Outcome::Prepared,
        text: None,
        sources: vec![],
        correction_of: None,
        created_ms: 1,
        updated_ms: 1,
        completion: None,
    };
    let capture = Uuid::new_v4();
    let pngs = [fixture_png(0)?, fixture_png(1)?];
    let hashes = pngs.each_ref().map(|bytes| digest(bytes));
    let images = pngs
        .iter()
        .enumerate()
        .map(|(index, bytes)| LegacyImageInput {
            descriptor: LegacyImage {
                media: Media {
                    sha256: hashes[index].clone(),
                    bytes: bytes.len() as u64,
                    media_type: "image/png".into(),
                },
                dimensions: [2, 2],
                role: if index == 0 {
                    LegacyImageRole::Overview
                } else {
                    LegacyImageRole::Detail
                },
                provider_ordinal: Some(index as u32),
            },
            bytes: bytes.clone(),
        })
        .collect();
    ledger.prepare_legacy(
        Uuid::new_v4(),
        ledger.expected(Namespace::Conversation, conversation)?,
        turn.clone(),
        capture,
        None,
        images,
    )?;
    turn.outcome = Outcome::Interpreted;
    turn.text = Some("Earlier image question?".into());
    turn.sources = vec![capture];
    ledger.advance(
        Uuid::new_v4(),
        ledger.expected(Namespace::Conversation, conversation)?,
        ledger.expected(Namespace::Conversation, turn.id)?,
        turn,
    )?;
    let (shared, _) = seed_image(ledger, conversation, source, 0)?;
    Ok((
        pngs.iter().map(|bytes| STANDARD.encode(bytes)).collect(),
        json!([
            {"source":capture,"ordinal":0,"dimensions":[2,2],"attachment_index":0,"sha256":hashes[0]},
            {"source":capture,"ordinal":1,"dimensions":[2,2],"attachment_index":1,"sha256":hashes[1]},
            {"source":shared,"ordinal":0,"dimensions":[2,2],"attachment_index":0,"sha256":hashes[0]},
        ]),
    ))
}

fn fixture_source(document: Uuid) -> SourceObservation {
    SourceObservation {
        document,
        page: Uuid::new_v4(),
        session: "simulated-session".into(),
        visit: "simulated-visit".into(),
        content_revision: Some("simulated-content".into()),
        order_revision: None,
        capability_revision: "simulated-v1".into(),
        evidence_procedure: "combined-fixture".into(),
    }
}

pub(super) fn run(scenario: Scenario) -> Result<Value> {
    ensure!(scenario.mode == "combined", "invalid combined mode");
    ensure!(
        scenario
            .requests
            .iter()
            .all(|request| !request.trim().is_empty() && request.len() <= 4096),
        "invalid scripted requests"
    );
    let notebook_model_calls = scenario
        .notebook
        .then(|| run_notebook(&scenario, true))
        .transpose()?;
    let fixture = SimulatorLedger::new();
    let ledger = fixture.open()?;
    let conversation = Uuid::new_v4();
    ledger.create(conversation, Uuid::new_v4(), 1)?;
    let mut source = fixture_source(scenario.document.document);
    let (attachments, associations) = seed_shared_images(&ledger, conversation, &source)?;
    // Separate the output visit from the independently retained image sources.
    source.session = "synthetic-saved-reply-session".into();
    source.visit = "synthetic-saved-reply-visit".into();
    source.content_revision = Some("synthetic-saved-reply-readback".into());
    let mut observe = || Ok(source.clone());
    let config: Config = serde_json::from_value(
        json!({"personalization":{"enabled":true,"text":scenario.preference}}),
    )?;
    let mut dispatch = Dispatch::local(&config, &ledger)?;
    use crate::device::interaction::Interaction;
    ensure!(
        dispatch.reader_trigger(&[Interaction::Reader])
            && !dispatch.reader_trigger(&[Interaction::Reader, Interaction::Undo])
            && !dispatch.reader_trigger(&[Interaction::Reader, Interaction::Reader]),
        "idle interaction arbitration changed"
    );
    let first_reply = scenario.replies[0].clone();
    let writer_reply = scenario.replies[1].clone();
    let mut engine = Model {
        replies: scenario.replies.into(),
        ..Model::default()
    };
    let destination = Destination::default();

    let initial = scope(&ledger, conversation, &source)?;
    let mut opened = 0;
    dispatch.blank_start(&ledger, &initial, &mut observe, || {
        opened += 1;
        Ok(())
    })?;
    ensure!(
        dispatch
            .blank_start(&ledger, &initial, &mut observe, || anyhow::bail!(
                "duplicate opened"
            ))
            .is_err(),
        "duplicate blank start"
    );
    ensure!(
        opened == 1
            && engine.seen.is_empty()
            && initial.root == ledger.expected(Namespace::Conversation, conversation)?,
        "blank start changed history or called model"
    );
    ensure!(
        matches!(dispatch.export_draft(&ledger, &mut engine, &destination, None, &initial, &mut observe)?, ExportDecision::Clarify(text) if !text.is_empty())
            && destination.writes() == 0,
        "ambiguous export dispatched"
    );

    let reader_draft = dispatch.reader(
        &ledger,
        &mut engine,
        &scenario.requests[0],
        None,
        &initial,
        &mut observe,
    )?;
    let output = scope(&ledger, conversation, &source)?;
    let reader_evidence = crate::conversation::CompletionEvidence {
        native_operation: output.operation,
        exact_text: reader_draft
            .generated_turn(&ledger)?
            .text
            .ok_or_else(|| anyhow::anyhow!("combined Reader answer missing"))?,
        observation: source.clone(),
        procedure: "combined-simulator-readback".into(),
    };
    dispatch.record_output(
        &ledger,
        &output,
        &reader_draft,
        reader_evidence.clone(),
        &mut observe,
    )?;
    ensure!(
        dispatch
            .reader(
                &ledger,
                &mut engine,
                &scenario.requests[0],
                None,
                &initial,
                &mut observe
            )
            .is_err(),
        "stale Reader request accepted"
    );
    drop(dispatch);
    drop(ledger);
    let ledger = fixture.open()?;
    let saved_reader = ledger
        .inspect(conversation, false)?
        .into_iter()
        .find_map(|record| match record {
            Record::Turn(turn)
                if turn.outcome == Outcome::Completed
                    && turn.completion.as_ref() == Some(&reader_evidence) =>
            {
                Some(turn)
            }
            _ => None,
        })
        .ok_or_else(|| anyhow::anyhow!("saved Reader evidence missing after reopen"))?;
    let mut dispatch = Dispatch::local(&config, &ledger)?;
    let current = scope(&ledger, conversation, &source)?;
    let generation = writer::Request::Generate {
        conversation,
        operation: current.operation,
        request: scenario.requests[1].clone(),
        document: scenario.document,
        selection: crate::conversation::TextScope::SuppliedNotebook,
        guidance: None,
    };
    let (draft, output) =
        dispatch.writer(&ledger, &mut engine, &generation, &current, &mut observe)?;
    ensure!(
        draft.status == writer::Status::Generated,
        "combined Writer failed: {:?}",
        draft.failure
    );
    let output = output.ok_or_else(|| anyhow::anyhow!("missing Writer output witness"))?;
    let visible = scope(&ledger, conversation, &source)?;
    let receipt = crate::conversation::CompletionEvidence {
        native_operation: visible.operation,
        exact_text: writer_reply.clone(),
        observation: source.clone(),
        procedure: "combined-simulator-writer-readback".into(),
    };
    let mut wrong = receipt.clone();
    wrong.exact_text.push('!');
    let mut departed = source.clone();
    departed.visit = "different-visit".into();
    ensure!(
        dispatch
            .record_output(&ledger, &visible, &output, wrong, &mut observe)
            .is_err(),
        "mismatched Writer output recorded"
    );
    ensure!(
        dispatch
            .record_output(&ledger, &visible, &output, receipt.clone(), &mut || Ok(
                departed.clone()
            ))
            .is_err(),
        "late Writer output recorded"
    );
    dispatch.record_output(&ledger, &visible, &output, receipt.clone(), &mut observe)?;
    ensure!(
        dispatch
            .record_output(&ledger, &visible, &output, receipt, &mut observe)
            .is_err(),
        "stale Writer output recorded"
    );
    let current = scope(&ledger, conversation, &source)?;
    let export = writer_flow::Request::ExportDraft {
        outer_operation: current.operation,
        conversation,
        draft: draft
            .draft
            .ok_or_else(|| anyhow::anyhow!("draft missing"))?,
        correlation: Uuid::new_v4(),
        effect_operation: Uuid::new_v4(),
    };
    ensure!(
        matches!(dispatch.export_draft(&ledger, &mut engine, &destination, Some(&export), &current, &mut observe)?, ExportDecision::Attempt(report) if report.status == writer_flow::Status::Exported),
        "combined Writer export failed"
    );
    let current = scope(&ledger, conversation, &source)?;
    dispatch.reader(
        &ledger,
        &mut engine,
        &scenario.requests[2],
        None,
        &current,
        &mut observe,
    )?;

    ensure!(
        engine.seen.len() == 3 && destination.writes() == 1,
        "unexpected operation count"
    );
    let mut expected = vec!["Earlier image question?".to_owned(); 2];
    let saved_reader_id = json!(saved_reader.id);
    let preference_part =
        crate::config::personalization::receiving_prompt_part(&config.personalization.text);
    for (index, ((text, images), request)) in engine.seen.iter().zip(&scenario.requests).enumerate()
    {
        ensure!(
            text.len() == 3 && text[1] == preference_part && images == &attachments,
            "receiving parts changed"
        );
        let payload: Value = serde_json::from_str(&text[2])?;
        ensure!(
            payload["request"] == *request && payload["historical_images"] == associations,
            "request or image associations changed"
        );
        let history = payload["history"]
            .as_array()
            .ok_or_else(|| anyhow::anyhow!("provider history absent"))?;
        ensure!(
            history
                .iter()
                .all(|turn| turn.get("completion") == Some(&Value::Null)),
            "provider request {index} did not use the null completion placeholder"
        );
        if index > 0 {
            // A custom scenario can also reuse the reply text in a later turn.
            let expected_copies = expected.iter().filter(|text| *text == &first_reply).count();
            ensure!(
                history
                    .iter()
                    .filter(|turn| turn["text"].as_str() == Some(first_reply.as_str()))
                    .count()
                    == expected_copies,
                "provider request {index} repeated or omitted the saved Reader answer"
            );
            let prior = history
                .iter()
                .find(|turn| turn["id"] == saved_reader_id)
                .ok_or_else(|| {
                    anyhow::anyhow!("provider request {index} omitted the prior turn")
                })?;
            ensure!(
                prior["created_ms"] == saved_reader.created_ms
                    && prior["updated_ms"] == saved_reader.updated_ms,
                "provider request {index} changed the saved Reader timestamps"
            );
        }
        ensure!(
            history.iter().all(|turn| {
                turn.get("sources").is_some()
                    && turn.get("correction_of").is_some()
                    && turn["conversation"] == json!(conversation)
                    && turn["id"].is_string()
                    && turn["exchange"].is_string()
                    && turn["role"].is_string()
                    && turn["mode"].is_string()
            }),
            "provider request {index} has the wrong history fields"
        );
        ensure!(
            history
                .iter()
                .filter_map(|turn| turn["text"].as_str())
                .collect::<Vec<_>>()
                == expected.iter().map(String::as_str).collect::<Vec<_>>(),
            "history changed"
        );
        expected.push(request.clone());
        if index == 0 {
            expected.push(first_reply.clone());
        } else if index == 1 {
            expected.push(writer_reply.clone());
        }
    }
    ensure!(
        engine.seen[0].0[0] == engine.seen[2].0[0] && engine.seen[0].0[0] != engine.seen[1].0[0],
        "receiver presets changed"
    );
    let records = ledger.inspect(conversation, false)?;
    let users: Vec<_> = records
        .into_iter()
        .filter_map(|record| match record {
            Record::Turn(turn) if turn.role == Role::User => turn.text,
            _ => None,
        })
        .collect();
    ensure!(
        users
            == std::iter::repeat_n("Earlier image question?".to_owned(), 2)
                .chain(scenario.requests.iter().cloned())
                .collect::<Vec<_>>(),
        "visible requests changed"
    );
    for (reader, writer) in [(true, false), (false, true), (false, false)] {
        let config: Config = serde_json::from_value(
            json!({"product_settings":{"reader_enabled":reader,"writer_enabled":writer}}),
        )?;
        let mut dispatch = Dispatch::local(&config, &ledger)?;
        ensure!(
            dispatch.reader_trigger(&[Interaction::Reader]) == reader
                && dispatch.admits(Mode::Writer, false) == writer,
            "saved module admission changed"
        );
        let current = scope(&ledger, conversation, &source)?;
        if !reader {
            ensure!(
                dispatch
                    .reader(
                        &ledger,
                        &mut engine,
                        "Disabled Reader",
                        None,
                        &current,
                        &mut observe
                    )
                    .is_err(),
                "disabled Reader ran"
            );
        }
        if !writer {
            ensure!(
                dispatch
                    .writer(&ledger, &mut engine, &generation, &current, &mut observe)
                    .is_err(),
                "disabled Writer ran"
            );
        }
    }
    let mut nonlocal = config.clone();
    nonlocal.sync.enabled = true;
    ensure!(
        Dispatch::local(&nonlocal, &ledger).is_err(),
        "nonlocal configuration entered unified dispatch"
    );

    let cancel = std::rc::Rc::new(std::cell::Cell::new(false));
    let flag = cancel.clone();
    let mut late = Model {
        replies: ["Late reply".to_owned()].into(),
        after_execute: Some(Box::new(move || {
            flag.set(true);
            Ok(())
        })),
        ..Model::default()
    };
    let current = scope(&ledger, conversation, &source)?;
    let mut cancel_observation = || {
        ensure!(!cancel.get(), "simulated cancel");
        Ok(source.clone())
    };
    ensure!(
        dispatch
            .reader(
                &ledger,
                &mut late,
                "Cancel after model dispatch",
                None,
                &current,
                &mut cancel_observation
            )
            .is_err()
            && late.seen.len() == 1,
        "late canceled reply admitted"
    );
    let current = scope(&ledger, conversation, &source)?;
    let replacement = Ledger::new(ledger.store().clone());
    let mut replaced = Model {
        replies: ["Stale reply".to_owned()].into(),
        after_execute: Some(Box::new(move || {
            replacement.append(
                Uuid::new_v4(),
                replacement.expected(Namespace::Conversation, conversation)?,
                Turn {
                    id: Uuid::new_v4(),
                    conversation,
                    exchange: Uuid::new_v4(),
                    sequence: 0,
                    role: Role::User,
                    mode: Mode::Reader,
                    outcome: Outcome::Interpreted,
                    text: Some("Synthetic changed revision".into()),
                    sources: vec![],
                    correction_of: None,
                    created_ms: 2,
                    updated_ms: 2,
                    completion: None,
                },
                vec![],
            )?;
            Ok(())
        })),
        ..Model::default()
    };
    ensure!(
        dispatch
            .reader(
                &ledger,
                &mut replaced,
                "Replace revision after model dispatch",
                None,
                &current,
                &mut observe
            )
            .is_err()
            && replaced.seen.len() == 1,
        "stale reply admitted"
    );
    ensure!(!ledger.inspect(conversation, false)?.iter().any(|record| matches!(record, Record::Turn(turn) if matches!(turn.text.as_deref(), Some("Late reply" | "Stale reply")))), "unowned output persisted");
    Ok(
        json!({"mode":"combined","model_calls":engine.seen.len(),"notebook_model_calls":notebook_model_calls,"destination_writes":destination.writes(),"blank_starts":opened}),
    )
}

#[test]
fn whole_notebook_writer_uses_complete_ordered_images() -> Result<()> {
    use crate::{
        conversation::notebook::{NotebookStage, NotebookStageKind, NotebookStageOutcome},
        retrieval::notebook::{NotebookSourceReceipt, OrderedNotebookImages, VISUAL_SECTION},
    };
    use writer::notebook::runner::Status;

    let fixture = SimulatorLedger::new();
    let ledger = fixture.open_targets()?;
    let conversation = Uuid::new_v4();
    ledger.create(conversation, Uuid::new_v4(), 1)?;
    let mut source = fixture_source(Uuid::new_v4());
    let no_patterns = std::collections::BTreeMap::new();
    let blank = Uuid::new_v4();
    let buddy = Uuid::new_v4();
    let last = Uuid::new_v4();
    let order = [source.page, blank, buddy, last];
    let buddy_pages = [buddy].into_iter().collect();
    let first_png = fixture_notebook_drawing(false)?;
    let blank_png = fixture_png(255)?;
    let last_png = fixture_notebook_drawing(true)?;
    let originals = [
        (source.page, first_png.as_slice()),
        (blank, blank_png.as_slice()),
        (last, last_png.as_slice()),
    ];
    let images = OrderedNotebookImages {
        document: source.document,
        order: &order,
        originals: &originals,
        buddy_pages: &buddy_pages,
        patterned_paper: &no_patterns,
    };
    source.order_revision = Some(images.order_revision()?);
    // Model the owner's saved-scene sampling independently of the rendered PNGs.
    let saved_revision = |last_scene: &[u8]| -> Result<String> {
        Ok(digest(&serde_json::to_vec(&(
            source.document,
            [
                (source.page, Some(digest(b"first saved scene"))),
                (blank, None),
                (last, Some(digest(last_scene))),
            ],
            digest(b"fixture layout and template assets"),
        ))?))
    };
    let receipt = NotebookSourceReceipt {
        saved_source_revision: saved_revision(b"last saved scene")?,
        ordered_image_sha256: images.image_digest()?,
    };
    let mut revised_source = source.clone();
    revised_source.content_revision = Some(saved_revision(b"edited last saved scene")?);
    source.content_revision = Some(receipt.saved_source_revision.clone());
    assert_ne!(receipt.saved_source_revision, receipt.ordered_image_sha256);
    let config = Config::default();
    let mut dispatch = Dispatch::local(&config, &ledger)?;
    let mut observe = || Ok(source.clone());
    let request = "Make a note from the whole notebook.\nKeep  the examples.";
    let ready = scope(&ledger, conversation, &source)?;
    let mut model = Model::default();

    let invalid_document = OrderedNotebookImages {
        document: Uuid::nil(),
        ..images
    };
    let Err(error) =
        invalid_document.admit_originals(source.page, &invalid_document.image_digest()?)
    else {
        anyhow::bail!("missing document identity was accepted");
    };
    assert_eq!(error.to_string(), "invalid notebook identity");
    assert!(model.seen.is_empty());

    let edited_png = fixture_png(19)?;
    let substituted = [originals[0], originals[1], (last, edited_png.as_slice())];
    for (wrong, expected) in [
        (&originals[..2], "complete ordered notebook source required"),
        (
            &[originals[2], originals[1], originals[0]],
            "original notebook page order changed",
        ),
        (
            &substituted,
            "notebook images differ from acquisition receipt",
        ),
    ] {
        let images = OrderedNotebookImages {
            document: source.document,
            order: &order,
            originals: wrong,
            buddy_pages: &buddy_pages,
            patterned_paper: &no_patterns,
        };
        let Err(error) = dispatch.whole_notebook(
            &ledger,
            &mut model,
            request,
            None,
            &images,
            &receipt,
            "fixture",
            &config.personalization_snapshot()?,
            &ready,
            &mut observe,
        ) else {
            anyhow::bail!("invalid notebook images were accepted");
        };
        assert_eq!(error.to_string(), expected);
        assert!(model.seen.is_empty());
        assert_eq!(
            ledger.expected(Namespace::Conversation, conversation)?,
            ready.root
        );
    }

    let revised_scope = scope(&ledger, conversation, &revised_source)?;
    let Err(error) = dispatch.whole_notebook(
        &ledger,
        &mut model,
        request,
        None,
        &images,
        &receipt,
        "fixture",
        &config.personalization_snapshot()?,
        &revised_scope,
        &mut || Ok(revised_source.clone()),
    ) else {
        anyhow::bail!("stale acquisition was accepted");
    };
    assert_eq!(
        error.to_string(),
        "notebook saved source differs from acquisition receipt"
    );
    assert!(model.seen.is_empty());
    assert_eq!(
        ledger.expected(Namespace::Conversation, conversation)?,
        ready.root
    );

    let transcript = json!({"pages": [
        {"page": 1, "status": "readable", "writing": "", "visual_observation": "Three strokes form a triangle."},
        {"page": 2, "status": "blank", "writing": "", "visual_observation": ""},
        {"page": 4, "status": "readable", "writing": "L", "visual_observation": "A triangle sits left of the letter."}
    ]});
    let unavailable = scope(&ledger, conversation, &source)?;
    for (status, expected) in [
        ("unreadable", "notebook page unreadable"),
        ("blank", "marked notebook page reported blank"),
    ] {
        let mut rejected = transcript.clone();
        rejected["pages"][0] =
            json!({"page":1, "status":status, "writing":"", "visual_observation":""});
        model.replies.push_back(rejected.to_string());
        let Err(error) = dispatch.whole_notebook(
            &ledger,
            &mut model,
            request,
            None,
            &images,
            &receipt,
            "fixture",
            &config.personalization_snapshot()?,
            &unavailable,
            &mut observe,
        ) else {
            anyhow::bail!("invalid page evidence reached planning");
        };
        assert_eq!(error.to_string(), expected);
        assert_eq!(model.seen.len(), 1);
        assert_eq!(
            ledger.expected(Namespace::Conversation, conversation)?,
            unavailable.root
        );
        model.seen.clear();
    }

    let map_text =
        "Page 1 depicts a triangle. Page 4 depicts a triangle beside the written letter L.";
    let draft_text = "# Study note\n\nPage 1 depicts a triangle. Page 4 shows a triangle next to the written label L.";
    let mut navigated_source = source.clone();
    navigated_source.page = last;
    assert_eq!(navigated_source.content_revision, source.content_revision);
    assert_eq!(navigated_source.order_revision, source.order_revision);
    for observation_fails in [false, true] {
        let interrupted_conversation = Uuid::new_v4();
        ledger.create(interrupted_conversation, Uuid::new_v4(), 1)?;
        let interrupted = scope(&ledger, interrupted_conversation, &source)?;
        let streaming = std::cell::Cell::new(false);
        let mut engine = InterruptedNotebookStream {
            model: Model {
                replies: [
                    transcript.to_string(),
                    "Map response".into(),
                    draft_text.into(),
                ]
                .into(),
                ..Model::default()
            },
            streaming: &streaming,
        };
        let (stopped, pending) = dispatch.whole_notebook(
            &ledger,
            &mut engine,
            request,
            None,
            &images,
            &receipt,
            "fixture",
            &config.personalization_snapshot()?,
            &interrupted,
            &mut || {
                if streaming.get() {
                    ensure!(!observation_fails, "simulated live observation error");
                    return Ok(navigated_source.clone());
                }
                Ok(source.clone())
            },
        )?;
        assert_eq!(stopped.status, Status::Canceled);
        assert_eq!(stopped.local_invocations, 1);
        assert_eq!(engine.model.seen.len(), 1);
        assert!(pending.is_none() && stopped.draft.is_none());
    }

    for current_source in [&revised_source, &navigated_source] {
        let interrupted_conversation = Uuid::new_v4();
        ledger.create(interrupted_conversation, Uuid::new_v4(), 1)?;
        let interrupted = scope(&ledger, interrupted_conversation, &source)?;
        let reducer = NotebookStage::identity(interrupted.operation, NotebookStageKind::Reduce, 0);
        let mut changed = false;
        let mut observe_until_publication = || {
            if let Some(envelope) = ledger.store().value(Namespace::Conversation, reducer)? {
                let Record::NotebookStage(stage) = Ledger::decode(&envelope)? else {
                    anyhow::bail!("expected reducer stage");
                };
                if stage.outcome == Some(NotebookStageOutcome::Generated) {
                    changed = true;
                    return Ok(current_source.clone());
                }
            }
            Ok(source.clone())
        };
        let mut interrupted_model = Model::default();
        interrupted_model.replies.extend([
            transcript.to_string(),
            "Ordered source coverage from pages 1 and 4.".into(),
            draft_text.into(),
        ]);
        let (stopped, pending) = dispatch.whole_notebook(
            &ledger,
            &mut interrupted_model,
            request,
            None,
            &images,
            &receipt,
            "fixture",
            &config.personalization_snapshot()?,
            &interrupted,
            &mut observe_until_publication,
        )?;
        assert!(changed);
        assert_eq!(interrupted_model.seen.len(), 3);
        assert_eq!(stopped.status, Status::Canceled);
        assert!(pending.is_none() && stopped.draft.is_none());
        assert!(ledger
            .store()
            .value(
                Namespace::Conversation,
                writer::stage(interrupted.operation, "draft"),
            )?
            .is_none());
    }

    model
        .replies
        .extend([transcript.to_string(), map_text.into(), draft_text.into()]);
    let (report, output) = dispatch.whole_notebook(
        &ledger,
        &mut model,
        request,
        None,
        &images,
        &receipt,
        "fixture",
        &config.personalization_snapshot()?,
        &ready,
        &mut observe,
    )?;
    assert_eq!(report.status, Status::Generated);
    assert_eq!(model.seen.len(), 3);
    let map_parts = &model.seen[1].0;
    assert!(map_parts[0].contains("unverified model observations"));
    let map: Value = serde_json::from_str(map_parts.last().unwrap())?;
    let segments = map["chunk"]["authoritative"].as_array().unwrap();
    let values = segments
        .iter()
        .map(|segment| {
            (
                segment["page"].as_u64(),
                segment["section"].as_str(),
                segment["text"].as_str().unwrap(),
            )
        })
        .collect::<Vec<_>>();
    assert_eq!(
        values,
        [
            (
                Some(1),
                Some(VISUAL_SECTION),
                "Three strokes form a triangle."
            ),
            (Some(2), None, ""),
            (Some(4), None, "L"),
            (
                Some(4),
                Some(VISUAL_SECTION),
                "A triangle sits left of the letter."
            ),
        ]
    );
    let reduce_parts = &model.seen[2].0;
    assert!(reduce_parts[0].contains("separately from the user's transcribed words"));
    assert!(reduce_parts.iter().any(|part| part.contains(map_text)));
    assert_eq!(
        model.seen[0]
            .1
            .iter()
            .map(|s| STANDARD.decode(s))
            .collect::<std::result::Result<Vec<_>, _>>()?,
        [first_png, blank_png, last_png]
    );
    let draft = ledger.writer_turn(
        report
            .draft
            .ok_or_else(|| anyhow::anyhow!("notebook draft absent"))?,
        conversation,
    )?;
    let user = ledger.writer_turn(writer::stage(ready.operation, "user"), conversation)?;
    assert_eq!(user.text.as_deref(), Some(request));
    let envelope = ledger
        .store()
        .value(Namespace::Source, draft.sources[0])?
        .ok_or_else(|| anyhow::anyhow!("notebook archive absent"))?;
    let Record::ArchivedNormalizedSource(archive) = Ledger::decode(&envelope)? else {
        anyhow::bail!("notebook archive absent");
    };
    let normalized = archive.load(ledger.store())?;
    assert_eq!(
        normalized.document().source_sha256,
        receipt.ordered_image_sha256
    );
    assert_eq!(
        normalized
            .document()
            .units
            .iter()
            .map(|unit| (unit.page, unit.section.as_deref(), unit.text.as_str()))
            .collect::<Vec<_>>(),
        [
            (
                Some(1),
                Some(VISUAL_SECTION),
                "Three strokes form a triangle."
            ),
            (Some(2), None, ""),
            (Some(4), None, "L"),
            (
                Some(4),
                Some(VISUAL_SECTION),
                "A triangle sits left of the letter."
            )
        ]
    );
    let visible = scope(&ledger, conversation, &source)?;
    dispatch.record_output(
        &ledger,
        &visible,
        &output.ok_or_else(|| anyhow::anyhow!("notebook output witness absent"))?,
        crate::conversation::CompletionEvidence {
            native_operation: visible.operation,
            exact_text: draft_text.into(),
            observation: source.clone(),
            procedure: "simulated-notebook-writer-readback".into(),
        },
        &mut observe,
    )?;
    let visible_turn =
        ledger.writer_turn(writer::stage(draft.id, "visible-output"), conversation)?;
    assert_eq!(visible_turn.outcome, Outcome::Completed);
    assert_eq!(visible_turn.text.as_deref(), Some(draft_text));
    assert_eq!(
        ledger.writer_turn(draft.id, conversation)?.outcome,
        Outcome::Generated
    );
    Ok(())
}

#[test]
fn whole_notebook_writer_batches_ocr_before_planning_one_complete_draft() -> Result<()> {
    use crate::{
        conversation::notebook::NotebookPlan,
        retrieval::notebook::{NotebookSourceReceipt, OrderedNotebookImages, PatternedPaper},
        writer::notebook::runner::Status,
    };

    let fixture = SimulatorLedger::new();
    let ledger = fixture.open_targets()?;
    let conversation = Uuid::new_v4();
    ledger.create(conversation, Uuid::new_v4(), 1)?;
    let mut source = fixture_source(Uuid::new_v4());
    let originals = [
        source.page,
        Uuid::new_v4(),
        Uuid::new_v4(),
        Uuid::new_v4(),
        Uuid::new_v4(),
    ];
    let [first, blank, third, fourth, fifth] = originals;
    let buddy = Uuid::new_v4();
    let order = [first, blank, buddy, third, fourth, fifth];
    let pngs = [5, 255, 12, 18, 25].map(fixture_png);
    let pngs = pngs.into_iter().collect::<Result<Vec<_>>>()?;
    let original_images: Vec<_> = originals
        .into_iter()
        .zip(pngs.iter().map(Vec::as_slice))
        .collect();
    let images = OrderedNotebookImages {
        document: source.document,
        order: &order,
        originals: &original_images,
        buddy_pages: &std::collections::BTreeSet::from([buddy]),
        patterned_paper: &std::collections::BTreeMap::from([
            (blank, PatternedPaper::PaperOnly),
            (fifth, PatternedPaper::Ink),
        ]),
    };
    let receipt = NotebookSourceReceipt {
        saved_source_revision: digest(b"independently observed fixture notebook"),
        ordered_image_sha256: images.image_digest()?,
    };
    source.order_revision = Some(images.order_revision()?);
    source.content_revision = Some(receipt.saved_source_revision.clone());
    let config = Config::default();
    let dispatch = Dispatch::local(&config, &ledger)?;
    let request = "Make one study note from this notebook.";

    let leading_notes = "First-page example. ".repeat(1_000);
    let trailing_notes = "Last-page example. ".repeat(1_000);
    let first_batch = json!({"pages": [
        {"page":1, "status":"readable", "writing":leading_notes, "visual_observation":""},
        {"page":2, "status":"blank", "writing":"", "visual_observation":""},
        {"page":4, "status":"readable", "writing":"Third original.", "visual_observation":""},
        {"page":5, "status":"readable", "writing":"Fourth original.", "visual_observation":""}
    ]});
    let later_unreadable = json!({"pages": [{"page":6, "status":"unreadable", "writing":"", "visual_observation":""}]});
    let refused = scope(&ledger, conversation, &source)?;
    let mut blocked = Model {
        replies: [first_batch.to_string(), later_unreadable.to_string()].into(),
        ..Model::default()
    };
    assert!(dispatch
        .whole_notebook(
            &ledger,
            &mut blocked,
            request,
            None,
            &images,
            &receipt,
            "fixture",
            &config.personalization_snapshot()?,
            &refused,
            &mut || Ok(source.clone()),
        )
        .is_err());
    assert_eq!(blocked.seen.len(), 2);
    assert_eq!(
        ledger.expected(Namespace::Conversation, conversation)?,
        refused.root
    );
    assert!(ledger
        .store()
        .value(
            Namespace::Conversation,
            NotebookPlan::identity(refused.operation)
        )?
        .is_none());

    let final_batch = json!({"pages": [{"page":6, "status":"readable", "writing":trailing_notes, "visual_observation":""}]});
    let mut model = Model {
        replies: [
            first_batch.to_string(),
            final_batch.to_string(),
            "First map summary".into(),
            "Second map summary".into(),
            "# One notebook note\n\nExamples from the entire notebook.".into(),
        ]
        .into(),
        ..Model::default()
    };
    let ready = scope(&ledger, conversation, &source)?;
    let (report, output) = dispatch.whole_notebook(
        &ledger,
        &mut model,
        request,
        None,
        &images,
        &receipt,
        "fixture",
        &config.personalization_snapshot()?,
        &ready,
        &mut || Ok(source.clone()),
    )?;
    assert_eq!(report.status, Status::Generated);
    assert_eq!(report.local_invocations, 3);
    assert!(output.is_some());
    assert_eq!(
        model
            .seen
            .iter()
            .map(|(_, attachments)| attachments.len())
            .collect::<Vec<_>>(),
        [4, 1, 0, 0, 0]
    );
    for (batch, pattern) in [json!({"2":"paper-only"}), json!({"6":"ink"})]
        .into_iter()
        .enumerate()
    {
        let manifest: Value = serde_json::from_str(&model.seen[batch].0[1])?;
        assert_eq!(manifest["patterned_paper"], pattern);
    }
    let encoded: Vec<_> = model
        .seen
        .iter()
        .take(2)
        .flat_map(|(_, images)| images)
        .collect();
    for (attachment, expected) in encoded.into_iter().zip(&pngs) {
        assert_eq!(STANDARD.decode(attachment)?, *expected);
    }
    let draft = ledger.writer_turn(report.draft.unwrap(), conversation)?;
    let archive = ledger
        .store()
        .value(Namespace::Source, draft.sources[0])?
        .unwrap();
    let Record::ArchivedNormalizedSource(archive) = Ledger::decode(&archive)? else {
        anyhow::bail!("notebook archive absent");
    };
    let normalized = archive.load(ledger.store())?;
    let document = normalized.document();
    assert_eq!(document.source_sha256, receipt.ordered_image_sha256);
    assert_eq!(
        document
            .units
            .iter()
            .map(|unit| (unit.page, unit.text.as_str()))
            .collect::<Vec<_>>(),
        [
            (Some(1), leading_notes.as_str()),
            (Some(2), ""),
            (Some(4), "Third original."),
            (Some(5), "Fourth original."),
            (Some(6), trailing_notes.as_str()),
        ]
    );
    Ok(())
}

#[test]
fn whole_notebook_writer_uses_confirmed_handwriting_only_in_ocr_batches() -> Result<()> {
    use crate::{
        handwriting::{self, LocalCorrections, Provider},
        retrieval::notebook::{
            NotebookSourceReceipt, OrderedNotebookImages, PatternedPaper, WRITER_VISUAL_REVISION,
        },
    };

    let fixture = SimulatorLedger::new();
    let ledger = fixture.open_targets()?;
    let source = fixture_source(Uuid::new_v4());
    let order = [
        source.page,
        Uuid::new_v4(),
        Uuid::new_v4(),
        Uuid::new_v4(),
        Uuid::new_v4(),
    ];
    let pngs = [12, 255, 36, 48, 60]
        .map(fixture_png)
        .into_iter()
        .collect::<Result<Vec<_>>>()?;
    let originals: Vec<_> = order
        .iter()
        .copied()
        .zip(pngs.iter().map(Vec::as_slice))
        .collect();
    let run = |config: &Config,
               patterned_paper: &std::collections::BTreeMap<_, _>|
     -> Result<(Model, String)> {
        let mut source = source.clone();
        let images = OrderedNotebookImages {
            document: source.document,
            order: &order,
            originals: &originals,
            buddy_pages: &Default::default(),
            patterned_paper,
        };
        let receipt = NotebookSourceReceipt {
            saved_source_revision: digest(b"sealed notebook"),
            ordered_image_sha256: images.image_digest()?,
        };
        source.content_revision = Some(receipt.saved_source_revision.clone());
        source.order_revision = Some(images.order_revision()?);
        let conversation = Uuid::new_v4();
        ledger.create(conversation, Uuid::new_v4(), 1)?;
        let request = scope(&ledger, conversation, &source)?;
        let mut pages: Vec<_> = (1..=5).map(|page| json!({
            "page":page, "status":"readable", "writing":format!("Target {page}"), "visual_observation":""
        })).collect();
        pages[1] = json!({"page":2, "status":"blank", "writing":"", "visual_observation":""});
        let mut model = Model {
            replies: [
                json!({"pages":&pages[..4]}).to_string(),
                json!({"pages":&pages[4..]}).to_string(),
                "Map of the five originals".into(),
                "# Notes\n\nFive original pages.".into(),
            ]
            .into(),
            ..Model::default()
        };
        let (report, _) = Dispatch::local(config, &ledger)?.whole_notebook(
            &ledger,
            &mut model,
            "Make a note from the whole notebook.",
            None,
            &images,
            &receipt,
            "fixture",
            &config.personalization_snapshot()?,
            &request,
            &mut || Ok(source.clone()),
        )?;
        let draft =
            ledger.writer_turn(report.draft.expect("Writer produced a draft"), conversation)?;
        let record = ledger
            .store()
            .value(Namespace::Source, draft.sources[0])?
            .unwrap();
        let Record::ArchivedNormalizedSource(archive) = Ledger::decode(&record)? else {
            anyhow::bail!("notebook archive absent");
        };
        assert_eq!(archive.source_sha256, receipt.ordered_image_sha256);
        let notebook = archive.load(ledger.store())?;
        let blank = &notebook.document().units[1];
        assert_eq!((blank.page, blank.text.as_str()), (Some(2), ""));
        Ok((model, archive.extractor_revision))
    };

    let mut config = Config {
        paths: ledger.store().paths.clone(),
        ..Config::default()
    };
    let plain_paper = Default::default();
    let (plain, plain_revision) = run(&config, &plain_paper)?;
    assert_eq!(
        plain_revision,
        format!("{WRITER_VISUAL_REVISION}{}", digest(b"fixture"))
    );
    let profile = Uuid::new_v4();
    config.handwriting = handwriting::Configuration {
        enabled: true,
        profile: Some(profile),
    };
    let confirm = |image: &[u8], correction: &str| {
        let command = json!({
            "handwriting_version":1, "command":"confirm", "profile":profile,
            "correction":Uuid::new_v4(), "operation":Uuid::new_v4(), "expected_heads":[],
            "confirmation":"user-confirmed", "original_text":"Earlier reading",
            "corrected_text":correction, "confirmed_ms":1,
            "provenance":{"kind":"caller-confirmed-sample","description":"Synthetic notebook handwriting","source":null},
            "sample_png_base64":STANDARD.encode(image),
        });
        let input = handwriting::parse(&mut Cursor::new(command.to_string().into_bytes())).unwrap();
        let result = LocalCorrections::new(ledger.store().clone(), &config)
            .unwrap()
            .execute(input);
        assert_eq!(result.status, handwriting::Status::Complete);
    };
    // The last original is outside the first batch. Neither batch may use it as an example.
    confirm(&pngs[4], "Target must stay excluded");
    let (empty, empty_revision) = run(&config, &plain_paper)?;
    assert_eq!(empty.seen[..2], plain.seen[..2]);
    assert_eq!(empty_revision, plain_revision);

    let reference = fixture_png(196)?;
    let correction = "Reference handwriting only";
    confirm(&reference, correction);
    let (personalized, revision) = run(&config, &plain_paper)?;
    assert_ne!(revision, plain_revision);
    assert!(revision.starts_with(WRITER_VISUAL_REVISION));
    assert_eq!(personalized.seen.len(), 4);
    for (i, (texts, attachments)) in personalized.seen[..2].iter().enumerate() {
        assert!(texts.iter().any(|text| text.contains(correction)));
        assert!(texts
            .iter()
            .all(|text| !text.contains("Target must stay excluded")));
        assert_eq!(attachments[0], STANDARD.encode(&reference));
        assert_eq!(attachments[1..], plain.seen[i].1);
    }
    for (texts, attachments) in &personalized.seen[2..] {
        assert!(attachments.is_empty());
        assert!(texts.iter().all(|text| !text.contains(correction)));
    }
    let paper = std::collections::BTreeMap::from([
        (order[1], PatternedPaper::PaperOnly),
        (order[4], PatternedPaper::Ink),
    ]);
    let (patterned, patterned_revision) = run(&config, &paper)?;
    let profile_digest = revision.strip_prefix(WRITER_VISUAL_REVISION).unwrap();
    assert_eq!(
        patterned_revision,
        format!("{WRITER_VISUAL_REVISION}stock-paper-ink-only-v2:{profile_digest}")
    );
    for (batch, expected) in [json!({"2":"paper-only"}), json!({"5":"ink"})]
        .into_iter()
        .enumerate()
    {
        let (texts, attachments) = &patterned.seen[batch];
        let manifest = texts
            .iter()
            .filter_map(|text| serde_json::from_str::<Value>(text).ok())
            .find(|value| value["protocol"] == "writer-notebook-page-evidence-v1")
            .expect("missing original-page manifest");
        assert_eq!(manifest["patterned_paper"], expected);
        assert!(texts.iter().any(|text| text.contains(correction)));
        assert!(texts
            .iter()
            .all(|text| !text.contains("Target must stay excluded")));
        assert_eq!(attachments, &personalized.seen[batch].1);
    }
    for (texts, attachments) in &patterned.seen[2..] {
        assert!(attachments.is_empty());
        assert!(texts.iter().all(|text| !text.contains(correction)));
    }
    Ok(())
}

#[test]
fn maintained_combined_fixture_runs() {
    let scenario = serde_json::from_str(include_str!(
        "../../docs/simulator/scenarios/combined-reader-writer-reader.json"
    ))
    .unwrap();
    run_notebook(&scenario, false).unwrap();
    run(scenario).unwrap();
}

fn run_notebook(scenario: &Scenario, preference_enabled: bool) -> Result<usize> {
    use writer::notebook::{
        command::{Generate, Refine, Request},
        runner::Status,
        ValidatedNotebook,
    };
    let fixture = SimulatorLedger::new();
    let ordinary = fixture.open()?;
    let paths = ordinary.store().paths.clone();
    drop(ordinary);
    let ledger = Ledger::new(std::sync::Arc::new(
        crate::storage::Store::prepare_notebook(paths)?,
    ));
    let conversation = Uuid::new_v4();
    ledger.create(conversation, Uuid::new_v4(), 1)?;
    let source = fixture_source(scenario.document.document);
    let mut observe = || Ok(source.clone());
    let (attachments, associations) = seed_shared_images(&ledger, conversation, &source)?;
    let config: Config = serde_json::from_value(
        json!({"personalization":{"enabled":preference_enabled,"text":scenario.preference}}),
    )?;
    let mut dispatch = Dispatch::local(&config, &ledger)?;
    let admitted = scope(&ledger, conversation, &source)?;
    let raw = serde_json::to_vec(&scenario.document)?;
    let sha256 = digest(&raw);
    let frozen = ValidatedNotebook::from_bytes(&raw, &sha256)?;
    let guidance = "Keep each equation exactly as written.";
    let request = Request::GenerateNotebook(Box::new(Generate {
        conversation,
        operation: admitted.operation,
        request: scenario.requests[1].clone(),
        document_file: fixture.0.join("unused-owner-frozen-input.json"),
        document_sha256: sha256,
        selection: crate::conversation::TextScope::SuppliedNotebook,
        guidance: Some(guidance.into()),
        max_model_calls: 2,
        history_range: None,
    }));
    let response = scenario.replies[1].clone();
    let mut model = Model {
        replies: ["x = 7".to_owned(), response.clone()].into(),
        ..Model::default()
    };
    let (report, output) = dispatch.notebook(
        &ledger,
        &mut model,
        &request,
        Some(frozen.clone()),
        &config.personalization_snapshot()?,
        &admitted,
        &mut observe,
    )?;
    ensure!(
        report.status == Status::Generated && model.seen.len() == 2,
        "routed notebook failed: {:?}",
        report.failure
    );
    ensure!(
        model.seen[0].1.is_empty() && model.seen[1].1 == attachments,
        "notebook stage attachments changed"
    );
    let preference_part =
        crate::config::personalization::receiving_prompt_part(&scenario.preference);
    for (parts, _) in &model.seen {
        if preference_enabled {
            ensure!(
                parts.len() == 3
                    && parts[0]
                        .contains("explicit_guidance take precedence over the saved preference")
                    && parts[1] == preference_part,
                "notebook stage lost the precedence of the current guidance"
            );
        } else {
            ensure!(
                parts.len() == 2 && !parts[0].contains("over the saved preference"),
                "disabled notebook preference changed the stage instructions"
            );
        }
    }
    let reduce: Value = serde_json::from_str(
        model.seen[1]
            .0
            .last()
            .ok_or_else(|| anyhow::anyhow!("reducer payload absent"))?,
    )?;
    let map: Value = serde_json::from_str(
        model.seen[0]
            .0
            .last()
            .ok_or_else(|| anyhow::anyhow!("map payload absent"))?,
    )?;
    for frame in [&map, &reduce] {
        ensure!(
            frame["request"] == scenario.requests[1] && frame["explicit_guidance"] == guidance,
            "notebook stage changed the current request or its guidance"
        );
    }
    ensure!(
        map.get("historical_images").is_none(),
        "map received image associations"
    );
    use crate::conversation::notebook::{notebook_input_digest, NotebookStageKind, REDUCE_PROMPT};
    let parts = &model.seen[1].0;
    let input_digest = notebook_input_digest(REDUCE_PROMPT, parts)?;
    ensure!(ledger.inspect(conversation, false)?.iter().any(|record| matches!(record,
        Record::NotebookStage(stage) if stage.kind == NotebookStageKind::Reduce && stage.input_digest == input_digest
    )), "reducer did not persist its exact input digest");
    let mut reordered = reduce.clone();
    reordered["historical_images"]
        .as_array_mut()
        .ok_or_else(|| anyhow::anyhow!("image associations absent"))?
        .swap(0, 1);
    let mut changed_parts = parts.clone();
    *changed_parts
        .last_mut()
        .ok_or_else(|| anyhow::anyhow!("reducer payload absent"))? =
        serde_json::to_string(&reordered)?;
    ensure!(
        notebook_input_digest(REDUCE_PROMPT, &changed_parts)? != input_digest,
        "reducer digest did not bind association order"
    );
    let mut reassigned = reduce.clone();
    reassigned["historical_images"][2]["attachment_index"] = json!(1);
    *changed_parts
        .last_mut()
        .ok_or_else(|| anyhow::anyhow!("reducer payload absent"))? =
        serde_json::to_string(&reassigned)?;
    ensure!(
        notebook_input_digest(REDUCE_PROMPT, &changed_parts)? != input_digest,
        "reducer digest did not bind attachment assignment"
    );
    ensure!(
        reduce["history"][0]["text"] == "Earlier image question?"
            && reduce["historical_images"] == associations
            && reduce["historical_png_base64_sha256"]
                == json!(attachments
                    .iter()
                    .map(|image| digest(image.as_bytes()))
                    .collect::<Vec<_>>()),
        "reducer receiving context changed"
    );
    let visible = scope(&ledger, conversation, &source)?;
    let draft = report
        .draft
        .ok_or_else(|| anyhow::anyhow!("notebook draft absent"))?;
    dispatch.record_output(
        &ledger,
        &visible,
        &output.ok_or_else(|| anyhow::anyhow!("notebook output witness absent"))?,
        crate::conversation::CompletionEvidence {
            native_operation: visible.operation,
            exact_text: response.clone(),
            observation: source.clone(),
            procedure: "simulated-notebook-writer-readback".into(),
        },
        &mut observe,
    )?;
    let current = scope(&ledger, conversation, &source)?;
    let mut repeated = scope(&ledger, conversation, &source)?;
    repeated.operation = admitted.operation;
    ensure!(
        dispatch
            .notebook(
                &ledger,
                &mut model,
                &request,
                Some(frozen),
                &config.personalization_snapshot()?,
                &repeated,
                &mut observe
            )
            .is_err(),
        "routed notebook operation replayed"
    );
    model.replies.push_back(scenario.replies[2].clone());
    dispatch.reader(
        &ledger,
        &mut model,
        &scenario.requests[2],
        None,
        &current,
        &mut observe,
    )?;
    ensure!(model.seen.len() == 3, "notebook route model count changed");
    let reader: Value = serde_json::from_str(
        model.seen[2]
            .0
            .last()
            .ok_or_else(|| anyhow::anyhow!("Reader payload absent"))?,
    )?;
    ensure!(
        reader["history"][3]["text"] == response
            && reader["historical_images"] == associations
            && model.seen[2].1 == attachments,
        "notebook handback changed"
    );
    let refinement = scope(&ledger, conversation, &source)?;
    let request = Request::RefineNotebook(Box::new(Refine {
        conversation,
        operation: refinement.operation,
        request: "Keep the original units.".into(),
        draft,
        max_model_calls: 2,
        history_range: None,
    }));
    let cancel = std::rc::Rc::new(std::cell::Cell::new(false));
    let flag = cancel.clone();
    let mut late = Model {
        replies: ["Late map result".to_owned()].into(),
        after_execute: Some(Box::new(move || {
            flag.set(true);
            Ok(())
        })),
        ..Model::default()
    };
    let (refused, output) = dispatch.notebook(
        &ledger,
        &mut late,
        &request,
        None,
        &config.personalization_snapshot()?,
        &refinement,
        &mut || {
            ensure!(!cancel.get(), "simulated notebook cancellation");
            Ok(source.clone())
        },
    )?;
    ensure!(
        refused.status == Status::Canceled && output.is_none() && late.seen.len() == 1,
        "canceled notebook refinement continued"
    );
    Ok(model.seen.len())
}

#[cfg(all(target_os = "linux", feature = "installed-resident-output"))]
#[test]
fn typed_reader_uses_the_corrected_target_on_its_bound_source_page() -> Result<()> {
    use crate::{
        conversation::{
            target::{geometry::Geometry, Candidate, RecordRef, Understanding},
            target_source::tests::{fixture, user},
            BindingAcquisition, BindingReceipt, ExpectedHeads, TargetChange,
        },
        workflow::{
            conversation_dispatch::TypedReplyDelivery,
            exchange_history::{PageOwner, SubmittedReaderPage},
        },
    };
    use anyhow::Context as _;

    const REQUEST: &str = "Make a note from just the circled part.";
    const REGION_TEXT: &str = "Divide 24 by 6.";
    const DRAFT: &str = "# Marked note\n\nDivision within the selected region.";

    let (_files, ledger, conversation, _) = fixture();
    let source = fixture_source(Uuid::new_v4());
    let page_image = |tone| -> Result<Vec<u8>> {
        let mut png = Cursor::new(Vec::new());
        image::GrayImage::from_fn(192, 128, |x, y| {
            image::Luma([if x < 96 && y < 64 { tone } else { 193 }])
        })
        .write_to(&mut png, image::ImageFormat::Png)?;
        Ok(png.into_inner())
    };
    let (capture, _) = resident::seed(&ledger, conversation, &source, page_image(41)?)?;
    let buddy = Uuid::new_v4();
    let page_order = vec![source.page, buddy];
    let operation = Uuid::new_v4();
    let root = || ledger.expected(Namespace::Conversation, conversation);
    ledger.bind(
        operation,
        root()?,
        ExpectedHeads::default(),
        BindingReceipt {
            operation,
            conversation,
            request_fingerprint: "typed-follow-up".into(),
            adapter_fingerprint: "11".repeat(32),
            source: source.clone(),
            intended_target: Some(buddy),
            observed_document: source.document,
            observed_page: buddy,
            expected_order: page_order.clone(),
            observed_order: page_order,
            persisted_revision: "saved".into(),
            observed_ms: 3,
            evidence_origin: "installed-native-guarded-v1".into(),
            acquisition: BindingAcquisition::ExistingAdjacent,
        },
    )?;
    let visit = SourceObservation {
        page: buddy,
        ..source.clone()
    };
    let config = Config::default();
    let mut dispatch = Dispatch::local(&config, &ledger)?;
    let mut ask = || -> Result<(Value, Vec<String>)> {
        let scope = scope(&ledger, conversation, &visit)?;
        let request = Turn {
            id: writer::stage(scope.operation, "composer-user"),
            exchange: scope.operation,
            text: Some("What was the circled expression?".into()),
            ..user(conversation)
        };
        let saved = ledger.append_reader_submission(scope.root.clone(), request)?;
        let mut model = Model {
            replies: ["24 / 6".to_owned()].into(),
            ..Default::default()
        };
        dispatch.reader_submitted(&ledger, &mut model, saved, None, &scope, &mut || {
            Ok(visit.clone())
        })?;
        let [(parts, images)] = model.seen.as_slice() else {
            anyhow::bail!("expected one follow-up")
        };
        Ok((serde_json::from_str(&parts[1])?, images.clone()))
    };
    let draft_from_mark = |target: Option<&RecordRef>| -> Result<()> {
        let owner = PageOwner {
            document: visit.document,
            page: visit.page,
            visit: visit.visit.clone(),
            session: visit.session.clone(),
        };
        let mut page = modeled_note_page(&ledger, conversation, owner)?;
        let history = page.state.content.exchanges.clone();
        let current = page.observe_source()?;
        let request = scope(&ledger, conversation, &current)?;
        let submitted = submit_typed_question(&ledger, &request, REQUEST)?;
        let saved_user = submitted.turn().clone();
        let mut model = DraftModel::default();
        model
            .0
            .replies
            .push_back(r#"{"kind":"marked-draft"}"#.into());
        if target.is_some() {
            model.0.replies.extend([
                json!({"pages": [{"page": 1, "status": "transcribed", "text": REGION_TEXT}]})
                    .to_string(),
                DRAFT.into(),
            ]);
        }
        let delivery = Dispatch::local(&config, &ledger)?
            .with_regional_writer_model("fixture".into())
            .answer_typed_followup(&ledger, &mut model, submitted, current, &mut page);
        match target {
            Some(_) => assert_eq!(delivery?, TypedReplyDelivery::Confirmed),
            None => assert!(format!("{:#}", delivery.unwrap_err())
                .contains(crate::conversation_feedback::MISSING_MARK)),
        }
        assert_eq!(page.state.content.exchanges[1..], history);
        let [question, reply] = page.state.content.exchanges[0].turns.as_slice() else {
            anyhow::bail!("expected the submitted question and one reply");
        };
        assert_eq!(
            (question.id, question.text.as_str()),
            (saved_user.id, REQUEST)
        );
        let draft_id = writer::stage(saved_user.exchange, "draft");
        let Some(target) = target else {
            assert_eq!(reply.text, crate::conversation_feedback::MISSING_MARK);
            assert_eq!(model.0.seen.len(), 1);
            assert!(ledger
                .expected(Namespace::Conversation, draft_id)?
                .0
                .is_empty());
            return Ok(());
        };
        assert_eq!(reply.id, draft_id);
        assert!(reply.text.contains("About: 24 / 6"));
        assert!(reply.text.contains("Division within the selected region."));
        let [_, (_, normalization_images), (parts, writer_images)] = model.0.seen.as_slice() else {
            anyhow::bail!("expected one routing, one normalization and one Writer request");
        };
        let [masked] = normalization_images.as_slice() else {
            anyhow::bail!("normalization should receive only the masked source");
        };
        let masked = image::load_from_memory(&STANDARD.decode(masked)?)?.to_luma8();
        assert_eq!(masked.dimensions(), (192, 128));
        assert_eq!(masked.get_pixel(32, 32).0, [41]);
        assert_eq!(masked.get_pixel(150, 32).0, [255]);
        assert!(writer_images.is_empty());
        let payload: Value = serde_json::from_str(parts.last().context("Writer payload absent")?)?;
        assert_eq!(payload["request"], REQUEST);
        assert_eq!(
            payload["source_units"]
                .as_array()
                .context("Writer source units absent")?
                .len(),
            1
        );
        assert_eq!(payload["source_units"][0]["text"], REGION_TEXT);

        let records = ledger.inspect(conversation, false)?;
        let turns: Vec<_> = records
            .iter()
            .filter_map(|record| match record {
                Record::Turn(turn) if turn.exchange == saved_user.exchange => Some(turn),
                _ => None,
            })
            .collect();
        let [question, draft] = turns.as_slice() else {
            anyhow::bail!("the scoped draft must reuse the submitted exchange");
        };
        assert_eq!(
            (question.id, question.sequence),
            (saved_user.id, saved_user.sequence)
        );
        assert_eq!(question.text.as_deref(), Some(REQUEST));
        assert_eq!(question.mode, Mode::Writer);
        assert_eq!((draft.id, &draft.outcome), (draft_id, &Outcome::Generated));
        let [source_id] = draft.sources.as_slice() else {
            anyhow::bail!("scoped draft must have one source");
        };
        let regional = records
            .iter()
            .find_map(|record| match record {
                Record::RegionSource(region) if region.id == *source_id => Some(region),
                _ => None,
            })
            .context("scoped draft did not retain a regional source")?;
        assert_eq!((&regional.target, regional.turn), (target, saved_user.id));
        assert_eq!(regional.original.sha256, capture.original_png.sha256);
        Ok(())
    };

    // The fixture's earlier target belongs to another page in this conversation.
    let (before, attached) = ask()?;
    assert!(before.get("targets").is_none());
    assert!(!attached.is_empty());
    draft_from_mark(None)?;

    let candidate = Candidate {
        subject: "24 / 8".into(),
        geometry: Some(Geometry {
            components: vec![vec![[0, 0], [500000, 0], [500000, 500000], [0, 500000]]],
        }),
        understanding: Understanding::Interpreted,
    };
    ledger.change_target(
        Uuid::new_v4(),
        root()?,
        user(conversation),
        &TargetChange::Retarget {
            source: capture.id,
            candidate,
        },
    )?;
    let initial = ledger
        .current_resident_writer_target(conversation, source.document, source.page)?
        .expect("original circled expression");
    ledger.change_target(
        Uuid::new_v4(),
        root()?,
        user(conversation),
        &TargetChange::CorrectSubject {
            target: initial.clone(),
            subject: "24 / 6".into(),
        },
    )?;
    let corrected = ledger
        .current_resident_writer_target(conversation, source.document, source.page)?
        .expect("corrected circled expression");
    assert_ne!(initial.revision, corrected.revision);

    // A later capture of this page does not change which frame the correction describes.
    resident::seed(&ledger, conversation, &source, page_image(97)?)?;
    let (followup, images) = ask()?;
    let targets = followup["targets"]
        .as_array()
        .expect("saved target must reach the model");
    assert_eq!(targets.len(), 1);
    assert_eq!(targets[0]["reference"], json!(corrected));
    assert_eq!(targets[0]["target"]["candidate"]["subject"], "24 / 6");
    assert_eq!(followup["target_uses"][0]["action"], "inherit");
    assert!(followup["target_uses"][0]["about"].is_null());
    assert_eq!(images, attached);
    draft_from_mark(Some(&corrected))?;
    Ok(())
}

#[cfg(all(target_os = "linux", feature = "installed-resident-output"))]
#[test]
fn stock_typed_followup_keeps_the_chat_and_only_the_latest_left_page_image() -> Result<()> {
    use crate::conversation::{BindingAcquisition, BindingReceipt, ExpectedHeads};
    use crate::device::stock_reader::PROCEDURE;

    let files = SimulatorLedger::new();
    let ledger = files.open()?;
    let conversation = Uuid::new_v4();
    ledger.create(conversation, Uuid::new_v4(), 1)?;
    let source = SourceObservation {
        capability_revision: PROCEDURE.into(),
        evidence_procedure: PROCEDURE.into(),
        content_revision: Some("11".repeat(32)),
        order_revision: Some("22".repeat(32)),
        ..fixture_source(Uuid::new_v4())
    };
    let buddy = Uuid::new_v4();
    let operation = Uuid::new_v4();
    let root = || ledger.expected(Namespace::Conversation, conversation);
    ledger.bind(
        operation,
        root()?,
        ExpectedHeads::default(),
        BindingReceipt {
            operation,
            conversation,
            request_fingerprint: "typed-stock-follow-up".into(),
            adapter_fingerprint: "33".repeat(32),
            source: source.clone(),
            intended_target: Some(buddy),
            observed_document: source.document,
            observed_page: buddy,
            expected_order: vec![source.page],
            observed_order: vec![source.page, buddy],
            persisted_revision: "saved".into(),
            observed_ms: 1,
            evidence_origin: PROCEDURE.into(),
            acquisition: BindingAcquisition::Inserted,
        },
    )?;
    let save = |page: &SourceObservation, tone: u8| -> Result<(Uuid, String)> {
        let mut png = Cursor::new(Vec::new());
        image::GrayImage::from_pixel(1404, 1872, image::Luma([tone]))
            .write_to(&mut png, image::ImageFormat::Png)?;
        let updated = SourceObservation {
            content_revision: Some(digest(png.get_ref())),
            ..page.clone()
        };
        seed_image_bytes(
            &ledger,
            conversation,
            &updated,
            png.into_inner(),
            "reader-saved-source",
            0,
        )
    };
    save(&source, 41)?;
    let (latest_id, latest_image) = save(&source, 97)?;
    save(
        &SourceObservation {
            page: Uuid::new_v4(),
            ..source.clone()
        },
        123,
    )?;
    let earlier = scope(&ledger, conversation, &source)?;
    ledger.append(
        Uuid::new_v4(),
        earlier.root.clone(),
        Turn {
            role: Role::Assistant,
            outcome: Outcome::Generated,
            ..typed_question(&earlier, "4")
        },
        vec![],
    )?;
    let visit = SourceObservation {
        page: buddy,
        ..source.clone()
    };
    let next = scope(&ledger, conversation, &visit)?;
    let submitted = submit_typed_question(&ledger, &next, "double that")?;
    let mut model = Model {
        replies: ["8".into()].into(),
        ..Default::default()
    };
    Dispatch::local(&Config::default(), &ledger)?.reader_submitted(
        &ledger,
        &mut model,
        submitted,
        None,
        &next,
        &mut || Ok(visit.clone()),
    )?;
    let [(parts, images)] = model.seen.as_slice() else {
        anyhow::bail!("expected one submission")
    };
    let payload: Value = serde_json::from_str(&parts[1])?;
    assert_eq!(payload["request"], "double that");
    assert_eq!(payload["history"].as_array().unwrap().len(), 4);
    assert_eq!(payload["history"][3]["text"], "4");
    assert_eq!(payload["history"][3]["role"], "assistant");
    assert_eq!(images.as_slice(), [latest_image]);
    assert_eq!(payload["historical_images"][0]["source"], json!(latest_id));

    // The same page changes again, but this time the request fails. Only
    // the new image belongs to the clarification, never the failure text.
    let (failed_id, failed_image) = save(&source, 151)?;
    let failed = ledger
        .inspect(conversation, false)?
        .into_iter()
        .find_map(|record| match record {
            Record::Turn(turn) if turn.sources == [failed_id] => Some(turn),
            _ => None,
        })
        .ok_or_else(|| anyhow::anyhow!("missing stock request"))?;
    let failed_exchange = failed.exchange;
    ledger.record_opened_reader_failure(
        Uuid::new_v4(),
        root()?,
        ledger.expected(Namespace::Conversation, failed.id)?,
        failed,
        crate::conversation::AttemptReason::ProviderFailure,
    )?;
    let clarify = scope(&ledger, conversation, &visit)?;
    let submitted = submit_typed_question(&ledger, &clarify, "Use the new figure")?;
    model.replies.push_back("12".into());
    Dispatch::local(&Config::default(), &ledger)?.reader_submitted(
        &ledger,
        &mut model,
        submitted,
        None,
        &clarify,
        &mut || Ok(visit.clone()),
    )?;
    assert_eq!(model.seen.len(), 2);
    let (parts, images) = &model.seen[1];
    let payload: Value = serde_json::from_str(&parts[1])?;
    assert_eq!(images.as_slice(), [failed_image]);
    assert_eq!(payload["historical_images"][0]["source"], json!(failed_id));
    assert!(payload["history"]
        .as_array()
        .unwrap()
        .iter()
        .all(|turn| turn["exchange"] != json!(failed_exchange)));
    Ok(())
}

#[test]
fn typed_followup_presents_the_question_and_answer_on_the_original_conversation() -> Result<()> {
    use super::exchange_history::Case;
    exercise_typed_page(
        None,
        &[
            (false, None),
            (true, None),
            (false, Some(Case::Refused)),
            (true, Some(Case::Refused)),
            (false, Some(Case::ChangedReadback)),
            (true, Some(Case::ChangedReadback)),
            (false, Some(Case::Unknown)),
            (true, Some(Case::Unknown)),
        ],
    )
}

#[cfg(all(test, target_os = "linux"))]
const TYPED_WRITER_REFUSAL: &str = "fixture-provider-refusal";

#[cfg(all(test, target_os = "linux"))]
#[derive(Default)]
struct DraftModel(Model);

#[cfg(all(test, target_os = "linux"))]
impl LLMEngine for DraftModel {
    fn add_text_content(&mut self, text: &str) {
        self.0.add_text_content(text);
    }
    fn add_image_content(&mut self, image: &str) {
        self.0.add_image_content(image);
    }
    fn clear_content(&mut self) {
        self.0.clear_content();
    }
    fn execute(&mut self) -> Result<String> {
        let text = self.0.execute()?;
        ensure!(text != TYPED_WRITER_REFUSAL, "fixture provider refused");
        Ok(text)
    }
    fn execute_with_deadline(
        &mut self,
        progress: &mut dyn FnMut() -> Result<()>,
        handoff: &mut crate::llm::ModelHandoff<'_>,
        _deadline: std::time::Instant,
    ) -> Result<String> {
        progress()?;
        let mut result = None;
        handoff(&mut || {
            result = Some(self.execute()?);
            Ok(())
        })?;
        progress()?;
        result.ok_or_else(|| anyhow::anyhow!("draft model was not submitted"))
    }
}

#[cfg(target_os = "linux")]
#[test]
fn typed_conversation_draft_reuses_the_committed_turn_and_shows_the_saved_note() -> Result<()> {
    use super::exchange_history::{seed, ModeledPage};
    use crate::workflow::{
        conversation_dispatch::TypedReplyDelivery,
        exchange_history::{project, Content, PageState, SubmittedReaderPage},
    };
    use anyhow::Context as _;

    const INPUT: &str = "  Make a note based on this conversation.  ";
    const PRIOR: &str = "Answer 0.\nPreserve newlines.";
    const DRAFT: &str = "# Conversation note\n\nPreserve newlines.";
    const UNRENDERABLE: &str = "# Conversation note\n\n2 × 3 = 6";
    const REFUSAL: &str = TYPED_WRITER_REFUSAL;
    const ACCEPT: &str = "Yes, go ahead.";
    const QUESTION: &str = "Why do my notes use this notation?";

    let verify_cleanup = |paths, conversation| -> Result<()> {
        let mut session =
            crate::storage::conversation_cleanup::Session::open(paths, &Default::default())?;
        let snapshot = session.snapshot(conversation)?;
        let eligible =
            crate::conversation::cleanup::eligible(&snapshot, conversation, &mut session.budget)?;
        assert!(!eligible.requires_deleted_page);
        assert_eq!(eligible.summary.turns, 4);
        Ok(())
    };

    for (input, draft_reply, reader_enabled, enabled) in [
        (INPUT, Some(DRAFT), true, true),
        ("Turn our discussion into a note.", Some(DRAFT), false, true),
        (ACCEPT, Some(DRAFT), true, true),
        (INPUT, Some(DRAFT), true, false),
        (INPUT, Some(UNRENDERABLE), true, true),
        (INPUT, Some(REFUSAL), true, true),
        ("What does this mean?", None, false, true),
        (QUESTION, None, true, true),
        ("Don't write a note. Explain the answer.", None, true, true),
    ] {
        let files = SimulatorLedger::new();
        let cleanup =
            !enabled || (!reader_enabled && draft_reply.is_none()) || draft_reply == Some(REFUSAL);
        let ledger = if cleanup {
            files.open()?
        } else {
            files.open_targets()?
        };
        let (conversation, owner, source_image, export, _) = seed(&ledger, 1)?;
        let earlier_exchange = Uuid::new_v4();
        let awaiting_id = writer::stage(earlier_exchange, "reader-draft");
        let earlier_reply = if input == ACCEPT {
            "4. I can turn our conversation into a note if you like."
        } else {
            "4"
        };
        let awaiting_page = Outcome::AwaitingPage {
            document: owner.document,
            page: owner.page,
            prewrite: None,
        };
        if !cleanup {
            let earlier = RequestScope {
                conversation,
                operation: earlier_exchange,
                root: ledger.expected(Namespace::Conversation, conversation)?,
                source: fixture_source(owner.document),
            };
            let prior_user = typed_question(&earlier, "What is 24 / 6?");
            ledger.append(Uuid::new_v4(), earlier.root, prior_user.clone(), vec![])?;
            let awaiting = Turn {
                id: awaiting_id,
                role: Role::Assistant,
                outcome: Outcome::Generated,
                text: Some(earlier_reply.into()),
                ..prior_user
            };
            ledger.append(
                Uuid::new_v4(),
                ledger.expected(Namespace::Conversation, conversation)?,
                awaiting,
                vec![],
            )?;
            let saved = ledger
                .store()
                .value(Namespace::Conversation, awaiting_id)?
                .context("previous Reader answer missing")?;
            let Record::Turn(mut awaiting) = Ledger::decode(&saved)? else {
                anyhow::bail!("previous Reader answer is not a turn");
            };
            awaiting.outcome = awaiting_page.clone();
            ledger.advance(
                Uuid::new_v4(),
                ledger.expected(Namespace::Conversation, conversation)?,
                ledger.expected(Namespace::Conversation, awaiting_id)?,
                awaiting,
            )?;
        }
        let history = project(&ledger, conversation, &owner, "")?.exchanges;
        let mut page = ModeledPage {
            state: PageState {
                owner: owner.clone(),
                content: Content {
                    header: "ReMarkableBuddies".into(),
                    composer: String::new(),
                    status: String::new(),
                    unrelated: "owner annotation".into(),
                    exchanges: history.clone(),
                },
                seal: "post-clear".into(),
            },
            order_revision: None,
            receipt: None,
            fault: None,
            calls: 0,
            pair_operation: None,
            on_source_read: None,
            on_typed_save: None,
            supports_answer: Some(|_, text| text.is_ascii()),
        };
        let source = page.observe_source()?;
        let request = scope(&ledger, conversation, &source)?;
        let submitted = submit_typed_question(&ledger, &request, input)?;
        let user_id = submitted.turn().id;
        let exchange = submitted.turn().exchange;
        let sequence = submitted.turn().sequence;
        let mut config = Config {
            product_settings: Some(Some(serde_json::from_value(json!({
                "schema_version": 1,
                "reader_enabled": reader_enabled,
                "writer_enabled": enabled,
                "export_destination": "disabled"
            }))?)),
            ..Default::default()
        };
        // Change the live preference on the first page read after Submit.
        // Both the routing request and a routed Writer draft must use the old one.
        const BEFORE: &str = "Use short paragraphs.";
        const AFTER: &str = "Answer in bullet points.";
        let live = if matches!(input, ACCEPT | QUESTION) {
            config.paths = ledger.store().paths.clone();
            config.personalization.enabled = true;
            config.personalization.text = BEFORE.into();
            let path = files.0.join("config.json");
            crate::storage::files::atomic(&path, &serde_json::to_vec(&config)?)?;
            config = Config::load(Some(path.clone()))?;
            let live = crate::config::personalization::start_live(&config, ledger.store().clone())?;
            let mut pending = Some(path);
            page.on_source_read = Some(Box::new(move |_, _| {
                if let Some(path) = pending.take() {
                    crate::config::personalization::fixture_save_live(&path, AFTER)?;
                }
                Ok(())
            }));
            Some(live)
        } else {
            None
        };
        let mut dispatch = Dispatch::local(&config, &ledger)?;
        let mut model = DraftModel::default();
        model.0.replies.push_back(if draft_reply.is_some() {
            r#"{"kind":"conversation-draft"}"#.into()
        } else if !reader_enabled {
            r#"{"kind":"reader-request"}"#.into()
        } else {
            "An ordinary Reader reply.".into()
        });
        if enabled {
            if let Some(reply) = draft_reply {
                model.0.replies.push_back(reply.into());
            }
        }
        let delivery =
            dispatch.answer_typed_followup(&ledger, &mut model, submitted, source, &mut page);
        if let Some(live) = live {
            assert_eq!(
                config.request_personalization()?.effective_text(),
                Some(AFTER)
            );
            let expected = crate::config::personalization::receiving_prompt_part(BEFORE);
            for (parts, _) in &model.0.seen {
                assert_eq!(parts.iter().filter(|part| **part == expected).count(), 1);
                assert!(!parts.iter().any(|part| part.contains(AFTER)));
            }
            drop(live);
        }
        let disabled = if !enabled && draft_reply.is_some() {
            Some(Mode::Writer)
        } else if !reader_enabled && draft_reply.is_none() {
            Some(Mode::Reader)
        } else {
            None
        };
        if let Some(disabled) = disabled {
            let text = crate::conversation_feedback::disabled_buddy_reply(&disabled);
            assert!(format!("{:#}", delivery.unwrap_err()).contains(text));
            assert_eq!(model.0.seen.len(), 1);
            if disabled == Mode::Reader {
                assert!(model.0.seen[0].0[0].contains("Do not generate a Reader answer."));
            }
            assert_eq!(page.calls, 2);
            let [question, reply] = page.state.content.exchanges[0].turns.as_slice() else {
                anyhow::bail!("expected one question and its disabled-mode reply");
            };
            assert_eq!((question.id, question.text.as_str()), (user_id, input));
            assert_eq!(reply.text, text);
            drop((dispatch, ledger));
            let reopened = files.open()?;
            assert_eq!(
                project(&reopened, conversation, &owner, "")?.exchanges[0].turns[1].text,
                text
            );
            assert!(reopened
                .expected(Namespace::Conversation, writer::stage(exchange, "draft"))?
                .0
                .is_empty());
            assert!(reopened
                .expected(
                    Namespace::Conversation,
                    writer::stage(exchange, "reader-draft")
                )?
                .0
                .is_empty());
            let paths = reopened.store().paths.clone();
            drop(reopened);
            verify_cleanup(paths, conversation)?;
            continue;
        }
        match draft_reply {
            Some(REFUSAL) => {
                assert!(format!("{:#}", delivery.unwrap_err()).contains("could not generate"))
            }
            Some(UNRENDERABLE) => assert_eq!(delivery?, TypedReplyDelivery::AwaitingPage),
            _ => assert_eq!(delivery?, TypedReplyDelivery::Confirmed),
        }
        let Some(draft_reply) = draft_reply else {
            assert_eq!(model.0.seen.len(), 1);
            assert!(model.0.seen[0].0[0].contains("plain answer or clarification"));
            let [question, reply] = page.state.content.exchanges[0].turns.as_slice() else {
                anyhow::bail!("expected one visible Reader exchange");
            };
            assert_eq!((question.id, question.text.as_str()), (user_id, input));
            assert_eq!(reply.text, "An ordinary Reader reply.");
            assert!(ledger
                .expected(Namespace::Conversation, writer::stage(exchange, "draft"))?
                .0
                .is_empty());
            continue;
        };
        let [(routing, _), (parts, images)] = model.0.seen.as_slice() else {
            anyhow::bail!("expected one routing and one Writer request");
        };
        let route: Value = serde_json::from_str(routing.last().context("routing input missing")?)?;
        assert_eq!(route["request"], input);
        assert!(images.is_empty());
        let frame: Value = serde_json::from_str(parts.last().context("Writer input missing")?)?;
        assert_eq!(frame["request"], input);
        let history_frame = frame["history"].as_array().context("history missing")?;
        assert_eq!(history_frame.len(), if cleanup { 2 } else { 4 });
        assert_eq!(history_frame[0]["text"], "Question 0?");
        assert_eq!(history_frame[1]["text"], PRIOR);
        if !cleanup {
            assert_eq!(history_frame[3]["text"], earlier_reply);
        }
        assert_eq!(route["history"], frame["history"]);
        assert!(history_frame
            .iter()
            .all(|turn| turn["id"] != json!(user_id)));
        assert_eq!(frame["source_units"], json!([]));
        assert_eq!(page.calls, 2);
        assert_eq!(page.state.owner, owner);
        assert_eq!(page.state.content.unrelated, "owner annotation");
        assert_eq!(page.state.content.exchanges[1..], history);
        let exchange_page = &page.state.content.exchanges[0];
        let question = &exchange_page.turns[0];
        assert_eq!(question.id, user_id);
        assert_eq!(question.text, input);
        let draft_id = writer::stage(exchange, "draft");
        match draft_reply {
            UNRENDERABLE => {
                assert_eq!(exchange_page.turns.len(), 1);
                assert_eq!(
                    page.state.content.status,
                    crate::conversation_feedback::SAVED_DRAFT_NOTICE
                );
                assert!(page.pair_operation.is_none());
            }
            REFUSAL => {
                assert_eq!(exchange_page.turns[1].id, draft_id);
                assert_eq!(
                    exchange_page.turns[1].text,
                    crate::conversation_feedback::draft_failure_message()
                );
                assert!(page.pair_operation.is_none());
            }
            _ => {
                assert_eq!(exchange_page.turns[1].id, draft_id);
                assert_eq!(
                    exchange_page.turns[1].text,
                    "Conversation note\n\nPreserve newlines."
                );
            }
        }
        drop((dispatch, ledger));
        let reopened = if cleanup {
            files.open()?
        } else {
            files.open_targets()?
        };
        let records = reopened.inspect(conversation, false)?;
        let turns: Vec<_> = records
            .iter()
            .filter_map(|record| match record {
                Record::Turn(turn) if turn.exchange == exchange => Some(turn),
                _ => None,
            })
            .collect();
        let [user, draft] = turns.as_slice() else {
            anyhow::bail!("expected the original submitted User and one durable draft");
        };
        assert_eq!(
            (user.id, user.sequence, user.text.as_deref()),
            (user_id, sequence, Some(input))
        );
        assert_eq!(user.mode, Mode::Writer);
        let (outcome, text) = if draft_reply == REFUSAL {
            let presentation = project(&reopened, conversation, &owner, "")?;
            assert_eq!(
                presentation.exchanges[0].turns[1].text,
                crate::conversation_feedback::draft_failure_message()
            );
            let context = reopened.context(
                conversation,
                &crate::conversation::ContextBudget {
                    max_text_bytes: 4096,
                    max_turns: 32,
                    provider_token_limit: Some(4096),
                },
                |turns| Ok(turns.len()),
            )?;
            assert!(!context.turns.iter().any(|turn| turn.id == draft_id));
            (
                Outcome::Failed,
                crate::conversation_feedback::draft_failure_message(),
            )
        } else {
            (Outcome::Generated, draft_reply)
        };
        assert_eq!(
            (draft.id, &draft.outcome, draft.text.as_deref()),
            (draft_id, &outcome, Some(text))
        );
        assert!(draft.completion.is_none());
        assert_eq!(
            records.iter().any(|record| matches!(record,
                Record::Turn(turn) if turn.id == awaiting_id && turn.outcome == awaiting_page
                    && turn.text.as_deref() == Some(earlier_reply) && turn.completion.is_none()
            )),
            !cleanup
        );
        assert_eq!(draft.sources, user.sources);
        assert!(records.iter().any(|record| matches!(record,
            Record::NormalizedText(source) if draft.sources == [source.id]
                && source.turn == user.id && source.document.document == owner.document
                && source.document.extractor_revision == "writer-bound-conversation-v1"
                && source.document.units.iter().any(|unit| unit.text == PRIOR && unit.page.is_none())
        )));
        assert!(records
            .iter()
            .any(|record| matches!(record, Record::Source(source) if source.id == source_image)));
        assert_eq!(
            records
                .iter()
                .filter_map(|record| match record {
                    Record::Export(record) => Some(record.id),
                    _ => None,
                })
                .collect::<Vec<_>>(),
            [export]
        );
        if cleanup {
            let paths = reopened.store().paths.clone();
            drop(reopened);
            verify_cleanup(paths, conversation)?;
        }
    }
    Ok(())
}

#[cfg(target_os = "linux")]
#[test]
fn typed_writer_refines_the_current_saved_note_after_reopening() -> Result<()> {
    use super::exchange_history::seed;
    use crate::workflow::{
        conversation_dispatch::TypedReplyDelivery,
        exchange_history::{EditAction, SubmittedReaderPage},
    };
    use anyhow::Context as _;

    let markdown = format!(
        "# Cabinet\n\nJuniper-49 stores the notebooks.\n\n{}",
        "Shelf × 4. ".repeat(50).trim_end()
    );
    const SHORTER: &str = "# Cabinet\n\nNotebooks and receipt: Juniper-49.";
    const REFINE: &str = "  make that note shorter  ";
    let files = SimulatorLedger::new();
    let mut ledger = files.open_targets()?;
    let (conversation, owner, _, export, _) = seed(&ledger, 1)?;
    let config = Config::default();
    let mut initial_page = modeled_note_page(&ledger, conversation, owner.clone())?;
    let original_exchange = initial_page.state.content.exchanges[0].clone();
    initial_page.supports_answer = Some(|action, projected| {
        action == EditAction::PresentAnswer
            && projected.starts_with("Cabinet\n\n")
            && projected.chars().count() > 512
            && projected.contains('×')
    });
    let source = initial_page.observe_source()?;
    let scope_before_draft = scope(&ledger, conversation, &source)?;
    let submitted = submit_typed_question(
        &ledger,
        &scope_before_draft,
        "Make a note based on this conversation.",
    )?;
    let original_id = writer::stage(submitted.turn().exchange, "draft");
    let mut model = DraftModel(Model {
        replies: [r#"{"kind":"conversation-draft"}"#.into(), markdown.clone()].into(),
        ..Default::default()
    });
    assert_eq!(
        Dispatch::local(&config, &ledger)?.answer_typed_followup(
            &ledger,
            &mut model,
            submitted,
            source,
            &mut initial_page
        )?,
        TypedReplyDelivery::Confirmed
    );
    let original = ledger.writer_turn(original_id, conversation)?;
    assert_eq!(
        initial_page.state.content.exchanges[0].turns[1].text,
        markdown.trim_start_matches("# ")
    );
    let source_id = original.sources[0];
    let original_source = ledger
        .store()
        .value(Namespace::Source, source_id)?
        .context("original draft provenance missing")?;
    drop(ledger);
    ledger = files.open_targets()?;

    let mut reopened_page = modeled_note_page(&ledger, conversation, owner.clone())?;
    let before = reopened_page.state.content.exchanges.clone();
    let source = reopened_page.observe_source()?;
    let update = scope(&ledger, conversation, &source)?;
    let submitted = submit_typed_question(&ledger, &update, REFINE)?;
    let user_id = submitted.turn().id;
    let sequence = submitted.turn().sequence;
    let mut model = DraftModel(Model {
        replies: [
            r#"{"kind":"conversation-refinement"}"#.into(),
            SHORTER.into(),
        ]
        .into(),
        ..Default::default()
    });
    assert_eq!(
        Dispatch::local(&config, &ledger)?.answer_typed_followup(
            &ledger,
            &mut model,
            submitted,
            source,
            &mut reopened_page
        )?,
        TypedReplyDelivery::Confirmed
    );
    let [(routing, _), (generation, images)] = model.0.seen.as_slice() else {
        anyhow::bail!("expected one receiving call and one Writer refinement");
    };
    assert!(images.is_empty());
    assert!(routing[0].contains("Buddy selects the saved draft."));
    let frame: Value =
        serde_json::from_str(generation.last().context("refinement input missing")?)?;
    assert_eq!(frame["request"], REFINE);
    assert_eq!(frame["selected_draft"], markdown);
    let history = frame["history"]
        .as_array()
        .context("refinement history missing")?;
    assert!(history
        .iter()
        .any(|entry| entry["text"] == "Make a note based on this conversation."));
    assert!(history.iter().all(|entry| entry["id"] != json!(user_id)));
    assert!(history
        .iter()
        .all(|entry| entry["text"] != markdown.as_str()));
    assert_eq!(reopened_page.state.content.exchanges[1..], before);
    assert_eq!(reopened_page.state.content.unrelated, "owner annotation");
    assert_eq!(
        reopened_page.state.content.exchanges[0].turns[1].text,
        "Cabinet\n\nNotebooks and receipt: Juniper-49."
    );
    assert_eq!(reopened_page.calls, 2);
    drop(ledger);

    let ledger = files.open_targets()?;
    let records = ledger.inspect(conversation, false)?;
    let refined: Vec<_> = records
        .iter()
        .filter_map(|record| match record {
            Record::Turn(turn) if turn.exchange == update.operation => Some(turn),
            _ => None,
        })
        .collect();
    let [user, draft] = refined.as_slice() else {
        anyhow::bail!("expected the original typed request and one refined draft");
    };
    assert_eq!(
        (user.id, user.sequence, user.text.as_deref()),
        (user_id, sequence, Some(REFINE))
    );
    assert_eq!(user.correction_of, Some(original_id));
    assert_eq!(user.sources, [source_id]);
    assert_eq!(draft.sources, [source_id]);
    assert_eq!(draft.outcome, Outcome::Generated);
    assert_eq!(draft.text.as_deref(), Some(SHORTER));
    assert!(draft.completion.is_none());
    assert_eq!(ledger.writer_turn(original_id, conversation)?, original);
    assert_eq!(
        ledger
            .store()
            .value(Namespace::Source, source_id)?
            .unwrap()
            .payload,
        original_source.payload
    );
    assert_eq!(
        records
            .iter()
            .filter_map(|record| match record {
                Record::Export(record) => Some(record.id),
                _ => None,
            })
            .collect::<Vec<_>>(),
        [export]
    );

    // Keep the editor's actual projected reply across the Store reopen. The
    // stock composer sees these previous exchanges as saved transcript text.
    let mut transcript = String::new();
    for exchange in std::mem::take(&mut reopened_page.state.content.exchanges) {
        let [question, answer] = exchange.turns.as_slice() else {
            anyhow::bail!("expected one visible question and answer per exchange");
        };
        let answer = answer.text.strip_prefix("# ").unwrap_or(&answer.text);
        transcript.push_str(&format!("Q: {}\n\nA: {answer}\n", question.text));
    }
    reopened_page.state.content.unrelated = transcript.clone();
    reopened_page.state.owner.visit = "modeled-return-to-refined-note".into();
    let source = reopened_page.observe_source()?;
    let request = scope(&ledger, conversation, &source)?;
    let question = "What receipt does the shorter note mention?";
    let answer = "The shorter note mentions receipt Juniper-49.";
    let submitted = submit_typed_question(&ledger, &request, question)?;
    let mut reader = Model {
        replies: [answer.to_owned()].into(),
        ..Default::default()
    };
    assert_eq!(
        Dispatch::local(&config, &ledger)?.answer_typed_followup(
            &ledger,
            &mut reader,
            submitted,
            source,
            &mut reopened_page,
        )?,
        TypedReplyDelivery::Confirmed
    );
    let [(parts, _)] = reader.seen.as_slice() else {
        anyhow::bail!("expected one Reader request after the visible note");
    };
    let payload: Value = serde_json::from_str(parts.last().context("Reader input missing")?)?;
    assert_eq!(payload["request"], question);
    let history = payload["history"]
        .as_array()
        .context("Reader history missing")?;
    assert_eq!(
        history
            .iter()
            .filter(|turn| turn["text"] == SHORTER)
            .count(),
        1
    );
    assert!(history.iter().all(|turn| turn["id"] != json!(original_id)));
    for original in original_exchange.turns {
        assert!(history.iter().any(|turn| {
            turn["id"] == json!(original.id) && turn["text"] == original.text.as_str()
        }));
    }
    assert_eq!(reopened_page.state.content.unrelated, transcript);
    assert_eq!(reopened_page.state.content.exchanges.len(), 1);
    assert_eq!(
        reopened_page.state.content.exchanges[0].turns[1].text,
        answer
    );
    assert_eq!(
        ledger
            .inspect(conversation, false)?
            .into_iter()
            .filter_map(|record| match record {
                Record::Export(record) => Some(record.id),
                _ => None,
            })
            .collect::<Vec<_>>(),
        [export]
    );

    let (other, other_owner, ..) = seed(&ledger, 0)?;
    let mut other_page = modeled_note_page(&ledger, other, other_owner)?;
    let source = other_page.observe_source()?;
    let missing = scope(&ledger, other, &source)?;
    let submitted = submit_typed_question(&ledger, &missing, REFINE)?;
    let mut model = DraftModel(Model {
        replies: [r#"{"kind":"conversation-refinement"}"#.into()].into(),
        ..Default::default()
    });
    let result = Dispatch::local(&config, &ledger)?.answer_typed_followup(
        &ledger,
        &mut model,
        submitted,
        source,
        &mut other_page,
    );
    assert_eq!(
        result.unwrap_err().to_string(),
        crate::conversation_feedback::MISSING_DRAFT
    );
    assert_eq!(model.0.seen.len(), 1);
    assert_eq!(
        other_page.state.content.exchanges[0].turns[1].text,
        crate::conversation_feedback::MISSING_DRAFT
    );
    assert!(writer::latest_draft_id(&ledger, other, None)?.is_none());
    assert_eq!(ledger.writer_turn(original_id, conversation)?, original);
    Ok(())
}

#[cfg(all(test, target_os = "linux"))]
fn modeled_note_page(
    ledger: &Ledger,
    conversation: Uuid,
    owner: crate::workflow::exchange_history::PageOwner,
) -> Result<super::exchange_history::ModeledPage> {
    use super::exchange_history::ModeledPage;
    use crate::workflow::exchange_history::{project, Content, PageState};

    let exchanges = project(ledger, conversation, &owner, "")?.exchanges;
    Ok(ModeledPage {
        state: PageState {
            owner,
            content: Content {
                header: "ReMarkableBuddies".into(),
                composer: String::new(),
                status: String::new(),
                unrelated: "owner annotation".into(),
                exchanges,
            },
            seal: "fresh post-clear scene".into(),
        },
        order_revision: None,
        receipt: None,
        fault: None,
        calls: 0,
        pair_operation: None,
        on_source_read: None,
        on_typed_save: None,
        supports_answer: Some(|_, text| text.is_ascii()),
    })
}

#[cfg(all(test, target_os = "linux"))]
pub(crate) struct ModeledNote {
    pub(crate) operation: Uuid,
    pub(crate) delivery: Result<crate::workflow::conversation_dispatch::TypedReplyDelivery>,
    pub(crate) visible: String,
    pub(crate) writer_input: Option<Value>,
    pub(crate) source: SourceObservation,
}

#[cfg(all(test, target_os = "linux"))]
pub(crate) fn submit_modeled_note(
    ledger: &Ledger,
    conversation: Uuid,
    owner: crate::workflow::exchange_history::PageOwner,
    text: &str,
    replies: &[&str],
) -> Result<ModeledNote> {
    use crate::workflow::exchange_history::SubmittedReaderPage;
    use anyhow::Context as _;

    let mut page = modeled_note_page(ledger, conversation, owner)?;
    let source = page.observe_source()?;
    let request = scope(ledger, conversation, &source)?;
    let submitted = submit_typed_question(ledger, &request, text)?;
    let mut model = DraftModel(Model {
        replies: replies.iter().map(|reply| (*reply).to_owned()).collect(),
        ..Default::default()
    });
    let delivery = Dispatch::local(&Config::default(), ledger)?
        .answer_typed_followup(ledger, &mut model, submitted, source, &mut page);
    assert_eq!(model.0.seen.len(), replies.len());
    let writer_input = model
        .0
        .seen
        .last()
        .filter(|_| model.0.seen.len() > 1)
        .map(|(parts, _)| {
            Ok::<Value, anyhow::Error>(serde_json::from_str(
                parts.last().context("Writer frame absent")?,
            )?)
        })
        .transpose()?;
    Ok(ModeledNote {
        operation: request.operation,
        delivery,
        visible: page.state.content.exchanges[0].turns[1].text.clone(),
        writer_input,
        source: page.observe_source()?,
    })
}

#[cfg(all(target_os = "linux", feature = "installed-resident-output"))]
#[test]
fn typed_save_exports_the_exact_retained_refinement_without_a_model() -> Result<()> {
    use super::exchange_history::seed_conversation;
    use crate::workflow::{
        conversation_dispatch::TypedReplyDelivery, exchange_history::SubmittedReaderPage,
    };
    use anyhow::Context as _;
    use std::sync::Arc;

    const ORIGINAL: &str = "# Note\n\nInitial wording that should not be exported.";
    const REFINED: &str = "# Note\n\nOnly the refined wording.";
    const SAVE: &str = "save that note";

    enum View {
        Current,
        Edited,
        NoDraft,
        StockCurrent,
        StockPrevious,
        StockNotice,
        DepartedWithoutReadback,
    }
    for view in [
        View::Current,
        View::Edited,
        View::NoDraft,
        View::StockCurrent,
        View::StockPrevious,
        View::StockNotice,
        View::DepartedWithoutReadback,
    ] {
        let files = SimulatorLedger::new();
        let ledger = files.open()?;
        let (conversation, owner, ..) = seed_conversation(&ledger, 1)?;
        let destination = Arc::new(crate::writer_flow::tests::Destination::default());
        let earlier = if !matches!(view, View::NoDraft) {
            let initial = submit_modeled_note(
                &ledger,
                conversation,
                owner.clone(),
                "Make a note.",
                &[r#"{"kind":"conversation-draft"}"#, ORIGINAL],
            )?;
            assert_eq!(initial.delivery?, TypedReplyDelivery::Confirmed);
            let refined = submit_modeled_note(
                &ledger,
                conversation,
                owner.clone(),
                "Make it shorter.",
                &[r#"{"kind":"conversation-refinement"}"#, REFINED],
            )?;
            assert_eq!(refined.delivery?, TypedReplyDelivery::Confirmed);
            Some((
                initial.operation,
                refined.operation,
                initial.visible,
                refined.visible,
            ))
        } else {
            None
        };
        assert_eq!(destination.counts(), (0, 0, 0));
        drop(ledger);

        let mut correlation = None;
        let can_export = matches!(view, View::Current | View::StockCurrent);
        for attempt in 0..if can_export { 2 } else { 1 } {
            let ledger = files.open()?;
            let mut page = modeled_note_page(&ledger, conversation, owner.clone())?;
            if let Some((_, refined, initial_text, refined_text)) = &earlier {
                // In the stock editor only the new exchange has turn IDs.
                // The rest was read back as text when the command was cleared.
                if matches!(
                    view,
                    View::StockCurrent | View::StockPrevious | View::StockNotice
                ) {
                    let mut history = String::from("Q: What is two plus two?\n\nA: Four.\n");
                    if !matches!(view, View::StockPrevious) {
                        let answer = if matches!(view, View::StockNotice) {
                            crate::conversation_feedback::SAVED_DRAFT_NOTICE
                        } else {
                            refined_text.as_str()
                        };
                        history.push_str(&format!("Q: Make it shorter.\n\nA: {answer}\n"));
                    }
                    history.push_str(&format!("Q: Make a note.\n\nA: {initial_text}\n"));
                    page.state.content.exchanges.clear();
                    page.state.content.unrelated = history;
                }
                if matches!(view, View::Edited) {
                    let id = writer::stage(*refined, "draft");
                    let visible = page
                        .state
                        .content
                        .exchanges
                        .iter_mut()
                        .flat_map(|exchange| &mut exchange.turns)
                        .find(|turn| turn.id == id)
                        .context("refined draft missing from modeled page")?;
                    visible.text = "User-edited draft text.".into();
                    page.state.seal = "user-edited scene".into();
                }
            }
            let source = page.observe_source()?;
            let request = scope(&ledger, conversation, &source)?;
            let submitted = submit_typed_question(&ledger, &request, SAVE)?;
            // Leave after the clear on the first stock Save, then repeat
            // from the same page to check that only one note was created.
            let left_after_clear = matches!(view, View::StockCurrent) && attempt == 0;
            let departed = left_after_clear || matches!(view, View::DepartedWithoutReadback);
            if left_after_clear {
                page.on_source_read = Some(Box::new(|state, _| {
                    Err(anyhow::Error::msg(
                        crate::workflow::conversation_dispatch::LeftSubmittedPage(
                            state.owner.clone(),
                        ),
                    ))
                }));
            } else if departed {
                page.state.owner.page = Uuid::new_v4();
            }
            let user = submitted.turn().id;
            let operation = submitted.turn().exchange;
            let config = Config::default();
            let mut dispatch = Dispatch::local(&config, &ledger)?;
            dispatch.test_note_destination = Some(destination.clone());
            let mut model = Model::default();
            assert_eq!(
                dispatch
                    .answer_typed_followup(&ledger, &mut model, submitted, source, &mut page)?,
                if departed {
                    TypedReplyDelivery::AwaitingPage
                } else {
                    TypedReplyDelivery::Confirmed
                }
            );
            assert!(model.seen.is_empty(), "saving a draft called the model");
            if departed {
                assert_eq!(page.calls, 0);
            }
            let records = ledger.inspect(conversation, false)?;
            let user_turns: Vec<_> = records
                .iter()
                .filter_map(|record| match record {
                    Record::Turn(turn) if turn.exchange == operation && turn.role == Role::User => {
                        Some(turn)
                    }
                    _ => None,
                })
                .collect();
            let [user_turn] = user_turns.as_slice() else {
                anyhow::bail!("save must use the already submitted User turn");
            };
            assert_eq!(user_turn.id, user);
            assert_eq!(user_turn.text.as_deref(), Some(SAVE));
            let exports: Vec<_> = records
                .iter()
                .filter_map(|record| match record {
                    Record::Export(export) => Some(export),
                    _ => None,
                })
                .collect();
            if can_export {
                let [export] = exports.as_slice() else {
                    anyhow::bail!("expected one current export association");
                };
                assert_eq!(export.outcome, Outcome::Completed);
                assert_eq!(*correlation.get_or_insert(export.id), export.id);
                assert_eq!(destination.remote_note_count(), 1);
                if attempt == 0 {
                    assert_eq!(destination.counts().2, 1);
                }
                if !departed && attempt == 0 {
                    assert_eq!(
                        page.state.content.status,
                        "Saved to your configured note destination."
                    );
                }
                assert_eq!(
                    destination.remote_note_content(
                        export
                            .native_note
                            .as_deref()
                            .context("export note ID absent")?
                    ),
                    Some(REFINED.replacen("\n", &format!(" {}\n", export.title_marker()), 1))
                );
            } else {
                assert!(exports.is_empty());
                assert_eq!(destination.counts(), (0, 0, 0));
                if !departed {
                    assert_eq!(page.state.content.status, "Which draft should I export?");
                }
            }
            if let Some((initial, refined, ..)) = &earlier {
                for (operation, markdown) in [(*initial, ORIGINAL), (*refined, REFINED)] {
                    assert_eq!(
                        ledger
                            .writer_turn(writer::stage(operation, "draft"), conversation)?
                            .text
                            .as_deref(),
                        Some(markdown)
                    );
                }
            }
        }
    }
    Ok(())
}

#[cfg(target_os = "linux")]
#[test]
fn typed_writer_refinement_cleanup_accepts_only_settled_lineage() -> Result<()> {
    use super::exchange_history::seed_conversation;
    use crate::conversation::CompletionEvidence;
    use crate::workflow::{
        conversation_dispatch::TypedReplyDelivery, exchange_history::SubmittedReaderPage,
    };
    use anyhow::Context as _;

    const RETIRED_NOTICE: &str =
        "This is a whole-notebook draft. Use Writer's notebook refinement to update it.";
    let files = SimulatorLedger::new();
    let ledger = files.open()?;
    let (conversation, owner, ..) = seed_conversation(&ledger, 1)?;
    let mut page = modeled_note_page(&ledger, conversation, owner.clone())?;
    let legacy = scope(&ledger, conversation, &page.observe_source()?)?;
    let submitted = submit_typed_question(&ledger, &legacy, "Shorten the notebook note.")?;
    // Keep the exact record and receipt shape emitted by the old redirect.
    ledger.append(
        writer::stage(legacy.operation, "composer-refinement-unavailable"),
        submitted.heads().0,
        Turn {
            id: writer::stage(legacy.operation, "composer-refinement-notice"),
            sequence: 0,
            role: Role::Assistant,
            mode: Mode::Writer,
            outcome: Outcome::Failed,
            text: Some(RETIRED_NOTICE.into()),
            ..submitted.turn().clone()
        },
        vec![],
    )?;
    let mut visible = Vec::new();
    for (request, kind, reply) in [
        ("Make a note.", "conversation-draft", "# Note\n\nOriginal."),
        (
            "Make it shorter.",
            "conversation-refinement",
            "# Note\n\nShorter.",
        ),
        (
            "Shorten it again.",
            "conversation-refinement",
            "# Note\n\nShort.",
        ),
        (
            "Polish that.",
            "conversation-refinement",
            TYPED_WRITER_REFUSAL,
        ),
    ] {
        let route = format!("{{\"kind\":\"{kind}\"}}");
        let note = submit_modeled_note(
            &ledger,
            conversation,
            owner.clone(),
            request,
            &[&route, reply],
        )?;
        let draft = ledger.writer_turn(writer::stage(note.operation, "draft"), conversation)?;
        if reply == TYPED_WRITER_REFUSAL {
            assert!(note.delivery.is_err());
            assert_eq!(
                note.visible,
                crate::conversation_feedback::draft_failure_message()
            );
            assert_eq!(draft.outcome, Outcome::Failed);
        } else {
            assert_eq!(note.delivery?, TypedReplyDelivery::Confirmed);
            assert_eq!(
                note.writer_input.context("Writer call missing")?["request"],
                request
            );
            assert_eq!(
                note.visible,
                crate::conversation_layout::writer_draft_text(reply, None)?
            );
            visible.push((draft, note.source));
        }
    }
    let paths = ledger.store().paths.clone();
    drop(ledger);
    let cleanup = || -> Result<_> {
        let mut session = crate::storage::conversation_cleanup::Session::open(
            paths.clone(),
            &Default::default(),
        )?;
        let snapshot = session.snapshot(conversation)?;
        crate::conversation::cleanup::eligible(&snapshot, conversation, &mut session.budget)
    };
    let Err(refusal) = cleanup() else {
        anyhow::bail!("an editable draft was eligible for cleanup");
    };
    assert!(
        refusal.to_string().contains("unfinished response"),
        "{refusal:#}"
    );
    let ledger = files.open()?;
    let reopened = modeled_note_page(&ledger, conversation, owner)?;
    let old_exchange = reopened
        .state
        .content
        .exchanges
        .iter()
        .find(|exchange| exchange.id == legacy.operation)
        .context("historical notebook exchange missing")?;
    assert_eq!(old_exchange.turns.len(), 2);
    assert_eq!(old_exchange.turns[1].text, RETIRED_NOTICE);
    // The modeled page has acknowledged exact display for each draft. Supply
    // the ordinary completion fact to exercise cleanup of fully settled rows.
    for (draft, observed) in &mut visible {
        draft.outcome = Outcome::Completed;
        draft.completion = Some(CompletionEvidence {
            native_operation: draft.exchange,
            exact_text: draft.text.clone().context("displayed draft absent")?,
            observation: observed.clone(),
            procedure: "modeled-readback".into(),
        });
        ledger.advance(
            Uuid::new_v4(),
            ledger.expected(Namespace::Conversation, conversation)?,
            ledger.expected(Namespace::Conversation, draft.id)?,
            draft.clone(),
        )?;
    }
    drop(ledger);
    let eligible = cleanup()?;
    assert_eq!(eligible.summary.turns, 12);
    assert_eq!(eligible.summary.export_associations, 0);

    let ledger = files.open()?;
    let records = ledger.inspect(conversation, false)?;
    let wrong_parent = records
        .iter()
        .find_map(|record| match record {
            Record::Turn(turn) if turn.mode == Mode::Reader && turn.role == Role::Assistant => {
                Some(turn.id)
            }
            _ => None,
        })
        .context("Reader control turn absent")?;
    let original = &visible[0].0;
    let exchange = Uuid::new_v4();
    ledger.append(
        Uuid::new_v4(),
        ledger.expected(Namespace::Conversation, conversation)?,
        Turn {
            id: writer::stage(exchange, "composer-user"),
            exchange,
            role: Role::User,
            sequence: 0,
            outcome: Outcome::Interpreted,
            text: Some("Refine the wrong source.".into()),
            correction_of: Some(wrong_parent),
            completion: None,
            ..(*original).clone()
        },
        vec![],
    )?;
    drop(ledger);
    let Err(refusal) = cleanup() else {
        anyhow::bail!("cleanup accepted a source without its Writer lineage");
    };
    assert!(
        refusal
            .to_string()
            .contains("inherited Writer source lacks a verified earlier draft"),
        "{refusal:#}"
    );
    Ok(())
}

#[cfg(target_os = "linux")]
#[test]
fn typed_writer_refines_the_latest_archived_notebook_draft_after_reopen() -> Result<()> {
    use super::exchange_history::seed_conversation;
    use crate::workflow::conversation_dispatch::TypedReplyDelivery;
    use crate::{
        conversation::TextScope,
        retrieval::{NormalizedDocument, SourceFormat, SourceUnit},
        writer::notebook::{command, runner, ValidatedNotebook},
    };
    use anyhow::Context as _;

    const REQUEST: &str = "  Make that note shorter.  ";
    const REFINEMENT: &str = "# Force\n\n10 N.";
    const CLARIFICATION: &str = "Which part of the notebook should the note cover?";
    let files = SimulatorLedger::new();
    let ledger = files.open()?;
    let (conversation, owner, ..) = seed_conversation(&ledger, 1)?;
    let earlier = submit_modeled_note(
        &ledger,
        conversation,
        owner.clone(),
        "Make a note.",
        &[
            r#"{"kind":"conversation-draft"}"#,
            "# Chat note\n\nOlder note.",
        ],
    )?;
    earlier.delivery?;
    let earlier = writer::stage(earlier.operation, "draft");
    let bytes = serde_json::to_vec(&NormalizedDocument {
        document: owner.document,
        format: SourceFormat::Notebook,
        source_sha256: "a".repeat(64),
        extractor_revision: "fixture-v1".into(),
        units: vec![SourceUnit {
            page: Some(1),
            section: None,
            text: "Force = 10 N.".into(),
        }],
    })?;
    let fingerprint = crate::storage::digest(&bytes);
    let notebook = ValidatedNotebook::from_bytes(&bytes, &fingerprint)?;
    let request = command::Request::GenerateNotebook(Box::new(command::Generate {
        conversation,
        operation: Uuid::new_v4(),
        request: "Generate notes for the whole notebook.".into(),
        document_file: files.0.join("unused-frozen-input.json"),
        document_sha256: fingerprint,
        selection: TextScope::SuppliedNotebook,
        guidance: Some("Retain the original measurement.".into()),
        max_model_calls: 2,
        history_range: None,
    }));
    let paths = ledger.store().paths.clone();
    drop(ledger);
    let preferences = crate::config::Personalization::default().snapshot()?;
    let (store, input) = crate::storage::Store::prepare_notebook_validated(paths, |ledger| {
        command::prepare_frozen(ledger, &request, &preferences, Some(notebook))
    })?;
    let command::Prepared::Fresh(input) = input else {
        anyhow::bail!("expected a fresh whole-notebook generation");
    };
    let ledger = Ledger::new(std::sync::Arc::new(store));
    let mut model = Model {
        replies: [
            "Force = 10 N. (page 1).".into(),
            "# Force\n\nForce = 10 N.".into(),
        ]
        .into(),
        ..Default::default()
    };
    let generated = runner::run(&ledger, &mut model, *input, &mut || false);
    assert_eq!(
        generated.report.status,
        runner::Status::Generated,
        "{:?}",
        generated.report.failure
    );
    let latest = generated
        .report
        .draft
        .context("archived notebook draft absent")?;
    drop(generated);
    let original = ledger.writer_turn(latest, conversation)?;
    let source = original.sources[0];
    let archive = ledger
        .store()
        .value(Namespace::Source, source)?
        .context("saved notebook archive absent")?;
    let Record::ArchivedNormalizedSource(archived) = Ledger::decode(&archive)? else {
        anyhow::bail!("saved notebook source is not an archive");
    };
    let canonical = archived.load(ledger.store())?.canonical_bytes().to_vec();
    let clarification = scope(&ledger, conversation, &fixture_source(owner.document))?;
    let clarified = Turn {
        mode: Mode::Writer,
        ..typed_question(&clarification, "Write something about the notebook.")
    };
    ledger.append(
        Uuid::new_v4(),
        clarification.root,
        clarified.clone(),
        vec![],
    )?;
    ledger.append(
        Uuid::new_v4(),
        ledger.expected(Namespace::Conversation, conversation)?,
        Turn {
            id: Uuid::new_v4(),
            role: Role::Assistant,
            outcome: Outcome::Clarification,
            text: Some(CLARIFICATION.into()),
            ..clarified
        },
        vec![],
    )?;
    drop(ledger);
    let ledger = files.open()?;

    let note = submit_modeled_note(
        &ledger,
        conversation,
        owner.clone(),
        REQUEST,
        &[
            r#"{"kind":"conversation-refinement"}"#,
            "Force = 10 N. (page 1).",
            REFINEMENT,
        ],
    )?;
    assert_eq!(note.delivery?, TypedReplyDelivery::Confirmed);
    assert_eq!(note.visible, "Force\n\n10 N.");
    let input = note.writer_input.context("notebook reducer input absent")?;
    assert_eq!(input["request"], REQUEST);
    assert_eq!(input["selected_draft"], original.text.as_deref().unwrap());
    assert_eq!(input["source_provenance"]["archive_id"], json!(source));
    assert_eq!(
        input["source_provenance"]["selection"],
        json!(TextScope::SuppliedNotebook)
    );
    assert_eq!(
        input["explicit_guidance"],
        "Retain the original measurement."
    );
    let history = input["history"]
        .as_array()
        .context("notebook reducer history absent")?;
    assert!(history.iter().all(|turn| turn["text"] != REQUEST));
    assert!(history.iter().any(|turn| turn["text"] == CLARIFICATION));
    let saved_answer = history
        .iter()
        .find(|turn| turn["text"] == "Answer 0.\nPreserve newlines.")
        .context("prior saved answer absent from the notebook prompt")?;
    assert_eq!(saved_answer.get("completion"), Some(&Value::Null));
    assert!(!serde_json::to_string(history)?.contains("modeled-readback"));

    let failed = submit_modeled_note(
        &ledger,
        conversation,
        owner,
        "Polish that original notebook note.",
        &[
            r#"{"kind":"conversation-refinement"}"#,
            TYPED_WRITER_REFUSAL,
        ],
    )?;
    assert!(failed.delivery.is_err());
    assert_eq!(
        failed.visible,
        crate::conversation_feedback::draft_failure_message()
    );
    drop(ledger);

    let ledger = files.open()?;
    let records = ledger.inspect(conversation, false)?;
    assert!(!records
        .iter()
        .any(|record| matches!(record, Record::Export(_))));
    assert!(records.iter().any(|record| matches!(record, Record::Turn(turn)
        if turn.text.as_deref() == Some("Answer 0.\nPreserve newlines.")
            && turn.completion.as_ref().is_some_and(|saved| saved.procedure == "modeled-readback"))));
    assert_eq!(
        records
            .iter()
            .filter_map(|record| match record {
                Record::Turn(turn)
                    if turn.mode == Mode::Writer && turn.outcome == Outcome::Generated =>
                    Some(turn.id),
                _ => None,
            })
            .collect::<std::collections::BTreeSet<_>>(),
        [earlier, latest, writer::stage(note.operation, "draft")].into(),
    );
    let exchange = |operation| {
        records
            .iter()
            .filter_map(|record| match record {
                Record::Turn(turn) if turn.exchange == operation => Some(turn),
                _ => None,
            })
            .collect::<Vec<_>>()
    };
    let turns = exchange(note.operation);
    let [user, draft] = turns.as_slice() else {
        anyhow::bail!("notebook refinement did not keep one user and one draft");
    };
    assert_eq!(user.id, writer::stage(note.operation, "composer-user"));
    assert_eq!(user.role, Role::User);
    assert_eq!(user.text.as_deref(), Some(REQUEST));
    assert_eq!(user.correction_of, Some(latest));
    assert_eq!(user.sources, [source]);
    assert_eq!(draft.sources, [source]);
    assert_eq!(draft.text.as_deref(), Some(REFINEMENT));
    assert_eq!(draft.outcome, Outcome::Generated);
    assert!(draft.completion.is_none());
    assert_eq!(ledger.writer_turn(latest, conversation)?, original);
    let failure = exchange(failed.operation);
    let [failed_user, feedback] = failure.as_slice() else {
        anyhow::bail!("failed notebook refinement lost the original user or feedback");
    };
    assert_eq!(
        failed_user.id,
        writer::stage(failed.operation, "composer-user")
    );
    assert_eq!(failed_user.correction_of, Some(draft.id));
    assert_eq!(feedback.outcome, Outcome::Failed);
    assert_eq!(feedback.sources, [source]);
    let retained = ledger
        .store()
        .value(Namespace::Source, source)?
        .context("archive lost after refinement")?;
    assert_eq!(retained.payload, archive.payload);
    assert_eq!(archived.load(ledger.store())?.canonical_bytes(), canonical);
    let published = records
        .iter()
        .find_map(|record| match record {
            Record::NotebookPlan(plan) if plan.operation == note.operation => Some(plan),
            _ => None,
        })
        .context("notebook refinement plan absent")?;
    assert_eq!(published.archive_id, source);
    assert_eq!(published.prior.as_ref().map(|prior| prior.0), Some(latest));
    assert!(records
        .iter()
        .any(|record| matches!(record, Record::Receipt(receipt)
        if receipt.acknowledgment.operation == note.operation
            && receipt.acknowledgment.records.contains(&user.id)
            && !receipt.acknowledgment.records.contains(&published.id))));
    let prep = writer::stage(note.operation, "prepare-composer-notebook");
    assert!(records
        .iter()
        .any(|record| matches!(record, Record::Receipt(receipt)
        if receipt.acknowledgment.operation == prep
            && receipt.acknowledgment.records.contains(&user.id)
            && receipt.acknowledgment.records.contains(&published.id))));
    Ok(())
}

#[test]
fn typed_reply_settles_only_from_its_submitted_page_after_departure() -> Result<()> {
    use super::exchange_history::{seed, ModeledPage};
    use crate::conversation::{CompletionEvidence, HistoricalPageAssociation, SubmittedUser};
    use crate::workflow::conversation_dispatch::TypedReplyDelivery;
    use crate::workflow::exchange_history::{
        project, Content, Edit, EditAction, Effect, PageBackend, PageState, PresentationReceipt,
        SubmittedReaderPage, TypedPageEdit,
    };
    use anyhow::Context as _;
    use std::{cell::Cell, rc::Rc};

    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    enum Departure {
        AfterAnswer,
        WrongNotebookSave,
        BeforeAnswer,
        UnknownWrite,
        SamePageSubmit,
        UnsentDraft,
        FailedWithDraft,
        SubmitDuringCommit,
        SubmitBeforeSend,
        RejectedByEditor,
        ProviderFailedAway,
    }

    struct SwitchedNotebook<'s> {
        ledger: &'s Ledger,
        conversation: Uuid,
        original: ModeledPage,
        foreground: PageState,
        original_save: Option<CompletionEvidence>,
        departure: Departure,
        departed: bool,
        event_ready: Rc<Cell<bool>>,
        next: Option<SubmittedUser>,
        waiting_root: Option<Uuid>,
        progress_finished: usize,
        missed: Option<(Uuid, Uuid, Uuid)>,
    }

    impl PageBackend for SwitchedNotebook<'_> {
        fn take_presentation(&mut self) -> Option<PresentationReceipt> {
            None
        }

        fn observe(&mut self) -> Result<PageState> {
            if self.departed {
                return Ok(self.foreground.clone());
            }
            self.original.observe()
        }

        fn observe_verified_pair(&mut self, evidence: &CompletionEvidence) -> Result<PageState> {
            ensure!(
                self.original_save.as_ref() == Some(evidence),
                "original saved pair changed"
            );
            self.original.observe()
        }

        fn apply(&mut self, edit: &Edit) -> Effect {
            assert!(
                !self.departed,
                "an edit reached the keyboard after departure"
            );
            let mut effect = self.original.apply(edit);
            if let Effect::Verified { page, .. } = &mut effect {
                let seal = crate::storage::digest(self.original.state.seal.as_bytes());
                self.original.state.seal = seal.clone();
                page.seal = seal;
            }
            effect
        }

        fn bind_completed_answer(
            &mut self,
            operation: Uuid,
            verified: &PageState,
            draft: Uuid,
            completed: Uuid,
        ) -> bool {
            self.original
                .bind_completed_answer(operation, verified, draft, completed)
        }
    }

    impl SubmittedReaderPage for SwitchedNotebook<'_> {
        fn observe_source(&mut self) -> Result<SourceObservation> {
            if self.departed {
                if self.departure == Departure::ProviderFailedAway {
                    return Err(anyhow::Error::msg(
                        crate::workflow::conversation_dispatch::LeftSubmittedPage(
                            self.original.state.owner.clone(),
                        ),
                    ));
                }
                let original = self.original.observe_source()?;
                return Ok(SourceObservation {
                    document: self.foreground.owner.document,
                    visit: self.foreground.owner.visit.clone(),
                    ..original
                });
            }
            self.original.observe_source()
        }

        fn observe_answer_progress(
            &mut self,
            ledger: &Ledger,
            binding: &HistoricalPageAssociation,
        ) -> Result<SourceObservation> {
            let current = self.observe_source()?;
            if self.event_ready.take() {
                assert!(!self.departed);
                if self.departure == Departure::ProviderFailedAway {
                    self.departed = true;
                    return self.observe_source();
                }
                let content = &self.original.state.content;
                assert_eq!(content.exchanges[0].turns.len(), 1);
                assert_eq!(content.exchanges[0].turns[0].text, "24 / 6");
                if matches!(
                    self.departure,
                    Departure::UnsentDraft | Departure::FailedWithDraft
                ) {
                    self.original.state.content.composer = "double that".into();
                    self.original.state.seal = crate::storage::digest(b"unsent draft");
                    return self.observe_source();
                }
                let request = scope(ledger, binding.receipt().conversation, &current)?;
                let next = submit_typed_question(ledger, &request, "double that")?;
                assert!(self.next.replace(next).is_none());
                anyhow::bail!("the editor committed the next question");
            }
            Ok(current)
        }

        fn defer_provider_feedback(
            &mut self,
            binding: &HistoricalPageAssociation,
            generation: Uuid,
            root: Uuid,
            shown: &PageState,
        ) {
            assert_eq!(self.departure, Departure::ProviderFailedAway);
            assert!(self.departed && self.missed.is_none());
            assert_eq!(shown, &self.original.state);
            self.missed = Some((generation, root, binding.binding_revision()));
        }

        fn check_queued_submit(
            &mut self,
            ledger: &Ledger,
            binding: &HistoricalPageAssociation,
            root: Uuid,
        ) -> Result<()> {
            self.waiting_root = Some(root);
            if self.departure == Departure::SubmitDuringCommit && self.progress_finished == 0 {
                assert_ne!(root, binding.root_revision());
                let current =
                    ledger.expected(Namespace::Conversation, binding.receipt().conversation)?;
                assert_eq!(current.0.first(), Some(&root));
                self.event_ready.set(true);
                self.observe_answer_progress(ledger, binding)?;
            }
            Ok(())
        }

        fn finish_answer_progress(&mut self) {
            self.progress_finished += 1;
        }

        fn observe_answer_target(&mut self) -> Result<Option<SourceObservation>> {
            if matches!(
                self.departure,
                Departure::UnsentDraft | Departure::FailedWithDraft
            ) && self.progress_finished == 1
            {
                assert_eq!(self.original.state.content.composer, "double that");
                return Ok(None);
            }
            self.observe_source().map(Some)
        }

        fn observe_typed_answer(
            &mut self,
            evidence: &CompletionEvidence,
        ) -> Result<SourceObservation> {
            ensure!(
                self.original_save.as_ref() == Some(evidence),
                "typed answer lacks its original save"
            );
            if self.departure == Departure::WrongNotebookSave {
                // Even identical text/page UUID/seal in B cannot settle A.
                return self.observe_source();
            }
            Ok(evidence.observation.clone())
        }

        fn begin_typed_edit<'a>(&'a mut self, edit: &'a Edit) -> TypedPageEdit<'a> {
            if edit.action == EditAction::PresentAnswer
                && matches!(
                    self.departure,
                    Departure::BeforeAnswer | Departure::UnknownWrite
                )
            {
                assert_eq!(self.original.state, edit.before);
                assert_eq!(edit.before.content.exchanges[0].turns.len(), 1);
                self.departed = true;
                return TypedPageEdit::Immediate(if self.departure == Departure::BeforeAnswer {
                    Effect::Refused
                } else {
                    Effect::Unknown
                });
            }
            if edit.action != EditAction::PresentAnswer {
                return TypedPageEdit::Immediate(self.apply(edit));
            }
            TypedPageEdit::Journaled(Box::new(move |current| {
                // The journal and a competing Submit both need the unlocked
                // store. A newer turn here must prevent the old page write.
                current().expect("original answer is current");
                if self.departure == Departure::RejectedByEditor {
                    self.departed = true;
                    return Effect::RejectedByEditor;
                }
                if self.departure == Departure::SubmitBeforeSend && self.progress_finished == 1 {
                    let source = self.observe_source().unwrap();
                    let request = scope(self.ledger, self.conversation, &source).unwrap();
                    self.next =
                        Some(submit_typed_question(self.ledger, &request, "double that").unwrap());
                    assert!(current().is_err());
                    return Effect::Refused;
                }
                let mut effect = self.apply(edit);
                if let Effect::VerifiedPair { evidence, .. } = &mut effect {
                    assert_eq!(edit.action, EditAction::PresentAnswer);
                    evidence.observation.evidence_procedure =
                        crate::conversation::STOCK_SUBMITTED_READBACK.into();
                    self.original_save = Some((**evidence).clone());
                    self.departed = !matches!(
                        self.departure,
                        Departure::SamePageSubmit
                            | Departure::UnsentDraft
                            | Departure::FailedWithDraft
                            | Departure::SubmitDuringCommit
                            | Departure::SubmitBeforeSend
                    );
                }
                effect
            }))
        }
    }

    for departure in [
        Departure::AfterAnswer,
        Departure::WrongNotebookSave,
        Departure::BeforeAnswer,
        Departure::UnknownWrite,
        Departure::SamePageSubmit,
        Departure::UnsentDraft,
        Departure::FailedWithDraft,
        Departure::SubmitDuringCommit,
        Departure::SubmitBeforeSend,
        Departure::RejectedByEditor,
        Departure::ProviderFailedAway,
    ] {
        let files = SimulatorLedger::new();
        let ledger = files.open()?;
        let generated = matches!(
            departure,
            Departure::SubmitDuringCommit | Departure::SubmitBeforeSend | Departure::UnsentDraft
        );
        let failed_with_draft = departure == Departure::FailedWithDraft;
        let same_page_submit =
            departure == Departure::SamePageSubmit || generated || failed_with_draft;
        let (conversation, owner, ..) = seed(&ledger, usize::from(!same_page_submit))?;
        let history = project(&ledger, conversation, &owner, "draft still open")?.exchanges;
        let original = PageState {
            owner: owner.clone(),
            content: Content {
                header: "Buddy".into(),
                composer: "draft still open".into(),
                status: String::new(),
                unrelated: "original ink".into(),
                exchanges: history.clone(),
            },
            seal: "before question".into(),
        };
        let mut foreground = original.clone();
        foreground.owner.document = Uuid::new_v4();
        foreground.owner.visit = "notebook B".into();
        foreground.content.unrelated = "notebook B ink".into();
        let mut page = SwitchedNotebook {
            ledger: &ledger,
            conversation,
            original: ModeledPage {
                state: original,
                order_revision: None,
                receipt: None,
                fault: None,
                calls: 0,
                pair_operation: None,
                on_source_read: None,
                on_typed_save: None,
                supports_answer: None,
            },
            foreground: foreground.clone(),
            original_save: None,
            departure,
            departed: false,
            event_ready: Rc::new(Cell::new(false)),
            next: None,
            waiting_root: None,
            progress_finished: 0,
            missed: None,
        };
        let source = page.observe_source()?;
        let request = scope(&ledger, conversation, &source)?;
        let question = if same_page_submit {
            "24 / 6"
        } else {
            "What comes next?"
        };
        let submitted = submit_typed_question(&ledger, &request, question)?;
        let exchange = submitted.turn().exchange;
        let generation = submitted.generation();
        let failed_away = departure == Departure::ProviderFailedAway;
        let answer = "Try the next page.";
        let mut model = Model {
            replies: if failed_away || failed_with_draft {
                VecDeque::new()
            } else if generated {
                ["4".into(), "8".into()].into()
            } else if same_page_submit {
                ["LATE".into(), "8".into()].into()
            } else {
                [answer.to_owned()].into()
            },
            after_execute: if matches!(
                departure,
                Departure::SamePageSubmit | Departure::UnsentDraft | Departure::FailedWithDraft
            ) || failed_away
            {
                let ready = page.event_ready.clone();
                Some(Box::new(move || {
                    // The user types, submits or switches notebooks during the call.
                    ready.set(true);
                    Ok(())
                }))
            } else {
                None
            },
            ..Default::default()
        };
        let config = Config::default();
        let mut dispatch = Dispatch::local(&config, &ledger)?;
        let result =
            dispatch.answer_typed_followup(&ledger, &mut model, submitted, source, &mut page);
        if same_page_submit {
            if departure == Departure::UnsentDraft || failed_with_draft {
                if failed_with_draft {
                    assert_eq!(
                        result.unwrap_err().to_string(),
                        "Reader provider failure saved"
                    );
                    assert!(page.missed.is_none());
                    model.replies.push_back("8".into());
                } else {
                    assert_eq!(result?, TypedReplyDelivery::AwaitingPage);
                }
                assert!(page.next.is_none() && page.original_save.is_none());
                assert_eq!(model.seen.len(), 1);
                // Only the next explicit Submit consumes the preserved text.
                let draft = std::mem::take(&mut page.original.state.content.composer);
                assert_eq!(draft, "double that");
                let request = scope(&ledger, conversation, &page.observe_source()?)?;
                assert_eq!(page.waiting_root, request.root.0.first().copied());
                page.next = Some(submit_typed_question(&ledger, &request, &draft)?);
            } else {
                assert!(result.is_err());
            }
            assert_eq!(page.progress_finished, 1);
            assert_eq!(
                page.original.calls, 1,
                "only the first question was written"
            );
            assert!(page.original.state.content.status.is_empty());
            let next = page.next.take().context("second Submit was not retained")?;
            let second_user = next.turn().id;
            let second_revision = next.turn_revision();
            let source = page.observe_source()?;
            assert_eq!(
                dispatch.answer_typed_followup(&ledger, &mut model, next, source, &mut page)?,
                TypedReplyDelivery::Confirmed
            );
            assert_eq!(page.progress_finished, 2);
            assert_eq!(page.original.calls, 3);
            assert_eq!(model.seen.len(), 2);
            let payload: Value = serde_json::from_str(&model.seen[1].0[1])?;
            assert_eq!(payload["request"], "double that");
            if failed_with_draft {
                assert_eq!(payload["history"], json!([]));
            } else {
                assert_eq!(payload["history"][0]["text"], "24 / 6");
            }
            if generated {
                assert_eq!(payload["history"][1]["role"], "assistant");
                assert_eq!(payload["history"][1]["text"], "4");
                let prior = ledger
                    .store()
                    .value(
                        Namespace::Conversation,
                        writer::stage(exchange, "reader-draft"),
                    )?
                    .context("missing first answer")?;
                let Record::Turn(prior) = Ledger::decode(&prior)? else {
                    anyhow::bail!("expected a saved answer");
                };
                assert_eq!(prior.outcome, Outcome::Generated);
                assert!(prior.completion.is_none());
            }
            let content = &page.original.state.content;
            let [new, old] = content.exchanges.as_slice() else {
                anyhow::bail!("expected only the two submitted exchanges");
            };
            assert_eq!(new.turns.len(), 2);
            assert_eq!(
                (new.turns[0].id, new.turns[0].revision),
                (second_user, second_revision)
            );
            assert_eq!(new.turns[1].text, "8");
            assert_eq!(old.id, exchange);
            assert_eq!(old.turns.len(), 1);
            assert_eq!(old.turns[0].text, question);
            assert_eq!(content.unrelated, "original ink");
            assert!(content.status.is_empty());
            continue;
        }
        let answer_keys = matches!(
            departure,
            Departure::AfterAnswer | Departure::WrongNotebookSave
        );
        assert_eq!(
            page.original.calls,
            1 + usize::from(answer_keys),
            "{departure:?}"
        );
        assert_eq!(page.observe()?, foreground);
        assert_eq!(page.original.state.content.exchanges[1..], history);
        assert_eq!(page.original.state.content.composer, "draft still open");
        assert_eq!(model.seen.len(), 1);

        let answer_id = writer::stage(exchange, "reader-draft");
        if failed_away {
            assert!(result.is_err());
            let saved = project(&ledger, conversation, &owner, "")?;
            assert_eq!(page.missed, Some((generation, saved.root, saved.binding)));
            assert_eq!(
                saved.exchanges[0].turns[1].text,
                "The response service could not complete this request."
            );
            assert_eq!(saved.exchanges[1..], history);
            continue;
        }
        let head = ledger
            .store()
            .value(Namespace::Conversation, answer_id)?
            .context("typed answer absent")?;
        let Record::Turn(saved) = Ledger::decode(&head)? else {
            panic!("typed answer is not a turn");
        };
        assert_eq!(saved.text.as_deref(), Some(answer));
        if departure == Departure::BeforeAnswer {
            assert_eq!(result?, TypedReplyDelivery::AwaitingPage);
            assert!(saved.completion.is_none());
            let shown = page.original.state.clone();
            let [question] = shown.content.exchanges[0].turns.as_slice() else {
                panic!("only the question belongs on the original page");
            };
            let binding = project(&ledger, conversation, &owner, "")?.binding;
            drop((dispatch, ledger));
            let reopened = files.open()?;
            let stored = reopened
                .store()
                .value(Namespace::Conversation, answer_id)?
                .context("typed answer absent after reopen")?;
            let Record::Turn(stored) = Ledger::decode(&stored)? else {
                panic!("reopened answer is not a turn");
            };
            assert_eq!(stored, saved);
            let Outcome::AwaitingPage {
                document,
                page,
                prewrite: Some(proof),
            } = stored.outcome
            else {
                panic!("definitely unwritten answer lacks its exact question proof");
            };
            assert_eq!((document, page), (owner.document, owner.page));
            assert_eq!(proof.binding_revision, binding);
            assert_eq!(proof.question, question.id);
            assert_eq!(proof.question_revision, question.revision);
            assert_eq!(proof.scene_sha256, shown.seal);
        } else if departure == Departure::RejectedByEditor {
            assert!(result.is_err());
            assert_eq!(saved.outcome, Outcome::Failed);
            assert!(saved.completion.is_none());
        } else if matches!(
            departure,
            Departure::WrongNotebookSave | Departure::UnknownWrite
        ) {
            assert!(result.is_err());
            assert_eq!(saved.outcome, Outcome::ReconcileRequired);
            assert!(saved.completion.is_none());
        } else {
            assert_eq!(result?, TypedReplyDelivery::Confirmed);
            assert_eq!(saved.outcome, Outcome::Completed);
            let completion = saved.completion.context("original save missing")?;
            assert_eq!(completion.native_operation, exchange);
            assert_eq!(completion.observation.document, owner.document);
            assert_eq!(completion.observation.page, owner.page);
            assert_eq!(completion.observation.visit, owner.visit);
            assert_eq!(
                completion.observation.evidence_procedure,
                crate::conversation::STOCK_SUBMITTED_READBACK
            );
            assert_eq!(
                page.original.state.content.exchanges[0].turns[1].revision,
                head.revision_id
            );
        }
    }
    Ok(())
}

#[test]
fn unrenderable_typed_answer_survives_the_page_notice_and_reopen() -> Result<()> {
    use super::exchange_history::{seed, ModeledPage};
    use crate::workflow::conversation_dispatch::TypedReplyDelivery;
    use crate::workflow::exchange_history::{
        project, Content, EditAction, PageState, SubmittedReaderPage,
    };

    let files = SimulatorLedger::new();
    let ledger = files.open()?;
    let (conversation, owner, ..) = seed(&ledger, 1)?;
    let history = project(&ledger, conversation, &owner, "")?.exchanges;
    let mut page = ModeledPage {
        state: PageState {
            owner: owner.clone(),
            content: Content {
                header: "Buddy".into(),
                composer: String::new(),
                status: String::new(),
                unrelated: "original ink".into(),
                exchanges: history.clone(),
            },
            seal: "start".into(),
        },
        order_revision: None,
        receipt: None,
        fault: None,
        calls: 0,
        pair_operation: None,
        on_source_read: None,
        on_typed_save: None,
        supports_answer: Some(|_, text| text.is_ascii()),
    };
    let source = page.observe_source()?;
    let request = scope(&ledger, conversation, &source)?;
    let submitted = submit_typed_question(&ledger, &request, "Show the multiplication.")?;
    let exchange = submitted.turn().exchange;
    let answer_id = writer::stage(exchange, "reader-draft");
    let answer = "2 × 3 = 6";
    let store = ledger.store().clone();
    page.on_typed_save = Some(Box::new(move |edit| {
        if edit.action == EditAction::PresentUser {
            return;
        }
        assert_eq!(edit.action, EditAction::PresentFeedback);
        assert_eq!(
            edit.operation,
            writer::stage(exchange, "composer-saved-answer-notice")
        );
        assert_eq!(edit.before.content.exchanges, edit.expected.exchanges);
        let retained = store
            .value(Namespace::Conversation, answer_id)
            .unwrap()
            .unwrap();
        assert!(
            matches!(Ledger::decode(&retained).unwrap(), Record::Turn(turn)
            if matches!(turn.outcome, Outcome::AwaitingPage { prewrite: None, .. })
            && turn.text.as_deref() == Some(answer) && turn.completion.is_none())
        );
    }));
    let config = Config::default();
    let mut dispatch = Dispatch::local(&config, &ledger)?;
    let mut model = Model {
        replies: [answer.to_owned()].into(),
        ..Default::default()
    };
    assert_eq!(
        dispatch.answer_typed_followup(&ledger, &mut model, submitted, source, &mut page)?,
        TypedReplyDelivery::AwaitingPage
    );
    assert_eq!(model.seen.len(), 1);
    assert_eq!(page.calls, 2);
    assert!(page.pair_operation.is_none());
    assert_eq!(
        page.state.content.status,
        crate::conversation_feedback::SAVED_ANSWER_UNDISPLAYABLE
    );
    assert_eq!(page.state.content.exchanges[0].turns.len(), 1);
    assert_eq!(page.state.content.exchanges[1..], history);
    drop((dispatch, page, ledger));

    let reopened = files.open()?;
    let full = project(&reopened, conversation, &owner, "")?;
    let [question, saved] = full.exchanges[0].turns.as_slice() else {
        panic!("expected one submitted question and one saved answer")
    };
    assert_eq!(question.text, "Show the multiplication.");
    assert_eq!((saved.id, saved.text.as_str()), (answer_id, answer));
    assert_eq!(full.exchanges[1..], history);
    let stored = reopened
        .store()
        .value(Namespace::Conversation, answer_id)?
        .unwrap();
    assert!(matches!(Ledger::decode(&stored)?, Record::Turn(turn)
        if turn.outcome == (Outcome::AwaitingPage { document: owner.document, page: owner.page, prewrite: None })
        && turn.completion.is_none()));
    Ok(())
}

#[test]
fn typed_provider_failure_remains_a_chat_reply_after_reopening() -> Result<()> {
    use super::exchange_history::Case;
    exercise_typed_page(
        Some(TypedPageFailure::Provider),
        &[
            (false, None),
            (true, Some(Case::Refused)),
            (true, Some(Case::ChangedReadback)),
        ],
    )?;
    exercise_typed_page(Some(TypedPageFailure::HistoryLimit), &[(false, None)])
}

#[cfg(test)]
fn submit_typed_question(
    ledger: &Ledger,
    request: &RequestScope,
    text: &str,
) -> Result<crate::conversation::SubmittedUser> {
    let user = typed_question(request, text);
    let origin = &request.source;
    ledger.submit_composer_draft_at(
        request.root.clone(),
        user,
        text,
        origin.document,
        origin.page,
        &origin.visit,
    )
}

#[cfg(test)]
fn typed_question(request: &RequestScope, text: &str) -> Turn {
    Turn {
        id: writer::stage(request.operation, "composer-user"),
        conversation: request.conversation,
        exchange: request.operation,
        sequence: 0,
        role: Role::User,
        mode: Mode::Reader,
        outcome: Outcome::Interpreted,
        text: Some(text.into()),
        sources: vec![],
        correction_of: None,
        created_ms: 2,
        updated_ms: 2,
        completion: None,
    }
}

#[test]
fn typed_reply_stays_with_its_submitted_conversation_after_foreground_changes() -> Result<()> {
    use super::exchange_history::{seed, ModeledPage};
    use crate::conversation::AttemptReason;
    use crate::workflow::conversation_dispatch::TypedReplyDelivery;
    use crate::workflow::exchange_history::{project, Content, PageState, SubmittedReaderPage};
    use std::sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    };

    #[derive(Clone, Copy, Debug)]
    enum Case {
        DepartOnRead(usize),
        DepartDuringAnswer,
        CloseOnRead(usize),
        CloseDuringAnswer,
        ClosedInDifferentSession,
        RestartWhileClosing,
        EditBeforeDispatch,
        EditDuringAnswer,
        ReorderBeforeDispatch,
        RevisitDuringAnswer { reordered: bool },
        RevisitEditedDuringAnswer,
        CancelDuringAnswer,
        ForeignSource,
        StaleVisit,
        StaleVisitAfterDeparture,
        UnpinnedAfterDeparture,
        StaleContent,
        ObservationUnavailable,
        DifferentSession,
        IncompleteObservation,
    }

    let closed_notebook = SimulatorLedger::new();
    std::fs::create_dir(&closed_notebook.0)?;
    let settings = closed_notebook.0.join("xochitl.conf");
    std::fs::write(&settings, "[General]\nLastOpen=@ByteArray()\n")?;

    for case in [
        Case::DepartOnRead(1), // before presenting the question
        Case::DepartOnRead(2), // after confirming its presentation
        Case::DepartOnRead(3), // at the Reader handoff
        Case::DepartDuringAnswer,
        Case::CloseOnRead(1),
        Case::CloseOnRead(2),
        Case::CloseDuringAnswer,
        Case::ClosedInDifferentSession,
        Case::RestartWhileClosing,
        Case::EditBeforeDispatch,
        Case::EditDuringAnswer,
        Case::ReorderBeforeDispatch,
        Case::RevisitDuringAnswer { reordered: false },
        Case::RevisitDuringAnswer { reordered: true },
        Case::RevisitEditedDuringAnswer,
        Case::CancelDuringAnswer,
        Case::ForeignSource,
        Case::StaleVisit,
        Case::StaleVisitAfterDeparture,
        Case::UnpinnedAfterDeparture,
        Case::StaleContent,
        Case::ObservationUnavailable,
        Case::DifferentSession,
        Case::IncompleteObservation,
    ] {
        let files = SimulatorLedger::new();
        let ledger = files.open()?;
        let (conversation, owner, ..) = seed(&ledger, 1)?;
        let mut page = ModeledPage {
            order_revision: Some("initial order".into()),
            state: PageState {
                content: Content {
                    header: "Buddy".into(),
                    composer: String::new(),
                    status: String::new(),
                    unrelated: "margin note".into(),
                    exchanges: project(&ledger, conversation, &owner, "")?.exchanges,
                },
                owner,
                seal: "original".into(),
            },
            on_source_read: None,
            on_typed_save: None,
            supports_answer: None,
            receipt: None,
            fault: None,
            calls: 0,
            pair_operation: None,
        };
        let original = page.observe_source()?;
        let request = scope(&ledger, conversation, &original)?;
        if matches!(case, Case::ForeignSource) {
            let result = ledger.submit_composer_draft_at(
                request.root.clone(),
                typed_question(&request, "double that"),
                "double that",
                original.document,
                Uuid::new_v4(),
                &original.visit,
            );
            assert!(result.is_err(), "an unrelated editor page saved the draft");
        }
        let saved = if matches!(case, Case::UnpinnedAfterDeparture) {
            let user = typed_question(&request, "double that");
            ledger.submit_composer_draft(request.root, user, "double that")?
        } else {
            submit_typed_question(&ledger, &request, "double that")?
        };
        let user = saved.turn().clone();
        let mut supplied = original.clone();
        let mut other_page = page.state.clone();
        let (other_conversation, other_owner, ..) = seed(&ledger, 1)?;
        let other_records = ledger.inspect(other_conversation, false)?;
        other_page.owner = other_owner;
        other_page.owner.visit = "another visit".into();
        other_page.seal = "another page".into();
        other_page.content.composer = "another draft".into();
        other_page.content.exchanges =
            project(&ledger, other_conversation, &other_page.owner, "")?.exchanges;
        match case {
            Case::ForeignSource => supplied.page = Uuid::new_v4(),
            Case::StaleVisit | Case::StaleVisitAfterDeparture => {
                supplied.visit = "older visit".into()
            }
            Case::StaleContent => supplied.content_revision = Some("older draft".into()),
            Case::DifferentSession => other_page.owner.session = "different session".into(),
            Case::IncompleteObservation => other_page.owner.visit.clear(),
            _ => {}
        }
        let switch_on = match case {
            Case::DepartOnRead(n) => Some(n),
            Case::RevisitDuringAnswer { .. } | Case::RevisitEditedDuringAnswer => Some(3),
            Case::DifferentSession | Case::IncompleteObservation => Some(1),
            _ => None,
        };
        if matches!(
            case,
            Case::StaleVisitAfterDeparture | Case::UnpinnedAfterDeparture
        ) {
            page.state = other_page.clone();
        }
        let retained = matches!(
            case,
            Case::DepartOnRead(_)
                | Case::DepartDuringAnswer
                | Case::CloseOnRead(_)
                | Case::CloseDuringAnswer
                | Case::EditBeforeDispatch
                | Case::EditDuringAnswer
                | Case::RevisitEditedDuringAnswer
                | Case::StaleContent
        );
        let canceled = matches!(case, Case::CancelDuringAnswer);
        let edited = matches!(
            case,
            Case::EditBeforeDispatch | Case::EditDuringAnswer | Case::RevisitEditedDuringAnswer
        );
        let revisited = matches!(
            case,
            Case::RevisitDuringAnswer { .. } | Case::RevisitEditedDuringAnswer
        );
        let confirmed = matches!(
            case,
            Case::ReorderBeforeDispatch | Case::RevisitDuringAnswer { .. }
        );
        let at_provider = Arc::new(AtomicBool::new(false));
        let on_source_read = at_provider.clone();
        let expected_other_page = (!revisited
            && (switch_on.is_some() || matches!(case, Case::DepartDuringAnswer)))
        .then(|| other_page.clone());
        let before = page.state.clone();
        let mut reads = 0;
        let mut return_page = None;
        let settings = settings.clone();
        page.on_source_read = Some(Box::new(move |state, order_revision| {
            reads += 1;
            let answering = on_source_read.load(Ordering::Relaxed);
            if reads == 1 && matches!(case, Case::ReorderBeforeDispatch) {
                *order_revision = Some("reordered pages".into());
            }
            if matches!(case, Case::ObservationUnavailable) || (answering && canceled) {
                anyhow::bail!("page observer revoked");
            }
            if matches!(case, Case::CloseOnRead(n) if reads >= n)
                || (answering && matches!(case, Case::CloseDuringAnswer))
                || matches!(
                    case,
                    Case::ClosedInDifferentSession | Case::RestartWhileClosing
                )
            {
                let session = if matches!(case, Case::ClosedInDifferentSession) {
                    "restarted-session".to_owned()
                } else {
                    state.owner.session.clone()
                };
                let mut checks = 0;
                return crate::device::native_page::read_document_in_session(
                    &settings,
                    &session,
                    || {
                        checks += 1;
                        Ok(!matches!(case, Case::RestartWhileClosing) || checks == 1)
                    },
                )
                .map(|_| ());
            }
            if switch_on == Some(reads) || (answering && matches!(case, Case::DepartDuringAnswer)) {
                if revisited {
                    let mut original = state.clone();
                    original.owner.visit = "reopened A".into();
                    if edited {
                        original.seal = "independently edited".into();
                        original.content.unrelated = "user edit".into();
                    }
                    return_page = Some(original);
                }
                *state = other_page.clone();
            }
            if answering {
                if let Some(original) = return_page.take() {
                    assert_eq!(*state, other_page, "B changed before returning to A");
                    *state = original;
                    if matches!(case, Case::RevisitDuringAnswer { reordered: true }) {
                        *order_revision = Some("reordered pages".into());
                    }
                }
            }
            if (answering && matches!(case, Case::EditDuringAnswer))
                || (reads == 1 && matches!(case, Case::EditBeforeDispatch))
            {
                state.seal = "independently edited".into();
                state.content.unrelated = "user edit".into();
            }
            Ok(())
        }));
        let config = Config::default();
        let mut dispatch = Dispatch::local(&config, &ledger)?;
        let mut model = Model {
            replies: ["8".into()].into(),
            after_execute: Some(Box::new(move || {
                at_provider.store(true, Ordering::Relaxed);
                Ok(())
            })),
            ..Default::default()
        };
        let result =
            dispatch.answer_typed_followup(&ledger, &mut model, saved, supplied, &mut page);
        if confirmed {
            assert_eq!(result?, TypedReplyDelivery::Confirmed, "{case:?}");
        } else if retained {
            assert_eq!(result?, TypedReplyDelivery::AwaitingPage, "{case:?}");
        } else {
            assert!(result.is_err(), "{case:?}");
        }
        let presented_question = matches!(
            case,
            Case::DepartOnRead(2..)
                | Case::DepartDuringAnswer
                | Case::CloseOnRead(2..)
                | Case::CloseDuringAnswer
                | Case::EditDuringAnswer
                | Case::ReorderBeforeDispatch
                | Case::RevisitDuringAnswer { .. }
                | Case::RevisitEditedDuringAnswer
                | Case::CancelDuringAnswer
        );
        if let Some(expected) = expected_other_page {
            assert_eq!(page.state, expected, "{case:?}");
        } else {
            let mut actual = page.state.clone();
            let mut expected = before.clone();
            if edited {
                expected.seal = "independently edited".into();
                expected.content.unrelated = "user edit".into();
            }
            if revisited {
                expected.owner.visit = "reopened A".into();
            }
            if presented_question {
                let exchange = actual.content.exchanges.remove(0);
                assert_eq!(exchange.id, user.exchange);
                assert_eq!(exchange.turns.len(), 1 + usize::from(confirmed));
                assert_eq!(exchange.turns[0].text, "double that");
                if confirmed {
                    assert_eq!(exchange.turns[1].text, "8");
                }
                if !edited {
                    assert_ne!(actual.seal, before.seal);
                    actual.seal = before.seal.clone();
                }
            }
            assert_eq!(actual, expected, "{case:?}");
        }
        assert_eq!(
            page.calls,
            usize::from(presented_question) + usize::from(confirmed),
            "{case:?}"
        );
        assert!(page.pair_operation.is_none(), "{case:?}");
        assert_eq!(
            model.seen.len(),
            usize::from(retained || confirmed || canceled),
            "{case:?}"
        );
        if retained || confirmed {
            let payload = model.seen[0]
                .0
                .iter()
                .find_map(|part| serde_json::from_str::<serde_json::Value>(part).ok())
                .expect("typed Reader payload");
            assert_eq!(payload["request"], "double that");
        }
        drop((dispatch, ledger));

        let reopened = files.open()?;
        let records = reopened.inspect(conversation, false)?;
        let stored = records
            .iter()
            .find_map(|record| match record {
                Record::Turn(turn) if turn.id == user.id => Some(turn),
                _ => None,
            })
            .expect("saved typed question");
        assert_eq!(stored.text.as_deref(), Some("double that"));
        assert_eq!(
            stored.outcome,
            if canceled {
                Outcome::Canceled
            } else {
                Outcome::Interpreted
            },
            "{case:?}"
        );
        assert_eq!(
            reopened.inspect(other_conversation, false)?,
            other_records,
            "{case:?}"
        );
        let recorded_cancellation = records.iter().any(|record| matches!(record, Record::OutcomeFact(fact)
            if fact.turn == user.id && fact.outcome == Outcome::Canceled && fact.reason == AttemptReason::Canceled));
        assert_eq!(recorded_cancellation, canceled, "{case:?}");
        let answers: Vec<_> = records
            .iter()
            .filter_map(|record| match record {
                Record::Turn(turn)
                    if turn.exchange == user.exchange && turn.role == Role::Assistant =>
                {
                    Some(turn)
                }
                _ => None,
            })
            .collect();
        if retained || confirmed {
            let [answer] = answers.as_slice() else {
                panic!("expected one retained answer for {case:?}");
            };
            assert_eq!(answer.conversation, conversation);
            assert_eq!(answer.text.as_deref(), Some("8"));
            if confirmed {
                assert_eq!(answer.outcome, Outcome::Completed);
                let receipt = answer.completion.as_ref().expect("verified answer receipt");
                assert_eq!(receipt.observation, page.observe_source()?);
                let visit = if revisited {
                    "reopened A"
                } else {
                    &original.visit
                };
                assert_eq!(receipt.observation.visit, visit);
                if matches!(
                    case,
                    Case::ReorderBeforeDispatch | Case::RevisitDuringAnswer { reordered: true }
                ) {
                    assert_eq!(
                        receipt.observation.order_revision.as_deref(),
                        Some("reordered pages")
                    );
                }
                assert_eq!(receipt.native_operation, user.exchange);
            } else {
                assert_eq!(
                    answer.outcome,
                    Outcome::AwaitingPage {
                        document: original.document,
                        page: original.page,
                        prewrite: None,
                    }
                );
                assert!(answer.completion.is_none());
            }
            let original_owner = if revisited || edited {
                &page.state.owner
            } else {
                &before.owner
            };
            let reopened_page = project(&reopened, conversation, original_owner, "")?;
            let exchange = reopened_page
                .exchanges
                .first()
                .expect("typed exchange on A");
            assert_eq!(exchange.id, user.exchange);
            assert_eq!(
                exchange
                    .turns
                    .iter()
                    .map(|turn| turn.text.as_str())
                    .collect::<Vec<_>>(),
                ["double that", "8"]
            );
            assert_eq!(model.seen.len(), 1, "reopening A must use the saved reply");
            if matches!(case, Case::DepartDuringAnswer) {
                page.on_source_read = None;
                let mut dispatch = Dispatch::local(&config, &reopened)?;
                let mut followups = Model {
                    replies: ["B answer".into(), "16".into()].into(),
                    ..Default::default()
                };
                for (target, question) in [
                    (other_conversation, "What is on this page?"),
                    (conversation, "Double the last answer again."),
                ] {
                    if target == conversation {
                        page.state = before.clone();
                        page.state.owner.visit = "back in A".into();
                    }
                    page.state.content.exchanges =
                        project(&reopened, target, &page.state.owner, "")?.exchanges;
                    let source = page.observe_source()?;
                    let request = scope(&reopened, target, &source)?;
                    let submitted = submit_typed_question(&reopened, &request, question)?;
                    assert_eq!(
                        dispatch.answer_typed_followup(
                            &reopened,
                            &mut followups,
                            submitted,
                            source,
                            &mut page
                        )?,
                        TypedReplyDelivery::Confirmed
                    );
                    let (parts, _) = followups.seen.last().expect("follow-up provider call");
                    let payload: serde_json::Value = serde_json::from_str(&parts[1])?;
                    assert_eq!(payload["request"], question);
                    let history = payload["history"].as_array().expect("Reader turn history");
                    assert!(history
                        .iter()
                        .all(|turn| turn["conversation"] == serde_json::json!(target)));
                    let saved: Vec<_> = history
                        .iter()
                        .filter(|turn| turn["id"] == serde_json::json!(answer.id))
                        .collect();
                    if target == conversation {
                        let [saved] = saved.as_slice() else {
                            panic!("expected A's saved answer exactly once")
                        };
                        assert_eq!(saved["role"], "assistant");
                        assert_eq!(saved["text"], "8");
                        assert_eq!(saved["outcome"], "awaiting-page");
                        assert!(saved["completion"].is_null());
                    } else {
                        assert!(saved.is_empty());
                    }
                }
                assert_eq!(followups.seen.len(), 2);
                assert!(reopened
                    .inspect(conversation, false)?
                    .iter()
                    .any(|record| matches!(record, Record::Turn(current) if current == *answer)));
            }
        } else {
            assert!(answers.is_empty(), "{case:?}");
        }
    }
    Ok(())
}

#[cfg(test)]
enum TypedPageFailure {
    Provider,
    HistoryLimit,
}

#[cfg(test)]
fn exercise_typed_page(
    failure: Option<TypedPageFailure>,
    cases: &[(bool, Option<super::exchange_history::Case>)],
) -> Result<()> {
    use super::exchange_history::{seed, Case, ModeledPage};
    use crate::workflow::exchange_history::{
        project, Content, EditAction, PageState, PresentedExchange, PresentedTurn,
        SubmittedReaderPage,
    };

    let history_limit = matches!(failure, Some(TypedPageFailure::HistoryLimit));
    let provider_fails = matches!(failure, Some(TypedPageFailure::Provider));
    let prior_answer = if history_limit {
        // The answer fits by itself. Adding its question exceeds the history limit.
        "4".repeat(16 * 1024)
    } else {
        "4".to_owned()
    };
    for &(question_visible, fault) in cases {
        let files = SimulatorLedger::new();
        let ledger = files.open()?;
        let (conversation, owner, ..) = seed(&ledger, 0)?;
        let mut page = ModeledPage {
            on_source_read: None,
            on_typed_save: None,
            supports_answer: None,
            order_revision: None,
            state: PageState {
                owner,
                content: Content {
                    header: "Buddy".into(),
                    composer: "an unsent draft".into(),
                    status: "status".into(),
                    unrelated: "my handwritten margin note".into(),
                    exchanges: vec![],
                },
                seal: "original".into(),
            },
            receipt: None,
            fault,
            calls: 0,
            pair_operation: None,
        };
        let config = Config::default();
        let mut dispatch = Dispatch::local(&config, &ledger)?;
        // On reuse an old failure stays visible, but is not an answer or a
        // search instruction for the next two turns.
        let old_failure = if failure.is_none() && fault.is_none() && !question_visible {
            let source = page.observe_source()?;
            let old = scope(&ledger, conversation, &source)?;
            let saved = submit_typed_question(&ledger, &old, "Answer without searching.")?;
            dispatch
                .answer_typed_followup(&ledger, &mut Model::default(), saved, source, &mut page)
                .expect_err("the provider has no reply yet");
            let failed = &page.state.content.exchanges[0];
            assert_eq!(
                failed.turns[1].text,
                "The response service could not complete this request."
            );
            Some(failed.clone())
        } else {
            None
        };
        let source = page.observe_source()?;
        let mut model = Model {
            replies: [prior_answer.clone(), "8".to_owned()].into(),
            ..Default::default()
        };
        let first = scope(&ledger, conversation, &source)?;
        let draft = dispatch.reader(&ledger, &mut model, "24 / 6", None, &first, &mut || {
            page.observe_source()
        })?;
        let output = RequestScope {
            root: draft.root().clone(),
            ..first
        };
        dispatch.record_output(
            &ledger,
            &output,
            &draft,
            crate::conversation::CompletionEvidence {
                native_operation: output.operation,
                exact_text: prior_answer.clone(),
                observation: source.clone(),
                procedure: "modeled-readback".into(),
            },
            &mut || page.observe_source(),
        )?;
        page.state.content.exchanges = project(
            &ledger,
            conversation,
            &page.state.owner,
            &page.state.content.composer,
        )?
        .exchanges;
        let original = page.state.content.clone();
        assert_eq!(&original.exchanges[1..], old_failure.as_slice());
        let previous_calls = page.calls;
        let request = scope(&ledger, conversation, &source)?;
        let saved = submit_typed_question(&ledger, &request, "double that")?;
        let user = saved.turn().clone();
        let answer_id = writer::stage(user.exchange, "reader-draft");
        if question_visible {
            page.state.content.exchanges.insert(
                0,
                PresentedExchange {
                    id: user.exchange,
                    turns: vec![PresentedTurn {
                        id: user.id,
                        revision: saved.turn_revision(),
                        text: "double that".into(),
                        about: None,
                    }],
                },
            );
        }
        let (witness, at_model_call) = std::sync::mpsc::channel();
        page.on_source_read = Some(Box::new(move |state, _| {
            let _ = witness.send(state.clone());
            Ok(())
        }));
        if provider_fails {
            model.replies.clear();
        }
        model.after_execute = Some(Box::new(move || {
            let visible = at_model_call
                .try_iter()
                .last()
                .expect("page at provider invocation");
            let [submitted, earlier, older @ ..] = visible.content.exchanges.as_slice() else {
                panic!("expected typed request above the prior answer before the model replied")
            };
            assert_eq!(older, old_failure.as_slice());
            assert_eq!(submitted.turns.len(), 1);
            assert_eq!(submitted.turns[0].text, "double that");
            assert_eq!(earlier.turns[1].text, "4");
            Ok(())
        }));
        let observe_save = failure.is_none() && matches!(fault, None | Some(Case::Unknown));
        let (observed, saves) = std::sync::mpsc::channel();
        if observe_save {
            let store = ledger.store().clone();
            let user_id = user.id;
            let exchange = user.exchange;
            page.on_typed_save = Some(Box::new(move |edit| {
                let (id, text, outcome) = match edit.action {
                    EditAction::PresentUser => (user_id, "double that", Outcome::Interpreted),
                    EditAction::PresentAnswer => (answer_id, "8", Outcome::Generated),
                    action => panic!("unexpected typed save: {action:?}"),
                };
                let (send, result) = std::sync::mpsc::sync_channel(1);
                let store = store.clone();
                let read = std::thread::spawn(move || {
                    let _ = send.send(store.value(Namespace::Conversation, id));
                });
                // Wait for an actual Store read while save observation is still
                // in progress. A held Store lock must fail the test, not hang it.
                let stored = result
                    .recv_timeout(std::time::Duration::from_secs(5))
                    .expect("typed save observation could not read the Store")
                    .expect("read typed turn during save observation")
                    .expect("typed turn persisted before save observation");
                read.join().expect("typed save Store reader");
                let presented = edit.expected.exchanges[0]
                    .turns
                    .iter()
                    .find(|turn| turn.id == id)
                    .expect("accepted edit contains its current turn");
                assert_eq!(presented.revision, stored.revision_id);
                let Record::Turn(turn) = Ledger::decode(&stored).expect("read stored typed turn")
                else {
                    panic!("typed save did not retain a turn")
                };
                assert_eq!((turn.conversation, turn.exchange), (conversation, exchange));
                assert_eq!(turn.outcome, outcome);
                assert_eq!(turn.text.as_deref(), Some(text));
                observed.send(edit.action).expect("record typed save");
            }));
        }
        let result = dispatch.answer_typed_followup(&ledger, &mut model, saved, source, &mut page);
        if observe_save {
            let expected = match (question_visible, fault) {
                (false, Some(Case::Unknown)) => &[EditAction::PresentUser][..],
                (true, _) => &[EditAction::PresentAnswer],
                (false, _) => &[EditAction::PresentUser, EditAction::PresentAnswer],
            };
            assert_eq!(saves.try_iter().collect::<Vec<_>>(), expected);
        }
        // Release the observer's Store handle before simulating a restart.
        page.on_typed_save = None;
        drop((dispatch, ledger));
        let reopened = files.open()?;
        let answer = reopened.store().value(Namespace::Conversation, answer_id)?;
        if failure.is_some() {
            let error = result.expect_err("expected a saved failure");
            assert!(answer.is_none());
            assert_eq!(model.seen.len(), if history_limit { 1 } else { 2 });
            assert_eq!(page.calls, if question_visible { 1 } else { 2 });
            let stored = project(
                &reopened,
                conversation,
                &page.state.owner,
                &original.composer,
            )?;
            let [failed, earlier] = stored.exchanges.as_slice() else {
                panic!("expected the failed follow-up and original exchange")
            };
            let [question, feedback] = failed.turns.as_slice() else {
                panic!("expected one question and one failure reply")
            };
            assert_eq!(failed.id, user.exchange);
            assert_eq!(question.text, "double that");
            assert_eq!(
                feedback.id,
                crate::conversation_feedback::opened_reply_id(user.exchange)
            );
            if history_limit {
                use crate::conversation::{AttemptReason, ContextRefusal};
                assert!(
                    matches!(
                        error.downcast_ref::<ContextRefusal>(),
                        Some(ContextRefusal::SelectionRequired { .. })
                    ),
                    "{error:#}"
                );
                assert_eq!(feedback.text, crate::conversation_feedback::HISTORY_LIMIT);
                assert!(reopened
                    .inspect(conversation, false)?
                    .iter()
                    .any(|r| matches!(r, Record::OutcomeFact(fact)
                        if fact.turn == user.id && fact.reason == AttemptReason::RequestFailed)));
            } else {
                assert_eq!(
                    feedback.text,
                    "The response service could not complete this request."
                );
            }
            assert_eq!(earlier, &original.exchanges[0]);
            if fault.is_none() {
                let mut expected = original.clone();
                expected.exchanges = stored.exchanges;
                assert_eq!(page.state.content, expected);
            } else {
                assert!(error
                    .to_string()
                    .contains("could not be confirmed on the page"));
            }
            let context = reopened.reader_prior_context(
                reopened.inspect(conversation, false)?,
                None,
                None,
                None,
                &crate::conversation::ContextBudget {
                    max_text_bytes: 32 * 1024,
                    max_turns: 16,
                    provider_token_limit: Some(2048),
                },
                |turns| Ok(turns.len()),
            )?;
            assert!(context
                .turns
                .iter()
                .all(|turn| turn.exchange != user.exchange));
            assert!(context
                .turns
                .iter()
                .any(|turn| turn.text.as_deref() == Some(prior_answer.as_str())));
            continue;
        }
        if let Some(fault) = fault {
            use crate::conversation::AttemptReason;
            assert!(result.is_err());
            assert_eq!(page.calls, 1, "uncertain or refused edit was retried");
            if matches!(fault, Case::Unknown) {
                let displayed = &page.state.content.exchanges[0];
                assert_eq!(displayed.id, user.exchange);
                assert_eq!(displayed.turns.len(), if question_visible { 2 } else { 1 });
                assert_eq!(page.state.content.exchanges[1], original.exchanges[0]);
            }
            let (failed_id, head) = if question_visible {
                assert_eq!(model.seen.len(), 2);
                (answer_id, answer.expect("saved model response"))
            } else {
                assert_eq!(model.seen.len(), 1);
                assert!(answer.is_none());
                if matches!(fault, Case::Refused) {
                    assert_eq!(page.state.content, original);
                }
                (
                    user.id,
                    reopened
                        .store()
                        .value(Namespace::Conversation, user.id)?
                        .expect("saved question"),
                )
            };
            let Record::Turn(turn) = Ledger::decode(&head)? else {
                panic!("expected saved turn")
            };
            let (outcome, reason) = if matches!(fault, Case::Refused) {
                (Outcome::Failed, AttemptReason::NativeOutputUnavailable)
            } else {
                (Outcome::ReconcileRequired, AttemptReason::DeviceUncertain)
            };
            assert_eq!(turn.outcome, outcome);
            assert!(turn.completion.is_none());
            assert!(reopened.inspect(conversation,false)?.into_iter().any(|record|
                matches!(record, Record::OutcomeFact(fact) if fact.turn == failed_id && fact.reason == reason)));
            continue;
        }
        let answer = answer.expect("saved model response");
        let Record::Turn(turn) = Ledger::decode(&answer)? else {
            panic!("expected answer")
        };
        assert_eq!(model.seen.len(), 2);
        assert_eq!(
            result?,
            crate::workflow::conversation_dispatch::TypedReplyDelivery::Confirmed
        );
        assert_eq!(
            page.calls - previous_calls,
            if question_visible { 1 } else { 2 }
        );
        let followup: Value = serde_json::from_str(&model.seen[1].0[1])?;
        let history = followup["history"]
            .as_array()
            .expect("prior Reader history");
        assert_eq!(history.len(), 2);
        assert_eq!(history[0]["text"], "24 / 6");
        assert_eq!(history[1]["text"], "4");
        assert_eq!(turn.outcome, Outcome::Completed);
        assert_eq!(turn.completion.unwrap().observation, page.observe_source()?);
        let mut actual = page.state.content.clone();
        let displayed = actual.exchanges.remove(0);
        assert_eq!(actual, original);
        assert_eq!(displayed.id, user.exchange);
        let [question, reply] = displayed.turns.as_slice() else {
            panic!("expected one question and one answer")
        };
        assert_eq!(
            (question.id, question.text.as_str()),
            (user.id, "double that")
        );
        assert_eq!(
            (reply.id, reply.revision, reply.text.as_str()),
            (turn.id, answer.revision_id, "8")
        );
        assert_eq!(actual.exchanges[0].turns[1].text, "4");
    }
    Ok(())
}

#[test]
fn reader_consumes_one_fresh_submitted_turn_in_its_original_exchange() -> Result<()> {
    for case in [
        "current",
        "stale",
        "writer",
        "reopened store",
        "lost acknowledgment",
        "local preparation failed",
    ] {
        let fixture = SimulatorLedger::new();
        let ledger = fixture.open()?;
        let conversation = Uuid::new_v4();
        ledger.create(conversation, Uuid::new_v4(), 1)?;
        let source = fixture_source(Uuid::new_v4());
        let config = Config::default();
        let mut dispatch = Dispatch::local(&config, &ledger)?;
        let mut model = Model {
            replies: ["4".to_owned(), "8".to_owned()].into(),
            ..Default::default()
        };
        let observe = &mut || Ok(source.clone());
        let first = scope(&ledger, conversation, &source)?;
        let draft = dispatch.reader(&ledger, &mut model, "24 / 6", None, &first, observe)?;
        let first_text = draft.generated_turn(&ledger)?.text.expect("Reader answer");
        assert_eq!(first_text, "4");
        let output = scope(&ledger, conversation, &source)?;
        dispatch.record_output(
            &ledger,
            &output,
            &draft,
            crate::conversation::CompletionEvidence {
                native_operation: output.operation,
                exact_text: first_text,
                observation: source.clone(),
                procedure: "combined-simulator-readback".into(),
            },
            observe,
        )?;

        let prior_exchange = "Q: 24 / 6\nA: 4\n";
        let page_file = fixture.0.join("conversation-page.txt");
        std::fs::write(&page_file, format!("Q: double that\n\n{prior_exchange}"))?;
        let source = SourceObservation {
            content_revision: Some(digest(&std::fs::read(&page_file)?)),
            ..source
        };
        let observe = &mut || Ok(source.clone());
        let scope = scope(&ledger, conversation, &source)?;
        let user = Turn {
            id: writer::stage(scope.operation, "composer-user"),
            conversation,
            exchange: scope.operation,
            sequence: 0,
            role: Role::User,
            mode: if case == "writer" {
                Mode::Writer
            } else {
                Mode::Reader
            },
            outcome: Outcome::Interpreted,
            text: Some("double that".into()),
            sources: vec![],
            correction_of: None,
            created_ms: 2,
            updated_ms: 2,
            completion: None,
        };
        let invalid = Config {
            personalization: crate::config::Personalization {
                schema_version: 2,
                ..Default::default()
            },
            ..Default::default()
        };
        if case == "local preparation failed" {
            let mut invalid_dispatch = Dispatch::local(&invalid, &ledger)?;
            let error = invalid_dispatch
                .reader(&ledger, &mut model, "double that", None, &scope, observe)
                .err()
                .expect("invalid preference must stop before saving fresh text");
            assert_eq!(error.to_string(), "unsupported personalization version");
            assert_eq!(
                ledger.expected(Namespace::Conversation, conversation)?,
                scope.root
            );
            assert!(ledger
                .expected(
                    Namespace::Conversation,
                    writer::stage(scope.operation, "reader-user")
                )?
                .0
                .is_empty());
        }
        assert!(ledger
            .submit_composer_draft(scope.root.clone(), user.clone(), "double it")
            .is_err());
        assert_eq!(
            ledger.expected(Namespace::Conversation, conversation)?,
            scope.root
        );
        if case == "lost acknowledgment" {
            ledger
                .store()
                .set_fault(crate::storage::Fault::AfterCommit)?;
        }
        let submission =
            ledger.submit_composer_draft(scope.root.clone(), user.clone(), "double that");
        let original_head = ledger.expected(Namespace::Conversation, user.id)?;
        assert_eq!(original_head.0.len(), 1);
        assert!(ledger
            .append_reader_submission(scope.root.clone(), user.clone())
            .is_err());
        let mut submitted_before_close = None;
        if case == "current" {
            let answer = dispatch.reader_submitted(
                &ledger,
                &mut model,
                submission?,
                None,
                &scope,
                observe,
            )?;
            assert_eq!(model.seen.len(), 2);
            let request: Value = serde_json::from_str(&model.seen[1].0[1])?;
            assert_eq!(request["request"], "double that");
            let prior = request["history"].as_array().expect("prior Reader history");
            assert_eq!(prior.len(), 2);
            assert_eq!(prior[0]["text"], "24 / 6");
            assert_eq!(prior[1]["text"], "4");
            let generated = answer.generated_turn(&ledger)?;
            assert_eq!(generated.exchange, scope.operation);
            assert!(generated.completion.is_none());
            let displayed_text = generated.text.expect("submitted Reader answer");
            assert_eq!(displayed_text, "8");
            let answer_scope = RequestScope {
                root: answer.root().clone(),
                ..scope
            };
            // Read the displayed answer and revision back from the modeled page.
            let rendered = format!("Q: double that\nA: {displayed_text}\n\n{prior_exchange}");
            std::fs::write(&page_file, &rendered)?;
            let mut read_page = || -> Result<SourceObservation> {
                Ok(SourceObservation {
                    content_revision: Some(digest(&std::fs::read(&page_file)?)),
                    evidence_procedure: "combined-page-file-readback".into(),
                    ..source.clone()
                })
            };
            let saved = std::fs::read_to_string(&page_file)?;
            let (latest, history) = saved.split_once("\n\n").expect("two exchanges");
            assert_eq!(history, prior_exchange);
            let observed = crate::conversation::CompletionEvidence {
                native_operation: answer_scope.operation,
                exact_text: latest
                    .strip_prefix("Q: double that\nA: ")
                    .expect("latest typed answer")
                    .into(),
                observation: read_page()?,
                procedure: "combined-simulator-readback".into(),
            };
            let mut confirm = |evidence, current: &mut dyn FnMut() -> Result<SourceObservation>| {
                dispatch.record_output(&ledger, &answer_scope, &answer, evidence, current)
            };
            for wrong in [
                source.clone(),
                SourceObservation {
                    page: Uuid::new_v4(),
                    ..observed.observation.clone()
                },
                SourceObservation {
                    visit: "reopened-page".into(),
                    ..observed.observation.clone()
                },
            ] {
                let stale = crate::conversation::CompletionEvidence {
                    observation: wrong.clone(),
                    ..observed.clone()
                };
                assert!(confirm(stale, &mut || Ok(wrong.clone())).is_err());
            }
            let mut edited = observed.clone();
            edited.exact_text.push('!');
            assert!(confirm(edited, &mut read_page).is_err());
            std::fs::write(&page_file, format!("{rendered}A later edit"))?;
            assert!(confirm(observed.clone(), &mut read_page).is_err());
            std::fs::write(&page_file, &rendered)?;
            confirm(observed.clone(), &mut read_page)?;
            assert!(confirm(observed, &mut read_page).is_err());
            assert!(answer.generated_turn(&ledger).is_err());
        } else if case == "writer" {
            let error = dispatch
                .reader_submitted(&ledger, &mut model, submission?, None, &scope, observe)
                .err()
                .expect("a Writer turn must stay out of the Reader provider");
            assert_eq!(error.to_string(), "invalid Reader submission");
        } else if case == "reopened store" {
            submitted_before_close = Some(submission?);
        } else if case == "stale" {
            ledger.append(
                Uuid::new_v4(),
                ledger.expected(Namespace::Conversation, conversation)?,
                Turn {
                    id: Uuid::new_v4(),
                    exchange: Uuid::new_v4(),
                    text: Some("Later turn".into()),
                    ..user.clone()
                },
                vec![],
            )?;
            assert!(dispatch
                .reader_submitted(&ledger, &mut model, submission?, None, &scope, observe)
                .is_err());
        } else if case == "local preparation failed" {
            let mut invalid_dispatch = Dispatch::local(&invalid, &ledger)?;
            let error = invalid_dispatch
                .reader_submitted(&ledger, &mut model, submission?, None, &scope, observe)
                .err()
                .expect("invalid preference must fail the submitted turn");
            assert_eq!(
                error.root_cause().to_string(),
                "unsupported personalization version"
            );
        } else {
            assert!(submission.is_err());
        }
        assert_eq!(model.seen.len(), if case == "current" { 2 } else { 1 });
        drop((dispatch, ledger));
        let reopened = fixture.open()?;
        if let Some(submitted) = submitted_before_close {
            assert!(submitted.check_current(&reopened).is_err());
        }
        let persisted = reopened
            .store()
            .value(Namespace::Conversation, user.id)?
            .expect("original Reader submission remains");
        if case == "local preparation failed" {
            assert_eq!(persisted.parents, original_head.0);
        } else {
            assert!(original_head.0.contains(&persisted.revision_id));
        }
        assert!(reopened
            .append_reader_submission(
                reopened.expected(Namespace::Conversation, conversation)?,
                user.clone(),
            )
            .is_err());
        let records = reopened.inspect(conversation, false)?;
        let users: Vec<_> = records
            .iter()
            .filter_map(|record| match record {
                Record::Turn(turn)
                    if turn.role == Role::User && turn.exchange == scope.operation =>
                {
                    Some(turn)
                }
                _ => None,
            })
            .collect();
        assert_eq!(users.len(), 1);
        assert_eq!(users[0].id, user.id);
        assert_eq!(users[0].text.as_deref(), Some("double that"));
        if case == "local preparation failed" {
            assert_eq!(users[0].outcome, Outcome::Failed);
            let reasons: Vec<_> = records
                .iter()
                .filter_map(|record| match record {
                    Record::OutcomeFact(fact) if fact.turn == user.id => Some(&fact.reason),
                    _ => None,
                })
                .collect();
            assert_eq!(
                reasons,
                [&crate::conversation::AttemptReason::RequestFailed]
            );
        }
        let answers: Vec<_> = records
            .iter()
            .filter_map(|record| match record {
                Record::Turn(turn)
                    if turn.role == Role::Assistant && turn.exchange == scope.operation =>
                {
                    Some(turn)
                }
                _ => None,
            })
            .collect();
        assert_eq!(
            answers.len(),
            usize::from(matches!(case, "current" | "local preparation failed"))
        );
        if case == "local preparation failed" {
            let notice = answers[0];
            assert_eq!(
                notice.id,
                crate::conversation_feedback::opened_reply_id(user.exchange)
            );
            assert_eq!(
                notice.text.as_deref(),
                Some("This request could not be completed.")
            );
            assert_eq!(notice.outcome, Outcome::Failed);
            assert!(notice.completion.is_none());
        } else if let [answer] = answers.as_slice() {
            assert_eq!(answer.text.as_deref(), Some("8"));
            assert_eq!(answer.outcome, Outcome::Completed);
            let completion = answer.completion.as_ref().expect("verified readback");
            assert_eq!(completion.native_operation, user.exchange);
            assert_eq!(
                completion.observation.content_revision,
                Some(digest(&std::fs::read(&page_file)?))
            );

            let next = self::scope(&reopened, conversation, &completion.observation)?;
            let mut dispatch = Dispatch::local(&config, &reopened)?;
            model.replies.push_back("16".into());
            dispatch.reader(
                &reopened,
                &mut model,
                "double it again",
                None,
                &next,
                &mut || Ok(completion.observation.clone()),
            )?;
            let request: Value = serde_json::from_str(&model.seen[2].0[1])?;
            let history = request["history"]
                .as_array()
                .expect("reopened Reader history");
            let texts: Vec<_> = history.iter().map(|turn| turn["text"].as_str()).collect();
            assert_eq!(
                texts,
                [Some("24 / 6"), Some("4"), Some("double that"), Some("8")]
            );
        }
    }
    Ok(())
}

#[test]
fn bound_reader_followup_keeps_generated_reply_and_explicit_correction() -> Result<()> {
    let files = SimulatorLedger::new();
    let ledger = files.open()?;
    let (conversation, owner, ..) = super::exchange_history::seed(&ledger, 0)?;
    let source = SourceObservation {
        page: owner.page,
        session: owner.session,
        visit: owner.visit,
        ..fixture_source(owner.document)
    };
    let config = Config::default();
    let mut dispatch = Dispatch::local(&config, &ledger)?;
    let mut model = Model {
        replies: ["4".into(), "10".into()].into(),
        ..Default::default()
    };
    let first = scope(&ledger, conversation, &source)?;
    let generated = dispatch.reader(&ledger, &mut model, "24 / 6", None, &first, &mut || {
        Ok(source.clone())
    })?;
    let answer = generated.generated_turn(&ledger)?;
    let correction_scope = scope(&ledger, conversation, &source)?;
    let correction = Turn {
        correction_of: Some(answer.id),
        ..typed_question(&correction_scope, "Correction: use 5 as the earlier value.")
    };
    ledger.append(
        correction_scope.operation,
        correction_scope.root,
        correction.clone(),
        vec![],
    )?;
    let request = scope(&ledger, conversation, &source)?;
    let submitted = submit_typed_question(&ledger, &request, "double that")?;
    let followup =
        dispatch.reader_submitted(&ledger, &mut model, submitted, None, &request, &mut || {
            Ok(source.clone())
        })?;
    let [_, (parts, _)] = model.seen.as_slice() else {
        anyhow::bail!("expected one model call per submitted question");
    };
    assert!(parts[0].contains("Give an explicit user correction priority"));
    let payload: Value = serde_json::from_str(&parts[1])?;
    assert_eq!(payload["request"], "double that");
    let history = payload["history"].as_array().unwrap();
    assert_eq!(history.len(), 3);
    assert_eq!(history[0]["text"], "24 / 6");
    assert_eq!(history[1]["id"], json!(answer.id));
    assert_eq!(history[1]["text"], "4");
    assert_eq!(history[1]["outcome"], "generated");
    assert!(history[1]["completion"].is_null());
    assert_eq!(history[2]["id"], json!(correction.id));
    assert_eq!(history[2]["correction_of"], json!(answer.id));
    assert_eq!(
        history[2]["text"],
        "Correction: use 5 as the earlier value."
    );
    assert_eq!(
        followup.generated_turn(&ledger)?.text.as_deref(),
        Some("10")
    );
    assert!(ledger
        .inspect(conversation, false)?
        .iter()
        .any(|record| { matches!(record, Record::Turn(turn) if *turn == answer) }));
    Ok(())
}

#[test]
fn later_reader_submission_keeps_both_questions_and_discards_a_stale_reply() -> Result<()> {
    use std::{cell::RefCell, rc::Rc};

    let files = SimulatorLedger::new();
    let ledger = files.open()?;
    let (conversation, owner, ..) = super::exchange_history::seed(&ledger, 0)?;
    let source = SourceObservation {
        page: owner.page,
        session: owner.session,
        visit: owner.visit,
        ..fixture_source(owner.document)
    };
    let config = Config::default();
    let mut dispatch = Dispatch::local(&config, &ledger)?;
    let accepted = Rc::new(RefCell::new(None));
    let saved = accepted.clone();
    let second_ledger = Ledger::new(ledger.store().clone());
    let second_source = source.clone();
    let mut model = Model {
        // This adapter returns normally from the old call even after the new turn is saved.
        // The ordinary completion guard must still reject the stale response.
        replies: ["LATE".into(), "8".into()].into(),
        after_execute: Some(Box::new(move || {
            let request = scope(&second_ledger, conversation, &second_source)?;
            let submitted = submit_typed_question(&second_ledger, &request, "double that")?;
            saved.replace(Some((request, submitted)));
            Ok(())
        })),
        ..Default::default()
    };

    let first = scope(&ledger, conversation, &source)?;
    let submitted = submit_typed_question(&ledger, &first, "24 / 6")?;
    assert!(dispatch
        .reader_submitted(&ledger, &mut model, submitted, None, &first, &mut || {
            Ok(source.clone())
        })
        .is_err());
    assert!(ledger
        .store()
        .value(
            Namespace::Conversation,
            writer::stage(first.operation, "reader-draft")
        )?
        .is_none());

    let (request, submitted) = accepted
        .take()
        .expect("second Submit accepted while the first call ran");
    let next =
        dispatch.reader_submitted(&ledger, &mut model, submitted, None, &request, &mut || {
            Ok(source.clone())
        })?;
    let [_, (parts, _)] = model.seen.as_slice() else {
        anyhow::bail!("expected one superseded call and one replacement");
    };
    let payload: Value = serde_json::from_str(&parts[1])?;
    assert_eq!(payload["request"], "double that");
    let history = payload["history"].as_array().unwrap();
    let [question] = history.as_slice() else {
        anyhow::bail!("expected the earlier unanswered question: {history:?}");
    };
    assert_eq!(question["role"], "user");
    assert_eq!(question["text"], "24 / 6");
    let records = ledger.inspect(conversation, false)?;
    let texts: Vec<_> = records
        .iter()
        .filter_map(|record| match record {
            Record::Turn(turn) => turn.text.as_deref(),
            _ => None,
        })
        .collect();
    assert_eq!(texts, ["24 / 6", "double that", "8"]);
    assert_eq!(next.generated_turn(&ledger)?.exchange, request.operation);
    Ok(())
}

#[test]
fn unavailable_or_over_budget_history_never_reaches_the_reader_model() -> Result<()> {
    for missing in [true, false] {
        let fixture = SimulatorLedger::new();
        let ledger = fixture.open()?;
        let conversation = Uuid::new_v4();
        ledger.create(conversation, Uuid::new_v4(), 1)?;
        let source = fixture_source(Uuid::new_v4());
        for tone in 0..if missing { 1 } else { 13 } {
            let (_, image) = seed_image(&ledger, conversation, &source, tone)?;
            if missing {
                let data = &ledger.store().paths.data;
                let generation: Uuid =
                    serde_json::from_slice(&std::fs::read(data.join("CURRENT"))?)?;
                let object = data
                    .join("generations")
                    .join(generation.to_string())
                    .join("objects")
                    .join(digest(&STANDARD.decode(image)?));
                std::fs::remove_file(object)?;
            }
        }
        let config = Config::default();
        let mut dispatch = Dispatch::local(&config, &ledger)?;
        let admitted = scope(&ledger, conversation, &source)?;
        let mut model = Model::default();
        assert!(dispatch
            .reader(
                &ledger,
                &mut model,
                "Use the images",
                None,
                &admitted,
                &mut || Ok(source.clone())
            )
            .is_err());
        assert!(model.seen.is_empty());
        assert_local_reader_failure(&ledger, &admitted, "Use the images")?;
    }
    Ok(())
}

#[cfg(test)]
fn assert_local_reader_failure(
    ledger: &Ledger,
    admitted: &RequestScope,
    request: &str,
) -> Result<()> {
    let id = writer::stage(admitted.operation, "reader-user");
    let records = ledger.inspect(admitted.conversation, false)?;
    let turn = records
        .iter()
        .find_map(|record| match record {
            Record::Turn(turn) if turn.id == id => Some(turn),
            _ => None,
        })
        .expect("missing original Reader request");
    assert_eq!(turn.text.as_deref(), Some(request));
    assert_eq!(turn.outcome, Outcome::Failed);
    assert!(turn.completion.is_none());
    let reasons: Vec<_> = records
        .iter()
        .filter_map(|record| match record {
            Record::OutcomeFact(fact) if fact.turn == id => Some(&fact.reason),
            _ => None,
        })
        .collect();
    assert_eq!(
        reasons,
        [&crate::conversation::AttemptReason::RequestFailed]
    );
    // The public fact-only API cannot replay a local preparation failure.
    assert!(ledger
        .record_attempt_outcome(
            writer::stage(admitted.operation, "reader-failure"),
            ledger.expected(Namespace::Conversation, admitted.conversation)?,
            ledger.expected(Namespace::Conversation, id)?,
            turn.clone(),
            crate::conversation::AttemptReason::RequestFailed,
        )
        .is_err());
    Ok(())
}
