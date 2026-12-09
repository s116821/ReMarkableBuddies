use remarkable_reader_buddy::simulator::{
    execute,
    scenario::{ModelConfig, Operation, Scenario},
    Run,
};
use std::path::{Path, PathBuf};

#[test]
fn known_trigger_overlay_uses_one_outside_tap_and_preserves_core_answer() {
    use remarkable_reader_buddy::simulator::scenario::{StatusCapability, TriggerOverlay};
    let baseline = run("stationary-hold");
    let mut scenario = load("stationary-hold");
    scenario.pages[0].trigger_overlay = TriggerOverlay::KnownOpen;
    // Unsuitable ink must not be an entry/dismissal restriction.
    scenario.pages[0].status_capability = StatusCapability::UnsuitableTool;
    let run = execute(&scenario, &root()).unwrap();
    assert!(
        run.report.assertion_failures.is_empty(),
        "{:?}",
        run.report.assertion_failures
    );
    assert_eq!(run.report.pages[1].text, baseline.report.pages[1].text);
    assert_eq!(run.report.model_calls, baseline.report.model_calls);
    assert_eq!(
        run.report
            .trace
            .iter()
            .filter(|event| event.action == "trigger_dismiss_tap")
            .count(),
        1
    );
    assert!(!run
        .report
        .trace
        .iter()
        .any(|event| event.page == 0 && event.action == "statusstroke"));
}

#[test]
fn unknown_or_failed_trigger_dismissal_stops_before_model_and_ink() {
    use remarkable_reader_buddy::simulator::scenario::{Effect, Fault, TriggerOverlay};
    for failed_tap in [false, true] {
        let mut scenario = load("stationary-hold");
        scenario.expect = Default::default();
        scenario.replies.clear();
        scenario.pages[0].trigger_overlay = if failed_tap {
            TriggerOverlay::KnownOpen
        } else {
            TriggerOverlay::Unknown
        };
        if failed_tap {
            scenario.faults.push(Fault {
                operation: Operation::TriggerDismiss,
                call: 1,
                effect: Effect::NoMove,
            });
        }
        let run = execute(&scenario, &root()).unwrap();
        assert_eq!(run.report.errors.len(), 1);
        assert_eq!(run.report.model_calls, 0);
        assert!(run.report.pages.iter().all(|page| page.unchanged));
        assert_eq!(
            run.report
                .trace
                .iter()
                .filter(|event| event.action == "trigger_dismiss_tap")
                .count(),
            usize::from(failed_tap)
        );
        assert!(!run.report.trace.iter().any(|event| matches!(
            event.action.as_str(),
            "statusstroke" | "next" | "previous" | "text"
        )));
    }
}

#[test]
fn unsupported_selected_tool_or_layout_preserves_exact_core_answer_without_ink() {
    use remarkable_reader_buddy::simulator::scenario::StatusCapability;
    let baseline = run("blank-answer");
    for capability in [
        StatusCapability::UnsuitableTool,
        StatusCapability::UnknownTool,
        StatusCapability::UnverifiedLayout,
    ] {
        let mut scenario = load("blank-answer");
        for page in &mut scenario.pages {
            page.status_capability = capability;
        }
        let run = execute(&scenario, &root()).unwrap();
        assert!(
            run.report.assertion_failures.is_empty(),
            "{:?}",
            run.report.assertion_failures
        );
        assert!(run.report.errors.is_empty());
        assert_eq!(run.report.model_calls, baseline.report.model_calls);
        assert_eq!(run.report.pages[1].text, baseline.report.pages[1].text);
        assert!(run.report.pages[0].unchanged);
        assert!(run
            .report
            .trace
            .iter()
            .all(|event| event.action != "status_suppressed"));
        assert!(!run.report.trace.iter().any(|event| matches!(
            event.action.as_str(),
            "statusstroke" | "statusclear" | "line" | "erase"
        )));
    }
}

fn root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("docs/simulator/scenarios")
}
fn load(name: &str) -> Scenario {
    serde_json::from_slice(&std::fs::read(root().join(format!("{name}.json"))).unwrap()).unwrap()
}

#[test]
fn live_examples_accept_a_decline_on_the_opened_page() {
    let live = root().parent().unwrap().join("live");
    for name in [
        "highlight-no-question",
        "question-no-selection",
        "highlight-illegible",
    ] {
        let bytes = std::fs::read(live.join(format!("{name}.json"))).unwrap();
        let mut scenario: Scenario = serde_json::from_slice(&bytes).unwrap();
        assert!(matches!(scenario.llm, ModelConfig::Live { .. }));
        scenario.llm = ModelConfig::Scripted;
        scenario.replies = load(name).replies;
        let result = execute(&scenario, &live).unwrap();
        assert!(
            result
                .report
                .trace
                .iter()
                .any(|event| event.action == "model_request" && event.page == 1),
            "{name}"
        );
        assert!(
            result.report.assertion_failures.is_empty(),
            "{name}: {:?}",
            result.report.assertion_failures
        );
    }
}

#[test]
fn invalid_selection_centers_stop_before_verification_or_writing() {
    for center in [
        "",
        "SELECTION_CENTER: NaN,230",
        "SELECTION_CENTER: 769,230",
        "SELECTION_CENTER: 385,230\nSELECTION_CENTER: 384,230",
    ] {
        let mut scenario = load("blank-answer");
        scenario.replies[0].text = Some(
            scenario.replies[0]
                .text
                .as_ref()
                .unwrap()
                .replace("SELECTION_CENTER: 385,230", center),
        );
        scenario.expect = Default::default();
        scenario.replies.truncate(1);
        scenario.expect.active_page = Some(1);
        scenario.expect.model_calls = Some(1);
        scenario.expect.operations.insert(Operation::Next, 1);
        scenario.expect.operations.insert(Operation::Text, 0);
        scenario.expect.unchanged_pages.push(1);
        scenario.expect.history = Some("empty".into());
        let run = execute(&scenario, &root()).unwrap();
        assert!(
            run.report.assertion_failures.is_empty(),
            "{center}: {:?}",
            run.report.assertion_failures
        );
    }
}

#[test]
fn circle_and_highlight_tags_follow_the_selection_not_the_question() {
    for (name, tag) in [
        ("blank-answer", "(0.5, 0.22)"),
        ("highlighted-g", "(0.52, 0.24)"),
    ] {
        let run = run(name);
        let text = &run.report.pages[1].text;
        assert!(text.contains(&format!("<Start of Q-A block for Q @ {tag}>\nQ: G unc.?")));
        assert!(text.ends_with(&format!("<End of Q-A block for Q @ {tag}>\n")));
        // Both fixtures put the question at (230, 60), far above the selection.
        assert!(!text.contains("Q @ (0.3, 0.06)"));
    }
}

#[test]
fn no_movement_with_conflicting_pixels_never_advances_to_classification_or_output() {
    use remarkable_reader_buddy::simulator::scenario::{Effect, Fault};
    let mut scenario = load("forward-no-movement");
    scenario.expect = Default::default();
    scenario.faults.push(Fault {
        operation: Operation::Capture,
        call: 2,
        effect: Effect::WrongPage,
    });
    let run = execute(&scenario, &root()).unwrap();
    assert_eq!(run.report.model_calls, 0);
    assert_eq!(run.report.errors.len(), 1);
    assert!(
        run.report.errors[0].contains("Unconfirmed source after navigation reported no movement")
    );
    assert_eq!(
        run.report
            .trace
            .iter()
            .filter(|event| event.action == "capture")
            .count(),
        2
    );
    assert_eq!(
        run.report
            .trace
            .iter()
            .filter(|event| event.action == "next")
            .count(),
        1
    );
    assert!(!run
        .report
        .trace
        .iter()
        .any(|event| matches!(event.action.as_str(), "previous" | "text")));
    assert!(run.report.pages.iter().all(|page| page.text.is_empty()
        && page.failure_codes.is_empty()
        && !page.indicator_visible));
}

#[test]
fn an_empty_cached_heading_does_not_open_an_occupied_page_for_answers() {
    use image::{imageops, GrayImage, Luma};

    let mut scenario = load("occupied-return");
    let mut page = image::open(root().join(scenario.pages[1].image.as_ref().unwrap()))
        .unwrap()
        .into_luma8();
    let mut heading = GrayImage::from_pixel(page.width(), 150, Luma([255]));
    // Toolbar ink is outside the area where Buddy looks for its heading.
    heading.put_pixel(40, 90, Luma([0]));
    imageops::replace(&mut page, &heading, 0, 0);

    let base = std::env::temp_dir().join(format!("buddy-heading-{}", uuid::Uuid::new_v4()));
    let page_path = base.with_extension("page.png");
    let header_path = base.with_extension("header.png");
    page.save(&page_path).unwrap();
    heading.save(&header_path).unwrap();
    scenario.pages[1].image = Some(page_path.clone());
    scenario.header_image = Some(header_path.clone());
    let result = execute(&scenario, &root());
    std::fs::remove_file(page_path).unwrap();
    std::fs::remove_file(header_path).unwrap();
    let report = result.unwrap().report;
    assert!(
        report.assertion_failures.is_empty(),
        "{:?}",
        report.assertion_failures
    );
    assert!(report.pages.iter().all(|page| page.unchanged));
}

#[test]
fn invalid_successor_returns_without_attempting_an_activity_mark() {
    let mut scenario = load("occupied-return");
    // Keep printed content, but make its status corner eligible: the old ordering
    // would draw here and a backend failure could skip the required return.
    let mut page = image::open(root().join(scenario.pages[1].image.as_ref().unwrap()))
        .unwrap()
        .to_rgba8();
    for y in 900..page.height() {
        for x in 660..page.width() {
            page.put_pixel(x, y, image::Rgba([255, 255, 255, 255]));
        }
    }
    let path =
        std::env::temp_dir().join(format!("reader-invalid-corner-{}.png", std::process::id()));
    page.save(&path).unwrap();
    scenario.pages[1].image = Some(path.clone());
    let run = execute(&scenario, &root()).unwrap();
    std::fs::remove_file(path).unwrap();
    assert!(
        run.report.assertion_failures.is_empty(),
        "{:?}",
        run.report.assertion_failures
    );
    assert!(!run
        .report
        .trace
        .iter()
        .any(|event| event.page == 1
            && matches!(event.action.as_str(), "statusstroke" | "statusclear")));
    assert_eq!(
        run.report
            .trace
            .iter()
            .filter(|event| event.action == "previous")
            .count(),
        1
    );
    assert!(run.report.pages[1].unchanged);
    assert_eq!(run.report.pages[0].x_count, 0);
    assert!(run.report.pages[0].unchanged);
}

#[test]
fn preexisting_corner_ink_is_preserved_without_status_admission() {
    let mut scenario = load("blank-answer");
    let path = std::env::temp_dir().join(format!("reader-corner-{}.json", std::process::id()));
    std::fs::write(&path, "[[[690,940],[690,960]]]").unwrap();
    scenario.pages[0].strokes = Some(path.clone());
    let run = execute(&scenario, &root()).unwrap();
    std::fs::remove_file(path).unwrap();
    assert!(
        run.report.assertion_failures.is_empty(),
        "{:?}",
        run.report.assertion_failures
    );
    assert!(run.report.pages[0].unchanged);
    assert!(!run.report.pages[1].text.is_empty());
    assert!(!run
        .report
        .trace
        .iter()
        .any(|event| event.action == "status_suppressed"));
    assert!(!run
        .report
        .trace
        .iter()
        .any(|event| event.page == 0
            && matches!(event.action.as_str(), "statusstroke" | "statusclear")));
}

#[test]
fn occupied_or_unknown_corner_failures_do_not_add_or_erase_marks() {
    for name in [
        "no-question",
        "illegible-question",
        "highlight-illegible",
        "failed-return",
        "recovery-precheck-error",
        "return-capture-error",
        "return-input-error",
    ] {
        let run = run(name);
        assert!(run
            .report
            .pages
            .iter()
            .all(|page| page.x_count == 0 && !page.indicator_visible));
        assert!(
            run.report
                .trace
                .iter()
                .all(|event| event.action != "status_suppressed"),
            "{name}"
        );
    }
}
fn run(name: &str) -> Run {
    let run = execute(&load(name), &root()).unwrap();
    assert!(
        !run.report.trace.iter().any(|event| matches!(
            event.action.as_str(),
            "line"
                | "statusstroke"
                | "statusclear"
                | "statusstylebegin"
                | "statusstylerestore"
                | "statusstyleend"
        )),
        "{name}: retired source ink or lease operation"
    );
    assert!(
        run.report.assertion_failures.is_empty(),
        "{name}: {:?}",
        run.report.assertion_failures
    );
    let mut request_in_iteration = 0;
    for event in &run.report.trace {
        if event.action == "iteration" {
            request_in_iteration = 0;
        } else if event.action == "model_request" {
            request_in_iteration += 1;
            // Analysis includes the same-request handwritten-mark observation;
            // independent transcription still receives its single prompt.
            let expected = if request_in_iteration == 1 {
                "scripted texts=2 images=4"
            } else {
                "scripted texts=1 images=4"
            };
            assert_eq!(event.detail, expected, "{name}");
        }
    }
    run
}
macro_rules! scenario_test {
    ($name:ident,$fixture:literal) => {
        #[test]
        fn $name() {
            run($fixture);
        }
    };
}
scenario_test!(blank_answer, "blank-answer");

#[test]
fn prepared_answer_survives_close_and_reopen() {
    use remarkable_reader_buddy::simulator::scenario::HistoryAction;

    let mut scenario = load("blank-answer");
    scenario.iterations[0].actions = vec![HistoryAction::Close, HistoryAction::Reopen { page: 1 }];
    scenario.expect.history = Some("empty".into());
    let run = execute(&scenario, &root()).unwrap();
    assert!(
        run.report.assertion_failures.is_empty(),
        "{:?}",
        run.report.assertion_failures
    );
    let events: Vec<_> = run
        .report
        .trace
        .iter()
        .filter(|event| event.action.starts_with("document_"))
        .map(|event| (event.action.as_str(), event.page))
        .collect();
    assert_eq!(
        events,
        [("document_saved_and_closed", 1), ("document_reopened", 1)]
    );
    assert_eq!(run.report.pages[0].saved_modified_at_ms, None);
    let saved_at = run.report.pages[1].saved_modified_at_ms.unwrap();

    scenario.iterations[0]
        .actions
        .extend([HistoryAction::Close, HistoryAction::Reopen { page: 1 }]);
    let reopened = execute(&scenario, &root()).unwrap();
    assert_eq!(reopened.report.pages[0].saved_modified_at_ms, None);
    assert_eq!(
        reopened.report.pages[1].saved_modified_at_ms,
        Some(saved_at)
    );
}

scenario_test!(
    highlight_without_question_is_rejected,
    "highlight-no-question"
);
scenario_test!(
    highlighted_question_uses_existing_answer_workflow,
    "highlighted-g"
);
scenario_test!(
    question_without_selection_is_rejected,
    "question-no-selection"
);
scenario_test!(
    classification_corrupt_returns_without_writing,
    "classification-corrupt"
);
scenario_test!(
    header_corrupt_keeps_existing_decode_behavior,
    "header-corrupt"
);
scenario_test!(
    missing_cache_preserves_previous_answer,
    "missing-cache-append"
);
scenario_test!(append_preserves_previous_answers, "append");
scenario_test!(no_question, "no-question");
scenario_test!(illegible_question, "illegible-question");
scenario_test!(independent_disagreement, "disagreement");
scenario_test!(verification_error, "verification-error");
scenario_test!(occupied_return, "occupied-return");
scenario_test!(failed_return_never_retries, "failed-return");
scenario_test!(return_input_error, "return-input-error");
scenario_test!(return_capture_error, "return-capture-error");
scenario_test!(recovery_precheck_error, "recovery-precheck-error");
scenario_test!(end_page, "end-page");
scenario_test!(forward_no_movement, "forward-no-movement");
scenario_test!(stale_forward_documents_heuristic_limit, "stale-forward");
scenario_test!(initial_capture_error, "capture-error");
scenario_test!(proposal_error, "proposal-error");
scenario_test!(header_cache_error_still_writes_answer, "header-cache-error");
scenario_test!(
    render_error_suppresses_x_after_possible_partial_typing,
    "render-error"
);
scenario_test!(
    body_error_suppresses_marks_after_uncertain_viewport,
    "body-error"
);
scenario_test!(short_tap_never_calls_model, "short-tap");

#[test]
fn stationary_hold_uses_virtual_deadline() {
    let run = run("stationary-hold");
    let trigger = run
        .report
        .trace
        .iter()
        .find(|e| e.action == "hold_triggered")
        .unwrap();
    assert_eq!(trigger.at_ms, 2000);
    assert_eq!(run.report.virtual_ms, 4500); // No source indicator cadence or unconditional dismissal tap.
    assert!(!run
        .report
        .trace
        .iter()
        .any(|event| event.action == "dismiss_trigger"));
}
#[test]
fn interrupted_hold_discards_elapsed_time() {
    let run = run("interrupted-hold");
    assert_eq!(
        run.report
            .trace
            .iter()
            .find(|e| e.action == "hold_triggered")
            .unwrap()
            .at_ms,
        4000
    );
}
#[test]
fn reports_and_pixels_are_deterministic() {
    let first = run("failed-return");
    let second = run("failed-return");
    assert_eq!(
        serde_json::to_vec(&first.report).unwrap(),
        serde_json::to_vec(&second.report).unwrap()
    );
    assert_eq!(first.images, second.images);
}
#[test]
fn wrong_expectations_cannot_pass() {
    let mut scenario = load("blank-answer");
    scenario.expect.active_page = Some(0);
    scenario.expect.text.insert(1, "wrong answer".into());
    scenario
        .expect
        .text_contains
        .insert(1, vec!["absent phrase".into()]);
    scenario.expect.operations.insert(Operation::Previous, 1);
    scenario.expect.unchanged_pages.push(1);
    let run = execute(&scenario, &root()).unwrap();
    assert_eq!(run.report.assertion_failures.len(), 5);
}
#[test]
fn schema_rejects_unknown_fields_modes_and_invalid_faults() {
    let mut value = serde_json::to_value(
        serde_json::from_slice::<serde_json::Value>(
            &std::fs::read(root().join("blank-answer.json")).unwrap(),
        )
        .unwrap(),
    )
    .unwrap();
    value["accidental_option"] = true.into();
    assert!(serde_json::from_value::<Scenario>(value).is_err());
    let mut scenario = load("blank-answer");
    for mode in ["writer", "combined"] {
        scenario.mode = mode.into();
        assert!(scenario
            .validate()
            .unwrap_err()
            .to_string()
            .contains("Unsupported"));
    }
    scenario.mode = "reader".into();
    scenario.active_page = 99;
    assert!(scenario.validate().is_err());
    scenario.active_page = 0;
    scenario
        .faults
        .push(remarkable_reader_buddy::simulator::scenario::Fault {
            operation: Operation::Text,
            call: 1,
            effect: remarkable_reader_buddy::simulator::scenario::Effect::NoMove,
        });
    assert!(scenario.validate().is_err());
}
#[test]
fn cli_is_offline_and_saves_report_before_assertion_failure() {
    let temporary = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("target")
        .join(format!(
            "simulator-cli-test-{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
    std::fs::create_dir_all(&temporary).unwrap();
    let mut value: serde_json::Value =
        serde_json::from_slice(&std::fs::read(root().join("blank-answer.json")).unwrap()).unwrap();
    value["pages"][0]["image"] = root()
        .join("../../validation/images/rem13/final-input.png")
        .to_string_lossy()
        .to_string()
        .into();
    value["output"] = "result".into();
    value["expect"]["active_page"] = 0.into();
    let path = temporary.join("scenario.json");
    std::fs::write(&path, serde_json::to_vec(&value).unwrap()).unwrap();
    let output = std::process::Command::new(env!("CARGO_BIN_EXE_reader-buddy"))
        .args(["--simulate", path.to_str().unwrap()])
        .env_remove("OPENAI_API_KEY")
        .env_remove("OPENAI_BASE_URL")
        .current_dir(&temporary)
        .output()
        .unwrap();
    assert!(!output.status.success());
    let report: serde_json::Value =
        serde_json::from_slice(&std::fs::read(temporary.join("result/report.json")).unwrap())
            .unwrap();
    assert_eq!(report["model_mode"], "scripted-offline");
    assert_eq!(report["assertion_failures"].as_array().unwrap().len(), 1);
    assert!(temporary.join("result/page-1.png").exists());
    std::fs::remove_dir_all(&temporary).unwrap();
}

scenario_test!(
    highlight_with_illegible_question_is_rejected,
    "highlight-illegible"
);

#[test]
fn verified_navigation_omits_only_redundant_transition_waits() {
    for (name, saved_ms) in [("blank-answer", 1300), ("occupied-return", 2100)] {
        let legacy = run(name);
        let mut scenario = load(name);
        scenario.verified_navigation = true;
        let ready = execute(&scenario, &root()).unwrap();
        assert!(
            ready.report.assertion_failures.is_empty(),
            "{:?}",
            ready.report.assertion_failures
        );
        assert_eq!(legacy.report.virtual_ms - ready.report.virtual_ms, saved_ms);
        assert_eq!(legacy.report.model_calls, ready.report.model_calls);
        for (before, after) in legacy.report.pages.iter().zip(&ready.report.pages) {
            assert_eq!(before.text, after.text);
            assert_eq!(before.unchanged, after.unchanged);
            assert_eq!(after.x_count, 0);
        }
    }
}

#[test]
fn source_target_about_uses_the_real_reader_transaction_and_render_body() {
    let run = execute(&load("source-target-about"), &root()).unwrap();
    assert!(
        run.report.assertion_failures.is_empty(),
        "{:?}",
        run.report.assertion_failures
    );
    assert_eq!(run.report.model_calls, 2);
    let records = run.report.target_records.as_ref().unwrap();
    for kind in ["source-target", "target-use", "target-state"] {
        assert_eq!(
            records
                .iter()
                .filter(|e| e.payload["record_kind"] == kind)
                .count(),
            1,
            "{kind}"
        );
    }
    let used = records
        .iter()
        .find(|e| e.payload["record_kind"] == "target-use")
        .unwrap();
    let about = used.payload["record"]["about"].as_str().unwrap();
    assert_eq!(used.payload["record"]["action"], "introduce");
    let text = &run.report.pages[1].text;
    let body = &text[text.find(about).unwrap()..];
    assert_eq!(
        used.payload["record"]["inline_body_sha256"],
        remarkable_reader_buddy::storage::digest(body.as_bytes())
    );
    assert_eq!(body.matches("About: ").count(), 1);
    assert!(run.report.pages[0].unchanged);
}

#[test]
fn source_target_invalid_geometry_remains_explicitly_uncertain() {
    let run = execute(&load("source-target-uncertain"), &root()).unwrap();
    assert!(
        run.report.assertion_failures.is_empty(),
        "{:?}",
        run.report.assertion_failures
    );
    let records = run.report.target_records.as_ref().unwrap();
    let target = records
        .iter()
        .find(|e| e.payload["record_kind"] == "source-target")
        .unwrap();
    assert_eq!(
        target.payload["record"]["candidate"]["geometry"],
        serde_json::Value::Null
    );
    assert_eq!(
        target.payload["record"]["candidate"]["understanding"]["status"],
        "uncertain"
    );
    let calls = run
        .report
        .trace
        .iter()
        .filter(|e| e.action == "model_request")
        .map(|e| e.detail.as_str())
        .collect::<Vec<_>>();
    assert_eq!(
        calls,
        vec!["scripted texts=3 images=4", "scripted texts=1 images=4"]
    );
}
