use super::{
    native_page::{self, NavigationMetadata},
    native_text,
    navigation_completion::NAVIGATION_SETTLE_LIMIT,
    request_input::{RequestInput, ResidentGesture, INPUT_POLL_INTERVAL},
    touch::{Touch, TriggerCorner},
    DeviceModel,
};
use crate::{
    config::inspection::strict_json,
    storage::{digest, files, StorePaths, Uuid},
    workflow::xochitl_integration::{NavigationDirection, XochitlIntegration},
};
use anyhow::{ensure, Context, Result};
use nix::{
    errno::Errno,
    poll::{poll, PollFd, PollTimeout},
    sys::inotify::{AddWatchFlags as Event, InitFlags, Inotify},
};
use remarkable_open_sdk::navigation::gesture::Orientation;
use serde::{Deserialize, Serialize};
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

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Plan {
    document: Uuid,
    source_page: Uuid,
    source_scene_sha256: String,
}

#[derive(Debug, Serialize)]
pub struct StockNotebookAppend {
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

enum ObservedAppend {
    Unchanged,
    PendingSelection,
    Selected(Uuid),
}

/// One explicitly pinned, already-saved notebook. The operator verifies the
/// visible source and retains sole input ownership across both ordinary swipes.
pub fn run(plan_path: &Path) -> Result<StockNotebookAppend> {
    let release = fs::read_to_string("/etc/os-release")?;
    let mut firmware = release
        .lines()
        .filter_map(|line| line.strip_prefix("IMG_VERSION="));
    ensure!(
        DeviceModel::detect() == DeviceModel::Remarkable2
            && firmware
                .next()
                .is_some_and(|version| version.trim().trim_matches('"') == "3.29.2.1")
            && firmware.next().is_none(),
        "stock append requires RM2 firmware 3.29.2.1"
    );
    let plan: Plan = files::json(plan_path, 4096)?;
    ensure!(
        !plan.document.is_nil()
            && !plan.source_page.is_nil()
            && plan.source_scene_sha256.len() == 64
            && plan
                .source_scene_sha256
                .bytes()
                .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte)),
        "invalid stock notebook append plan"
    );

    let journal = StorePaths::default().data.join("stock-notebook-append");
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
    let root = Path::new(NOTEBOOKS);
    let settings = Path::new(SETTINGS);
    let corner = TriggerCorner::LowerRight;
    let before = observe(root, settings, &plan)?;
    ensure_start(&before, &plan)?;
    let release = RequestInput::wait_released_reader(corner.clone(), false, &mut || Ok(()))?;
    ensure!(
        release.gesture == ResidentGesture::Reader,
        "expected Reader hold"
    );
    let mut input = release.input;
    let mut touch = Touch::try_new(false, corner.clone())?;
    let mut events = SaveEvents::new(root, settings, plan.document)?;
    input.require_quiet()?;
    ensure!(
        observe(root, settings, &plan)? == before,
        "source changed before the hold"
    );
    input.require_quiet()?;

    files::directory(&journal)?;
    files::create_identity(&intent, &plan).context("persist the one stock append attempt")?;
    // From here on any failure leaves the durable reservation. No caller
    // retries an unobserved stock effect, including an incomplete swipe.
    let result = (|| {
        let mut swipes = 0;
        for _ in 0..2 {
            input.require_quiet()?;
            match appended(&before, &observe(root, settings, &plan)?)? {
                ObservedAppend::Selected(page) if swipes != 0 => {
                    return finish(root, settings, &plan, &before, &mut input, page, swipes);
                }
                ObservedAppend::PendingSelection if swipes != 0 => break,
                ObservedAppend::Unchanged => {}
                _ => anyhow::bail!("notebook changed before the first swipe"),
            }
            input.require_quiet()?;
            // Match normal adjacent navigation: end the old input window for
            // the deliberate touch, then open a fresh quiet input observer.
            // This is scoped to the operator's exclusive-input trial.
            drop(input);
            XochitlIntegration::swipe_with_orientation(
                &mut touch,
                NavigationDirection::Next,
                Orientation::Portrait,
            )?;
            swipes += 1;
            input = RequestInput::new(corner.clone(), None)?;
        }
        let deadline = Instant::now() + NAVIGATION_SETTLE_LIMIT;
        loop {
            input.require_quiet()?;
            let observed = observe(root, settings, &plan)?;
            if let ObservedAppend::Selected(page) = appended(&before, &observed, &plan)? {
                return finish(root, settings, &plan, &before, &mut input, page, swipes);
            }
            events.wait(deadline, &mut input)?;
        }
    })()
    .context("stock append unconfirmed; the retained attempt must not be retried")?;

    files::create_identity(&completion, &result).context("save verified stock append readback")?;
    Ok(result)
}

fn ensure_start(before: &SavedSelection, plan: &Plan) -> Result<()> {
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
    let owner = &current.navigation.owner;
    if owner.page == source.id || (owner.page == added.id && !current.navigation.index_matches) {
        return Ok(ObservedAppend::PendingSelection);
    }
    ensure!(
        owner.page == added.id && current.selected_is_blank_template,
        "the added Blank page is not the saved selection"
    );
    Ok(ObservedAppend::Selected(added.id.parse()?))
}

fn finish(
    root: &Path,
    settings: &Path,
    plan: &Plan,
    before: &SavedSelection,
    input: &mut RequestInput,
    page: Uuid,
    swipes: u8,
) -> Result<StockNotebookAppend> {
    input.require_quiet()?;
    let scene = scene_path(root, plan.document, page);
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
        selected_page: page,
        source_scene_sha256: plan.source_scene_sha256.clone(),
        swipes,
    })
}

fn observe(root: &Path, settings: &Path, plan: &Plan) -> Result<SavedSelection> {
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
            && table["zoomMode"] == "bestFit"
            && table
                .get("customZoomOrientation")
                .is_none_or(|value| value == "portrait"),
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

    fn wait(&self, deadline: Instant, input: &mut RequestInput) -> Result<()> {
        loop {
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
            ObservedAppend::PendingSelection
        ));
        assert!(matches!(
            appended(&before, &snapshot(&two, added, 0)?)?,
            ObservedAppend::PendingSelection
        ));
        assert!(matches!(
            appended(&before, &snapshot(&two, added, 1)?)?,
            ObservedAppend::Selected(page) if page == added
        ));

        assert!(appended(&before, &snapshot(&[added, original], added, 0)?).is_err());
        assert!(appended(
            &before,
            &snapshot(&[original, added, Uuid::from_u128(4)], added, 1)?
        )
        .is_err());
        let mut edited = snapshot(&two, added, 1)?;
        edited.selected_is_blank_template = false;
        assert!(appended(&before, &edited).is_err());
        Ok(())
    }
}
