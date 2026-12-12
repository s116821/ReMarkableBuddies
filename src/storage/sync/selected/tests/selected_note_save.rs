use super::*;
use crate::{
    conversation::{
        selected_note_export::SelectedNoteExport, BindingAcquisition, BindingReceipt, Ledger,
        Outcome, Record, SelectedBindingInspection, SelectedDomainProjection,
        SelectedWriterPublication, SourceObservation,
    },
    device::stock_reader::PROCEDURE,
    note_export::{
        dispatch::OwnedDestination, ExportControl, ExportObservation, ExportOwner, ExportPhase,
        ExportStatus,
    },
    storage::selection::SelectionMutation,
    writer::selected::run_fresh_capture,
};

#[path = "selected_note_save_mem.rs"]
mod mem;

#[test]
fn selected_stock_note_export_uses_only_the_original_verified_worker_winner() -> Result<()> {
    for superseded in [false, true] {
        exercise(superseded, false)?;
    }
    exercise(false, true)
}

fn exercise(superseded: bool, lose_ack: bool) -> Result<()> {
    let fixture = WriterFixture::new(false);
    let fixture_store = &fixture.correction.a;
    let document = fixture.correction.document;
    let settings = json!({"reader_enabled": true, "writer_enabled": true});
    files::atomic_json(
        &fixture.path,
        &json!({"paths": fixture_store.paths, "reader": {"selection": fixture.scope},
            "product_settings": settings}),
    )?;
    let (policy, token) = ReaderPreferences::from_binding(
        fixture_store.clone(),
        fixture.path.clone(),
        &fixture.writer,
        Instant::now(),
        fixture.correction.binding.clone(),
        |_| panic!("established Reader opened new transport"),
    )?;
    let source = Uuid::new_v4();
    let target = Uuid::new_v4();
    let conversation = Uuid::new_v4();
    let order = vec![source, target];
    let scene = include_bytes!("../../../../../tests/fixtures/notebook-ink/pens-small.rm");
    let observation = SourceObservation {
        document,
        page: source,
        session: "selected-stock-note-save".into(),
        visit: "verified-save-source".into(),
        content_revision: Some(digest(scene)),
        order_revision: Some(digest(&serde_json::to_vec(&[source])?)),
        capability_revision: PROCEDURE.into(),
        evidence_procedure: PROCEDURE.into(),
    };
    let receipt = BindingReceipt {
        operation: Uuid::new_v4(),
        conversation,
        request_fingerprint: digest(b"selected note opening"),
        adapter_fingerprint: PROCEDURE.into(),
        source: observation.clone(),
        intended_target: Some(target),
        observed_document: document,
        observed_page: target,
        expected_order: vec![source],
        observed_order: order.clone(),
        persisted_revision: "verified-blank-destination".into(),
        observed_ms: 3,
        evidence_origin: PROCEDURE.into(),
        acquisition: BindingAcquisition::Inserted,
    };
    let exact_request = "Save a note from this page";
    let binding = SelectedAdmission::with_gates(&[&fixture.writer], |store| {
        let mut reads = route::allowance();
        let snapshot = store
            .selected_snapshot_with_budget(&fixture.scope, MAX_ITEMS, &mut reads)?
            .context("registered selected save snapshot absent")?
            .snapshot;
        assert_eq!(snapshot.token, token);
        fixture.writer.publish_stock_first_page_locked(
            store,
            snapshot,
            receipt,
            &[],
            &mut reads,
            &mut || Ok(()),
        )
    })?;
    let observation = SourceObservation {
        order_revision: Some(digest(&serde_json::to_vec(&order)?)),
        ..observation
    };
    let pixels =
        crate::retrieval::notebook::saved_render::render_saved_blank_page_rows(scene, 1872)?;
    let mut png = std::io::Cursor::new(Vec::new());
    image::DynamicImage::ImageRgba8(pixels).write_to(&mut png, image::ImageFormat::Png)?;
    let png = png.into_inner();
    let generate =
        |policy: &ReaderPreferences, token: &SelectionToken, operation: Uuid| -> Result<_> {
            let SelectedBindingInspection::HistoricalCandidate(binding) = fixture
                .writer
                .inspect_buddy_binding(token, conversation, document, target)?
            else {
                anyhow::bail!("selected stock save lost the original page association");
            };
            let (accepted, prepared) =
                SelectedAdmission::with_gates(&[&fixture.writer], |store| {
                    let mut reads = route::allowance();
                    ResidentPrepared::new_stock_bound(
                        store,
                        token,
                        (&observation, png.clone()),
                        &binding,
                        operation,
                        u64::try_from(
                            std::time::SystemTime::now()
                                .duration_since(std::time::UNIX_EPOCH)?
                                .as_millis(),
                        )?,
                        Some((exact_request.into(), order.clone())),
                        &mut reads,
                    )?
                    .publish_locked(store, token, &mut reads)
                })?;
            let input = WriterImageRequest {
                operation,
                request: exact_request.into(),
                guidance: None,
                model_profile: "fixture".into(),
                image: SelectedWriterImage {
                    source: prepared.capture,
                    turn: prepared.user,
                    ordinal: 0,
                    page: 1,
                },
            };
            let mut model = fixture.model(&input);
            let report = run_fresh_capture(
                &fixture.writer,
                &Selection {
                    accepted,
                    root: prepared.root,
                    refine: None,
                },
                &input,
                &mut model,
                policy.writer_preferences(),
                None,
                &mut || false,
                &|| Ok(()),
            )?;
            let Some(SelectedWriterPublication::Published {
                publication,
                acknowledgment,
            }) = report.publication
            else {
                anyhow::bail!("the selected stock Writer did not publish the draft");
            };
            assert_eq!(model.calls.len(), 2);
            Ok((publication.token, acknowledgment))
        };
    let operation = Uuid::new_v4();
    let (draft_token, acknowledgment) = generate(&policy, binding.selection(), operation)?;
    let ledger = Ledger::new(fixture_store.clone());
    let correlation = Uuid::new_v4();
    let effect = writer::stage(operation, "save-note-effect");
    assert!(ledger
        .export_association(conversation, correlation)?
        .is_none());
    let remote = mem::Mem::new(lose_ack);
    let destination = remote.destination();
    assert!(policy.saved_config_revision().current());
    let journal = SelectedNoteExport::new(
        &fixture.writer,
        &policy,
        &binding,
        draft_token,
        &acknowledgment,
        (correlation, effect),
    )?;
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?;
    let owner = ExportOwner::acquire(&ledger).context("fixture exporter busy")?;
    let (_cancel, canceled) = tokio::sync::watch::channel(false);
    let mut observed = ExportObservation::default();
    let step_worker = || {
        std::thread::scope(|threads| {
            threads
                .spawn(|| -> Result<()> {
                    let mut engine = fixture.correction.engine(fixture_store);
                    for _ in 0..24 {
                        engine.step()?;
                        if fixture_store
                            .selected_snapshot(&fixture.scope, MAX_ITEMS)?
                            .is_some_and(|selected| {
                                selected.transaction.mutation == SelectionMutation::Activate
                            })
                        {
                            return Ok(());
                        }
                    }
                    anyhow::bail!(
                        "ordinary Shared Worker did not verify the save's selected scope"
                    );
                })
                .join()
                .expect("fixture Worker panicked")
        })
        .unwrap();
    };
    let export =
        |journal: &SelectedNoteExport<'_>, supersede: bool, observed: &mut ExportObservation| {
            let mut after_admission = |phase: ExportPhase, ledger: &Ledger| {
                if !matches!(phase, ExportPhase::AfterAdmission) {
                    return;
                }
                assert_eq!(remote.writes(), 0);
                assert_eq!(
                    ledger
                        .export_association(conversation, correlation)
                        .unwrap()
                        .unwrap()
                        .outcome,
                    Outcome::Prepared
                );
                if supersede {
                    fixture.change(Change::Source);
                }
                step_worker();
            };
            let mut control = ExportControl {
                input: None,
                guard: None,
                selected: Some(journal),
                observation: observed,
                event: &mut after_admission,
                deadline: Some(journal.deadline()),
            };
            runtime.block_on(destination.export_owned(
                &ledger,
                journal.note(),
                canceled.clone(),
                &owner,
                Some(&mut control),
            ))
        };
    let report = export(&journal, superseded, &mut observed);
    assert_eq!(observed.write_polled, !superseded);
    assert_eq!(observed.destination_polled, !superseded);
    assert_eq!(remote.writes(), usize::from(!superseded));
    let persisted = ledger
        .export_association(conversation, correlation)?
        .context("save fact missing")?;
    if superseded {
        assert!(matches!(
            report.status,
            ExportStatus::Refused | ExportStatus::Conflict
        ));
        assert_eq!(observed.no_send_recorded, Some(true));
        assert_eq!(persisted.outcome, Outcome::Failed);
        assert!(persisted.attempt.as_ref().unwrap().no_send);
        assert_ne!(
            journal.token()?,
            fixture_store
                .selected_snapshot(&fixture.scope, MAX_ITEMS)?
                .unwrap()
                .token,
            "recording no-send must not renew the superseded page writer",
        );
    } else if lose_ack {
        assert_eq!(report.status, ExportStatus::ReconcileRequired);
        assert_eq!(persisted.outcome, Outcome::ReconcileRequired);
    } else {
        assert_eq!(report.status, ExportStatus::VerifiedCurrent);
        assert_eq!(persisted.outcome, Outcome::Completed);
    }
    if superseded || lose_ack {
        let requests = remote.requests();
        let (policy, token) = ReaderPreferences::from_binding(
            fixture_store.clone(),
            fixture.path.clone(),
            &fixture.writer,
            Instant::now(),
            fixture.correction.binding.clone(),
            |_| panic!("established Reader opened new transport"),
        )?;
        let fresh = Uuid::new_v4();
        let (draft_token, acknowledgment) = generate(&policy, &token, fresh)?;
        let journal = SelectedNoteExport::new(
            &fixture.writer,
            &policy,
            &binding,
            draft_token,
            &acknowledgment,
            (correlation, writer::stage(fresh, "save-note-effect")),
        )?;
        let mut fresh_observation = ExportObservation::default();
        let report = export(&journal, false, &mut fresh_observation);
        if superseded {
            assert_eq!(report.status, ExportStatus::VerifiedCurrent);
            assert!(fresh_observation.write_polled);
        } else {
            assert_eq!(report.status, ExportStatus::ReconcileRequired);
            assert_eq!(remote.requests(), requests);
        }
    }
    assert_eq!(remote.writes(), 1);
    assert!(remote.note().unwrap()["content"]
        .as_str()
        .unwrap()
        .contains("x = 7"));
    let selected = fixture_store
        .selected_snapshot(&fixture.scope, MAX_ITEMS)?
        .unwrap();
    assert!(SelectedDomainProjection::from_snapshot(&selected)?
        .inspect(conversation)?
        .iter()
        .any(|record| matches!(record, Record::Export(found) if found.id == correlation)));
    let original = journal.note().clone();
    let current = ledger
        .export_association(conversation, correlation)?
        .unwrap();
    let paths = fixture_store.paths.clone();
    drop(owner);
    drop(journal);
    drop(policy);
    drop(ledger);
    let WriterFixture {
        correction, writer, ..
    } = fixture;
    let CorrectionFixture {
        a,
        storage: _storage,
        ..
    } = correction;
    drop((a, writer));
    let reopened = Ledger::new(Arc::new(Store::open(paths)?));
    assert_eq!(
        reopened
            .export_association(conversation, correlation)?
            .unwrap(),
        current,
    );
    assert_eq!(
        reopened.historical_export_attempt(conversation, correlation, effect)?,
        Some(persisted),
    );
    let reopened_owner = ExportOwner::acquire(&reopened).context("reopened exporter busy")?;
    let recovered = runtime.block_on(destination.export_owned(
        &reopened,
        &original,
        canceled,
        &reopened_owner,
        None,
    ));
    assert_eq!(
        recovered.status,
        if superseded {
            ExportStatus::Refused
        } else if lose_ack {
            ExportStatus::ReconcileRequired
        } else {
            ExportStatus::HistoricalCompleted
        }
    );
    assert_eq!(remote.writes(), 1);
    Ok(())
}
