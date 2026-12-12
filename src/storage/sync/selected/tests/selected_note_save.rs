use super::*;
use crate::{
    conversation::{
        selected_note_export::SelectedNoteExport, BindingAcquisition, BindingReceipt,
        CapacitiesAttempt, Ledger, Outcome, Record, SelectedBindingInspection,
        SelectedDomainProjection, SelectedWriterPublication, SourceObservation,
    },
    device::stock_reader::PROCEDURE,
    note_export::{
        capacities::CapacitiesDestination,
        dispatch::{ConfiguredDestination, OwnedDestination},
        mem::MemDestination,
        ExportControl, ExportObservation, ExportOwner, ExportPhase, ExportStatus,
    },
    storage::{selection::SelectionMutation, Fault},
    writer::selected::run_fresh_capture,
};

#[allow(
    dead_code,
    reason = "the standalone exporter tests exercise the other shared HTTP fixture controls"
)]
#[path = "../../../../../tests/support/note_export_http.rs"]
mod http;

#[test]
fn selected_stock_note_export_uses_only_the_original_verified_worker_winner() -> Result<()> {
    for superseded in [false, true] {
        exercise(superseded, false, false)?;
    }
    exercise(false, true, false)
}

#[test]
fn selected_stock_configured_capacities_save_verifies_content_and_reopens_without_replay(
) -> Result<()> {
    exercise(false, false, true)
}

fn exercise(superseded: bool, lose_ack: bool, capacities: bool) -> Result<()> {
    use std::os::unix::fs::PermissionsExt;
    let fixture = WriterFixture::new(false);
    let fixture_store = &fixture.correction.a;
    let document = fixture.correction.document;
    let api = http::Api::new();
    api.state.lock().unwrap().lose_ack = lose_ack;
    let connection = if capacities {
        let remote = http::CapacitiesApi::fixture();
        let grant = Uuid::new_v4();
        let expires = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)?
            .as_secs()
            + 900;
        let mut credentials =
            crate::config::capacities::tests::grant_fixture(grant, remote.space, expires);
        credentials["access_token"] = json!("fixture-token");
        let path = fixture_store
            .paths
            .credentials
            .join(format!("capacities-grant-{grant}.json"));
        std::fs::set_permissions(
            &fixture_store.paths.credentials,
            std::fs::Permissions::from_mode(0o700),
        )?;
        files::atomic_json(&path, &credentials)?;
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600))?;
        let config = crate::config::capacities::ExportConnection {
            schema_version: 1,
            space_id: remote.space,
            grant_id: grant,
            tags: vec![remote.tag],
        };
        api.state.lock().unwrap().capacities = Some(remote);
        Some(config)
    } else {
        None
    };
    let backend = if capacities { "capacities" } else { "mem" };
    let settings =
        json!({"reader_enabled": true, "writer_enabled": true, "export_destination": backend});
    files::atomic_json(
        &fixture.path,
        &json!({"paths": fixture_store.paths, "reader": {"selection": fixture.scope},
            "product_settings": settings, "capacities_export": connection}),
    )?;
    let open_policy = || {
        ReaderPreferences::from_binding(
            fixture_store.clone(),
            fixture.path.clone(),
            &fixture.writer,
            Instant::now(),
            fixture.correction.binding.clone(),
            |_| panic!("established Reader opened new transport"),
        )
    };
    let (pending, pending_token) = open_policy()?;
    accept_fixture_preferences(&fixture, &pending)?;
    let stale = pending
        .check_progress(&fixture.writer, &pending_token)
        .expect_err("Worker acceptance must invalidate the old pinned preference revision");
    assert_eq!(stale.to_string(), "preference progress selection changed");
    drop(pending);
    let (policy, token) = open_policy()?;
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
    let config = policy.config().clone();
    let saved = policy.saved_config_revision();
    assert!(saved.current());
    let open_destination = |store: &Store| -> Result<_> {
        if capacities {
            Ok(
                ConfiguredDestination::selected(&config, Some(&saved), Some(store))
                    .map_err(|error| anyhow::anyhow!("configured Capacities admission: {error:?}"))?
                    .capacities_loopback(&api.origin),
            )
        } else {
            Ok(ConfiguredDestination::Mem(api.client()))
        }
    };
    let destination = open_destination(fixture_store)?;
    let association = destination.association_id(conversation, correlation);
    assert_eq!(destination.backend(), backend);
    assert!(ledger
        .export_association(conversation, association)?
        .is_none());
    assert!(api.state.lock().unwrap().requests.is_empty());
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
    let export = |journal: &SelectedNoteExport<'_>,
                  supersede: bool,
                  observed: &mut ExportObservation| {
        let started = Instant::now();
        let mut phases = Vec::new();
        let mut after_admission = |phase: ExportPhase, ledger: &Ledger| {
            phases.push((phase, started.elapsed()));
            if !matches!(phase, ExportPhase::AfterAdmission) {
                return;
            }
            assert_eq!(api.count("POST"), 0);
            assert_eq!(
                ledger
                    .export_association(conversation, association)
                    .unwrap()
                    .unwrap()
                    .outcome,
                Outcome::Prepared
            );
            if supersede {
                fixture.change(Change::Source);
            }
            step_worker();
            phases.push((phase, started.elapsed()));
        };
        let mut control = ExportControl {
            input: None,
            guard: None,
            selected: Some(journal),
            observation: observed,
            event: &mut after_admission,
            deadline: Some(journal.deadline()),
        };
        let report = runtime.block_on(destination.export_owned(
            &ledger,
            journal.note(),
            canceled.clone(),
            &owner,
            Some(&mut control),
        ));
        eprintln!(
                "selected export: backend={backend}, superseded={supersede}, lose_ack={lose_ack}, report={report:?}, phases (including Worker completion)={phases:?}, elapsed={:?}, destination_polled={}, selection_changed={}, no_send_recorded={:?}",
                started.elapsed(), observed.destination_polled, observed.selection_changed,
                observed.no_send_recorded,
            );
        report
    };
    let report = export(&journal, superseded, &mut observed);
    assert_eq!(
        observed.write_polled, !superseded,
        "export report: {report:?}"
    );
    assert_eq!(observed.destination_polled, !superseded);
    assert_eq!(api.count("POST"), usize::from(!superseded));
    let persisted = ledger
        .export_association(conversation, association)?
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
        let requests = api.state.lock().unwrap().requests.len();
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
            assert_eq!(api.state.lock().unwrap().requests.len(), requests);
        }
    }
    assert_eq!(api.count("POST"), 1);
    let requests = {
        let state = api.state.lock().unwrap();
        if let Some(remote) = &state.capacities {
            assert_ne!(association, correlation);
            assert_eq!(
                association,
                CapacitiesAttempt::association_id(conversation, remote.space, correlation)
            );
            let attempt = persisted
                .capacities
                .as_ref()
                .context("Capacities receipt missing")?;
            assert_eq!(attempt.space, remote.space);
            assert_eq!(attempt.correlation, correlation);
            assert_eq!(attempt.candidate, Some(remote.object));
            assert_eq!(
                attempt.grant_id,
                connection.as_ref().map(|connection| connection.grant_id)
            );
            assert_eq!(attempt.verified_body_block.as_deref(), Some("body-id"));
            assert!(state
                .requests
                .iter()
                .any(|(method, path, _)| method == "GET" && path == "/space"));
            assert!(state
                .requests
                .iter()
                .any(|(method, path, _)| method == "GET"
                    && path == &format!("/object?id={}", remote.object)));
            let page = remote.page.as_ref().context("provider page absent")?;
            assert_eq!(page["id"], json!(remote.object));
            assert_eq!(
                page["properties"]["tags"]["entity"],
                json!([{"id": remote.tag}])
            );
            assert!(page["blocks"]["content"][1].to_string().contains("x = 7"));
        } else {
            assert!(state.notes.values().next().unwrap()["content"]
                .as_str()
                .unwrap()
                .contains("x = 7"));
        }
        state.requests.len()
    };
    let selected = fixture_store
        .selected_snapshot(&fixture.scope, MAX_ITEMS)?
        .unwrap();
    assert!(SelectedDomainProjection::from_snapshot(&selected)?
        .inspect(conversation)?
        .iter()
        .any(|record| matches!(record, Record::Export(found) if found.id == association)));
    let original = journal.note().clone();
    let current = ledger
        .export_association(conversation, association)?
        .unwrap();
    let paths = fixture_store.paths.clone();
    drop(owner);
    drop(journal);
    drop(policy);
    drop(ledger);
    drop(destination);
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
            .export_association(conversation, association)?
            .unwrap(),
        current,
    );
    assert_eq!(
        reopened.historical_export_attempt(conversation, association, effect)?,
        Some(persisted),
    );
    let reopened_owner = ExportOwner::acquire(&reopened).context("reopened exporter busy")?;
    let destination = open_destination(reopened.store())?;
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
    assert_eq!(api.count("POST"), 1);
    if capacities {
        assert_eq!(api.state.lock().unwrap().requests.len(), requests);
    }
    Ok(())
}

fn accept_fixture_preferences(fixture: &WriterFixture, pending: &ReaderPreferences) -> Result<()> {
    let store = &fixture.correction.a;
    let [_, preferences] = pending.gates();
    let original = store
        .selected_snapshot(preferences.scope(), MAX_ITEMS)?
        .context("fixture shared preferences absent")?
        .token;
    let mut events = store.selected_winner_events();
    let mut worker = fixture.correction.engine(store);
    for _ in 0..24 {
        worker.step()?;
        while let Ok(event) = events.try_recv() {
            if event.previous == original {
                assert!(
                    event.original_won,
                    "fixture preferences lost their own slot"
                );
                return Ok(());
            }
        }
    }
    anyhow::bail!("the shared Worker did not accept the fixture preferences");
}
