use super::*;
use crate::{
    conversation::{
        selected_note_export::{SelectedNoteExport, SelectedNoteScope},
        target::geometry::Geometry,
        BindingAcquisition, BindingReceipt, CapacitiesAttempt, Ledger, Outcome, Record,
        SelectedBindingInspection, SelectedDomainProjection, SelectedReaderText,
        SelectedReaderWrite, SelectedWriterPublication, SourceObservation,
    },
    device::stock_reader::PROCEDURE,
    note_export::{
        capacities::CapacitiesDestination,
        dispatch::{ConfiguredDestination, OwnedDestination},
        mem::MemDestination,
        ExportControl, ExportObservation, ExportOwner, ExportPhase, ExportStatus,
    },
    storage::{selection::SelectionMutation, Fault},
    workflow::{selected_stock_note_fixture, stock_writer_fixture},
    writer::selected::{run_fresh_capture, run_fresh_stock_target, WriterTargetRequest},
};

#[allow(
    dead_code,
    reason = "the standalone exporter tests exercise the other shared HTTP fixture controls"
)]
#[path = "../../../../../tests/support/note_export_http.rs"]
mod http;
#[path = "selected_note_save/reviewed.rs"]
mod reviewed;

#[test]
fn selected_stock_note_export_uses_only_the_original_verified_worker_winner() -> Result<()> {
    for superseded in [false, true] {
        exercise(superseded, false, false, Input::Page)?;
    }
    exercise(false, true, false, Input::Page)
}

#[test]
fn selected_stock_configured_capacities_save_verifies_content_and_reopens_without_replay(
) -> Result<()> {
    exercise(false, false, true, Input::Page)
}

#[test]
fn selected_stock_circled_save_sends_the_masked_draft_and_respects_an_uncertain_write() -> Result<()>
{
    assert!(selected_stock_note_fixture(
        r#"{"intent":"writer-export-circled","request":"Save a note about the circled part","separate_note":false,"target":null}"#,
    )?.is_none());
    exercise(false, false, true, Input::Circled).context("circled Capacities save and reopen")?;
    exercise(false, true, false, Input::Circled)
        .context("circled Mem save with a lost acknowledgment")
}

#[cfg(feature = "stock-pdf-qualification")]
#[test]
fn selected_stock_saves_the_captured_annotated_pdf_after_leaving_the_notebook() -> Result<()> {
    exercise(false, false, false, Input::AnnotatedPdf)
}

#[cfg(feature = "stock-pdf-qualification")]
#[test]
fn selected_stock_saves_a_circled_annotated_pdf_only_with_the_captured_original() -> Result<()> {
    exercise(false, false, false, Input::CircledAnnotatedPdf)
}

#[test]
fn selected_typed_reviewed_save_uses_the_existing_draft_and_destination() -> Result<()> {
    exercise(false, false, true, Input::Reviewed)
}

#[derive(Clone, Copy, PartialEq)]
enum Input {
    Reviewed,
    Page,
    Circled,
    AnnotatedPdf,
    CircledAnnotatedPdf,
}

fn exercise(superseded: bool, lose_ack: bool, capacities: bool, input: Input) -> Result<()> {
    let circled_pdf = input == Input::CircledAnnotatedPdf;
    let circled = input == Input::Circled || circled_pdf;
    use std::os::unix::fs::PermissionsExt;
    let fixture = WriterFixture::with_targets(false, circled);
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
    if circled {
        settle_fixture_document(&fixture, "unrelated setup capture")?;
    }
    let (policy, token) = open_policy()?;
    let source = Uuid::new_v4();
    let target = Uuid::new_v4();
    let conversation = Uuid::new_v4();
    let order = vec![source, target];
    let scene = include_bytes!("../../../../../tests/fixtures/notebook-ink/pens-small.rm");
    let mut observation = SourceObservation {
        document,
        page: source,
        session: "selected-stock-note-save".into(),
        visit: "verified-save-source".into(),
        content_revision: Some(digest(scene)),
        order_revision: Some(digest(&serde_json::to_vec(&[source])?)),
        capability_revision: PROCEDURE.into(),
        evidence_procedure: PROCEDURE.into(),
    };
    let pdf = if input == Input::AnnotatedPdf || circled_pdf {
        let (notebook, capture, original_path) = stock_writer_fixture::capture(
            &fixture.correction.storage.0.join("stock"),
            &observation,
            target,
            stock_writer_fixture::PageFormat::Pdf,
        )?;
        observation.content_revision = Some(capture.revision()?);
        Some((notebook, capture, original_path))
    } else {
        None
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
    let reply = if circled {
        r#"{"intent":"writer-export-circled","request":"Save a note about the circled part","separate_note":false,"target":{"subject":"Left concept","geometry":{"components":[[[100000,100000],[500000,100000],[500000,900000],[100000,900000]]]},"understanding":{"status":"interpreted"}}}"#
    } else {
        r#"{"intent":"writer-export-current-page","request":"Save a note from this page","separate_note":false}"#
    };
    let route = selected_stock_note_fixture(reply)?.context("stock save was not routed")?;
    let exact_request = route.request.as_str();
    let separate = route
        .separate_export
        .context("stock save lost its export intent")?;
    assert_eq!(route.outline.is_some(), circled);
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
    let png = if let Some((_, capture, _)) = &pdf {
        stock_writer_fixture::rendered_png(capture)?
    } else {
        let pixels =
            crate::retrieval::notebook::saved_render::render_saved_blank_page_rows(scene, 1872)?;
        let mut png = std::io::Cursor::new(Vec::new());
        pixels.write_to(&mut png, image::ImageFormat::Png)?;
        png.into_inner()
    };
    let (policy, request_token) = if circled {
        // An existing stock conversation is test setup. Let the Worker publish
        // that earlier state before starting the new handwritten save.
        drop(policy);
        settle_fixture_document(&fixture, "existing stock binding")?;
        open_policy()?
    } else {
        (policy, binding.selection().clone())
    };
    let generate = |policy: &ReaderPreferences,
                    token: &SelectionToken,
                    operation: Uuid,
                    revised: bool|
     -> Result<_> {
        let SelectedBindingInspection::HistoricalCandidate(binding) = fixture
            .writer
            .inspect_buddy_binding(token, conversation, document, target)?
        else {
            anyhow::bail!("selected stock save lost the original page association");
        };
        let original = if revised {
            let mut revised_pixels = image::load_from_memory(&png)?.to_rgba8();
            revised_pixels.put_pixel(200, 400, image::Rgba([0, 0, 0, 255]));
            let mut revision = std::io::Cursor::new(Vec::new());
            revised_pixels.write_to(&mut revision, image::ImageFormat::Png)?;
            revision.into_inner()
        } else {
            png.clone()
        };
        let [catalog, preferences] = policy.gates();
        let (accepted, prepared, regional) = {
            let mut reads = policy.reads(ReaderPhase::Result)?;
            SelectedAdmission::with_gates(&[&fixture.writer, catalog, preferences], |store| {
                policy.verify_locked(store, &fixture.writer, token, &mut reads)?;
                let observed_ms = u64::try_from(
                    std::time::SystemTime::now()
                        .duration_since(std::time::UNIX_EPOCH)?
                        .as_millis(),
                )?;
                let (accepted, prepared) = ResidentPrepared::new_stock_bound(
                    store,
                    token,
                    (&observation, original.clone()),
                    &binding,
                    operation,
                    observed_ms,
                    Some((exact_request.into(), order.clone())),
                    &mut reads,
                )
                .context("prepare the original stock capture")?
                .publish_locked(store, token, &mut reads)
                .context("commit the original stock capture")?;
                let Some(candidate) = route.outline.as_ref() else {
                    return Ok((accepted, prepared, None));
                };
                policy.verify_locked(store, &fixture.writer, &accepted, &mut reads)?;
                let interpreted = SelectedReaderWrite {
                    operation: writer::stage(operation, "target-interpretation"),
                    root: prepared.root.clone(),
                    user: prepared.user.clone(),
                    updated_ms: observed_ms,
                    text: exact_request.into(),
                    kind: SelectedReaderText::InterpretTarget {
                        candidate: candidate.clone(),
                    },
                };
                fixture
                    .writer
                    .interpret_fresh_writer_locked(
                        store,
                        &accepted,
                        &prepared,
                        &interpreted,
                        &mut reads,
                        &mut || Ok(()),
                    )
                    .map(|(accepted, prepared, target)| (accepted, prepared, Some(target)))
                    .context("commit the stock interpretation")
            })?
        };
        let input = WriterImageRequest {
            operation,
            request: exact_request.into(),
            guidance: None,
            model_profile: "fixture".into(),
            image: SelectedWriterImage {
                source: prepared.capture,
                turn: prepared.user.clone(),
                ordinal: 0,
                page: 1,
            },
        };
        let mut model = fixture.model(&input);
        let selection = Selection {
            accepted,
            root: prepared.root,
            refine: None,
        };
        let report = if let Some(target) = regional {
            let regional = WriterTargetRequest {
                operation,
                request: exact_request.into(),
                target,
                guidance: None,
                model_profile: "fixture".into(),
            };
            model.preparation = regional.preparation();
            let masks = Geometry::mask_derivations_for_test();
            let report = run_fresh_stock_target(
                &fixture.writer,
                &selection,
                (&regional, &prepared.user, true),
                &mut model,
                policy.writer_preferences(),
                None,
                &mut || false,
                &|| Ok(()),
            )?;
            assert_eq!(Geometry::mask_derivations_for_test() - masks, 1);
            let derived = route
                .outline
                .as_ref()
                .unwrap()
                .geometry
                .as_ref()
                .unwrap()
                .mask_png(&original, [1404, 1872], &mut || Ok(()))?;
            if circled_pdf {
                let masked = image::load_from_memory(&derived)?.into_rgb8();
                // The selected area contains the printed title on PDF page two.
                // Its solid black square lies outside the user's outline.
                assert!((830..905).any(|y| (165..650).any(|x| masked.get_pixel(x, y)[0] < 100)));
                assert_eq!(masked.get_pixel(1068, 1404).0, [255; 3]);
            }
            assert_eq!(model.calls[0], [STANDARD.encode(derived)]);
            report
        } else {
            run_fresh_capture(
                &fixture.writer,
                &selection,
                &input,
                &mut model,
                policy.writer_preferences(),
                None,
                &mut || false,
                &|| Ok(()),
            )?
        };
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
    let (draft_token, acknowledgment) = generate(&policy, &request_token, operation, false)
        .context("generate the first stock draft")?;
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
    let step_worker = |regional_prepared: Option<SelectionToken>| {
        std::thread::scope(|threads| {
            threads
                .spawn(|| -> Result<Vec<Duration>> {
                    let mut engine = fixture.correction.engine(fixture_store);
                    let mut events = regional_prepared
                        .as_ref()
                        .map(|_| fixture_store.selected_winner_events());
                    let mut steps = Vec::new();
                    for _ in 0..24 {
                        let started = Instant::now();
                        engine.step()?;
                        steps.push(started.elapsed());
                        if let Some(events) = &mut events {
                            // The exporter still verifies its own winner event.
                            // Avoid reopening and hashing the entire closure again
                            // just to see that the worker applied this preparation.
                            while let Ok(event) = events.try_recv() {
                                if regional_prepared.as_ref() == Some(&event.previous) {
                                    return Ok(steps);
                                }
                            }
                        } else if fixture_store
                            .selected_snapshot(&fixture.scope, MAX_ITEMS)?
                            .is_some_and(|selected| {
                                selected.transaction.mutation == SelectionMutation::Activate
                            })
                        {
                            return Ok(steps);
                        }
                    }
                    anyhow::bail!(
                        "ordinary Shared Worker did not verify the save's selected scope"
                    );
                })
                .join()
                .expect("fixture Worker panicked")
        })
        .unwrap()
    };
    if input == Input::Reviewed {
        return reviewed::exercise(
            reviewed::ReviewedCase {
                fixture: &fixture,
                api: &api,
                destination: &destination,
                draft: &acknowledgment,
                observation: SourceObservation {
                    page: target,
                    visit: "verified-typed-save-visit".into(),
                    content_revision: Some(digest(b"verified post-clear Buddy scene")),
                    ..observation
                },
            },
            || {
                step_worker(None);
            },
        );
    }
    if let Some((notebook, captured, original_path)) = pdf {
        let save = |token, destination| {
            stock_writer_fixture::save_page(
                &ledger,
                (&fixture.writer, &policy),
                &binding,
                token,
                &acknowledgment,
                (&notebook, &captured, route.outline.is_some()),
                destination,
            )
        };
        if circled_pdf {
            let original_pdf = captured.pdf.as_deref().context("captured PDF absent")?;
            // The file still parses and renders identically, but these are no
            // longer the original bytes that produced the reviewed draft.
            std::fs::write(&original_path, [original_pdf, b"\n"].concat())?;
            let (retained, message) = save(draft_token.clone(), open_destination(fixture_store)?);
            assert_eq!(retained, draft_token);
            assert_eq!(message, "Draft saved. Export could not be verified.");
            assert!(api.state.lock().unwrap().requests.is_empty());
            std::fs::write(&original_path, original_pdf)?;
        }
        // Start the normal sync Worker on the export's prepared commit.
        let (wake, commits) = std::sync::mpsc::sync_channel(1);
        fixture_store.set_wake(Some(wake));
        let scope = &fixture.scope;
        let wait = policy.deadline().saturating_duration_since(Instant::now());
        let message = std::thread::scope(|threads| {
            let worker = threads.spawn(move || {
                if commits.recv_timeout(wait).is_ok() {
                    let prepared = fixture_store
                        .selected_snapshot(scope, MAX_ITEMS)
                        .unwrap()
                        .expect("prepared stock export");
                    step_worker(Some(prepared.token));
                }
            });
            let (_, message) = save(draft_token, destination);
            fixture_store.set_wake(None);
            worker.join().expect("fixture Worker panicked");
            message
        });
        assert_eq!(message, "Saved to your configured note destination.");
        assert_eq!(api.count("POST"), 1);
        let state = api.state.lock().unwrap();
        assert!(state
            .notes
            .values()
            .next()
            .context("destination note absent")?["content"]
            .as_str()
            .context("destination note content absent")?
            .contains("x = 7"));
        return Ok(());
    }
    let scope = || {
        if circled {
            SelectedNoteScope::Region { separate }
        } else {
            SelectedNoteScope::Page(correlation)
        }
    };
    let journal = SelectedNoteExport::new(
        &fixture.writer,
        &policy,
        &binding,
        draft_token,
        &acknowledgment,
        (scope(), effect),
    )?;
    let correlation = journal.note().correlation;
    let association = destination.association_id(conversation, correlation);
    assert_eq!(destination.backend(), backend);
    assert!(ledger
        .export_association(conversation, association)?
        .is_none());
    assert!(api.state.lock().unwrap().requests.is_empty());
    if circled {
        assert!(journal.note().source_scope.starts_with(&format!(
            "normalized-document:{document}:installed-region:{source}:"
        )));
    }
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?;
    let owner = ExportOwner::acquire(&ledger).context("fixture exporter busy")?;
    let (_cancel, canceled) = tokio::sync::watch::channel(false);
    let mut observed = ExportObservation::default();
    let export = |journal: &SelectedNoteExport<'_>,
                  supersede: bool,
                  expect_write: bool,
                  observed: &mut ExportObservation| {
        let prior_drive_requests = fixture.correction.wire.requests().len();
        let started = Instant::now();
        let mut phases = Vec::new();
        let mut worker_steps = Vec::new();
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
            let regional_prepared =
                circled.then(|| journal.token().expect("prepared stock export"));
            worker_steps = step_worker(regional_prepared);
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
        let entry_remaining = journal.deadline().saturating_duration_since(Instant::now());
        let report = runtime.block_on(destination.export_owned(
            &ledger,
            journal.note(),
            canceled.clone(),
            &owner,
            Some(&mut control),
        ));
        if observed.write_polled != expect_write {
            let resumable_requests = fixture
                .correction
                .wire
                .requests()
                .iter()
                .skip(prior_drive_requests)
                .filter(|request| request.contains("/upload/drive/v3/session/"))
                .count();
            eprintln!(
                "selected export: backend={backend}, circled={circled}, superseded={supersede}, lose_ack={lose_ack}, remaining_at_entry={entry_remaining:?}, report={report:?}, phases (including Worker completion)={phases:?}, worker_steps={worker_steps:?}, resumable_requests={resumable_requests}, elapsed={:?}, destination_polled={}, selection_changed={}, no_send_recorded={:?}",
                started.elapsed(), observed.destination_polled, observed.selection_changed, observed.no_send_recorded,
            );
        }
        report
    };
    let report = export(&journal, superseded, !superseded, &mut observed);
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
        let (draft_token, acknowledgment) = generate(&policy, &token, fresh, circled)
            .context("generate a fresh stock draft after reopening")?;
        let fresh_journal = SelectedNoteExport::new(
            &fixture.writer,
            &policy,
            &binding,
            draft_token,
            &acknowledgment,
            (scope(), writer::stage(fresh, "save-note-effect")),
        )?;
        if circled {
            assert_eq!(fresh_journal.note().correlation, journal.note().correlation);
            assert_eq!(
                fresh_journal.note().source_scope,
                journal.note().source_scope
            );
            assert_ne!(
                fresh_journal.note().source_revision,
                journal.note().source_revision
            );
        }
        let mut fresh_observation = ExportObservation::default();
        let report = export(&fresh_journal, false, superseded, &mut fresh_observation);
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
    accept_fixture_selection(fixture, &original, "preferences")?;
    Ok(())
}

fn settle_fixture_document(fixture: &WriterFixture, setup: &str) -> Result<()> {
    let snapshot = fixture
        .correction
        .a
        .selected_snapshot(&fixture.scope, MAX_ITEMS)?
        .context("fixture document absent before save")?;
    if snapshot.transaction.mutation != SelectionMutation::Activate {
        let started = Instant::now();
        let steps = accept_fixture_selection(fixture, &snapshot.token, setup)?;
        eprintln!(
            "selected circled-save setup: {setup} settled in {steps} Worker steps ({:?})",
            started.elapsed(),
        );
    }
    Ok(())
}

fn accept_fixture_selection(
    fixture: &WriterFixture,
    original: &SelectionToken,
    setup: &str,
) -> Result<usize> {
    let store = &fixture.correction.a;
    let mut events = store.selected_winner_events();
    let mut worker = fixture.correction.engine(store);
    for steps in 1..=24 {
        worker.step()?;
        while let Ok(event) = events.try_recv() {
            if &event.previous == original {
                ensure!(event.original_won, "fixture {setup} lost its own slot");
                return Ok(steps);
            }
        }
    }
    anyhow::bail!("the shared Worker did not accept fixture {setup}");
}
