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
    seed_image_bytes(ledger, conversation, source, png, u32::from(tone))
}

fn seed_image_bytes(
    ledger: &Ledger,
    conversation: Uuid,
    source: &SourceObservation,
    png: Vec<u8>,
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
            width,
            height,
            purpose: "overview".into(),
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
        exact_text: first_reply.clone(),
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
    let (refused, output) =
        dispatch.notebook(&ledger, &mut late, &request, None, &refinement, &mut || {
            ensure!(!cancel.get(), "simulated notebook cancellation");
            Ok(source.clone())
        })?;
    ensure!(
        refused.status == Status::Canceled && output.is_none() && late.seen.len() == 1,
        "canceled notebook refinement continued"
    );
    Ok(model.seen.len())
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
