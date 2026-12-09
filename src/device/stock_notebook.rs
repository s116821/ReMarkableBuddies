use super::{
    native_page::{self, NavigationMetadata},
    native_text,
    navigation_completion::NAVIGATION_SETTLE_LIMIT,
    request_input::{RequestInput, INPUT_POLL_INTERVAL},
    touch::{DiagnosticGestureEmitter, Touch},
    DeviceModel,
};
use crate::{
    config::inspection::strict_json,
    storage::{digest, files, Uuid},
    workflow::resident_output::StockNotebookObservation,
};
use anyhow::{ensure, Context, Result};
use nix::{
    errno::Errno,
    poll::{poll, PollFd, PollTimeout},
    sys::inotify::{AddWatchFlags as Event, InitFlags, Inotify},
};
use remarkable_open_sdk::{
    native_adapter::ReaderFacts,
    navigation::{
        gesture::{plan_gesture, Orientation, TabletModel},
        LogicalDirection,
    },
    Uuid as SdkUuid,
};
use serde::Serialize;
use serde_json::Value;
use std::{
    fs::{self, OpenOptions},
    io::Read,
    os::{
        fd::AsFd,
        unix::fs::{MetadataExt, OpenOptionsExt},
    },
    path::{Path, PathBuf},
    time::Instant,
};

const NOTEBOOKS: &str = "/home/root/.local/share/remarkable/xochitl";
const SETTINGS: &str = "/home/root/.config/remarkable/xochitl.conf";
const TABLE_LIMIT: u64 = 1024 * 1024;
const SCENE_LIMIT: u64 = 16 * 1024 * 1024;

#[derive(Serialize)]
struct SavedSource {
    document: Uuid,
    source_page: Uuid,
    source_scene_sha256: String,
}

#[derive(Debug, Serialize)]
struct StockNotebookAppend {
    document: Uuid,
    source_page: Uuid,
    selected_page: Uuid,
    source_scene_sha256: String,
    swipes: u8,
}

#[derive(PartialEq)]
struct SavedSelection {
    navigation: NavigationMetadata,
    source_row: Value,
    selected_is_blank_template: bool,
}

#[derive(Clone, Copy)]
enum ObservedAppend {
    Unchanged,
    PendingSelection(SdkUuid),
    Selected(SdkUuid),
}

impl ObservedAppend {
    fn successor(self) -> Option<SdkUuid> {
        match self {
            Self::Unchanged => None,
            Self::PendingSelection(page) | Self::Selected(page) => Some(page),
        }
    }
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

/// The service supplies its accepted input guard, live captured source and
/// guarded navigation. It independently observes the resulting live target
/// before binding; saved selection is only corroborating evidence.
pub(crate) fn append(
    mut input: RequestInput,
    source: &ReaderFacts,
    data: &Path,
    end: Instant,
    observation: &mut dyn StockNotebookObservation,
    mut next: impl FnMut(&mut RequestInput, &mut dyn StockNotebookObservation) -> Result<()>,
) -> Result<(RequestInput, SdkUuid)> {
    ensure!(
        matches_firmware()?,
        "stock append requires RM2 firmware 3.29.2.1"
    );
    let page = source.page();
    ensure!(
        source.order() == [page.page],
        "stock append requires a one-page notebook"
    );
    let root = Path::new(NOTEBOOKS);
    let settings = Path::new(SETTINGS);
    let document = Uuid::from_bytes(*page.document.as_bytes());
    let source_page = Uuid::from_bytes(*page.page.as_bytes());
    observation.progress()?;
    input.require_quiet()?;
    let ink = stock_file(&scene_path(root, document, source_page), SCENE_LIMIT)?;
    ensure!(
        native_text::recognizes_ink_only(&ink)?,
        "source handwriting is not a verified saved scene"
    );
    let plan = SavedSource {
        document,
        source_page,
        source_scene_sha256: digest(&ink),
    };
    drop(ink);

    let journal = data.join("stock-notebook-append");
    let intent = journal.join(format!(
        "{}-{}.attempt.json",
        plan.document, plan.source_page
    ));
    let completion = journal.join(format!(
        "{}-{}.selected.json",
        plan.document, plan.source_page
    ));
    files::safe_path(&intent)?;
    ensure!(
        !intent.try_exists()?,
        "stock append already attempted for this source"
    );
    let events = SaveEvents::new(root, settings, plan.document)?;
    let before = observe(root, settings, &plan)?;
    ensure_start(&before, &plan)?;
    observation.progress()?;
    input.require_quiet()?;

    files::directory(&journal)?;
    files::create_identity(&intent, &plan).context("persist the one stock append attempt")?;
    // From here on any failure leaves the durable reservation. No caller
    // retries an unobserved stock effect, including an incomplete swipe.
    let (selected, receipt) = (|| -> Result<_> {
        let (swipes, mut expected) = dispatch_swipes(
            &mut input,
            source,
            observation,
            || appended(&before, &observe(root, settings, &plan)?),
            &mut next,
        )?;
        let deadline = end.min(Instant::now() + NAVIGATION_SETTLE_LIMIT);
        loop {
            observation.progress()?;
            input.require_quiet()?;
            let saved = appended(&before, &observe(root, settings, &plan)?)?;
            expected = combine_successors(expected, saved.successor())?;
            if let ObservedAppend::Selected(page) = saved {
                let receipt = finish(root, settings, &plan, &before, &mut input, page, swipes)?;
                return Ok((page, receipt));
            }
            events.wait(deadline, &mut input, observation)?;
        }
    })()
    .context("stock append unconfirmed; the retained attempt must not be retried")?;

    observation.progress()?;
    input.require_quiet()?;
    files::create_identity(&completion, &receipt).context("save verified stock append readback")?;
    Ok((input, selected))
}

fn dispatch_swipes(
    input: &mut RequestInput,
    source: &ReaderFacts,
    observation: &mut dyn StockNotebookObservation,
    mut saved: impl FnMut() -> Result<ObservedAppend>,
    mut next: impl FnMut(&mut RequestInput, &mut dyn StockNotebookObservation) -> Result<()>,
) -> Result<(u8, Option<SdkUuid>)> {
    for sent in 0..2 {
        observation.progress()?;
        input.require_quiet()?;
        let saved = saved()?;
        let live = observation.observe(input)?;
        let observed = combine_successors(saved.successor(), live_successor(source, &live)?)?;
        if let Some(page) = observed {
            ensure!(sent != 0, "notebook changed before the first swipe");
            return Ok((sent, Some(page)));
        }
        // Sample live selection and order last. Saved metadata may still
        // show one page even after stock assigned and selected a new one.
        next(input, observation)?;
    }
    Ok((2, None))
}

fn live_successor(source: &ReaderFacts, current: &ReaderFacts) -> Result<Option<SdkUuid>> {
    if current == source {
        return Ok(None);
    }
    let [original, added] = current.order() else {
        anyhow::bail!("live notebook order changed ambiguously");
    };
    ensure!(
        current.page().document == source.page().document
            && *original == source.page().page
            && original != added
            && [*original, *added].contains(&current.page().page),
        "live source or adjacent page changed"
    );
    Ok(Some(*added))
}

fn combine_successors(a: Option<SdkUuid>, b: Option<SdkUuid>) -> Result<Option<SdkUuid>> {
    ensure!(
        a.zip(b).is_none_or(|(a, b)| a == b),
        "live and saved stock successor disagree"
    );
    Ok(a.or(b))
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

fn ensure_start(before: &SavedSelection, plan: &SavedSource) -> Result<()> {
    let navigation = &before.navigation;
    ensure!(
        navigation.owner.page == plan.source_page.to_string()
            && navigation.index_matches
            && navigation.order.len() == 1
            && before.selected_is_blank_template,
        "stock append requires the exact selected single Blank notebook page"
    );
    Ok(())
}

fn appended(before: &SavedSelection, current: &SavedSelection) -> Result<ObservedAppend> {
    if current == before {
        return Ok(ObservedAppend::Unchanged);
    }
    let order = &current.navigation.order;
    // One-page specialization of OpenSDK v0.9.1 navigation::inserted_successor.
    // The resident package still selects v0.2.0. Selection is checked separately.
    let [source, added] = order.as_slice() else {
        anyhow::bail!("stock notebook order changed ambiguously");
    };
    ensure!(
        current.navigation.owner.document == before.navigation.owner.document
            && source == &before.navigation.order[0]
            && current.source_row == before.source_row
            && source.id != added.id,
        "original notebook order or page record changed"
    );
    let added_id = SdkUuid::parse(&added.id).context("invalid stock successor ID")?;
    let owner = &current.navigation.owner;
    if owner.page == source.id || (owner.page == added.id && !current.navigation.index_matches) {
        return Ok(ObservedAppend::PendingSelection(added_id));
    }
    ensure!(
        owner.page == added.id && current.selected_is_blank_template,
        "the added Blank page is not the saved selection"
    );
    Ok(ObservedAppend::Selected(added_id))
}

fn finish(
    root: &Path,
    settings: &Path,
    plan: &SavedSource,
    before: &SavedSelection,
    input: &mut RequestInput,
    page: SdkUuid,
    swipes: u8,
) -> Result<StockNotebookAppend> {
    input.require_quiet()?;
    let scene = scene_path(root, plan.document, Uuid::from_bytes(*page.as_bytes()));
    match stock_file(&scene, SCENE_LIMIT) {
        Ok(bytes) => ensure!(
            native_text::recognizes_empty_scene(&bytes)?
                && stock_file(&scene, SCENE_LIMIT)? == bytes,
            "new stock page scene is occupied or changed"
        ),
        Err(error)
            if error
                .downcast_ref::<std::io::Error>()
                .is_some_and(|error| error.kind() == std::io::ErrorKind::NotFound) =>
        {
            ensure!(!scene.try_exists()?, "new stock page scene changed");
        }
        Err(error) => return Err(error),
    }
    ensure!(
        matches!(appended(before, &observe(root, settings, plan)?)?, ObservedAppend::Selected(current) if current == page),
        "stock page selection changed during readback"
    );
    input.require_quiet()?;
    Ok(StockNotebookAppend {
        document: plan.document,
        source_page: plan.source_page,
        selected_page: Uuid::from_bytes(*page.as_bytes()),
        source_scene_sha256: plan.source_scene_sha256.clone(),
        swipes,
    })
}

fn observe(root: &Path, settings: &Path, plan: &SavedSource) -> Result<SavedSelection> {
    let document = plan.document.to_string();
    let source = plan.source_page.to_string();
    let settings_before = read_last_open(settings)?;
    ensure!(
        settings_before.as_deref() == Some(document.as_str()),
        "planned stock notebook is no longer open in saved settings"
    );
    let metadata_path = root.join(format!("{document}.metadata"));
    let table_path = root.join(format!("{document}.content"));
    let metadata_raw = stock_file(&metadata_path, TABLE_LIMIT)?;
    let table_raw = stock_file(&table_path, TABLE_LIMIT)?;
    let metadata = strict_json(&metadata_raw)?;
    let table = strict_json(&table_raw)?;
    ensure!(
        metadata["type"] == "DocumentType"
            && metadata["parent"] != "trash"
            && matches!(metadata.get("deleted"), None | Some(Value::Bool(false)))
            && table["fileType"] == "notebook"
            && table["orientation"] == "portrait"
            && table["zoomMode"] == "bestFit",
        "stock append requires a live portrait best-fit notebook"
    );
    // This is a saved-state sample. Never supply it as resident native authority.
    let navigation = native_page::navigation_metadata(
        document.clone(),
        "stock-saved-readback".to_owned(),
        &metadata,
        &table,
    )?;
    let rows = table["cPages"]["pages"]
        .as_array()
        .context("missing stock page table")?;
    let find = |page: &str| -> Result<&Value> {
        let mut matches = rows.iter().filter(|row| {
            row["id"]
                .as_str()
                .is_some_and(|id| id.eq_ignore_ascii_case(page))
        });
        let row = matches.next().context("missing stock page record")?;
        ensure!(matches.next().is_none(), "duplicate stock page record");
        Ok(row)
    };
    let source_row = find(&source)?;
    ensure!(
        native_page::eligible_page(&table, source_row, true),
        "source requires the Blank template"
    );
    let selected_is_blank_template =
        native_page::eligible_page(&table, find(&navigation.owner.page)?, true);
    let saved_source = stock_file(
        &scene_path(root, plan.document, plan.source_page),
        SCENE_LIMIT,
    )?;
    ensure!(
        !saved_source.is_empty() && digest(&saved_source) == plan.source_scene_sha256,
        "saved source handwriting changed"
    );
    ensure!(
        table_raw == stock_file(&table_path, TABLE_LIMIT)?
            && metadata_raw == stock_file(&metadata_path, TABLE_LIMIT)?
            && read_last_open(settings)? == settings_before,
        "stock notebook changed during saved readback"
    );
    Ok(SavedSelection {
        navigation,
        source_row: source_row.clone(),
        selected_is_blank_template,
    })
}

fn read_last_open(settings: &Path) -> Result<Option<String>> {
    let raw = stock_file(settings, TABLE_LIMIT)?;
    native_page::parse_last_open(std::str::from_utf8(&raw)?)
}

fn scene_path(root: &Path, document: Uuid, page: Uuid) -> PathBuf {
    root.join(document.to_string()).join(format!("{page}.rm"))
}

fn stock_file(path: &Path, limit: u64) -> Result<Vec<u8>> {
    let parent = path.parent().context("missing stock file directory")?;
    let directory = fs::symlink_metadata(parent)?;
    ensure!(
        directory.is_dir() && directory.uid() == 0 && directory.mode() & 0o022 == 0,
        "unexpected stock file directory"
    );
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(nix::libc::O_NOFOLLOW | nix::libc::O_NONBLOCK)
        .open(path)?;
    let before = file.metadata()?;
    ensure!(
        before.is_file() && before.uid() == 0 && before.nlink() == 1 && before.len() <= limit,
        "unexpected stock file identity or size"
    );
    let identity = |value: &fs::Metadata| {
        (
            value.dev(),
            value.ino(),
            value.len(),
            value.ctime(),
            value.ctime_nsec(),
        )
    };
    let mut bytes = Vec::new();
    (&file).take(limit + 1).read_to_end(&mut bytes)?;
    ensure!(
        bytes.len() as u64 == before.len()
            && identity(&before) == identity(&file.metadata()?)
            && identity(&before) == identity(&fs::symlink_metadata(path)?),
        "stock file changed during read"
    );
    Ok(bytes)
}

struct SaveEvents {
    descriptor: Inotify,
    paths: [String; 3],
}

impl SaveEvents {
    fn new(root: &Path, settings: &Path, document: Uuid) -> Result<Self> {
        let descriptor = Inotify::init(InitFlags::IN_NONBLOCK | InitFlags::IN_CLOEXEC)?;
        let mask = Event::IN_ONLYDIR
            | Event::IN_DONT_FOLLOW
            | Event::IN_CLOSE_WRITE
            | Event::IN_MOVED_TO
            | Event::IN_MOVED_FROM
            | Event::IN_DELETE
            | Event::IN_DELETE_SELF
            | Event::IN_MOVE_SELF;
        descriptor.add_watch(root, mask)?;
        descriptor.add_watch(
            settings
                .parent()
                .context("stock settings directory absent")?,
            mask,
        )?;
        Ok(Self {
            descriptor,
            paths: [
                format!("{document}.content"),
                format!("{document}.metadata"),
                "xochitl.conf".into(),
            ],
        })
    }

    fn wait(
        &self,
        deadline: Instant,
        input: &mut RequestInput,
        observation: &mut dyn StockNotebookObservation,
    ) -> Result<()> {
        loop {
            observation.progress()?;
            input.require_quiet()?;
            let remaining = deadline
                .checked_duration_since(Instant::now())
                .context("stock page save not observed")?;
            let mut fds = [PollFd::new(self.descriptor.as_fd(), PollFlags::POLLIN)];
            match poll(
                &mut fds,
                PollTimeout::try_from(remaining.min(INPUT_POLL_INTERVAL))?,
            ) {
                Ok(0) | Err(Errno::EINTR) => continue,
                Ok(_) => ensure!(
                    fds[0].revents() == Some(PollFlags::POLLIN),
                    "stock save watch lost"
                ),
                Err(error) => return Err(error.into()),
            }
            let events = match self.descriptor.read_events() {
                Ok(events) => events,
                Err(Errno::EAGAIN) => continue,
                Err(error) => return Err(error.into()),
            };
            let mut changed = false;
            for event in events {
                ensure!(
                    !event.mask.intersects(
                        Event::IN_Q_OVERFLOW
                            | Event::IN_IGNORED
                            | Event::IN_DELETE_SELF
                            | Event::IN_MOVE_SELF
                            | Event::IN_UNMOUNT
                    ),
                    "stock save event continuity lost"
                );
                if event
                    .name
                    .as_deref()
                    .and_then(|name| name.to_str())
                    .is_some_and(|name| self.paths.iter().any(|path| path == name))
                {
                    ensure!(
                        event
                            .mask
                            .intersects(Event::IN_CLOSE_WRITE | Event::IN_MOVED_TO),
                        "stock selection file was removed"
                    );
                    changed = true;
                }
            }
            if changed {
                return Ok(());
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn ordered_saved_append_requires_the_new_page_to_be_selected() -> Result<()> {
        let document = Uuid::from_u128(1);
        let original = Uuid::from_u128(2);
        let added = Uuid::from_u128(3);
        let one = [original];
        let two = [original, added];
        let source_row =
            json!({"id": original, "template": {"value":"Blank"}, "idx":{"value":"0"}});
        let snapshot = |order: &[Uuid], selected: Uuid, index: usize| -> Result<SavedSelection> {
            let pages: Vec<_> = order.iter().enumerate().map(|(key, id)| {
                json!({"id": id, "template": {"value":"Blank"}, "idx":{"value":key.to_string()}})
            }).collect();
            let table = json!({"cPages":{"pages":pages, "lastOpened":{"value":selected,"timestamp":"1:2"}}});
            Ok(SavedSelection {
                navigation: native_page::navigation_metadata(
                    document.to_string(),
                    "stock-saved-readback".to_owned(),
                    &json!({"lastOpenedPage":index}),
                    &table,
                )?,
                source_row: source_row.clone(),
                selected_is_blank_template: true,
            })
        };
        let before = snapshot(&one, original, 0)?;
        assert!(matches!(
            appended(&before, &before)?,
            ObservedAppend::Unchanged
        ));
        assert!(matches!(
            appended(&before, &snapshot(&two, original, 0)?)?,
            ObservedAppend::PendingSelection(_)
        ));
        assert!(matches!(
            appended(&before, &snapshot(&two, added, 0)?)?,
            ObservedAppend::PendingSelection(_)
        ));
        assert!(matches!(
            appended(&before, &snapshot(&two, added, 1)?)?,
            ObservedAppend::Selected(page) if page.as_bytes() == added.as_bytes()
        ));

        assert!(appended(&before, &snapshot(&[added, original], added, 0)?).is_err());
        assert!(appended(
            &before,
            &snapshot(&[original, added, Uuid::from_u128(4)], added, 1)?
        )
        .is_err());
        for invalid in ["00000000-0000-0000-0000-000000000000", "bad page ID"] {
            let mut invalid_target = snapshot(&two, added, 1)?;
            invalid_target.navigation.order[1].id = invalid.to_owned();
            invalid_target.navigation.owner.page = invalid.to_owned();
            assert!(appended(&before, &invalid_target).is_err());
        }
        let mut edited = snapshot(&two, added, 1)?;
        edited.selected_is_blank_template = false;
        assert!(appended(&before, &edited).is_err());
        Ok(())
    }

    #[test]
    fn live_append_before_stock_save_cannot_dispatch_a_second_swipe() -> Result<()> {
        use remarkable_open_sdk::PageKey;
        use std::collections::VecDeque;

        struct Live(VecDeque<ReaderFacts>);
        impl StockNotebookObservation for Live {
            fn progress(&mut self) -> Result<()> {
                Ok(())
            }
            fn observe(&mut self, _: &mut RequestInput) -> Result<ReaderFacts> {
                self.0.pop_front().context("unexpected live sample")
            }
        }

        let id = |n| SdkUuid::parse(&Uuid::from_u128(n).to_string()).unwrap();
        let (document, source, target, other) = (id(1), id(2), id(3), id(4));
        let facts = |page, order| ReaderFacts::new(PageKey { document, page }, order).unwrap();
        let original = facts(source, vec![source]);
        let cases = [
            (facts(target, vec![source, target]), Ok((1, Some(target)))),
            (facts(source, vec![source, target]), Ok((1, Some(target)))),
            (original.clone(), Ok((2, None))),
            (facts(other, vec![source, target, other]), Err(())),
        ];
        for (second, expected) in cases {
            let mut live = Live([original.clone(), second].into());
            let mut input = RequestInput::scripted(vec![Ok(vec![]), Ok(vec![])]);
            let mut calls = 0;
            let result = dispatch_swipes(
                &mut input,
                &original,
                &mut live,
                || Ok(ObservedAppend::Unchanged),
                |_, _| {
                    calls += 1;
                    Ok(())
                },
            );
            assert_eq!(result.map_err(|_| ()), expected);
            assert_eq!(calls, expected.map_or(1, |(calls, _)| calls));
            assert!(live.0.is_empty());
        }
        assert!(combine_successors(Some(target), Some(other)).is_err());
        Ok(())
    }
}
