use super::*;
use crate::{
    conversation::{
        target::{Candidate, InstalledRegion},
        target_source::tests::{fixture, user as user_fixture},
        Record, TargetChange,
    },
    storage::{ObjectRef, Store},
    workflow::{
        conversation_dispatch::TypedReplyDelivery,
        exchange_history::PageOwner,
        orchestrator::current_page_writer::{export_reviewed_draft, NoteExport, NoteScope},
        resident_source::tests::{circled_draft_model, reviewed_circled_draft_model, RegionShape},
        selected_backend::RefusingBackend,
        Workflow,
    },
};
use std::{sync::Arc, time::Duration};

#[test]
fn stock_circled_draft_reopens_with_its_exact_request_and_masked_source() -> Result<()> {
    exercise_stock_circled(StockCircled::Review)
}

#[test]
fn explicit_stock_circled_save_exports_only_the_bound_region_once_across_reopen() -> Result<()> {
    exercise_stock_circled(StockCircled::Save)
}

#[test]
fn reviewed_stock_export_blocks_only_overlapping_selections_on_its_original_page() -> Result<()> {
    exercise_stock_circled(StockCircled::ExportReviewed)
}

#[test]
fn typed_save_of_a_reviewed_stock_circle_updates_the_same_note_and_separates_disjoint_ink(
) -> Result<()> {
    exercise_stock_circled(StockCircled::SaveThenReview)
}

enum StockCircled {
    Review,
    Save,
    SaveThenReview,
    ExportReviewed,
}

fn exercise_stock_circled(case: StockCircled) -> Result<()> {
    let save_now = matches!(case, StockCircled::Save | StockCircled::SaveThenReview);
    let (_files, ledger, conversation, _) = fixture();
    let (source, answer_page) = tests::bind(&ledger, conversation)?;
    let operation = Uuid::new_v4();
    let about = "About: selected equation";
    let candidate: Candidate = serde_json::from_value(serde_json::json!({
        "subject": "selected equation",
        "geometry": { "components": [[[100000,100000],[500000,100000],[500000,900000],[100000,900000]]] },
        "understanding": { "status": "interpreted" }
    }))?;
    let original_outline = candidate
        .geometry
        .clone()
        .context("original outline absent")?;
    // Multi-part review retains the historical target-only source shape.
    let mut candidate = candidate;
    if matches!(case, StockCircled::ExportReviewed) {
        candidate.geometry.as_mut().unwrap().components.push(vec![
            [10000, 10000],
            [40000, 10000],
            [40000, 40000],
            [10000, 40000],
        ]);
    }
    let candidate = candidate.canonicalize()?;
    let mut original = image::RgbImage::from_pixel(192, 128, image::Rgb([255; 3]));
    original.put_pixel(32, 32, image::Rgb([0; 3]));
    original.put_pixel(150, 32, image::Rgb([12, 34, 56]));
    let mut png = Cursor::new(Vec::new());
    image::DynamicImage::ImageRgb8(original).write_to(&mut png, image::ImageFormat::Png)?;
    let png = png.into_inner();
    let (model, request) = circled_draft_model(&png, save_now);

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
    let workflow = || Workflow::with_device(Box::new(RefusingBackend::with_owned_fixture()), false);
    let mut orchestrator = Orchestrator::new(workflow(), model, ledger);
    let deadline = Instant::now() + Duration::from_secs(90);
    let (selected, after_draft) = generate_circled(
        &mut orchestrator,
        &dispatch,
        input,
        (candidate.clone(), save_now.then_some(NoteExport::Update)),
        deadline,
    )?;
    let (draft, document, selected_about) = selected.presentation()?;
    assert_eq!(document, source.document);
    assert_eq!(selected_about.as_deref(), Some(about));
    assert_eq!(destination.counts(), (0, 0, 0));
    let make_save = |scope, export, had_association| PageSave {
        source: &source,
        conversation,
        answer_page,
        operation,
        scope,
        export,
        had_association,
    };
    let saved_region = if save_now {
        let AfterDraft::Save {
            scope,
            export,
            had_association,
        } = after_draft
        else {
            anyhow::bail!("explicit circled save produced only a draft");
        };
        let NoteScope::Region(id) = scope else {
            anyhow::bail!("circled save fell back to a wider source");
        };
        assert!(!had_association);
        let (ready, status) = export_stock_draft(
            &mut orchestrator,
            &dispatch,
            selected,
            make_save(scope, export, had_association),
            deadline,
            || Ok(()),
        )?;
        assert_eq!(ready.draft_value()?.id, draft.id);
        assert_eq!(status, "Saved to your configured note destination.");
        assert_eq!(destination.counts(), (1, 1, 1));
        Some(id)
    } else {
        assert!(!matches!(after_draft, AfterDraft::Save { .. }));
        drop(selected);
        None
    };
    drop((orchestrator, dispatch));

    let reopened = Ledger::new(Arc::new(Store::open_source_target_startup(&config)?));
    let records = reopened.inspect(conversation, false)?;
    let exports: Vec<_> = records
        .iter()
        .filter_map(|record| match record {
            Record::Export(export) => Some(export),
            _ => None,
        })
        .collect();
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

    if let Some(id) = saved_region {
        let installed = region
            .installed_region
            .as_ref()
            .context("missing installed region")?;
        assert_eq!(installed.id, id);
        assert_eq!(installed.document, source.document);
        assert_eq!(installed.page, source.page);
        assert_eq!(draft.sources, [region.id]);
        let [association] = exports.as_slice() else {
            anyhow::bail!("circled save did not retain exactly one export association");
        };
        assert_eq!(association.id, InstalledRegion::correlation(id));
        assert_eq!(association.outcome, Outcome::Completed);
        assert_eq!(
            association.source_scope,
            format!(
                "normalized-document:{}:installed-region:{}:{id}",
                source.document, source.page
            )
        );
        assert_eq!(
            destination.remote_note_content(
                association
                    .native_note
                    .as_deref()
                    .context("missing note id")?
            ),
            Some(format!(
                "# Circled note {}\n\nAbout: selected equation\n\nSelected equation: 24 / 6 = 4.",
                association.title_marker()
            ))
        );
        let replay = reopened.select_writer_for_flow(
            conversation,
            draft.id,
            reopened.expected(Namespace::Conversation, conversation)?,
        )?;
        let mut dispatch =
            Dispatch::local(&config, &reopened)?.with_regional_writer_model("fixture".into());
        dispatch.test_note_destination = Some(destination.clone());
        let mut service = Orchestrator::new(workflow(), crate::writer::command::NoModel, reopened);
        export_stock_draft(
            &mut service,
            &dispatch,
            replay,
            make_save(NoteScope::Region(id), NoteExport::Update, false),
            deadline,
            || Ok(()),
        )?;
        assert_eq!(destination.counts(), (1, 1, 1));
        assert_eq!(destination.remote_note_count(), 1);
        if matches!(case, StockCircled::SaveThenReview) {
            for (shape, expected_notes) in [
                (RegionShape::Left, 1),
                (RegionShape::Right, 2),
                (RegionShape::Overlap, 2),
            ] {
                let (model, request) = reviewed_circled_draft_model(&png, shape);
                let live = Ledger::new(service.ledger.store().clone());
                let mut review = Orchestrator::new(workflow(), model, live);
                let reviewed_operation = Uuid::new_v4();
                let target = Candidate {
                    geometry: Some(serde_json::from_value(shape.geometry())?),
                    ..candidate.clone()
                };
                let input = DraftInput {
                    conversation,
                    operation: reviewed_operation,
                    answer_page,
                    expected_root: review
                        .ledger
                        .expected(Namespace::Conversation, conversation)?,
                    source: &source,
                    page_number: 1,
                    png: png.clone(),
                    request: request.into(),
                    guidance: None,
                    handwriting: None,
                };
                let before = destination.counts();
                let (selected, after) =
                    generate_circled(&mut review, &dispatch, input, (target, None), deadline)?;
                assert!(matches!(after, AfterDraft::Review));
                assert_eq!(destination.counts(), before);
                let (_, status) = export_reviewed_draft(
                    &dispatch,
                    &review.ledger,
                    selected,
                    Uuid::new_v4(),
                    |_| Ok(()),
                )?;
                if shape == RegionShape::Overlap {
                    assert!(status.contains("couldn't match this selection"));
                    assert_eq!(destination.counts(), before);
                } else {
                    assert_eq!(status, "Saved to your configured note destination.");
                    assert_eq!(destination.counts().2, before.2 + 1);
                }
                assert_eq!(destination.remote_note_count(), expected_notes);
                let association = review
                    .ledger
                    .export_association(conversation, InstalledRegion::correlation(id))?
                    .unwrap();
                assert_eq!(association.native_note, exports[0].native_note);
                assert!(destination
                    .remote_note_content(association.native_note.as_deref().unwrap())
                    .unwrap()
                    .contains("Regional draft revision"));
            }
        }
        return Ok(());
    }
    assert!(exports.is_empty());

    let other: Candidate = serde_json::from_value(serde_json::json!({
        "subject": "later graph",
        "geometry": { "components": [[[600000,100000],[900000,100000],[900000,900000],[600000,900000]]] },
        "understanding": { "status": "interpreted" }
    }))?;
    if matches!(case, StockCircled::ExportReviewed) {
        assert!(region.installed_region.is_none());
        let correlation = Uuid::new_v4();
        let export = crate::writer_flow::Request::ExportDraft {
            outer_operation: Uuid::new_v4(),
            conversation,
            draft: draft.id,
            correlation,
            effect_operation: Uuid::new_v4(),
        };
        let (_cancel, canceled) = tokio::sync::watch::channel(false);
        let report = crate::writer_flow::run(
            &reopened,
            &mut crate::writer::command::NoModel,
            destination.as_ref(),
            &export,
            &config.personalization_snapshot()?,
            canceled,
        );
        assert_eq!(report.status, crate::writer_flow::Status::Exported);
        let association = reopened
            .export_association(conversation, correlation)?
            .context("missing historical export")?;
        assert_eq!(
            association.source_scope,
            format!(
                "normalized-document:{}:target:{}",
                source.document, region.target.record
            )
        );
        let left = original_outline;
        let right = other.geometry.context("missing disjoint outline")?;
        let association_for = |page, geometry| {
            let captured = crate::conversation::target::InstalledRegionCapture::from_png(
                source.document,
                page,
                [192, 128],
                &png,
                geometry,
                &mut || Ok(()),
            )?;
            reopened.installed_region_association(&captured.region)
        };
        assert!(association_for(Uuid::new_v4(), left.clone())?.is_none());
        assert!(association_for(source.page, right)?.is_none());
        assert!(association_for(source.page, left)
            .unwrap_err()
            .to_string()
            .contains("a historical export may overlap"));
        return Ok(());
    }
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
