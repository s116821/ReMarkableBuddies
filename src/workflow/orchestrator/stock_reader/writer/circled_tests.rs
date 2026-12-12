use super::*;
use crate::{
    conversation::{
        target::Candidate,
        target_source::tests::{fixture, user as user_fixture},
        Record, TargetChange,
    },
    storage::{ObjectRef, Store},
    workflow::{
        conversation_dispatch::TypedReplyDelivery, exchange_history::PageOwner,
        resident_source::tests::circled_draft_model, selected_backend::RefusingBackend, Workflow,
    },
};
use std::{sync::Arc, time::Duration};

#[test]
fn stock_circled_draft_reopens_with_its_exact_request_and_masked_source() -> Result<()> {
    let (_files, ledger, conversation, _) = fixture();
    let (source, answer_page) = tests::bind(&ledger, conversation)?;
    let operation = Uuid::new_v4();
    let request = "Make a note about the circled part for me to review before saving.";
    let about = "About: selected equation";
    let candidate: Candidate = serde_json::from_value(serde_json::json!({
        "subject": "selected equation",
        "geometry": { "components": [[[100000,100000],[500000,100000],[500000,900000],[100000,900000]]] },
        "understanding": { "status": "interpreted" }
    }))?;
    let mut original = image::RgbImage::from_pixel(192, 128, image::Rgb([255; 3]));
    original.put_pixel(32, 32, image::Rgb([0; 3]));
    original.put_pixel(150, 32, image::Rgb([12, 34, 56]));
    let mut png = Cursor::new(Vec::new());
    image::DynamicImage::ImageRgb8(original).write_to(&mut png, image::ImageFormat::Png)?;
    let png = png.into_inner();

    let config = crate::config::Config {
        paths: ledger.store().paths.clone(),
        ..Default::default()
    };
    let mut dispatch =
        Dispatch::local(&config, &ledger)?.with_regional_writer_model("fixture".into());
    let destination = Arc::new(crate::writer_flow::tests::Destination::default());
    dispatch.test_note_destination = Some(destination.clone());
    let input = DraftInput {
        conversation,
        operation,
        answer_page,
        expected_root: ledger.expected(Namespace::Conversation, conversation)?,
        source: &source,
        page_number: 1,
        png: png.clone(),
        request: request.into(),
        guidance: None,
        handwriting: None,
    };
    let workflow = Workflow::with_device(Box::new(RefusingBackend::with_owned_fixture()), false);
    let mut orchestrator = Orchestrator::new(workflow, circled_draft_model(&png), ledger);
    let selected = generate_circled(
        &mut orchestrator,
        &dispatch,
        input,
        candidate.canonicalize()?,
        Instant::now() + Duration::from_secs(90),
    )?;
    let (draft, document, selected_about) = selected.presentation()?;
    assert_eq!(document, source.document);
    assert_eq!(selected_about.as_deref(), Some(about));
    assert_eq!(destination.counts(), (0, 0, 0));
    drop((selected, orchestrator, dispatch));

    let reopened = Ledger::new(Arc::new(Store::open_source_target_startup(&config)?));
    let records = reopened.inspect(conversation, false)?;
    assert!(!records
        .iter()
        .any(|record| matches!(record, Record::Export(_))));
    let requests: Vec<_> = records
        .iter()
        .filter_map(|record| match record {
            Record::Turn(turn)
                if turn.role == Role::User && turn.text.as_deref() == Some(request) =>
            {
                Some(turn.id)
            }
            _ => None,
        })
        .collect();
    let user = writer::stage(operation, "user");
    assert_eq!(requests, [user]);
    assert_eq!(
        reopened
            .writer_turn(draft.id, conversation)?
            .text
            .as_deref(),
        Some("# Circled note\n\nAbout: selected equation\n\nSelected equation: 24 / 6 = 4.")
    );
    let region = records
        .iter()
        .find_map(|record| match record {
            Record::RegionSource(region) if region.turn == user => Some(region),
            _ => None,
        })
        .context("missing saved circled-note source")?;
    assert_eq!(region.about, about);
    assert_eq!(region.original.sha256, digest(&png));
    assert_eq!(
        reopened.image(writer::stage(operation, "source-evidence"))?,
        png
    );
    let masked = reopened.store().read_object(&ObjectRef {
        sha256: region.derived.sha256.clone(),
        bytes: region.derived.bytes,
    })?;
    let masked = image::load_from_memory(&masked)?.to_rgb8();
    assert_eq!(masked.dimensions(), (192, 128));
    assert_eq!(masked.get_pixel(32, 32).0, [0; 3]);
    assert_eq!(masked.get_pixel(150, 32).0, [255; 3]);

    let other: Candidate = serde_json::from_value(serde_json::json!({
        "subject": "later graph",
        "geometry": { "components": [[[600000,100000],[900000,100000],[900000,900000],[600000,900000]]] },
        "understanding": { "status": "interpreted" }
    }))?;
    reopened.change_target(
        Uuid::new_v4(),
        reopened.expected(Namespace::Conversation, conversation)?,
        user_fixture(conversation),
        &TargetChange::Retarget {
            source: writer::stage(operation, "source-evidence"),
            candidate: other,
        },
    )?;
    let request = "Make that note shorter.";
    let refined = crate::simulator::submit_modeled_note(
        &reopened,
        conversation,
        PageOwner {
            document: source.document,
            page: answer_page,
            visit: "revision-visit".into(),
            session: source.session.clone(),
        },
        request,
        &[
            r#"{"kind":"conversation-refinement"}"#,
            "# Circled note\n\n24 / 6 = 4.",
        ],
    )?;
    assert_eq!(refined.delivery?, TypedReplyDelivery::Confirmed);
    let input = refined
        .writer_input
        .context("Writer refinement frame missing")?;
    assert_eq!(input["request"], request);
    assert_eq!(
        input["selected_draft"],
        "# Circled note\n\nSelected equation: 24 / 6 = 4."
    );
    assert_eq!(
        input["source_provenance"]["region"]["target"],
        serde_json::to_value(&region.target)?
    );
    assert_eq!(refined.visible.matches(about).count(), 1);
    let note = reopened.writer_turn(writer::stage(refined.operation, "draft"), conversation)?;
    assert_eq!(note.sources, [region.id]);
    assert_eq!(
        note.text.as_deref(),
        Some("# Circled note\n\nAbout: selected equation\n\n24 / 6 = 4.")
    );
    assert_eq!(reopened.writer_turn(draft.id, conversation)?, draft);
    assert_eq!(destination.counts(), (0, 0, 0));
    Ok(())
}
