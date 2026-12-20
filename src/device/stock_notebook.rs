use super::{
    navigation_completion::NAVIGATION_SETTLE_LIMIT,
    request_input::{RequestInput, INPUT_POLL_INTERVAL},
    touch::{DiagnosticGestureEmitter, Touch},
    DeviceModel,
};
use crate::{
    storage::{files, Uuid},
    workflow::resident_output::{StockAppendSource, StockNotebookObservation},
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
use serde::{Deserialize, Serialize};
use std::{
    cell::Cell,
    fs,
    io::ErrorKind,
    path::{Path, PathBuf},
    rc::Rc,
    time::Instant,
};

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct SavedSource {
    document: Uuid,
    source_page: Uuid,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    source_scene_sha256: Option<String>,
    #[serde(default)]
    operation: Option<Uuid>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ClaimState {
    Unattempted,
    Reserving,
    Dispatched,
}

pub(crate) struct AppendClaim {
    path: PathBuf,
    source: SavedSource,
    state: Cell<ClaimState>,
}

impl AppendClaim {
    fn path(data: &Path, source: &ReaderFacts, after_deleted: Option<Uuid>) -> PathBuf {
        let page = source.page();
        let document = Uuid::from_bytes(*page.document.as_bytes());
        let source_page = Uuid::from_bytes(*page.page.as_bytes());
        let key = match after_deleted {
            Some(prior) => format!("{document}-{source_page}-{prior}"),
            None => format!("{document}-{source_page}"),
        };
        data.join("stock-notebook-append")
            .join(format!("{key}.attempt.json"))
    }

    fn new(
        data: &Path,
        source: &ReaderFacts,
        source_scene_sha256: Option<&str>,
        after_deleted: Option<Uuid>,
        operation: Option<Uuid>,
    ) -> Self {
        let page = source.page();
        Self {
            path: Self::path(data, source, after_deleted),
            source: SavedSource {
                document: Uuid::from_bytes(*page.document.as_bytes()),
                source_page: Uuid::from_bytes(*page.page.as_bytes()),
                source_scene_sha256: source_scene_sha256.map(str::to_owned),
                operation: Some(operation.unwrap_or_else(Uuid::new_v4)),
            },
            state: Cell::new(ClaimState::Unattempted),
        }
    }

    fn read(path: &Path, document: Uuid, source: Uuid) -> Result<SavedSource> {
        let saved: SavedSource =
            files::json(path, 4096).context("read existing stock append claim")?;
        ensure!(
            saved.document == document
                && saved.source_page == source
                && saved.operation.is_none_or(|operation| !operation.is_nil())
                && saved
                    .source_scene_sha256
                    .as_deref()
                    .is_none_or(crate::storage::valid_digest),
            "invalid existing stock append claim"
        );
        Ok(saved)
    }

    fn before_first_dispatch(&self, verify_deadline: impl FnOnce() -> Result<()>) -> Result<()> {
        match self.state.get() {
            ClaimState::Dispatched => return Ok(()),
            ClaimState::Reserving => anyhow::bail!("stock append claim outcome unresolved"),
            ClaimState::Unattempted => self.state.set(ClaimState::Reserving),
        }

        let journal = self.path.parent().context("stock append journal missing")?;
        files::directory(journal)?;
        match files::create_identity(&self.path, &self.source) {
            Ok(()) => {}
            Err(error)
                if error
                    .downcast_ref::<std::io::Error>()
                    .is_some_and(|error| error.kind() == ErrorKind::AlreadyExists) =>
            {
                Self::read(&self.path, self.source.document, self.source.source_page)?;
                return Err(error
                    .context("stock append was already attempted")
                    .context(StockSwipeBeforeDispatch));
            }
            Err(error) => return Err(error.context("persist the one stock append attempt")),
        }
        if let Err(expired) = verify_deadline() {
            // This request just created the claim under the owning Store and
            // has not invoked a writer. A prior claim never reaches this path.
            fs::remove_file(&self.path).context("remove unstarted stock append claim")?;
            files::sync_dir(journal).context("retire unstarted stock append claim")?;
            self.state.set(ClaimState::Unattempted);
            return Err(expired.context(StockSwipeBeforeDispatch));
        }
        self.state.set(ClaimState::Dispatched);
        Ok(())
    }
}

pub(crate) fn retained_operation(
    data: &Path,
    source: &ReaderFacts,
    after_deleted: Option<Uuid>,
) -> Result<Option<Option<Uuid>>> {
    let path = AppendClaim::path(data, source, after_deleted);
    if !path.try_exists()? {
        return Ok(None);
    }
    let page = source.page();
    let saved = AppendClaim::read(
        &path,
        Uuid::from_bytes(*page.document.as_bytes()),
        Uuid::from_bytes(*page.page.as_bytes()),
    )?;
    Ok(Some(saved.operation))
}

#[cfg(test)]
pub(crate) fn fixture_dispatch_claim(data: &Path, source: StockAppendSource<'_>) -> Result<Uuid> {
    let claim = AppendClaim::new(
        data,
        source.facts,
        Some(&crate::storage::digest(b"ink")),
        source.after_deleted,
        source.operation,
    );
    claim.before_first_dispatch(|| Ok(()))?;
    claim.source.operation.context("fixture operation missing")
}

#[cfg(test)]
pub(crate) fn fixture_age_claim(data: &Path, source: &ReaderFacts) -> Result<()> {
    let path = AppendClaim::path(data, source, None);
    let mut value: serde_json::Value = files::json(&path, 4096)?;
    value.as_object_mut().unwrap().remove("operation");
    fs::write(path, serde_json::to_vec(&value)?)?;
    Ok(())
}

#[derive(Debug)]
pub(crate) struct StockSwipeBeforeDispatch;

impl std::fmt::Display for StockSwipeBeforeDispatch {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("stock swipe refused before dispatch")
    }
}

impl std::error::Error for StockSwipeBeforeDispatch {}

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
    input: RequestInput,
    source: StockAppendSource<'_>,
    data: &Path,
    source_scene_sha256: Option<&str>,
    end: Instant,
    observation: &mut dyn StockNotebookObservation,
    next: impl FnMut(
        &mut RequestInput,
        &mut dyn StockNotebookObservation,
        Rc<AppendClaim>,
    ) -> Result<()>,
) -> Result<(RequestInput, SdkUuid, Uuid)> {
    ensure!(
        matches_firmware()?,
        "stock append requires RM2 firmware 3.29.2.1"
    );
    let StockAppendSource {
        facts: source,
        after_deleted,
        operation,
    } = source;
    let page = source.page();
    ensure!(
        source.order().last() == Some(&page.page),
        "stock append requires the final source page"
    );
    let claim = Rc::new(AppendClaim::new(
        data,
        source,
        source_scene_sha256,
        after_deleted,
        operation,
    ));
    let operation = claim
        .source
        .operation
        .context("new stock append operation missing")?;
    let (input, target) = open_with_claim(input, source, end, observation, claim, next)?;
    Ok((input, target, operation))
}

fn open_with_claim(
    mut input: RequestInput,
    source: &ReaderFacts,
    end: Instant,
    observation: &mut dyn StockNotebookObservation,
    claim: Rc<AppendClaim>,
    mut next: impl FnMut(
        &mut RequestInput,
        &mut dyn StockNotebookObservation,
        Rc<AppendClaim>,
    ) -> Result<()>,
) -> Result<(RequestInput, SdkUuid)> {
    let selected = open_adjacent(
        &mut input,
        source,
        end,
        observation,
        |input, observation| next(input, observation, Rc::clone(&claim)),
    )
    .map_err(|error| match claim.state.get() {
        ClaimState::Dispatched => {
            error.context("stock append unconfirmed; the retained attempt must not be retried")
        }
        _ => error,
    })?;
    Ok((input, selected))
}

fn open_adjacent(
    input: &mut RequestInput,
    source: &ReaderFacts,
    end: Instant,
    observation: &mut dyn StockNotebookObservation,
    mut next: impl FnMut(&mut RequestInput, &mut dyn StockNotebookObservation) -> Result<()>,
) -> Result<SdkUuid> {
    (|| -> Result<()> {
        observation.progress()?;
        input.require_quiet()?;
        ensure!(
            observation.observe(input, end)? == *source,
            "live source changed before stock append"
        );
        Ok(())
    })()
    .map_err(|error| {
        if input.integrity_lost() {
            error
        } else {
            error.context(StockSwipeBeforeDispatch)
        }
    })?;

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

    wait_for_selection(end, |deadline| {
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
                    return Ok(Some(page));
                }
                successor = Some(page);
            }
            None => ensure!(successor.is_none(), "live stock successor disappeared"),
        }
        Ok(None)
    })
}

pub(crate) fn wait_for_adjacent_selection(
    source: &ReaderFacts,
    target: &ReaderFacts,
    end: Instant,
    mut observe: impl FnMut(Instant) -> Result<ReaderFacts>,
) -> Result<ReaderFacts> {
    wait_for_selection(end, |deadline| {
        let current = observe(deadline)?;
        if &current == target {
            return Ok(Some(current));
        }
        ensure!(&current == source, "resident output source/order changed");
        Ok(None)
    })
}

fn wait_for_selection<T>(
    end: Instant,
    mut observe: impl FnMut(Instant) -> Result<Option<T>>,
) -> Result<T> {
    let deadline = end.min(Instant::now() + NAVIGATION_SETTLE_LIMIT);
    loop {
        if let Some(selected) = observe(deadline)? {
            return Ok(selected);
        }
        let remaining = deadline
            .checked_duration_since(Instant::now())
            .context("live stock page was not selected")?;
        // This is only the unresolved navigation path. Confirmed selection returns immediately.
        std::thread::sleep(remaining.min(INPUT_POLL_INTERVAL));
    }
}

pub(crate) fn live_successor(
    source: &ReaderFacts,
    current: &ReaderFacts,
) -> Result<Option<(SdkUuid, bool)>> {
    if current == source {
        return Ok(None);
    }
    let index = source
        .order()
        .iter()
        .position(|id| *id == source.page().page)
        .context("source page missing from notebook order")?
        + 1;
    let before = source.order();
    let after = current.order();
    ensure!(
        after.len() == before.len() + 1
            && after[..index] == before[..index]
            && after[index + 1..] == before[index..],
        "live notebook order changed ambiguously"
    );
    let added = after[index];
    let selected = current.page();
    ensure!(
        selected.document == source.page().document
            && !before.contains(&added)
            && added.as_bytes() != &[0; 16]
            && [source.page().page, added].contains(&selected.page),
        "live source or adjacent page changed"
    );
    Ok(Some((added, selected.page == added)))
}

struct Swipe {
    end: Instant,
    claim: Option<Rc<AppendClaim>>,
    started: bool,
}

impl Swipe {
    fn new(end: Instant, claim: Option<Rc<AppendClaim>>) -> Self {
        Self {
            end,
            claim,
            started: false,
        }
    }

    fn before_first_effect(&self) -> bool {
        !self.started
            && self
                .claim
                .as_ref()
                .is_none_or(|claim| claim.state.get() == ClaimState::Unattempted)
    }

    fn write(&mut self, release: bool, send: impl FnOnce() -> Result<()>) -> Result<()> {
        if release {
            // A refused down must not send even the terminating release. If
            // down may have reached stock, release is still required.
            return if self.started { send() } else { Ok(()) };
        }
        let deadline = || {
            ensure!(Instant::now() < self.end, "stock swipe expired");
            Ok(())
        };
        if let Err(error) = deadline() {
            return Err(if self.before_first_effect() {
                error.context(StockSwipeBeforeDispatch)
            } else {
                error
            });
        }
        if !self.started {
            if let Some(claim) = &self.claim {
                claim.before_first_dispatch(deadline)?;
            }
            self.started = true;
        }
        send()
    }
}

impl DiagnosticGestureEmitter for Swipe {
    fn emit(&mut self, device: &mut evdev::Device, events: &[evdev::InputEvent]) -> Result<()> {
        let release = events.len() == 3 && events[1].code() == 57 && events[1].value() == -1;
        self.write(release, || Ok(device.send_events(events)?))
    }
}

pub(crate) fn swipe(
    input: &mut RequestInput,
    direction: LogicalDirection,
    end: Instant,
    claim: Option<Rc<AppendClaim>>,
    source: &ReaderFacts,
    observation: &mut dyn StockNotebookObservation,
    mut check_pin: impl FnMut() -> Result<()>,
) -> Result<()> {
    const TRACKING: i32 = 32760;
    let plan = plan_gesture(TabletModel::Remarkable2, Orientation::Portrait, direction)
        .map_err(|error| anyhow::anyhow!("Stock swipe plan: {error:?}"))?;
    let emitter = Swipe::new(end, claim);
    let first_swipe = emitter.before_first_effect();
    let mut touch = Touch::stock_scoped_gesture(TRACKING, Box::new(emitter))?;
    let points: Vec<_> = std::iter::once(plan.start())
        .chain(plan.movements().iter().copied())
        .map(|point| touch.native_point(point))
        .collect();
    let writer = touch.input_identity()?;
    let mut progress = |observation: &mut dyn StockNotebookObservation| {
        observation.progress()?;
        check_pin()
    };
    progress(observation)?;
    (|| -> Result<()> {
        while input.wait_for_swipe_release(end, &mut || progress(observation))? {
            // Waiting for a second finger lift can outlive the source observation.
            // Recheck only after a wait, then poll again before taking the device.
            ensure!(
                observation.observe(input, end)? == *source,
                "Source changed during Reader repeat"
            );
            progress(observation)?;
        }
        Ok(())
    })()
    .map_err(|error| {
        if first_swipe && !input.integrity_lost() {
            error.context(StockSwipeBeforeDispatch)
        } else {
            error
        }
    })?;
    input.with_owned_swipe(writer, &points, TRACKING, || {
        let sent = (|| -> Result<()> {
            touch.touch_start(plan.start())?;
            std::thread::sleep(plan.hold_duration());
            for &point in plan.movements() {
                progress(observation)?;
                touch.goto_xy(point)?;
                std::thread::sleep(plan.movement_interval());
            }
            Ok(())
        })();
        let released = touch.touch_stop();
        sent.and(released)
    })?;
    progress(observation)
}

#[cfg(test)]
mod tests {
    use super::*;
    use remarkable_open_sdk::PageKey;
    use std::collections::VecDeque;

    const SAVED_INK: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";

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
    fn missing_scene_claim_still_blocks_a_second_append() -> Result<()> {
        let root = Scratch::new()?;
        let id = |n| SdkUuid::parse(&Uuid::from_u128(n).to_string()).unwrap();
        let page = id(2);
        let source = ReaderFacts::new(
            PageKey {
                document: id(1),
                page,
            },
            vec![page],
        )
        .map_err(|error| anyhow::anyhow!("fixture stock source: {error:?}"))?;
        let claim = AppendClaim::new(&root.0, &source, None, None, None);
        claim.before_first_dispatch(|| Ok(()))?;
        assert_eq!(
            retained_operation(&root.0, &source, None)?,
            Some(claim.source.operation)
        );
        let later = AppendClaim::new(&root.0, &source, Some(SAVED_INK), None, None);
        assert!(later.before_first_dispatch(|| Ok(())).is_err());
        assert_eq!(
            retained_operation(&root.0, &source, None)?,
            Some(claim.source.operation)
        );
        Ok(())
    }

    #[test]
    fn middle_insertion_preserves_both_sides_and_requires_new_identity() {
        let id = |n| SdkUuid::parse(&Uuid::from_u128(n).to_string()).unwrap();
        let (document, source, target, other, first) = (id(1), id(2), id(3), id(4), id(5));
        let facts = |page, order| ReaderFacts::new(PageKey { document, page }, order).unwrap();
        let original = facts(source, vec![first, source, other]);
        let inserted = vec![first, source, target, other];
        assert_eq!(
            live_successor(&original, &facts(target, inserted.clone())).unwrap(),
            Some((target, true))
        );
        assert_eq!(
            live_successor(&original, &facts(source, inserted)).unwrap(),
            Some((target, false))
        );
        assert!(live_successor(
            &original,
            &facts(target, vec![first, source, other, target])
        )
        .is_err());
        assert!(live_successor(
            &original,
            &facts(target, vec![other, source, target, first])
        )
        .is_err());
    }

    #[test]
    fn live_append_opens_without_saved_metadata_and_never_swipes_again_after_commit() {
        let id = |n| SdkUuid::parse(&Uuid::from_u128(n).to_string()).unwrap();
        let (document, source, target, other) = (id(1), id(2), id(3), id(4));
        let facts = |page, order| ReaderFacts::new(PageKey { document, page }, order).unwrap();
        let (first, second) = (id(5), id(6));
        let original = facts(source, vec![first, second, source]);
        let selected = facts(target, vec![first, second, source, target]);
        let added = facts(source, vec![first, second, source, target]);
        let conflict = facts(other, vec![first, second, source, other]);
        let cases = [
            (vec![selected.clone()], 1, Ok(target)),
            (vec![added.clone(), selected.clone()], 1, Ok(target)),
            (vec![original.clone(), selected], 2, Ok(target)),
            (vec![added.clone(), conflict], 1, Err(())),
            (vec![added, original.clone()], 1, Err(())),
            (
                vec![facts(other, vec![first, second, source, target, other])],
                1,
                Err(()),
            ),
            (
                vec![facts(target, vec![second, first, source, target])],
                1,
                Err(()),
            ),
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

    #[test]
    fn stock_claim_allows_a_fresh_hold_after_a_proven_pre_dispatch_refusal() -> Result<()> {
        let root = Scratch::new()?;
        let (source, target) = source_and_target();
        let path = AppendClaim::path(&root.0, &source, None);
        let (refused, downs, releases) = attempt(&root.0, &source, vec![target.clone()], None);
        assert!(refused.unwrap_err().is::<StockSwipeBeforeDispatch>());
        assert_eq!((downs, releases), (0, 0));
        assert!(!path.exists());

        let unstarted = AppendClaim::new(&root.0, &source, Some(SAVED_INK), None, None);
        assert!(unstarted
            .before_first_dispatch(|| anyhow::bail!("expired at dispatch boundary"))
            .unwrap_err()
            .is::<StockSwipeBeforeDispatch>());
        assert!(!path.exists());

        let (opened, downs, releases) =
            attempt(&root.0, &source, vec![source.clone(), target.clone()], None);
        assert_eq!(opened?, target.page().page);
        assert_eq!((downs, releases), (1, 1));
        assert!(path.is_file());
        Ok(())
    }

    #[test]
    fn stock_claim_refuses_replay_after_uncertain_first_or_second_swipe() -> Result<()> {
        let root = Scratch::new()?;
        let (source, _) = source_and_target();
        for fail_on in [1, 2] {
            let data = root.0.join(fail_on.to_string());
            let path = AppendClaim::path(&data, &source, None);
            let (failed, downs, releases) =
                attempt(&data, &source, vec![source.clone(); fail_on], Some(fail_on));
            assert!(failed.unwrap_err().to_string().contains("retained attempt"));
            assert_eq!((downs, releases), (fail_on, fail_on));
            let original = fs::read(&path)?;

            let (refused, downs, releases) = attempt(&data, &source, vec![source.clone()], None);
            assert!(refused.unwrap_err().is::<StockSwipeBeforeDispatch>());
            assert_eq!(
                (downs, releases),
                (0, 0),
                "no second down or cleanup release"
            );
            assert_eq!(fs::read(&path)?, original);
        }

        let data = root.0.join("malformed");
        let path = AppendClaim::path(&data, &source, None);
        files::directory(path.parent().unwrap())?;
        fs::write(&path, b"incomplete claim")?;
        let (refused, downs, releases) = attempt(&data, &source, vec![source.clone()], None);
        let error = refused.unwrap_err();
        assert!(!error.is::<StockSwipeBeforeDispatch>());
        assert!(error
            .to_string()
            .contains("read existing stock append claim"));
        assert_eq!((downs, releases), (0, 0));
        assert_eq!(fs::read(&path)?, b"incomplete claim");
        Ok(())
    }

    fn attempt(
        data: &Path,
        source: &ReaderFacts,
        observations: Vec<ReaderFacts>,
        fail_on: Option<usize>,
    ) -> (Result<SdkUuid>, usize, usize) {
        let input = RequestInput::scripted((0..observations.len()).map(|_| Ok(vec![])).collect());
        let mut live = Live(observations.into());
        let mut downs = 0;
        let mut releases = 0;
        let end = Instant::now() + NAVIGATION_SETTLE_LIMIT;
        let result = open_with_claim(
            input,
            source,
            end,
            &mut live,
            Rc::new(AppendClaim::new(data, source, Some(SAVED_INK), None, None)),
            |_, _, claim| {
                let mut swipe = Swipe::new(end, Some(Rc::clone(&claim)));
                let down = swipe.write(false, || {
                    assert!(claim.path.is_file(), "reservation must precede input");
                    downs += 1;
                    ensure!(Some(downs) != fail_on, "input delivery uncertain");
                    Ok(())
                });
                let release = swipe.write(true, || {
                    releases += 1;
                    Ok(())
                });
                down.and(release)
            },
        );
        (result.map(|(_, target)| target), downs, releases)
    }

    fn source_and_target() -> (ReaderFacts, ReaderFacts) {
        let id = |n| SdkUuid::parse(&Uuid::from_u128(n).to_string()).unwrap();
        let (document, source, target) = (id(1), id(2), id(3));
        let facts = |page, order| ReaderFacts::new(PageKey { document, page }, order).unwrap();
        (
            facts(source, vec![source]),
            facts(target, vec![source, target]),
        )
    }

    struct Scratch(PathBuf);

    impl Scratch {
        fn new() -> Result<Self> {
            let path = std::env::temp_dir().join(format!("buddy-stock-claim-{}", Uuid::new_v4()));
            fs::create_dir(&path)?;
            Ok(Self(path))
        }
    }

    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }
}
