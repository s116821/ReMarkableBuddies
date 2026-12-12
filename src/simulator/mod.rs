//! Deterministic Reader scenarios through the production orchestrator.
mod combined;
#[cfg(all(test, target_os = "linux", feature = "installed-resident-output"))]
pub(crate) use combined::submit_modeled_note;
mod device;
mod exchange_history;
#[cfg(test)]
mod handwriting_tests;
#[cfg(test)]
mod marked_question;
mod raster;
#[cfg(test)]
mod reader_persistence_tests;
pub mod scenario;
#[cfg(test)]
mod smart_erase_tests;
#[cfg(test)]
mod subject_memory_tests;
pub mod writer;

use crate::{LLMEngine, OpenAI, Orchestrator, Workflow};
use anyhow::{ensure, Context, Result};
use base64::{engine::general_purpose::STANDARD, Engine};
use device::{Event, Shared, SimDevice, State};
use scenario::{ModelConfig, Operation, Reply, Scenario};
use serde::Serialize;
use std::{
    cell::RefCell,
    collections::{BTreeMap, VecDeque},
    path::Path,
    rc::Rc,
};
struct SimulatorLedger(std::path::PathBuf);
impl SimulatorLedger {
    fn new() -> Self {
        Self(std::env::temp_dir().join(format!(
            "rmb-simulator-ledger-{}",
            crate::storage::Uuid::new_v4()
        )))
    }
    fn open_targets(&self) -> Result<crate::conversation::Ledger> {
        let config = crate::config::Config {
            paths: crate::storage::StorePaths {
                data: self.0.join("data"),
                cache: self.0.join("cache"),
                credentials: self.0.join("secrets"),
            },
            ..Default::default()
        };
        Ok(crate::conversation::Ledger::new(std::sync::Arc::new(
            crate::storage::Store::open_source_target_startup(&config)?,
        )))
    }
    fn open(&self) -> Result<crate::conversation::Ledger> {
        Ok(crate::conversation::Ledger::new(std::sync::Arc::new(
            crate::storage::Store::open(crate::storage::StorePaths {
                data: self.0.join("data"),
                cache: self.0.join("cache"),
                credentials: self.0.join("secrets"),
            })?,
        )))
    }
}
impl Drop for SimulatorLedger {
    fn drop(&mut self) {
        // Only the exact UUID-named directory created by this fixture is owned.
        if self.0.parent() == Some(std::env::temp_dir().as_path())
            && self
                .0
                .file_name()
                .is_some_and(|n| n.to_string_lossy().starts_with("rmb-simulator-ledger-"))
        {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }
}

struct ScriptedModel {
    state: Shared,
    replies: VecDeque<Reply>,
    text_count: usize,
    images: Vec<String>,
}

struct LiveModel<M> {
    inner: M,
    state: Shared,
    max_calls: usize,
}
impl<M: LLMEngine> LLMEngine for LiveModel<M> {
    fn add_text_content(&mut self, text: &str) {
        self.inner.add_text_content(text);
    }
    fn add_image_content(&mut self, image: &str) {
        self.inner.add_image_content(image);
    }
    fn clear_content(&mut self) {
        self.inner.clear_content();
    }
    fn execute(&mut self) -> Result<String> {
        self.execute_with_progress(&mut || Ok(()))
    }
    fn execute_with_progress(
        &mut self,
        progress: &mut dyn FnMut() -> Result<()>,
    ) -> Result<String> {
        {
            let mut state = self.state.borrow_mut();
            if state.model_calls >= self.max_calls {
                state.event("model_limit", "live request allowance exhausted");
                anyhow::bail!("Live model request allowance exhausted");
            }
            state.model_calls += 1;
            state.event("model_request", "live provider");
        }
        let result = self.inner.execute_with_progress(progress);
        self.state.borrow_mut().event(
            "model_response",
            if result.is_ok() {
                "live reply"
            } else {
                "live error"
            },
        );
        result
    }
}
impl LLMEngine for ScriptedModel {
    fn add_text_content(&mut self, _text: &str) {
        self.text_count += 1;
    }
    fn add_image_content(&mut self, image: &str) {
        self.images.push(image.to_owned());
    }
    fn clear_content(&mut self) {
        self.text_count = 0;
        self.images.clear();
    }
    fn execute(&mut self) -> Result<String> {
        let mut state = self.state.borrow_mut();
        state.model_calls += 1;
        state.event(
            "model_request",
            format!(
                "scripted texts={} images={}",
                self.text_count,
                self.images.len()
            ),
        );
        for encoded in &self.images {
            let bytes = STANDARD
                .decode(encoded)
                .context("Invalid model image base64")?;
            image::load_from_memory(&bytes).context("Invalid model image PNG")?;
        }
        let reply = self
            .replies
            .pop_front()
            .context("Scripted model replies exhausted")?;
        if let Some(error) = reply.error {
            state.event("model_response", "scripted error");
            anyhow::bail!("Scripted model error: {error}");
        }
        state.event("model_response", "scripted reply");
        Ok(reply.text.unwrap()) // Validated before device initialization.
    }
}

#[derive(Serialize)]
pub struct PageResult {
    pub index: usize,
    pub text: String,
    pub x_count: usize,
    pub failure_codes: Vec<String>,
    pub indicator_visible: bool,
    pub unchanged: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub saved_modified_at_ms: Option<u64>,
    pub png: String,
}
#[derive(Serialize)]
pub struct Report {
    pub history: crate::workflow::history::State,
    pub name: String,
    pub model_mode: &'static str,
    pub active_page: usize,
    pub virtual_ms: u64,
    pub model_calls: usize,
    pub operations: BTreeMap<Operation, usize>,
    pub pages: Vec<PageResult>,
    pub errors: Vec<String>,
    pub assertion_failures: Vec<String>,
    pub trace: Vec<Event>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub target_records: Option<Vec<crate::storage::Envelope>>,
}
pub struct Run {
    pub report: Report,
    pub images: Vec<image::RgbaImage>,
}

pub fn execute(scenario: &Scenario, root: &Path) -> Result<Run> {
    scenario.validate()?;
    // Read live configuration before initializing even the simulated device.
    let live = match &scenario.llm {
        ModelConfig::Scripted => None,
        ModelConfig::Live {
            model,
            timeout_seconds,
            ..
        } => Some(
            OpenAI::from_env(model.clone())?
                .with_timeout(std::time::Duration::from_secs(*timeout_seconds)),
        ),
    };
    let state = Rc::new(RefCell::new(State::new(scenario, root)?));
    if let (ModelConfig::Live { max_calls, .. }, Some(inner)) = (&scenario.llm, live) {
        let model = LiveModel {
            inner,
            state: state.clone(),
            max_calls: *max_calls,
        };
        return execute_with_model(scenario, state, model, "live-provider");
    }
    let model = ScriptedModel {
        state: state.clone(),
        replies: scenario.replies.clone().into(),
        text_count: 0,
        images: Vec::new(),
    };
    execute_with_model(scenario, state, model, "scripted-offline")
}

fn execute_with_model<M: LLMEngine>(
    scenario: &Scenario,
    state: Shared,
    model: M,
    model_mode: &'static str,
) -> Result<Run> {
    let workflow = Workflow::with_device(Box::new(SimDevice(state.clone())), false);
    let ledger_fixture = SimulatorLedger::new();
    let ledger = if scenario.source_targets {
        ledger_fixture.open_targets()?
    } else {
        ledger_fixture.open()?
    };
    let evidence_store = ledger.store().clone();
    let mut orchestrator = Orchestrator::new(workflow, model, ledger);
    orchestrator.set_personalization(scenario.personalization.snapshot()?);
    let mut errors = Vec::new();
    for (index, iteration) in scenario.iterations.iter().enumerate() {
        if let Some(page) = iteration.page {
            let mut state = state.borrow_mut();
            state.active = page;
            state.visit += 1;
            state.event("scenario_page_selected", page.to_string());
        }
        state.borrow_mut().event("iteration", index.to_string());
        orchestrator.set_trigger_enabled(iteration.wait_for_trigger);
        if let Err(error) = orchestrator.run_iteration() {
            errors.push(format!("{error:#}"));
        }
        history_actions(&iteration.actions, &state, &mut orchestrator, &mut errors)?;
    }
    let target_records = if scenario.source_targets {
        Some(evidence_store.snapshot_heads_matching(
            &[
                crate::storage::Namespace::Conversation,
                crate::storage::Namespace::Source,
            ],
            crate::storage::MAX_ITEMS,
            |e| e.domain_schema_version == crate::conversation::target::SCHEMA,
        )?)
    } else {
        None
    };
    let history = orchestrator.history_state();
    let state = state.borrow();
    let images: Vec<_> = state.pages.iter().map(device::Page::image).collect();
    let pages: Vec<_> = state
        .pages
        .iter()
        .enumerate()
        .map(|(index, page)| PageResult {
            index,
            text: page.text.clone(),
            x_count: page.x_count(),
            failure_codes: page.failure_codes(),
            indicator_visible: page.indicator_visible,
            unchanged: images[index] == state.initial[index],
            saved_modified_at_ms: state
                .saved_pages
                .as_ref()
                .and_then(|pages| pages[index].modified_at_ms),
            png: format!("page-{index}.png"),
        })
        .collect();
    let mut failures = Vec::new();
    if let Some(expected) = &scenario.expect.history {
        let actual = serde_json::to_value(history)?.as_str().unwrap().to_owned();
        if expected != &actual {
            failures.push(format!("history expected {expected}, got {actual}"));
        }
    }
    if errors.is_empty() && pages.iter().any(|page| page.indicator_visible) {
        failures.push("Successful iteration left a temporary circle".into());
    }
    if let Some(expected) = scenario.expect.active_page {
        if expected != state.active {
            failures.push(format!(
                "active_page expected {expected}, got {}",
                state.active
            ));
        }
    }
    if let Some(expected) = scenario.expect.model_calls {
        if expected != state.model_calls {
            failures.push(format!(
                "model_calls expected {expected}, got {}",
                state.model_calls
            ));
        }
    }
    for (&page, expected) in &scenario.expect.text {
        if pages[page].text != *expected {
            failures.push(format!("page {page} text differs from expected"));
        }
    }
    for (&page, expected) in &scenario.expect.text_contains {
        for substring in expected {
            if !pages[page].text.contains(substring) {
                failures.push(format!("page {page} missing expected text substring"));
            }
        }
    }
    for (&page, &expected) in &scenario.expect.x_count {
        if pages[page].x_count != expected {
            failures.push(format!(
                "page {page} x_count expected {expected}, got {}",
                pages[page].x_count
            ));
        }
    }
    for (&page, expected) in &scenario.expect.failure_codes {
        if &pages[page].failure_codes != expected {
            failures.push(format!(
                "page {page} failure codes expected {expected:?}, got {:?}",
                pages[page].failure_codes
            ));
        }
    }
    for &page in &scenario.expect.unchanged_pages {
        if !pages[page].unchanged {
            failures.push(format!("page {page} was modified"));
        }
    }
    for (&operation, &expected) in &scenario.expect.operations {
        let count = state.counts.get(&operation).copied().unwrap_or(0);
        if count != expected {
            failures.push(format!("{operation:?} expected {expected}, got {count}"));
        }
    }
    if errors.len() != scenario.expect.errors.len()
        || !errors
            .iter()
            .zip(&scenario.expect.errors)
            .all(|(actual, expected)| actual.contains(expected))
    {
        failures.push(format!(
            "errors expected {:?}, got {errors:?}",
            scenario.expect.errors
        ));
    }
    if matches!(scenario.llm, ModelConfig::Scripted) && state.model_calls != scenario.replies.len()
    {
        failures.push(format!(
            "{} scripted replies but {} calls",
            scenario.replies.len(),
            state.model_calls
        ));
    }
    if state.used_faults != scenario.faults.len() {
        failures.push("Not every declared fault was reached".into());
    }
    Ok(Run {
        report: Report {
            target_records,
            history,
            name: scenario.name.clone(),
            model_mode,
            active_page: state.active,
            virtual_ms: state.clock,
            model_calls: state.model_calls,
            operations: state.counts.clone(),
            pages,
            errors,
            assertion_failures: failures,
            trace: state.events.clone(),
        },
        images,
    })
}

fn history_actions<M: LLMEngine>(
    actions: &[scenario::HistoryAction],
    state: &Shared,
    orchestrator: &mut Orchestrator<M>,
    errors: &mut Vec<String>,
) -> Result<()> {
    use crate::{
        device::interaction::{ContactReducer, Interaction},
        workflow::history::Action,
    };
    use scenario::HistoryAction;
    use std::time::Duration;
    let deliver =
        |events: Vec<Interaction>, orchestrator: &mut Orchestrator<M>, errors: &mut Vec<String>| {
            if events.contains(&Interaction::Invalidated) {
                orchestrator.invalidate_history();
            }
            for event in events {
                state
                    .borrow_mut()
                    .event("history_interaction", format!("{event:?}"));
                let action = match event {
                    Interaction::Undo => Some(Action::Undo),
                    Interaction::Redo => Some(Action::Redo),
                    _ => {
                        orchestrator.invalidate_history();
                        None
                    }
                };
                if let Some(action) = action {
                    match orchestrator.history_action(action) {
                        Ok(changed) => state
                            .borrow_mut()
                            .event("history_result", format!("changed={changed}")),
                        Err(error) => errors.push(format!("{error:#}")),
                    }
                }
            }
        };
    let mut closed_pages = None;
    for action in actions {
        match action {
            HistoryAction::Hold { frames } => {
                let mut reducer = ContactReducer::new(state.borrow().corner.clone());
                let start = state.borrow().clock;
                let mut previous = Vec::new();
                let mut timer = 0;
                for frame in frames {
                    while timer < frame.at_ms {
                        state.borrow_mut().clock = start + timer;
                        deliver(
                            reducer.frame(&previous, Duration::from_millis(timer)),
                            orchestrator,
                            errors,
                        );
                        timer += 10;
                    }
                    state.borrow_mut().clock = start + frame.at_ms;
                    deliver(
                        reducer.frame(&frame.contacts, Duration::from_millis(frame.at_ms)),
                        orchestrator,
                        errors,
                    );
                    previous = frame.contacts.clone();
                    timer = frame.at_ms + 10;
                }
                if !previous.is_empty() {
                    deliver(vec![reducer.cancel()], orchestrator, errors);
                }
            }
            HistoryAction::Page { page } => {
                orchestrator.invalidate_history();
                let mut state = state.borrow_mut();
                state.active = *page;
                state.visit += 1;
                state.event(
                    "history_departure",
                    "visit advanced; returning cannot revive ownership",
                );
            }
            HistoryAction::Edit { text } => {
                orchestrator.invalidate_history();
                let mut state = state.borrow_mut();
                let page = state.active;
                state.pages[page].text.push_str(text);
                state.event("history_external_edit", "manual text retained");
            }
            HistoryAction::Close => {
                orchestrator.invalidate_history();
                let mut state = state.borrow_mut();
                state.save_visible_pages();
                closed_pages = Some(std::mem::take(&mut state.pages));
                state.last = Default::default();
                state.persisted = None;
                state.deletion = None;
                state.visit += 1;
                state.event("document_saved_and_closed", "visible page content saved");
            }
            HistoryAction::Reopen { page } => {
                let mut state = state.borrow_mut();
                state.pages = closed_pages.take().context("Document was not closed")?;
                state.active = *page;
                state.pages[*page].trigger_overlay = scenario::TriggerOverlay::Closed;
                state.event("document_reopened", "saved pages in a fresh viewport");
            }
            HistoryAction::InputLost => {
                orchestrator.invalidate_history();
                state
                    .borrow_mut()
                    .event("history_input_lost", "observation discontinuity");
            }
            HistoryAction::Restart => {
                orchestrator.invalidate_history();
                let mut state = state.borrow_mut();
                state.session += 1;
                state.event("history_restart", "native session changed");
            }
        }
        state.borrow_mut().event(
            "history_state",
            format!("{:?}", orchestrator.history_state()),
        );
    }
    Ok(())
}

pub fn run_file(path: &Path) -> Result<Report> {
    let scenario: Scenario = serde_json::from_slice(
        &std::fs::read(path).with_context(|| format!("Read scenario {}", path.display()))?,
    )?;
    save_reader(&scenario, path.parent().unwrap_or_else(|| Path::new(".")))
}
fn save_reader(scenario: &Scenario, root: &Path) -> Result<Report> {
    let output = root.join(&scenario.output);
    protect_source_images(scenario, root, &output)?;
    let run = execute(scenario, root)?;
    std::fs::create_dir_all(&output)?;
    for (index, image) in run.images.iter().enumerate() {
        image.save(output.join(format!("page-{index}.png")))?;
    }
    std::fs::write(
        output.join("report.json"),
        serde_json::to_vec_pretty(&run.report)?,
    )?;
    println!("Simulator report: {}", output.join("report.json").display());
    ensure!(
        run.report.assertion_failures.is_empty(),
        "Simulator assertions failed: {}",
        run.report.assertion_failures.join("; ")
    );
    Ok(run.report)
}

fn protect_source_images(scenario: &Scenario, root: &Path, output: &Path) -> Result<()> {
    let mut destinations = std::collections::HashSet::new();
    let page_names = (0..scenario.pages.len()).map(|index| format!("page-{index}.png"));
    for name in page_names.chain(std::iter::once(String::from("report.json"))) {
        match same_file::Handle::from_path(output.join(name)) {
            Ok(file) => {
                destinations.insert(file);
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => return Err(error.into()),
        }
    }
    if !destinations.is_empty() {
        for image in scenario.pages.iter().filter_map(|page| page.image.as_ref()) {
            let input = root.join(image);
            ensure!(
                !destinations.contains(&same_file::Handle::from_path(&input)?),
                "Simulator output would overwrite source image {}",
                input.display()
            );
        }
    }
    Ok(())
}

enum ParsedScenario {
    Reader(Box<Scenario>),
    Writer(Box<writer::Scenario>),
    Combined(Box<combined::Scenario>),
    CombinedQualification(combined::qualification::Scenario),
    ExchangeHistory(exchange_history::Scenario),
}
/// Probe the mode, then parse original bytes directly without untagged buffering.
/// Reader retains its original admissibility; only the new Writer schema is capped.
fn parse_scenario(bytes: &[u8]) -> Result<ParsedScenario> {
    #[derive(serde::Deserialize)]
    struct ModeProbe {
        mode: Option<String>,
    }
    let mode: ModeProbe = serde_json::from_slice(bytes)?;
    match mode.mode.as_deref().unwrap_or("reader") {
        "reader" => {
            let scenario: Scenario = serde_json::from_slice(bytes)?;
            scenario.validate()?;
            Ok(ParsedScenario::Reader(Box::new(scenario)))
        }
        "writer" => {
            ensure!(bytes.len() <= 1024 * 1024, "Writer scenario exceeds 1 MiB");
            let scenario: writer::Scenario = serde_json::from_slice(bytes)?;
            scenario.validate()?;
            Ok(ParsedScenario::Writer(Box::new(scenario)))
        }
        "combined" => {
            ensure!(bytes.len() <= 256 * 1024, "combined scenario exceeds bound");
            let scenario = serde_json::from_slice(bytes)?;
            Ok(ParsedScenario::Combined(Box::new(scenario)))
        }
        "combined-qualification" => {
            ensure!(
                bytes.len() <= 16 * 1024,
                "qualification scenario exceeds bound"
            );
            let scenario = serde_json::from_slice(bytes)?;
            combined::qualification::validate(&scenario)?;
            Ok(ParsedScenario::CombinedQualification(scenario))
        }
        "exchange-history" => {
            ensure!(
                bytes.len() <= 16 * 1024,
                "exchange history scenario exceeds bound"
            );
            Ok(ParsedScenario::ExchangeHistory(serde_json::from_slice(
                bytes,
            )?))
        }
        _ => anyhow::bail!(
            "unsupported simulator mode; combined/native Writer routing is unsupported"
        ),
    }
}
pub fn run_any_file(path: &Path) -> Result<()> {
    let bytes = std::fs::read(path)?;
    let root = path.parent().unwrap_or_else(|| Path::new("."));
    match parse_scenario(&bytes)? {
        ParsedScenario::Reader(scenario) => {
            save_reader(&scenario, root)?;
            Ok(())
        }
        ParsedScenario::Writer(scenario) => writer::save(&scenario, root),
        ParsedScenario::Combined(scenario) => {
            println!("{}", combined::run(*scenario)?);
            Ok(())
        }
        ParsedScenario::CombinedQualification(scenario) => {
            combined::qualification::save(scenario, root)
        }
        ParsedScenario::ExchangeHistory(scenario) => {
            println!("{}", exchange_history::run(scenario)?);
            Ok(())
        }
    }
}

#[cfg(test)]
mod request_retirement_tests {
    use super::*;
    fn blank_successor() -> (Shared, Workflow) {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("docs/simulator/scenarios");
        let scenario: Scenario =
            serde_json::from_slice(&std::fs::read(root.join("blank-answer.json")).unwrap())
                .unwrap();
        let state = Rc::new(RefCell::new(State::new(&scenario, &root).unwrap()));
        state.borrow_mut().active = 1;
        let workflow = Workflow::with_device(Box::new(SimDevice(state.clone())), false);
        (state, workflow)
    }
    #[test]
    fn idle_loop_preserves_history_until_reader_and_prioritizes_input_loss() {
        use crate::{device::interaction::Interaction as I, workflow::history::State as H};
        for (events, mutations) in [
            (vec![vec![I::Undo], vec![I::Redo], vec![I::Reader]], 2),
            (vec![vec![I::Undo, I::Invalidated], vec![I::Reader]], 0),
            // Observer initialization fallback must retain the Reader event
            // while invalidating its former history in the very same batch.
            (vec![vec![I::Invalidated, I::Reader]], 0),
        ] {
            let (state, mut workflow) = blank_successor();
            workflow.render_text("Header\n").unwrap();
            workflow.render_qa("Q: new?\nA: yes.\n---\n").unwrap();
            assert_eq!(workflow.history_state(), H::Applied);
            state.borrow_mut().idle_events = events.into();
            workflow.wait_for_reader().unwrap();
            assert_eq!(workflow.history_state(), H::Empty);
            let state = state.borrow();
            assert!(state.idle_events.is_empty());
            assert_eq!(
                state
                    .counts
                    .get(&Operation::HistoryMutation)
                    .copied()
                    .unwrap_or(0),
                mutations
            );
            assert_eq!(state.model_calls, 0);
            assert_eq!(state.pages[1].text, "Header\nQ: new?\nA: yes.\n---\n");
        }
    }

    struct ChangingModel {
        state: Shared,
        change: usize,
    }
    impl LLMEngine for ChangingModel {
        fn add_text_content(&mut self, _: &str) {}
        fn add_image_content(&mut self, _: &str) {}
        fn clear_content(&mut self) {}
        fn execute(&mut self) -> Result<String> {
            let mut state = self.state.borrow_mut();
            state.model_calls += 1;
            match self.change {
                0 => state.active = 0,
                1 => state.visit += 1,
                2 => state.session += 1,
                3 => {
                    let call = state
                        .counts
                        .get(&Operation::RequestGuard)
                        .copied()
                        .unwrap_or(0)
                        + 1;
                    state.faults.push(scenario::Fault {
                        operation: Operation::RequestGuard,
                        call,
                        effect: scenario::Effect::Error,
                    });
                }
                _ => {}
            }
            Ok("QUESTION: Why?\nQUESTION_BOX: 20,20,30,30\nSELECTION_CENTER: 300,400\n---\nANSWER: Because.".into())
        }
    }
    #[test]
    fn lost_destination_after_response_never_rebaselines_or_starts_verification() {
        for change in 0..4 {
            let (state, workflow) = blank_successor();
            state.borrow_mut().active = 0;
            let model = ChangingModel {
                state: state.clone(),
                change,
            };
            let ledger_fixture = SimulatorLedger::new();
            let mut orchestrator =
                Orchestrator::new(workflow, model, ledger_fixture.open().unwrap());
            orchestrator.set_trigger_enabled(false);
            assert!(orchestrator.run_iteration().is_err());
            assert!(orchestrator.run_iteration().is_err());
            let state = state.borrow();
            assert_eq!(state.model_calls, 1);
            assert_eq!(state.counts.get(&Operation::Next), Some(&1));
            assert!(state
                .pages
                .iter()
                .all(|p| p.lines.is_empty() && p.text.is_empty() && !p.indicator_visible));
            assert!(!state.events.iter().any(|e| matches!(
                e.action.as_str(),
                "previous" | "text" | "body" | "statusstylebegin" | "statusstroke" | "statusclear"
            )));
        }
    }
    #[test]
    fn legacy_indicator_faults_are_rejected_for_product_scenarios() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("docs/simulator/scenarios");
        let mut scenario: Scenario =
            serde_json::from_slice(&std::fs::read(root.join("blank-answer.json")).unwrap())
                .unwrap();
        scenario.faults.push(scenario::Fault {
            operation: Operation::StatusStyleBegin,
            call: 1,
            effect: scenario::Effect::Error,
        });
        assert!(scenario
            .validate()
            .unwrap_err()
            .to_string()
            .contains("retired"));
    }
    #[test]
    fn capture_and_keyboard_boundaries_preserve_original_pin_and_latch_loss() {
        use crate::device::backend::DeviceBackend;
        use scenario::{Effect, Fault};
        for operation in [
            Operation::Capture,
            Operation::Body,
            Operation::Text,
            Operation::Previous,
        ] {
            for effect in [Effect::OwnerChange, Effect::ExternalInput] {
                let (state, _) = blank_successor();
                let mut device = SimDevice(state.clone());
                if operation != Operation::Capture {
                    device.capture().unwrap();
                }
                state.borrow_mut().faults.push(Fault {
                    operation,
                    call: 1,
                    effect,
                });
                let result = match operation {
                    Operation::Capture => device.capture().map(|_| ()),
                    Operation::Body => device.body_mode(),
                    Operation::Text => device.render_text("partial output"),
                    Operation::Previous => device
                        .navigate(
                            crate::workflow::xochitl_integration::NavigationDirection::Previous,
                        )
                        .map(|_| ()),
                    _ => unreachable!(),
                };
                assert!(result.is_err(), "{operation:?}/{effect:?}");
                let before = state.borrow().counts.clone();
                assert!(device.capture().is_err());
                assert!(device.body_mode().is_err());
                assert!(device.render_text("must not append").is_err());
                assert_eq!(state.borrow().counts, before);
            }
        }
        for effect in [Effect::Stale, Effect::Corrupt] {
            let (state, _) = blank_successor();
            let mut device = SimDevice(state.clone());
            device.capture().unwrap();
            let original = state.borrow().request_pin;
            state.borrow_mut().faults.push(Fault {
                operation: Operation::Capture,
                call: 2,
                effect,
            });
            device.capture().unwrap();
            assert_eq!(state.borrow().request_pin, original);
            state.borrow_mut().visit += 1;
            assert!(device.capture().is_err());
        }
    }

    #[test]
    fn only_the_owned_keyboard_preserves_request_authority() {
        use crate::device::backend::DeviceBackend;
        use scenario::{Effect, Fault};

        let (state, _) = blank_successor();
        let mut device = SimDevice(state.clone());
        device.capture().unwrap();
        let pin = state.borrow().request_pin;
        device.body_mode().unwrap();
        device.render_text("owned").unwrap();
        assert_eq!(state.borrow().request_pin, pin);

        state.borrow_mut().faults.push(Fault {
            operation: Operation::Text,
            call: 2,
            effect: Effect::KeyboardIdentityChanged,
        });
        assert!(device.render_text(" possible partial output").is_err());
        assert!(device.render_text(" must not append").is_err());
        let state = state.borrow();
        assert_eq!(
            state.pages[state.active].text,
            "owned possible partial output"
        );
        assert_eq!(state.counts[&Operation::Text], 2);
        let events: Vec<_> = state
            .events
            .iter()
            .filter(|event| event.action == "keyboard_input")
            .map(|event| event.detail.as_str())
            .collect();
        assert_eq!(events, ["owned", "owned", "unmatched"]);
    }
}

#[cfg(test)]
mod dispatch_admission_tests {
    use super::*;
    #[test]
    fn valid_large_reader_history_preserves_admissibility_without_execution() {
        let mut value: serde_json::Value = serde_json::from_str(include_str!(
            "../../docs/simulator/scenarios/blank-answer.json"
        ))
        .unwrap();
        value["iterations"][0]["actions"] = serde_json::json!((0..100)
            .map(|_| serde_json::json!({"action":"edit","text":"x".repeat(16000)}))
            .collect::<Vec<_>>());
        let bytes = serde_json::to_vec(&value).unwrap();
        assert!(bytes.len() > 1600000);
        let ParsedScenario::Reader(scenario) = parse_scenario(&bytes).unwrap() else {
            panic!("Reader expected")
        };
        assert_eq!(scenario.iterations[0].actions.len(), 100);
        // Admission only: no Store, engine, device or execute call exists here.
    }
    #[test]
    fn writer_size_cap_and_duplicate_mode_are_scoped_before_execution() {
        let mut bytes =
            include_bytes!("../../docs/simulator/scenarios/writer-create-replay.json").to_vec();
        bytes.extend(vec![b' '; 1024 * 1024]);
        assert!(parse_scenario(&bytes)
            .err()
            .unwrap()
            .to_string()
            .contains("Writer scenario exceeds"));
        let duplicate = br#"{"mode":"reader","mode":"writer"}"#;
        assert!(parse_scenario(duplicate).is_err());
    }
}

#[cfg(test)]
mod provider_cancellation_tests;
