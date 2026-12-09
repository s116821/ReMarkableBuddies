use super::{
    navigation_completion::NAVIGATION_SETTLE_LIMIT,
    request_input::{RequestInput, INPUT_POLL_INTERVAL},
    touch::{DiagnosticGestureEmitter, Touch},
    DeviceModel,
};
use crate::{
    storage::{files, Uuid},
    workflow::resident_output::StockNotebookObservation,
};
use anyhow::{ensure, Context, Result};
use remarkable_open_sdk::{
    native_adapter::ReaderFacts,
    navigation::{
        gesture::{plan_gesture, Orientation, TabletModel},
        LogicalDirection,
    },
    Uuid as SdkUuid,
};
use serde::Serialize;
use std::{fs, path::Path, time::Instant};

#[derive(Serialize)]
struct SavedSource<'a> {
    document: Uuid,
    source_page: Uuid,
    source_scene_sha256: &'a str,
}

pub(crate) fn matches_firmware() -> Result<bool> {
    if DeviceModel::detect() != DeviceModel::Remarkable2 {
        return Ok(false);
    }
    let release = fs::read_to_string("/etc/os-release")?;
    let mut versions = release
        .lines()
        .filter_map(|line| line.strip_prefix("IMG_VERSION="));
    Ok(versions
        .next()
        .is_some_and(|version| version.trim().trim_matches('"') == "3.29.2.1")
        && versions.next().is_none())
}

/// Live selection and order decide when to stop sending swipes. The caller
/// retains the normal source and target scene checks and binds the live result.
pub(crate) fn append(
    mut input: RequestInput,
    source: &ReaderFacts,
    data: &Path,
    source_scene_sha256: &str,
    end: Instant,
    observation: &mut dyn StockNotebookObservation,
    next: impl FnMut(&mut RequestInput, &mut dyn StockNotebookObservation) -> Result<()>,
) -> Result<(RequestInput, SdkUuid)> {
    ensure!(
        matches_firmware()?,
        "stock append requires RM2 firmware 3.29.2.1"
    );
    let page = source.page();
    ensure!(
        source.order() == [page.page],
        "stock append requires one source page"
    );
    let saved_source = SavedSource {
        document: Uuid::from_bytes(*page.document.as_bytes()),
        source_page: Uuid::from_bytes(*page.page.as_bytes()),
        source_scene_sha256,
    };
    observation.progress()?;
    input.require_quiet()?;
    let journal = data.join("stock-notebook-append");
    files::directory(&journal)?;
    let intent = journal.join(format!(
        "{}-{}.attempt.json",
        saved_source.document, saved_source.source_page
    ));
    files::create_identity(&intent, &saved_source)
        .context("persist the one stock append attempt")?;
    // An unobserved or partial effect retains this reservation and is never replayed.
    let selected = open_adjacent(&mut input, source, end, observation, next)
        .context("stock append unconfirmed; the retained attempt must not be retried")?;
    Ok((input, selected))
}

fn open_adjacent(
    input: &mut RequestInput,
    source: &ReaderFacts,
    end: Instant,
    observation: &mut dyn StockNotebookObservation,
    mut next: impl FnMut(&mut RequestInput, &mut dyn StockNotebookObservation) -> Result<()>,
) -> Result<SdkUuid> {
    observation.progress()?;
    input.require_quiet()?;
    ensure!(
        observation.observe(input, end)? == *source,
        "live source changed before stock append"
    );

    let mut successor = None;
    for _ in 0..2 {
        next(input, observation)?;
        observation.progress()?;
        input.require_quiet()?;
        let current = observation.observe(input, end)?;
        if let Some((page, selected)) = live_successor(source, &current)? {
            if selected {
                return Ok(page);
            }
            successor = Some(page);
            break;
        }
        // Only the exact original live page and order permit the second swipe.
    }

    let deadline = end.min(Instant::now() + NAVIGATION_SETTLE_LIMIT);
    loop {
        observation.progress()?;
        input.require_quiet()?;
        let current = observation.observe(input, deadline)?;
        match live_successor(source, &current)? {
            Some((page, selected)) => {
                ensure!(
                    successor.is_none_or(|expected| expected == page),
                    "live stock successor changed"
                );
                if selected {
                    return Ok(page);
                }
                successor = Some(page);
            }
            None => ensure!(successor.is_none(), "live stock successor disappeared"),
        }
        let remaining = deadline
            .checked_duration_since(Instant::now())
            .context("live stock page was not selected")?;
        // This is only the unresolved navigation path. Confirmed selection returns immediately.
        std::thread::sleep(remaining.min(INPUT_POLL_INTERVAL));
    }
}

fn live_successor(source: &ReaderFacts, current: &ReaderFacts) -> Result<Option<(SdkUuid, bool)>> {
    if current == source {
        return Ok(None);
    }
    let [original, added] = current.order() else {
        anyhow::bail!("live notebook order changed ambiguously");
    };
    let selected = current.page();
    ensure!(
        selected.document == source.page().document
            && *original == source.page().page
            && original != added
            && added.as_bytes() != &[0; 16]
            && [*original, *added].contains(&selected.page),
        "live source or adjacent page changed"
    );
    Ok(Some((*added, selected.page == *added)))
}

pub(crate) fn swipe_next(
    input: &mut RequestInput,
    end: Instant,
    progress: &mut dyn FnMut() -> Result<()>,
) -> Result<()> {
    struct Emit(Instant);
    impl DiagnosticGestureEmitter for Emit {
        fn emit(&mut self, device: &mut evdev::Device, events: &[evdev::InputEvent]) -> Result<()> {
            // Allow the terminating release if the request expired in flight.
            if !(events.len() == 3 && events[1].code() == 57 && events[1].value() == -1) {
                ensure!(Instant::now() < self.0, "Stock swipe expired");
            }
            device.send_events(events)?;
            Ok(())
        }
    }

    const TRACKING: i32 = 32760;
    let plan = plan_gesture(
        TabletModel::Remarkable2,
        Orientation::Portrait,
        LogicalDirection::Next,
    )
    .map_err(|error| anyhow::anyhow!("Stock swipe plan: {error:?}"))?;
    let mut touch = Touch::stock_scoped_gesture(TRACKING, Box::new(Emit(end)))?;
    let points: Vec<_> = std::iter::once(plan.start())
        .chain(plan.movements().iter().copied())
        .map(|point| touch.native_point(point))
        .collect();
    progress()?;
    input.with_owned_swipe(touch.input_identity()?, &points, TRACKING, || {
        let sent = (|| -> Result<()> {
            touch.touch_start(plan.start())?;
            std::thread::sleep(plan.hold_duration());
            for &point in plan.movements() {
                progress()?;
                touch.goto_xy(point)?;
                std::thread::sleep(plan.movement_interval());
            }
            Ok(())
        })();
        let released = touch.touch_stop();
        sent.and(released)
    })?;
    progress()
}

#[cfg(test)]
mod tests {
    use super::*;
    use remarkable_open_sdk::PageKey;
    use std::collections::VecDeque;

    struct Live(VecDeque<ReaderFacts>);
    impl StockNotebookObservation for Live {
        fn progress(&mut self) -> Result<()> {
            Ok(())
        }
        fn observe(&mut self, _: &mut RequestInput, _: Instant) -> Result<ReaderFacts> {
            self.0.pop_front().context("unexpected live sample")
        }
    }

    #[test]
    fn live_append_opens_without_saved_metadata_and_never_swipes_again_after_commit() {
        let id = |n| SdkUuid::parse(&Uuid::from_u128(n).to_string()).unwrap();
        let (document, source, target, other) = (id(1), id(2), id(3), id(4));
        let facts = |page, order| ReaderFacts::new(PageKey { document, page }, order).unwrap();
        let original = facts(source, vec![source]);
        let selected = facts(target, vec![source, target]);
        let added = facts(source, vec![source, target]);
        let conflict = facts(other, vec![source, other]);
        let cases = [
            (vec![selected.clone()], 1, Ok(target)),
            (vec![added.clone(), selected.clone()], 1, Ok(target)),
            (vec![original.clone(), selected], 2, Ok(target)),
            (vec![added.clone(), conflict], 1, Err(())),
            (vec![added, original.clone()], 1, Err(())),
            (vec![facts(other, vec![source, target, other])], 1, Err(())),
        ];
        for (after, swipes, expected) in cases {
            let mut input = RequestInput::scripted((0..=after.len()).map(|_| Ok(vec![])).collect());
            let mut live = Live(std::iter::once(original.clone()).chain(after).collect());
            let mut calls = 0;
            let result = open_adjacent(
                &mut input,
                &original,
                Instant::now() + NAVIGATION_SETTLE_LIMIT,
                &mut live,
                |_, _| {
                    calls += 1;
                    Ok(())
                },
            );
            assert_eq!(result.map_err(|_| ()), expected);
            assert_eq!(calls, swipes);
            assert!(live.0.is_empty());
        }
    }
}
