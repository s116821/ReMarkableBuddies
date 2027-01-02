//! Guarded native Reader output for installed and fixture requests.
mod source_page;

use super::*;
#[cfg(feature = "installed-resident-output")]
use crate::device::stock_notebook::StockSwipeBeforeDispatch;
use crate::workflow::resident_supervisor::recovery::activation::InstalledOutput;
use crate::{
    conversation::{
        BindingAcquisition, BindingReceipt, HistoricalPageAssociationInspection, SourceObservation,
    },
    device::{
        keyboard::Keyboard,
        touch::{DiagnosticGestureEmitter, Touch, TriggerCorner},
    },
    storage::Namespace,
};
use anyhow::{ensure, Context};
use serde::Deserialize;
use std::{
    cell::RefCell,
    fs::{File, OpenOptions},
    io::{Read, Write},
    os::unix::fs::{MetadataExt, OpenOptionsExt},
    path::{Path, PathBuf},
    rc::Rc,
};
pub(crate) const PROFILE: &str = "91ba3d8c200f8bfa3898ef7410595bf4ddff62f25fba3106c7f4ed442938eb5b";
pub(crate) const ADAPTER: &str = "fe52512fd08f26bc727357106a7e9e5e0bdacdd0f93c8b3a6ba1e0ee63b843fc";
const LEGACY_TITLE: &str = "=== Reader Buddy Answers ===";
const LEGACY_INSTALLED_BINDING: &str = "installed-full-admission-fresh-observe-guarded-v1";
pub(in crate::workflow) const UNIFIED_BINDING_PROCEDURE: &str =
    "installed-full-admission-fresh-observe-unified-display-v1";
pub(in crate::workflow) const UNWRITTEN_SCENE: &str = "installed-unwritten-scene-v1";
const SCENE_LIMIT: u64 = 16 * 1024 * 1024;
pub(in crate::workflow) const KEYBOARD_MAX_CHARACTERS: usize =
    crate::device::keyboard::STOCK_TEXT_LIMIT;
const NATIVE_ROOT: &str = "/home/root/.local/share/remarkable/xochitl";
const HEADING_ROWS: std::ops::Range<u32> = 110..330;
const HEADING_COLUMNS: std::ops::Range<u32> = 200..1240;
// Keep the one-pixel border used to match antialiased ink at all four edges.
const BAND_LEFT: u32 = HEADING_COLUMNS.start - 1;
const BAND_TOP: u32 = HEADING_ROWS.start - 1;
const BAND_WIDTH: u32 = HEADING_COLUMNS.end + 1 - BAND_LEFT;
const BAND_HEIGHT: u32 = HEADING_ROWS.end + 1 - BAND_TOP;
pub(crate) const REPEAT_PROFILE: &str =
    "40b1ddfc7a85d856e8c0091f136196f57dbdef99df29886bcca0947911d68070";
pub(crate) const REPEAT_ADAPTER: &str =
    "1c7073cb698be50f05cdf78a13a31163dc3baa5a71bcbae4373261a6a2d1fa56";
fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|v| format!("{v:02x}")).collect()
}
fn stored(id: remarkable_open_sdk::Uuid) -> Uuid {
    Uuid::from_bytes(*id.as_bytes())
}

fn blank_pixel(pixel: &image::Rgba<u8>) -> bool {
    let [red, green, blue, alpha] = pixel.0;
    alpha == 255 && red >= 245 && green >= 245 && blue >= 245
}

#[cfg(all(test, feature = "installed-resident-output"))]
// One complete RMv6 PageInfo record with zero text and line counts.
pub(in crate::workflow) const EMPTY_FIRST_SCENE: &[u8] = b"reMarkable .lines file, version=6          \
    \x19\x00\x00\x00\x00\x00\x01\x0a\x14\x00\x00\x00\x00\x24\x00\x00\x00\x00\x34\x00\x00\x00\x00\x44\x00\x00\x00\x00\x54\x00\x00\x00\x00";

#[cfg(all(test, feature = "installed-resident-output"))]
pub(in crate::workflow) fn test_unwritten_notebook_revision(
    root: &Path,
    facts: &ReaderFacts,
) -> Result<String> {
    let document = facts.page().document.to_string();
    let directory = root.join(&document);
    std::fs::create_dir_all(&directory)?;
    let pages = facts
        .order()
        .iter()
        .map(|page| serde_json::json!({"id": page.to_string(), "template": {"value": "Blank"}}))
        .collect::<Vec<_>>();
    std::fs::write(
        root.join(format!("{document}.content")),
        serde_json::to_vec(&serde_json::json!({
            "fileType": "notebook",
            "orientation": "portrait",
            "zoomMode": "bestFit",
            "cPages": {"pages": pages}
        }))?,
    )?;
    std::fs::write(
        root.join(format!("{document}.metadata")),
        br#"{"type":"DocumentType","deleted":false}"#,
    )?;
    test_observe_notebook_revision(root, facts)
}

#[cfg(all(test, feature = "installed-resident-output"))]
pub(in crate::workflow) fn test_lined_paper(root: &Path, facts: &ReaderFacts) -> Result<()> {
    let dir = root.join("templates");
    std::fs::create_dir_all(&dir)?;
    std::fs::write(
        dir.join("templates.json"),
        br#"{"templates":[{"filename":"P Lines medium"}]}"#,
    )?;
    std::fs::write(
        dir.join("P Lines medium.template"),
        br#"{"orientation":"portrait"}"#,
    )?;
    let path = root.join(format!("{}.content", facts.page().document));
    let mut table: serde_json::Value = serde_json::from_slice(&std::fs::read(&path)?)?;
    for row in table["cPages"]["pages"].as_array_mut().unwrap() {
        row["template"]["value"] = serde_json::json!("P Lines medium");
    }
    std::fs::write(path, serde_json::to_vec(&table)?)?;
    Ok(())
}

#[cfg(all(test, feature = "installed-resident-output"))]
pub(in crate::workflow) fn test_observe_notebook_revision(
    root: &Path,
    facts: &ReaderFacts,
) -> Result<String> {
    let metadata = std::fs::metadata(root.join(facts.page().document.to_string()))?;
    NativeOutputBackend::inserted_notebook_revision(root, facts, (metadata.uid(), metadata.gid()))
        .map(|(revision, _)| revision)
}

#[cfg(all(test, feature = "installed-resident-output"))]
pub(in crate::workflow) fn test_first_notebook_save_baseline(
    root: &Path,
    facts: &ReaderFacts,
    revision: &str,
) -> Result<()> {
    let path = NativeOutputBackend::scene_path(root, facts);
    let owner = std::fs::metadata(path.parent().context("fixture scene directory absent")?)?;
    saved_reader::baseline(&path, (owner.uid(), owner.gid()), Some(revision), true)?;
    Ok(())
}

#[cfg(all(test, feature = "installed-resident-output"))]
pub(in crate::workflow) fn test_recovered_notebook_revision(
    root: &Path,
    facts: &ReaderFacts,
) -> Result<String> {
    let metadata = std::fs::metadata(root.join(facts.page().document.to_string()))?;
    NativeOutputBackend::blank_notebook_revision(
        root,
        facts,
        (metadata.uid(), metadata.gid()),
        true,
    )
}

#[cfg(all(test, feature = "installed-resident-output"))]
pub(in crate::workflow) fn test_live_stock_revision(
    root: &Path,
    source: &ReaderFacts,
    facts: &ReaderFacts,
    pixels: &[u8],
) -> Result<String> {
    use std::os::unix::fs::MetadataExt;
    let metadata = std::fs::metadata(root.join(facts.page().document.to_string()))?;
    NativeOutputBackend::live_stock_revision(
        root,
        source,
        facts,
        (metadata.uid(), metadata.gid()),
        pixels,
    )
}

#[cfg(all(test, feature = "installed-resident-output"))]
pub(in crate::workflow) fn test_recognizes_ordinary_page(
    root: &Path,
    facts: &ReaderFacts,
    capture: &HistoricalCapture,
    blank_start_source: bool,
) -> Result<bool> {
    let metadata = std::fs::metadata(root)?;
    if !blank_start_source && capture.dimensions() == [1404, 1872] {
        // Compare the existing notebook scenarios with the full-frame reference.
        let heading = NativeOutputBackend::notebook_heading(capture)?;
        let full = image::load_from_memory(capture.png())?.into_rgba8();
        assert_eq!(heading.dimensions(), (1042, 222));
        for (x, y, pixel) in heading.enumerate_pixels() {
            assert_eq!(pixel, full.get_pixel(x + 199, y + 109));
        }
    }
    NativeOutputBackend::recognizes_ordinary_page(
        root,
        (metadata.uid(), metadata.gid()),
        None,
        facts,
        capture,
        blank_start_source,
    )
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct FixturePage {
    page: Uuid,
    png_sha256: String,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct FollowUp {
    nonce: Uuid,
    target: Uuid,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct CreationFollowUp {
    nonce: Uuid,
    document: Uuid,
    source: Uuid,
    order: Vec<Uuid>,
    png_sha256: String,
}

fn is_digest(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

fn valid_order(order: &[Uuid], source: Uuid) -> bool {
    (1..=16).contains(&order.len())
        && order.iter().all(|id| !id.is_nil())
        && order.iter().collect::<std::collections::HashSet<_>>().len() == order.len()
        && order.contains(&source)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Plan {
    schema: u32,
    nonce: Uuid,
    document: Uuid,
    source: Uuid,
    order: Vec<Uuid>,
    /// Explicit operator-selected disposable fixture negatives, NOT absence of binding.
    confirmed_non_buddy: Vec<FixturePage>,
    profile_sha256: String,
    adapter_sha256: String,
    executable_sha256: String,
    policy: String,
    follow_up: Option<FollowUp>,
    creation_follow_up: Option<CreationFollowUp>,
    blank_start_conversation: Option<Uuid>,
    writer_refinement: Option<crate::writer::Request>,
    #[serde(default)]
    activate_at_startup: bool,
    #[serde(default)]
    recognize_plain_notebook: bool,
    #[serde(default)]
    recognize_original_pdf: bool,
}
struct PinnedPlan {
    path: PathBuf,
    file: File,
    bytes: Vec<u8>,
    identity: (u64, u64, i64, i64),
}
impl PinnedPlan {
    fn current(&self) -> Result<()> {
        let a = self.file.metadata()?;
        let b = std::fs::symlink_metadata(&self.path)?;
        for m in [a, b] {
            ensure!(
                m.is_file()
                    && m.uid() == 0
                    && m.gid() == 0
                    && m.mode() & 0o777 == 0o600
                    && m.nlink() == 1
                    && (m.dev(), m.ino(), m.ctime(), m.ctime_nsec()) == self.identity,
                "development plan identity changed"
            );
        }
        use std::os::unix::fs::FileExt;
        let mut raw = vec![0; self.bytes.len()];
        self.file.read_exact_at(&mut raw, 0)?;
        ensure!(raw == self.bytes, "development plan bytes changed");
        Ok(())
    }
}
enum OutputPin {
    Fixture(PinnedPlan),
    Installed(Box<InstalledOutput>),
}

impl OutputPin {
    fn current(&self) -> Result<()> {
        match self {
            Self::Fixture(pin) => pin.current(),
            Self::Installed(pin) => pin.current(),
        }
    }

    fn evidence_origin(&self) -> &'static str {
        match self {
            Self::Fixture(_) => "development-native-guarded-v1",
            Self::Installed(_) => "installed-native-guarded-v1",
        }
    }

    fn new_page_display(&self) -> DisplayFormat {
        if cfg!(feature = "installed-resident-output") && matches!(self, Self::Installed(_)) {
            DisplayFormat::Unified
        } else {
            DisplayFormat::Legacy
        }
    }
}

enum NewPageEvidence<'a> {
    Saved {
        allow_unwritten: bool,
    },
    #[cfg(feature = "installed-resident-output")]
    LiveStockBlank {
        revision: String,
        operation: Uuid,
    },
    #[cfg(feature = "installed-resident-output")]
    ConfirmedSelectedBlank {
        original: &'a ReaderFacts,
        revision: String,
        operation: Uuid,
        request_fingerprint: String,
    },
    Recovered(
        &'a crate::workflow::resident_client::HistoricalAttempt,
        String,
    ),
}

pub struct NativeOutputBackend {
    plan: Option<Plan>,
    pin: Rc<OutputPin>,
    keyboard: Rc<RefCell<Keyboard>>,
    corner: TriggerCorner,
    runtime: Option<RuntimeIdentity>,
    original: Option<ReaderFacts>,
    first_notebook: Option<FirstNotebookScene>,
    admitted: u8,
    rendered: bool,
    reuse_binding: Option<Uuid>,
    reopened_binding: Option<Uuid>,
}
impl NativeOutputBackend {
    pub(crate) fn startup_activation_corner(&self) -> Option<TriggerCorner> {
        self.plan
            .as_ref()
            .is_none_or(|plan| plan.activate_at_startup)
            .then(|| self.corner.clone())
    }

    pub(crate) fn installed(pin: InstalledOutput, corner: TriggerCorner) -> Result<Self> {
        pin.current()?;
        Ok(Self::new(
            None,
            OutputPin::Installed(Box::new(pin)),
            corner,
            None,
        ))
    }

    #[cfg(feature = "installed-resident-output")]
    pub(in crate::workflow) fn selected(
        pin: InstalledOutput,
        corner: TriggerCorner,
        keyboard: ReplyKeyboard,
    ) -> Result<Self> {
        pin.current()?;
        Ok(Self::new(
            None,
            OutputPin::Installed(Box::new(pin)),
            corner,
            Some(keyboard),
        ))
    }

    fn new(
        plan: Option<Plan>,
        pin: OutputPin,
        corner: TriggerCorner,
        keyboard: Option<Rc<RefCell<Keyboard>>>,
    ) -> Self {
        Self {
            plan,
            pin: Rc::new(pin),
            keyboard: keyboard.unwrap_or_else(|| Rc::new(RefCell::new(Keyboard::new(false, true)))),
            corner,
            runtime: None,
            original: None,
            first_notebook: None,
            admitted: 0,
            rendered: false,
            reuse_binding: None,
            reopened_binding: None,
        }
    }

    #[cfg(feature = "installed-resident-output")]
    pub(crate) fn supports_selected_notebook_source(&self, source: &ReaderFacts) -> Result<bool> {
        self.pin.current()?;
        let table = Self::saved_page_table(Path::new(NATIVE_ROOT), source, (0, 0))?;
        let content = crate::config::inspection::strict_json(&table)?;
        Ok(
            source_page::installed_paper(Path::new(NATIVE_ROOT), (0, 0), &content, source)?
                .is_some(),
        )
    }

    pub fn load(path: &Path, corner: TriggerCorner) -> Result<Self> {
        let parent = std::fs::symlink_metadata(path.parent().context("plan parent")?)?;
        ensure!(
            parent.is_dir() && parent.uid() == 0 && parent.mode() & 0o077 == 0,
            "private development plan parent required"
        );
        let mut file = OpenOptions::new()
            .read(true)
            .custom_flags(nix::libc::O_NOFOLLOW | nix::libc::O_CLOEXEC)
            .open(path)?;
        let m = file.metadata()?;
        ensure!(m.len() > 0 && m.len() <= 16384, "development plan bound");
        let mut bytes = Vec::new();
        file.read_to_end(&mut bytes)?;
        let plan: Plan = serde_json::from_slice(&bytes)?;
        ensure!(
            plan.schema == 1
                && !plan.nonce.is_nil()
                && !plan.document.is_nil()
                && !plan.source.is_nil(),
            "development plan identity"
        );
        let (expected_policy, profile, adapter) = match (&plan.follow_up, &plan.creation_follow_up)
        {
            (None, None) => ("one-disposable-reader-output-v1", PROFILE, ADAPTER),
            (Some(_), None) => ("two-disposable-reader-reuses-v1", PROFILE, ADAPTER),
            (None, Some(_)) => (
                "two-disposable-reader-creations-v1",
                REPEAT_PROFILE,
                REPEAT_ADAPTER,
            ),
            (Some(_), Some(_)) => anyhow::bail!("select only one follow-up policy"),
        };
        ensure!(
            plan.policy == expected_policy
                && plan.profile_sha256 == profile
                && plan.adapter_sha256 == adapter,
            "explicit development profile required"
        );
        ensure!(is_digest(&plan.executable_sha256), "executable digest");
        ensure!(valid_order(&plan.order, plan.source), "fixture order");
        ensure!(
            plan.confirmed_non_buddy.len() <= 2,
            "only source/immediate successor negatives permitted"
        );
        ensure!(
            !(plan.recognize_plain_notebook || plan.recognize_original_pdf)
                || (plan.confirmed_non_buddy.is_empty() && plan.creation_follow_up.is_none()),
            "native page recognition requires a plan without fixture image proofs"
        );
        let index = plan.order.iter().position(|p| *p == plan.source).unwrap();
        if let Some(conversation) = plan.blank_start_conversation {
            ensure!(
                !conversation.is_nil()
                    && plan.follow_up.is_none()
                    && plan.creation_follow_up.is_none()
                    && plan.writer_refinement.is_none(),
                "blank start requires one explicit conversation and no follow-up"
            );
        }
        if let Some(refinement) = &plan.writer_refinement {
            ensure!(
                matches!(refinement, crate::writer::Request::Refine { .. })
                    && refinement.preflight().is_ok()
                    && plan.follow_up.is_none()
                    && plan.creation_follow_up.is_none(),
                "Writer placement requires one valid refinement without follow-up"
            );
        }
        if let Some(follow_up) = &plan.follow_up {
            ensure!(
                !follow_up.nonce.is_nil() && follow_up.nonce != plan.nonce,
                "follow-up requires its own fresh request identity"
            );
            ensure!(
                follow_up.target == plan.source
                    || plan.order.get(index + 1) == Some(&follow_up.target),
                "follow-up requires the current or immediately adjacent bound page"
            );
        }
        if let Some(second) = &plan.creation_follow_up {
            ensure!(
                !second.nonce.is_nil()
                    && second.nonce != plan.nonce
                    && !second.document.is_nil()
                    && second.document != plan.document
                    && valid_order(&second.order, second.source)
                    && plan.order.last() == Some(&plan.source)
                    && second.order.last() == Some(&second.source)
                    && is_digest(&second.png_sha256)
                    && plan.confirmed_non_buddy.len() == 1,
                "creation follow-up requires two separate end-of-document fixtures"
            );
        }
        for proof in &plan.confirmed_non_buddy {
            ensure!(
                (proof.page == plan.source || plan.order.get(index + 1) == Some(&proof.page))
                    && proof.png_sha256.len() == 64
                    && proof
                        .png_sha256
                        .bytes()
                        .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b)),
                "fixture negative scope"
            );
        }
        ensure!(
            plan.confirmed_non_buddy
                .iter()
                .map(|p| p.page)
                .collect::<std::collections::HashSet<_>>()
                .len()
                == plan.confirmed_non_buddy.len(),
            "duplicate fixture proofs"
        );
        let pin = PinnedPlan {
            path: path.to_path_buf(),
            file,
            bytes,
            identity: (m.dev(), m.ino(), m.ctime(), m.ctime_nsec()),
        };
        pin.current()?;
        Ok(Self::new(Some(plan), OutputPin::Fixture(pin), corner, None))
    }
    fn page_path(facts: &ReaderFacts) -> PathBuf {
        Self::scene_path(Path::new(NATIVE_ROOT), facts)
    }

    fn scene_path(root: &Path, facts: &ReaderFacts) -> PathBuf {
        root.join(facts.page().document.to_string())
            .join(format!("{}.rm", facts.page().page))
    }

    fn page_file(facts: &ReaderFacts) -> Result<Vec<u8>> {
        Self::read_native_file(&Self::page_path(facts), SCENE_LIMIT)
    }

    fn read_native_file(path: &Path, limit: u64) -> Result<Vec<u8>> {
        Self::read_native_asset(path, limit, (0, 0), false)?.context("native asset missing")
    }

    fn read_native_asset(
        path: &Path,
        limit: u64,
        owner: (u32, u32),
        allow_missing: bool,
    ) -> Result<Option<Vec<u8>>> {
        let Some((file, before)) = Self::open_native_asset(path, limit, owner, allow_missing)?
        else {
            return Ok(None);
        };
        Self::read_open_native_asset(path, limit, &file, &before).map(Some)
    }

    fn asset_identity(m: &std::fs::Metadata) -> (u64, u64, u64, u32, i64, i64) {
        (
            m.dev(),
            m.ino(),
            m.len(),
            m.mode(),
            m.ctime(),
            m.ctime_nsec(),
        )
    }

    fn read_open_native_asset(
        path: &Path,
        limit: u64,
        file: &File,
        before: &std::fs::Metadata,
    ) -> Result<Vec<u8>> {
        let mut raw = Vec::new();
        file.take(limit + 1).read_to_end(&mut raw)?;
        ensure!(
            raw.len() as u64 == before.len()
                && Self::asset_identity(before) == Self::asset_identity(&file.metadata()?)
                && Self::asset_identity(before)
                    == Self::asset_identity(&std::fs::symlink_metadata(path)?),
            "native asset changed during read"
        );
        Ok(raw)
    }

    fn open_native_asset(
        path: &Path,
        limit: u64,
        (uid, gid): (u32, u32),
        allow_missing: bool,
    ) -> Result<Option<(File, std::fs::Metadata)>> {
        let directory = path.parent().context("native document directory absent")?;
        let parent = std::fs::symlink_metadata(directory)?;
        let directory_identity = |m: &std::fs::Metadata| {
            (
                m.dev(),
                m.ino(),
                m.uid(),
                m.mode(),
                m.ctime(),
                m.ctime_nsec(),
            )
        };
        ensure!(
            parent.is_dir() && parent.uid() == uid && parent.mode() & 0o022 == 0,
            "native document directory changed"
        );
        let file = OpenOptions::new()
            .read(true)
            .custom_flags(nix::libc::O_NOFOLLOW | nix::libc::O_CLOEXEC | nix::libc::O_NONBLOCK)
            .open(path);
        let file = match file {
            Err(error) if allow_missing && error.kind() == std::io::ErrorKind::NotFound => {
                ensure!(
                    matches!(std::fs::symlink_metadata(path), Err(error)
                        if error.kind() == std::io::ErrorKind::NotFound)
                        && directory_identity(&std::fs::symlink_metadata(directory)?)
                            == directory_identity(&parent),
                    "native scene or document directory changed"
                );
                return Ok(None);
            }
            result => result?,
        };
        let before = file.metadata()?;
        ensure!(
            before.is_file()
                && before.uid() == uid
                && before.gid() == gid
                && before.nlink() == 1
                && before.mode() & 0o022 == 0
                && before.len() <= limit,
            "native asset outside supported file bounds"
        );
        Ok(Some((file, before)))
    }

    fn target_revision(facts: &ReaderFacts) -> Result<String> {
        Ok(crate::storage::digest(&Self::page_file(facts)?))
    }

    fn inserted_notebook_revision(
        root: &Path,
        facts: &ReaderFacts,
        owner: (u32, u32),
    ) -> Result<(String, bool)> {
        let saved = Self::saved_page_table(root, facts, owner)?;
        let content = crate::config::inspection::strict_json(&saved)?;
        if content["fileType"] == "notebook" {
            let revision =
                Self::checked_blank_notebook_revision(root, facts, owner, &saved, &content, true)?;
            return Ok((revision, true));
        }

        let path = Self::scene_path(root, facts);
        let scene = Self::read_native_asset(&path, SCENE_LIMIT, owner, false)?
            .context("native scene absent")?;
        Ok((crate::storage::digest(&scene), false))
    }

    #[cfg(feature = "installed-resident-output")]
    fn stock_source_scene(
        root: &Path,
        source: &ReaderFacts,
        owner: (u32, u32),
    ) -> Result<(PathBuf, std::fs::Metadata, String)> {
        let saved = Self::saved_page_table(root, source, owner)?;
        let content = crate::config::inspection::strict_json(&saved)?;
        let backing = content["fileType"]
            .as_str()
            .context("stock source backing missing")?;
        if backing != "notebook"
            || source_page::ordinary_page(&content, source, true)?
                != Some(source_page::OrdinaryPage::Notebook)
        {
            return Err(
                anyhow::anyhow!("stock append requires the original Blank notebook")
                    .context(StockSwipeBeforeDispatch),
            );
        }

        let path = Self::scene_path(root, source);
        let Some((file, before)) = Self::open_native_asset(&path, SCENE_LIMIT, owner, true)? else {
            return Err(anyhow::anyhow!("saved stock source scene missing")
                .context(StockSwipeBeforeDispatch));
        };
        let bytes = Self::read_open_native_asset(&path, SCENE_LIMIT, &file, &before)?;
        if !crate::device::native_text::recognizes_ink_only(&bytes)? {
            return Err(
                anyhow::anyhow!("stock source scene is not recognized saved ink")
                    .context(StockSwipeBeforeDispatch),
            );
        }
        Ok((path, before, crate::storage::digest(&bytes)))
    }

    fn saved_page_table(root: &Path, facts: &ReaderFacts, owner: (u32, u32)) -> Result<Vec<u8>> {
        let table = root.join(format!("{}.content", facts.page().document));
        Self::read_native_asset(&table, 1024 * 1024, owner, false)?
            .context("saved notebook page table absent")
    }

    #[cfg(feature = "installed-resident-output")]
    pub(in crate::workflow) fn notebook_page_deleted(
        saved: &[u8],
        source: &ReaderFacts,
        target: Uuid,
    ) -> Result<bool> {
        let content = crate::config::inspection::strict_json(saved)?;
        if source_page::notebook_template(&content, source)?.is_none() {
            return Ok(false);
        }
        crate::device::native_page::page_marked_deleted(&content, target)
    }

    fn blank_notebook_revision(
        root: &Path,
        facts: &ReaderFacts,
        owner: (u32, u32),
        allow_empty_scene: bool,
    ) -> Result<String> {
        let saved = Self::saved_page_table(root, facts, owner)?;
        let content = crate::config::inspection::strict_json(&saved)?;
        Self::checked_blank_notebook_revision(
            root,
            facts,
            owner,
            &saved,
            &content,
            allow_empty_scene,
        )
    }

    fn checked_blank_notebook_revision(
        root: &Path,
        facts: &ReaderFacts,
        owner: (u32, u32),
        saved: &[u8],
        content: &serde_json::Value,
        allow_empty_scene: bool,
    ) -> Result<String> {
        let metadata = root.join(format!("{}.metadata", facts.page().document));
        let metadata = Self::read_native_asset(&metadata, 1024 * 1024, owner, false)?
            .context("saved notebook metadata absent")?;
        let metadata = crate::config::inspection::strict_json(&metadata)?;
        let supported_paper = source_page::ordinary_page(content, facts, true)?
            == Some(source_page::OrdinaryPage::Notebook);
        #[cfg(feature = "installed-resident-output")]
        let supported_paper =
            supported_paper || source_page::inherited_paper(root, owner, content, facts)?;
        ensure!(
            metadata["type"] == "DocumentType"
                && matches!(
                    metadata.get("deleted"),
                    None | Some(serde_json::Value::Bool(false))
                )
                && supported_paper,
            "first scene requires confirmed Blank or inherited notebook paper"
        );
        let path = Self::scene_path(root, facts);
        let revision = if allow_empty_scene {
            Self::empty_notebook_scene_revision(&path, owner)?
        } else {
            ensure!(
                Self::open_native_asset(&path, SCENE_LIMIT, owner, true)?.is_none(),
                "new notebook scene changed"
            );
            UNWRITTEN_SCENE.to_owned()
        };
        ensure!(
            Self::saved_page_table(root, facts, owner)? == saved,
            "new notebook page table changed"
        );
        Ok(revision)
    }

    fn empty_notebook_scene_revision(path: &Path, owner: (u32, u32)) -> Result<String> {
        let Some(bytes) = Self::read_native_asset(path, SCENE_LIMIT, owner, true)? else {
            return Ok(UNWRITTEN_SCENE.to_owned());
        };
        ensure!(
            crate::device::native_text::recognizes_empty_scene(&bytes)?,
            "new notebook scene is not empty"
        );
        Ok(crate::storage::digest(&bytes))
    }

    #[cfg(feature = "installed-resident-output")]
    pub(in crate::workflow) fn resumable_blank_revision(
        root: &Path,
        target: &ReaderFacts,
        owner: (u32, u32),
        bound: &str,
    ) -> Result<Option<String>> {
        let path = Self::scene_path(root, target);
        let revision = match Self::read_native_asset(&path, SCENE_LIMIT, owner, true)? {
            Some(bytes) => {
                let revision = crate::storage::digest(&bytes);
                if (bound != UNWRITTEN_SCENE && bound != revision)
                    || !matches!(
                        crate::device::native_text::recognizes_empty_scene(&bytes),
                        Ok(true)
                    )
                {
                    return Ok(None);
                }
                revision
            }
            None if bound == UNWRITTEN_SCENE => bound.to_owned(),
            None => return Ok(None),
        };
        ensure!(
            Self::blank_notebook_revision(root, target, owner, true)? == revision,
            "first notebook scene changed on return"
        );
        Ok(Some(revision))
    }

    #[cfg(feature = "installed-resident-output")]
    fn require_blank_canvas(pixels: &[u8]) -> Result<()> {
        let image = image::load_from_memory(pixels)?.into_rgba8();
        ensure!(
            image.dimensions() == (1404, 1872),
            "unknown notebook canvas dimensions"
        );
        if !(110..1720).all(|y| {
            (150..1254).all(|x| {
                let [r, g, b, a] = image.get_pixel(x, y).0;
                a == 255 && r >= 245 && g >= 245 && b >= 245
            })
        }) {
            return Err(crate::device::native_text::PageContainsContent.into());
        }
        Ok(())
    }

    #[cfg(feature = "installed-resident-output")]
    fn live_stock_revision(
        root: &Path,
        source: &ReaderFacts,
        facts: &ReaderFacts,
        owner: (u32, u32),
        pixels: &[u8],
    ) -> Result<String> {
        ensure!(
            matches!(
                crate::device::stock_notebook::live_successor(source, facts)?,
                Some((_, true))
            ),
            "live stock page no longer follows its original source"
        );
        Self::require_blank_canvas(pixels)?;
        let revision = Self::empty_notebook_scene_revision(&Self::scene_path(root, facts), owner)?;
        // Stock may have saved the appended order or still have the original table.
        let table = Self::saved_page_table(root, source, owner)?;
        let content = crate::config::inspection::strict_json(&table)?;
        ensure!(
            content["fileType"] == "notebook",
            "stock source no longer qualifies as the original Blank notebook"
        );
        let source_after = ReaderFacts::new(source.page(), facts.order().to_vec())
            .map_err(|error| anyhow::anyhow!("stock source facts: {error:?}"))?;
        ensure!(
            source_page::ordinary_page(&content, source, true)?
                == Some(source_page::OrdinaryPage::Notebook)
                || source_page::ordinary_page(&content, &source_after, true)?
                    == Some(source_page::OrdinaryPage::Notebook),
            "stock source no longer qualifies as the original Blank notebook"
        );
        Ok(revision)
    }

    #[cfg(feature = "installed-resident-output")]
    pub(in crate::workflow) fn saved_notebook_neighbor(
        root: &Path,
        owner: (u32, u32),
        neighbor: &ReaderFacts,
    ) -> Result<bool> {
        // The caller checked the binding by ID. Preserve supported notes in
        // place, including a user-typed heading that resembles a conversation.
        let saved = Self::saved_page_table(root, neighbor, owner)?;
        let content = crate::config::inspection::strict_json(&saved)?;
        Ok(
            source_page::notebook_template(&content, neighbor)?.is_some()
                && Self::stable_scene(&Self::scene_path(root, neighbor), owner, true, |bytes| {
                    Ok(crate::device::native_text::recognizes_ink_only(bytes)?
                        || crate::retrieval::notebook::saved_render::text_scene_strokes(bytes)?
                            .is_some())
                })?
                && saved == Self::saved_page_table(root, neighbor, owner)?,
        )
    }

    fn heading_band(image: &image::RgbaImage) -> image::RgbaImage {
        image::imageops::crop_imm(image, BAND_LEFT, BAND_TOP, BAND_WIDTH, BAND_HEIGHT).to_image()
    }

    // The SDK verified the entire PNG. Decode through the heading, keeping
    // only the columns and rows we need before converting to RGBA.
    fn notebook_heading(capture: &HistoricalCapture) -> Result<image::RgbaImage> {
        use png::{BitDepth, ColorType};

        let mut decoder = png::Decoder::new(std::io::Cursor::new(capture.png()));
        decoder.set_transformations(png::Transformations::EXPAND);
        let mut reader = decoder.read_info()?;
        let (color, depth) = reader.output_color_type();
        if reader.info().interlaced || depth != BitDepth::Eight {
            return Ok(Self::heading_band(
                &image::load_from_memory(capture.png())?.into_rgba8(),
            ));
        }

        let (width, rows) = (BAND_WIDTH, BAND_HEIGHT);
        let start = BAND_LEFT as usize * color.samples();
        let stride = width as usize * color.samples();
        let mut band = Vec::with_capacity(stride * rows as usize);
        for y in 0..BAND_TOP + rows {
            let row = reader.next_row()?.context("incomplete notebook heading")?;
            if y >= BAND_TOP {
                band.extend_from_slice(
                    row.data()
                        .get(start..start + stride)
                        .context("short notebook row")?,
                );
            }
        }
        use image::DynamicImage as Image;
        Ok(match color {
            ColorType::Rgb => Image::ImageRgb8(
                image::RgbImage::from_raw(width, rows, band).context("RGB heading")?,
            ),
            ColorType::Rgba => Image::ImageRgba8(
                image::RgbaImage::from_raw(width, rows, band).context("RGBA heading")?,
            ),
            ColorType::Grayscale => Image::ImageLuma8(
                image::GrayImage::from_raw(width, rows, band).context("gray heading")?,
            ),
            ColorType::GrayscaleAlpha => Image::ImageLumaA8(
                image::GrayAlphaImage::from_raw(width, rows, band).context("gray alpha heading")?,
            ),
            ColorType::Indexed => anyhow::bail!("unexpanded notebook palette"),
        }
        .into_rgba8())
    }

    fn recognizes_ordinary_page(
        root: &Path,
        owner: (u32, u32),
        plan: Option<&Plan>,
        facts: &ReaderFacts,
        capture: &HistoricalCapture,
        blank_start_source: bool,
    ) -> Result<bool> {
        let content_path = root.join(format!("{}.content", facts.page().document));
        let read = |path: &Path, limit| {
            Self::read_native_asset(path, limit, owner, false)?.context("native asset missing")
        };
        let raw = read(&content_path, 1024 * 1024)?;
        let content = crate::config::inspection::strict_json(&raw)?;
        if capture.dimensions() != [1404, 1872] {
            return Ok(false);
        }
        let Some(page) = source_page::ordinary_page(&content, facts, plan.is_none())? else {
            #[cfg(feature = "installed-resident-output")]
            if plan.is_none()
                && !blank_start_source
                && source_page::installed_paper(root, owner, &content, facts)?.is_some()
            {
                // The full Qt capture includes the template. White-paper heading
                // comparisons cannot distinguish printed lines from handwriting.
                return Ok(Self::stable_scene(
                    &Self::scene_path(root, facts),
                    owner,
                    false,
                    crate::retrieval::notebook::saved_render::has_saved_handwriting,
                )? && raw == read(&content_path, 1024 * 1024)?);
            }
            return Ok(false);
        };
        use source_page::OrdinaryPage;
        // The SDK already checked the full PNG. Decode pixels here only for
        // the heading or blank-page check that consumes them.
        let full_image =
            || image::load_from_memory(capture.png()).map(image::DynamicImage::into_rgba8);
        let clear = |image: &image::RgbaImage, mut rows: std::ops::Range<u32>| {
            rows.all(|y| {
                (HEADING_COLUMNS.start..HEADING_COLUMNS.end)
                    .all(|x| blank_pixel(image.get_pixel(x, y)))
            })
        };
        // Only a visibly empty notebook page may lack a saved scene on Blank Start.
        let blank_check = (page == OrdinaryPage::Notebook && blank_start_source)
            .then(full_image)
            .transpose()?;
        let blank_notebook = blank_check
            .as_ref()
            .is_some_and(|image| clear(image, 110..1720));
        let notebook_image = || match blank_check {
            Some(image) => Ok(Self::heading_band(&image)),
            None => Self::notebook_heading(capture),
        };
        let clear_heading = |band: &image::RgbaImage| {
            (1..BAND_HEIGHT - 1)
                .all(|y| (1..BAND_WIDTH - 1).all(|x| blank_pixel(band.get_pixel(x, y))))
        };
        let scene = Self::scene_path(root, facts);
        let ordinary = match page {
            #[cfg(feature = "installed-resident-output")]
            OrdinaryPage::Notebook if plan.is_none() => {
                Self::stable_scene(&scene, owner, blank_notebook, |saved| {
                    if crate::device::native_text::recognizes_ink_only(saved)? {
                        if blank_notebook {
                            return Ok(true);
                        }
                        let image = notebook_image()?;
                        return Ok(clear_heading(&image)
                            || Self::heading_matches_saved_ink(&image, saved)?);
                    }
                    // The editor capture already includes text and ink together.
                    // Comparing it with an ink-only rendering would discard typed subjects.
                    Ok(
                        crate::retrieval::notebook::saved_render::text_scene_strokes(saved)?
                            .is_some_and(|strokes| strokes > 0),
                    )
                })?
            }
            OrdinaryPage::Notebook if plan.is_none_or(|plan| plan.recognize_plain_notebook) => {
                (blank_notebook || clear_heading(&notebook_image()?))
                    && Self::stable_scene(
                        &scene,
                        owner,
                        blank_notebook,
                        crate::device::native_text::recognizes_ink_only,
                    )?
            }
            OrdinaryPage::OriginalPdf | OrdinaryPage::InsertedPdfNote
                if plan.is_none_or(|plan| plan.recognize_original_pdf) =>
            {
                let allow_missing_ink = page == OrdinaryPage::OriginalPdf;
                // A stock inserted note also needs a clear header, visible body marks and saved ink.
                if !allow_missing_ink {
                    let image = full_image()?;
                    if !clear(&image, HEADING_ROWS) || clear(&image, 330..1720) {
                        return Ok(false);
                    }
                }
                let check_ink = || {
                    Self::stable_scene(
                        &scene,
                        owner,
                        allow_missing_ink,
                        crate::device::native_text::recognizes_ink_only,
                    )
                };
                if plan.is_none() {
                    crate::workflow::resident_source::original_pdf::confirms_installed_pdf_page(
                        facts, check_ink,
                    )?
                } else {
                    let path = root.join(format!("{}.pdf", facts.page().document));
                    let pdf = read(&path, 16 * 1024 * 1024)?;
                    pdf.starts_with(b"%PDF-")
                        && check_ink()?
                        && pdf == read(&path, 16 * 1024 * 1024)?
                }
            }
            _ => false,
        };
        Ok(ordinary && raw == read(&content_path, 1024 * 1024)?)
    }

    #[cfg(feature = "installed-resident-output")]
    fn heading_matches_saved_ink(image: &image::RgbaImage, scene: &[u8]) -> Result<bool> {
        use crate::retrieval::notebook::saved_render::render_saved_blank_page_rows;

        let saved = render_saved_blank_page_rows(scene, HEADING_ROWS.end + 1)?;
        // Corroborate both masks in the same portrait coordinates. A one-pixel
        // edge allowance covers raster antialiasing without translating ink.
        let nearby_ink = |raster: &image::RgbaImage, x, y| {
            (y - 1..=y + 1)
                .any(|row| (x - 1..=x + 1).any(|col| !blank_pixel(raster.get_pixel(col, row))))
        };
        Ok((HEADING_ROWS.start..HEADING_ROWS.end).all(|y| {
            (HEADING_COLUMNS.start..HEADING_COLUMNS.end).all(|x| {
                let (col, row) = (x - BAND_LEFT, y - BAND_TOP);
                let live = image.get_pixel(col, row);
                let saved_ink = !blank_pixel(saved.get_pixel(x, y));
                live[3] == 255
                    && match (!blank_pixel(live), saved_ink) {
                        (true, false) => nearby_ink(&saved, x, y),
                        (false, true) => nearby_ink(image, col, row),
                        _ => true,
                    }
            })
        }))
    }

    fn stable_scene(
        path: &Path,
        owner: (u32, u32),
        allow_missing: bool,
        accepts: impl FnOnce(&[u8]) -> Result<bool>,
    ) -> Result<bool> {
        let read = || match Self::read_native_asset(path, SCENE_LIMIT, owner, false) {
            Err(error)
                if allow_missing
                    && error
                        .downcast_ref::<std::io::Error>()
                        .is_some_and(|error| error.kind() == std::io::ErrorKind::NotFound) =>
            {
                Ok(None)
            }
            other => other,
        };
        let scene = read()?;
        if let Some(bytes) = &scene {
            if !accepts(bytes)? {
                return Ok(false);
            }
        }
        Ok(scene == read()?)
    }
    fn prepare_renderer(
        &mut self,
        target: &ReaderFacts,
        new: bool,
        end: Instant,
        progress: &mut dyn FnMut() -> Result<()>,
        format: impl FnOnce(&mut Self) -> Result<DisplayFormat>,
    ) -> Result<Box<dyn ResidentRenderer + '_>> {
        progress()?;
        self.pin.current()?;
        ensure!(Instant::now() < end, "renderer expired");
        let display = format(self)?;
        let first_notebook = self.first_notebook.as_ref().filter(|_| new);
        if let Some(scene) = first_notebook {
            ensure!(&scene.target == target, "first notebook target changed");
        }
        Ok(Box::new(Renderer {
            keyboard: self.keyboard.clone(),
            pin: self.pin.clone(),
            new,
            display,
            first_notebook: first_notebook.cloned(),
        }))
    }

    #[allow(clippy::too_many_arguments)]
    fn bind(
        &mut self,
        ledger: &Ledger,
        conversation: Uuid,
        facts: &ReaderFacts,
        may_create: bool,
        evidence: NewPageEvidence<'_>,
    ) -> Result<DisplayFormat> {
        ensure!(self.original.is_some(), "development original absent");
        let installed_display = self.pin.new_page_display();
        if let HistoricalPageAssociationInspection::HistoricalCandidate(binding) = ledger
            .inspect_page_association(
                conversation,
                stored(facts.page().document),
                stored(facts.page().page),
            )?
        {
            ensure!(
                matches!(evidence, NewPageEvidence::Saved { .. }),
                "new notebook page was already bound"
            );
            let receipt = binding.receipt();
            return Ok(installed_display.for_receipt(receipt));
        }
        ensure!(
            may_create,
            "Existing page lacks a matching conversation binding"
        );
        let (receipt, first_scene) = self.binding_receipt(conversation, facts, evidence)?;
        let display = installed_display.for_receipt(&receipt);
        ledger.bind(
            receipt.operation,
            ledger.expected(Namespace::Conversation, conversation)?,
            ledger.expected(
                Namespace::Conversation,
                Ledger::binding_id(receipt.observed_document, receipt.observed_page),
            )?,
            receipt,
        )?;
        if let Some(scene) = first_scene {
            self.first_notebook = Some(scene);
        }
        Ok(display)
    }

    #[cfg(feature = "installed-resident-output")]
    fn stock_blank_evidence(
        &self,
        target: &ReaderFacts,
        pixels: &[u8],
        operation: Uuid,
    ) -> Result<NewPageEvidence<'static>> {
        ensure!(
            self.requires_stock_append()?
                && self.uses_stock_notebook_navigation()?
                && self.pin.new_page_display() == DisplayFormat::Unified,
            "live stock Blank page requires installed unified notebook output"
        );
        Ok(NewPageEvidence::LiveStockBlank {
            revision: Self::live_stock_revision(
                Path::new(NATIVE_ROOT),
                self.original
                    .as_ref()
                    .context("stock source unavailable at binding")?,
                target,
                (0, 0),
                pixels,
            )?,
            operation,
        })
    }

    fn binding_receipt(
        &self,
        conversation: Uuid,
        facts: &ReaderFacts,
        evidence: NewPageEvidence<'_>,
    ) -> Result<(BindingReceipt, Option<FirstNotebookScene>)> {
        let original = self
            .original
            .as_ref()
            .context("development original absent")?;
        let installed_display = self.pin.new_page_display();
        let recovery = match &evidence {
            NewPageEvidence::Recovered(attempt, _) => Some(*attempt),
            _ => None,
        };
        let operation = match &evidence {
            NewPageEvidence::Recovered(attempt, _) => stored(attempt.request.frame().operation.0),
            #[cfg(feature = "installed-resident-output")]
            NewPageEvidence::LiveStockBlank { operation, .. }
            | NewPageEvidence::ConfirmedSelectedBlank { operation, .. } => *operation,
            NewPageEvidence::Saved { .. } => Uuid::new_v4(),
        };
        let runtime = self.runtime.as_ref().unwrap();
        let insertion_source = recovery
            .map(|attempt| {
                attempt
                    .possible_insertion()
                    .context("recovered insertion intent absent")
            })
            .transpose()?;
        let order = match &evidence {
            #[cfg(feature = "installed-resident-output")]
            NewPageEvidence::ConfirmedSelectedBlank { original, .. } => original.order(),
            _ => insertion_source.map_or(original.order(), |insertion| insertion.source.order()),
        };
        let expected_order: Vec<Uuid> = order.iter().copied().map(stored).collect();
        let (mut request_fingerprint, evidence_procedure) = match self.pin.as_ref() {
            OutputPin::Fixture(pin) => (
                crate::storage::digest(&pin.bytes),
                "development-full-admission-fresh-observe-guarded-v1",
            ),
            OutputPin::Installed(pin) => (
                crate::storage::digest(&serde_json::to_vec(&(
                    pin.digest(),
                    operation,
                    conversation,
                    original.page().document.to_string(),
                    original.page().page.to_string(),
                    facts.page().page.to_string(),
                    &expected_order,
                ))?),
                if installed_display == DisplayFormat::Unified {
                    UNIFIED_BINDING_PROCEDURE
                } else {
                    LEGACY_INSTALLED_BINDING
                },
            ),
        };
        let (persisted_revision, first_notebook) = match evidence {
            NewPageEvidence::Recovered(attempt, revision) => {
                request_fingerprint = crate::storage::digest(attempt.request.encoded());
                (revision, false)
            }
            #[cfg(feature = "installed-resident-output")]
            NewPageEvidence::LiveStockBlank { revision, .. } => (revision, true),
            #[cfg(feature = "installed-resident-output")]
            NewPageEvidence::ConfirmedSelectedBlank {
                revision,
                request_fingerprint: original,
                ..
            } => {
                request_fingerprint = original;
                (revision, true)
            }
            NewPageEvidence::Saved {
                allow_unwritten: true,
            } if matches!(self.pin.as_ref(), OutputPin::Installed(_))
                && installed_display == DisplayFormat::Unified =>
            {
                Self::inserted_notebook_revision(Path::new(NATIVE_ROOT), facts, (0, 0))?
            }
            NewPageEvidence::Saved { .. } => (Self::target_revision(facts)?, false),
        };
        let first_scene = first_notebook.then(|| FirstNotebookScene {
            target: facts.clone(),
            revision: persisted_revision.clone(),
        });
        let receipt = BindingReceipt {
            operation,
            conversation,
            request_fingerprint,
            adapter_fingerprint: hex(&runtime.adapter_sha256),
            source: SourceObservation {
                document: stored(original.page().document),
                page: stored(original.page().page),
                session: runtime_session(runtime),
                visit: operation.to_string(),
                content_revision: None,
                order_revision: None,
                capability_revision: hex(&runtime.profile_sha256),
                evidence_procedure: evidence_procedure.into(),
            },
            intended_target: Some(stored(facts.page().page)),
            observed_document: stored(facts.page().document),
            observed_page: stored(facts.page().page),
            expected_order,
            observed_order: facts.order().iter().copied().map(stored).collect(),
            persisted_revision,
            observed_ms: std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)?
                .as_millis()
                .try_into()?,
            evidence_origin: self.pin.evidence_origin().into(),
            acquisition: BindingAcquisition::Inserted,
        };
        Ok((receipt, first_scene))
    }
}
impl NativeOutputBackend {
    pub(crate) fn accepts_blank_start(&self) -> bool {
        matches!(self.pin.as_ref(), OutputPin::Installed(_))
    }

    #[cfg(feature = "installed-resident-output")]
    fn admit_selected_notebook_source(
        &mut self,
        source: &ReaderFacts,
        capture: &HistoricalCapture,
        blank_start: bool,
    ) -> Result<()> {
        self.pin.current()?;
        ensure!(
            matches!(self.pin.as_ref(), OutputPin::Installed(_))
                && self.runtime.is_some()
                && self.original.is_none(),
            "selected first page requires the admitted installed output"
        );
        ensure!(
            Self::recognizes_ordinary_page(
                Path::new(NATIVE_ROOT),
                (0, 0),
                None,
                source,
                capture,
                blank_start,
            )?,
            "selected first page requires an ordinary source"
        );
        self.original = Some(source.clone());
        Ok(())
    }

    #[cfg(feature = "installed-resident-output")]
    fn reader_save_watch(
        &self,
        runtime: &RuntimeIdentity,
        target: &ReaderFacts,
        fresh_revision: Option<&str>,
    ) -> Result<Option<Box<dyn ReaderSaveObservation>>> {
        let OutputPin::Installed(pin) = self.pin.as_ref() else {
            return Ok(None);
        };
        pin.current()?;
        ensure!(pin.admits(runtime), "Reader save runtime differs");
        let first_notebook = self.first_notebook.as_ref().filter(|scene| {
            &scene.target == target
                && fresh_revision
                    .is_some_and(|bound| bound == UNWRITTEN_SCENE || bound == scene.revision)
        });
        Ok(Some(Box::new(saved_reader::Watch::new(
            runtime,
            target,
            first_notebook
                .map(|scene| scene.revision.as_str())
                .or(fresh_revision),
            first_notebook.is_some(),
        )?)))
    }
}

impl ResidentOutputBackend for NativeOutputBackend {
    #[cfg(feature = "installed-resident-output")]
    fn prepare_selected_reused_question(
        &mut self,
        runtime: &RuntimeIdentity,
        target: &ReaderFacts,
        binding: &crate::conversation::SelectedBindingCandidate,
        reader: &crate::conversation::SelectedAdmission,
    ) -> Result<Option<SelectedReusedRenderer>> {
        use crate::workflow::{
            orchestrator::stock_reader::StockTypedBaseline,
            resident_source::SelectedFirstOutputTarget,
        };
        let OutputPin::Installed(pin) = self.pin.as_ref() else {
            return Ok(None);
        };
        pin.current()?;
        if self.runtime.as_ref() != Some(runtime)
            || !pin.admits(runtime)
            || !crate::workflow::resident_source::editor::matches_preview(runtime)
            || self.pin.new_page_display().for_receipt(binding.receipt()) != DisplayFormat::Unified
            || runtime_session(runtime) != binding.receipt().source.session
        {
            return Ok(None);
        }
        let opened = crate::device::stock_reader::Notebook::installed()?
            .for_typed_reply()
            .select_in(&format!("{}:{}", runtime.pid, runtime.start_ticks))?;
        if &opened.facts != target {
            return Ok(None);
        }
        let (live, scene) = saved_reader::draft_scene(runtime, target)?;
        let Some((before, after)) = StockTypedBaseline::shared_handwritten_boundary(
            reader,
            binding,
            &live,
            &opened.order(),
            &scene,
        )?
        else {
            return Ok(None);
        };
        let admission = SelectedFirstOutputTarget::for_reused_native(
            binding,
            &opened,
            &crate::storage::digest(&scene),
            &live,
        )?;
        let mut watch = saved_reader::Watch::new(runtime, target, None, false)?;
        watch.bind_reused_scene(&live, opened)?;
        Ok(Some(SelectedReusedRenderer {
            admission,
            output: SelectedFirstRenderer {
                renderer: Box::new(SharedInsertion {
                    conversation: binding.receipt().conversation,
                    page: target.page(),
                    before,
                    after,
                }),
                watch: Box::new(watch),
            },
        }))
    }

    #[cfg(feature = "installed-resident-output")]
    fn prepare_selected_first_answer(
        &mut self,
        runtime: &RuntimeIdentity,
        target: &ReaderFacts,
        binding: &BindingReceipt,
        text: ResidentOutputText<'_>,
    ) -> Result<Option<super::SelectedFirstRenderer>> {
        let OutputPin::Installed(pin) = self.pin.as_ref() else {
            return Ok(None);
        };
        pin.current()?;
        ensure!(
            self.runtime.as_ref() == Some(runtime)
                && pin.admits(runtime)
                && binding.evidence_origin == "installed-native-guarded-v1"
                && binding.acquisition.is_inserted()
                && binding.observed_document.as_bytes() == target.page().document.as_bytes()
                && binding.observed_page.as_bytes() == target.page().page.as_bytes(),
            "selected first answer differs from its installed opening"
        );
        let current = Self::blank_notebook_revision(Path::new(NATIVE_ROOT), target, (0, 0), true)?;
        ensure!(
            binding.persisted_revision == UNWRITTEN_SCENE || current == binding.persisted_revision,
            "selected first answer page changed"
        );
        if !self.supports_bound_reader_text(binding, text, true)? {
            return Ok(None);
        }
        let watch = saved_reader::Watch::new(runtime, target, Some(&current), true)?;
        let renderer = Renderer {
            keyboard: self.keyboard.clone(),
            pin: self.pin.clone(),
            new: true,
            display: self.pin.new_page_display().for_receipt(binding),
            first_notebook: Some(FirstNotebookScene {
                target: target.clone(),
                revision: current,
            }),
        };
        Ok(Some(super::SelectedFirstRenderer {
            renderer: Box::new(renderer),
            watch: Box::new(watch),
        }))
    }

    #[cfg(feature = "installed-resident-output")]
    fn admit_selected_first_source(
        &mut self,
        source: &ReaderFacts,
        capture: &HistoricalCapture,
    ) -> Result<()> {
        self.admit_selected_notebook_source(source, capture, false)
    }

    #[cfg(feature = "installed-resident-output")]
    fn admit_selected_blank_source(
        &mut self,
        source: &ReaderFacts,
        capture: &HistoricalCapture,
    ) -> Result<()> {
        self.admit_selected_notebook_source(source, capture, true)
    }

    #[cfg(feature = "installed-resident-output")]
    fn saved_neighbor_is_ordinary(&self, neighbor: &ReaderFacts) -> Result<bool> {
        if !matches!(self.pin.as_ref(), OutputPin::Installed(_)) {
            return Ok(false);
        }
        self.pin.current()?;
        Self::saved_notebook_neighbor(Path::new(NATIVE_ROOT), (0, 0), neighbor)
    }

    #[cfg(feature = "installed-resident-output")]
    fn selected_neighbor_is_ordinary(
        &self,
        facts: &ReaderFacts,
        capture: &HistoricalCapture,
    ) -> Result<bool> {
        self.pin.current()?;
        Self::recognizes_ordinary_page(Path::new(NATIVE_ROOT), (0, 0), None, facts, capture, false)
    }

    #[cfg(feature = "installed-resident-output")]
    fn selected_first_page_receipt(
        &self,
        attempt: &crate::workflow::resident_client::HistoricalAttempt,
        target: &ReaderFacts,
        recovered_png: Option<&[u8]>,
    ) -> Result<BindingReceipt> {
        use remarkable_open_sdk::native_adapter::Reply;

        self.pin.current()?;
        let frame = attempt.request.frame();
        let insertion = attempt
            .possible_insertion()
            .context("first-page insertion missing")?;
        ensure!(
            matches!(self.pin.as_ref(), OutputPin::Installed(_))
                && self
                    .runtime
                    .as_ref()
                    .is_some_and(|runtime| runtime.adapter_sha256
                        == frame.scope.runtime.adapter_sha256
                        && runtime.profile_sha256 == frame.scope.runtime.profile_sha256)
                && self
                    .original
                    .as_ref()
                    .is_some_and(|source| source.page() == insertion.source.page()
                        && (source == &insertion.source || recovered_png.is_some()))
                && matches!(&attempt.reply, Some(Reply::InsertionObserved { target: observed, after_order })
                    if *observed == target.page() && after_order == target.order()),
            "selected first page differs from its admitted insertion"
        );
        if let Some(pixels) = recovered_png {
            Self::require_blank_canvas(pixels)?;
        }
        self.binding_receipt(
            attempt.conversation,
            target,
            NewPageEvidence::ConfirmedSelectedBlank {
                original: &insertion.source,
                revision: Self::blank_notebook_revision(
                    Path::new(NATIVE_ROOT),
                    target,
                    (0, 0),
                    true,
                )?,
                operation: stored(frame.operation.0),
                request_fingerprint: crate::storage::digest(attempt.request.encoded()),
            },
        )
        .map(|(receipt, _)| receipt)
    }

    #[cfg(feature = "installed-resident-output")]
    fn selected_stock_first_page_receipt(
        &self,
        conversation: Uuid,
        target: &ReaderFacts,
        png: &[u8],
        operation: Uuid,
    ) -> Result<BindingReceipt> {
        let evidence = self.stock_blank_evidence(target, png, operation)?;
        self.binding_receipt(conversation, target, evidence)
            .map(|(receipt, _)| receipt)
    }

    #[cfg(feature = "installed-resident-output")]
    fn watch_reader_save(
        &self,
        runtime: &RuntimeIdentity,
        target: &ReaderFacts,
        binding: &HistoricalPageAssociation,
    ) -> Result<Option<Box<dyn ReaderSaveObservation>>> {
        self.reader_save_watch(runtime, target, Some(&binding.receipt().persisted_revision))
    }

    #[cfg(feature = "installed-resident-output")]
    fn can_stage_title(&self, target: &ReaderFacts) -> bool {
        self.first_notebook
            .as_ref()
            .is_some_and(|scene| &scene.target == target)
    }

    #[cfg(feature = "installed-resident-output")]
    fn watch_reused_reader_save(
        &self,
        runtime: &RuntimeIdentity,
        target: &ReaderFacts,
        binding: &HistoricalPageAssociation,
    ) -> Result<Option<Box<dyn ReaderSaveObservation>>> {
        if binding.receipt().source.evidence_procedure != UNIFIED_BINDING_PROCEDURE {
            return Ok(None);
        }
        self.reader_save_watch(runtime, target, None)
    }

    #[cfg(feature = "installed-resident-output")]
    fn opens_submission_page(&self) -> bool {
        matches!(self.pin.as_ref(), OutputPin::Installed(_))
    }

    #[cfg(feature = "installed-resident-output")]
    fn bind_opened_page(
        &mut self,
        ledger: &Ledger,
        conversation: Uuid,
        target: &ReaderFacts,
        stock_capture: Option<(&[u8], Uuid)>,
    ) -> Result<()> {
        self.pin.current()?;
        let evidence = if let Some((pixels, operation)) = stock_capture {
            self.stock_blank_evidence(target, pixels, operation)?
        } else {
            NewPageEvidence::Saved {
                allow_unwritten: true,
            }
        };
        self.bind(ledger, conversation, target, true, evidence)?;
        Ok(())
    }

    #[cfg(feature = "installed-resident-output")]
    fn bind_recovered_opened_page(
        &mut self,
        ledger: &Ledger,
        attempt: &crate::workflow::resident_client::HistoricalAttempt,
        target: &ReaderFacts,
        pixels: &[u8],
        progress: &mut dyn FnMut() -> Result<()>,
    ) -> Result<()> {
        self.pin.current()?;
        ensure!(
            matches!(self.pin.as_ref(), OutputPin::Installed(_))
                && self.pin.new_page_display() == DisplayFormat::Unified,
            "installed unified notebook output required for insertion recovery"
        );
        Self::require_blank_canvas(pixels)?;
        let revision = Self::blank_notebook_revision(Path::new(NATIVE_ROOT), target, (0, 0), true)?;
        progress()?;
        self.pin.current()?;
        self.bind(
            ledger,
            attempt.conversation,
            target,
            true,
            NewPageEvidence::Recovered(attempt, revision),
        )?;
        Ok(())
    }

    #[cfg(feature = "installed-resident-output")]
    fn require_recovered_opened_revision(
        &self,
        target: &ReaderFacts,
        revision: &str,
    ) -> Result<()> {
        self.pin.current()?;
        ensure!(
            Self::blank_notebook_revision(Path::new(NATIVE_ROOT), target, (0, 0), true)?
                == revision,
            "recovered notebook scene changed before writing"
        );
        Ok(())
    }

    #[cfg(feature = "installed-resident-output")]
    fn observes_unwritten_scene(&self, facts: &ReaderFacts) -> Result<bool> {
        self.pin.current()?;
        if Self::open_native_asset(&Self::page_path(facts), SCENE_LIMIT, (0, 0), true)?.is_some() {
            return Ok(false);
        }
        Self::blank_notebook_revision(Path::new(NATIVE_ROOT), facts, (0, 0), false)?;
        Ok(true)
    }

    #[cfg(feature = "installed-resident-output")]
    fn resume_blank_notebook(&mut self, target: &ReaderFacts, bound: &str) -> Result<bool> {
        self.pin.current()?;
        let Some(revision) =
            Self::resumable_blank_revision(Path::new(NATIVE_ROOT), target, (0, 0), bound)?
        else {
            return Ok(false);
        };
        self.first_notebook = Some(FirstNotebookScene {
            target: target.clone(),
            revision,
        });
        Ok(true)
    }

    fn selected_conversation_request(&self) -> Result<Option<SelectedConversationRequest>> {
        self.pin.current()?;
        Ok(self.plan.as_ref().and_then(|plan| {
            plan.blank_start_conversation
                .map(|conversation| SelectedConversationRequest::BlankStart(Some(conversation)))
                .or_else(|| {
                    plan.writer_refinement.clone().map(|request| {
                        SelectedConversationRequest::WriterRefinement {
                            request,
                            require_current_draft: false,
                        }
                    })
                })
        }))
    }

    fn validate_new_page_text(&self, text: &str) -> Result<()> {
        ensure!(
            self.supports_page_text(ResidentOutputText::Plain(text), true)?,
            "development text/keyboard repertoire bound"
        );
        Ok(())
    }

    fn supports_page_text(&self, text: ResidentOutputText<'_>, new_page: bool) -> Result<bool> {
        self.pin.current()?;
        let keyboard = self.keyboard.borrow();
        Ok(self
            .pin
            .new_page_display()
            .text_for_keyboard(new_page, text, |value| keyboard.supports_text(value))
            .is_some())
    }

    #[cfg(feature = "installed-resident-output")]
    fn supports_reader_insertion(&self, runtime: &RuntimeIdentity) -> bool {
        matches!(self.pin.as_ref(), OutputPin::Installed(pin) if pin.admits(runtime))
            && crate::workflow::resident_source::editor::matches_preview(runtime)
    }

    fn supports_bound_reader_text(
        &self,
        binding: &BindingReceipt,
        text: ResidentOutputText<'_>,
        new_page: bool,
    ) -> Result<bool> {
        self.pin.current()?;
        let keyboard = self.keyboard.borrow();
        Ok(self
            .pin
            .new_page_display()
            .for_receipt(binding)
            .text_for_keyboard(new_page, text, |value| keyboard.supports_text(value))
            .is_some())
    }

    fn admit(
        &mut self,
        runtime: &RuntimeIdentity,
        association: Option<&HistoricalPageAssociation>,
        end: Instant,
    ) -> Result<()> {
        self.pin.current()?;
        ensure!(Instant::now() < end, "native output intent expired");
        self.first_notebook = None;
        self.reopened_binding = None;
        let model = crate::device::DeviceModel::detect();
        let release = std::fs::read_to_string("/etc/os-release")?;
        let platform_admitted = match self.pin.as_ref() {
            OutputPin::Installed(pin) => pin.admits_platform(model, &release),
            OutputPin::Fixture(_) => crate::device::native_page::verified_contract(model, &release),
        };
        ensure!(platform_admitted, "unqualified native device");
        let (Some(plan), OutputPin::Fixture(pin)) = (&self.plan, self.pin.as_ref()) else {
            let OutputPin::Installed(pin) = self.pin.as_ref() else {
                anyhow::bail!("native output selection missing");
            };
            ensure!(pin.admits(runtime), "installed native runtime pin mismatch");
            self.reopened_binding = association
                .filter(|binding| binding.locally_installed())
                .map(HistoricalPageAssociation::binding_revision);
            self.runtime = Some(runtime.clone());
            self.original = None;
            return Ok(());
        };
        let follow_up_nonce = plan
            .follow_up
            .as_ref()
            .map(|follow_up| follow_up.nonce)
            .or_else(|| {
                plan.creation_follow_up
                    .as_ref()
                    .map(|follow_up| follow_up.nonce)
            });
        let nonce = match (self.admitted, follow_up_nonce) {
            (0, _) => plan.nonce,
            (1, Some(nonce)) if self.rendered && self.runtime.as_ref() == Some(runtime) => nonce,
            _ => anyhow::bail!("development output intent already consumed"),
        };
        ensure!(
            plan.creation_follow_up.is_none() || association.is_none(),
            "creation fixture already has a page association"
        );
        let reuse_binding = if let Some(follow_up) = &plan.follow_up {
            let association = association.context("repeat fixture requires an existing binding")?;
            let receipt = association.receipt();
            ensure!(
                receipt.observed_document == plan.document
                    && receipt.observed_page == follow_up.target
                    && receipt.observed_order == plan.order,
                "repeat fixture binding differs from the pinned target or order"
            );
            Some(association.binding_revision())
        } else {
            None
        };
        ensure!(
            self.admitted == 0 || self.reuse_binding == reuse_binding,
            "repeat fixture binding revision changed"
        );
        ensure!(
            hex(&runtime.profile_sha256) == plan.profile_sha256
                && hex(&runtime.adapter_sha256) == plan.adapter_sha256
                && hex(&runtime.executable_sha256) == plan.executable_sha256,
            "development runtime pin mismatch"
        );
        // Older development builds used one fixed marker. Preserve it and refuse
        // its original nonce; unrelated fresh plans must have their own marker.
        match OpenOptions::new()
            .read(true)
            .custom_flags(nix::libc::O_NOFOLLOW | nix::libc::O_CLOEXEC)
            .open(pin.path.with_extension("consumed"))
        {
            Ok(mut legacy) => {
                let metadata = legacy.metadata()?;
                ensure!(
                    metadata.is_file()
                        && metadata.uid() == 0
                        && metadata.nlink() == 1
                        && metadata.len() <= 1024
                        && metadata.mode() & 0o077 == 0,
                    "unsafe historical development claim"
                );
                let mut text = String::new();
                (&mut legacy).take(1025).read_to_string(&mut text)?;
                let claimed = Uuid::parse_str(
                    text.split_whitespace()
                        .next()
                        .context("empty historical development claim")?,
                )?;
                ensure!(
                    !claimed.is_nil() && claimed != nonce,
                    "historical development plan already consumed"
                );
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => return Err(error.into()),
        }
        let claim = pin
            .path
            .parent()
            .context("development plan parent")?
            .join(format!("plan-{nonce}.consumed"));
        let mut out = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&claim)?;
        writeln!(
            out,
            "{} {} {} {}",
            nonce, runtime.boot, runtime.pid, runtime.start_ticks
        )?;
        out.sync_all()?;
        File::open(claim.parent().unwrap())?.sync_all()?;
        self.admitted += 1;
        self.rendered = false;
        self.runtime = Some(runtime.clone());
        self.original = None;
        self.reuse_binding = reuse_binding;
        Ok(())
    }
    #[cfg(feature = "installed-resident-output")]
    fn typed_reply_keyboard(&self, runtime: &RuntimeIdentity) -> Result<Rc<RefCell<Keyboard>>> {
        self.pin.current()?;
        ensure!(
            matches!(self.pin.as_ref(), OutputPin::Installed(pin) if pin.admits(runtime)),
            "Native reply keyboard runtime changed"
        );
        Ok(self.keyboard.clone())
    }
    fn owned_keyboard(&mut self) -> Result<Option<PathBuf>> {
        self.keyboard.borrow_mut().owned_sysfs()
    }
    fn classify(
        &mut self,
        ledger: &Ledger,
        conversation: Uuid,
        runtime: &RuntimeIdentity,
        facts: &ReaderFacts,
        pixels: Option<&HistoricalCapture>,
        blank_start_source: bool,
        end: Instant,
        progress: &mut dyn FnMut() -> Result<()>,
    ) -> Result<PageUse> {
        self.classify_with_binding(
            ledger,
            conversation,
            runtime,
            facts,
            pixels,
            blank_start_source,
            end,
            progress,
        )
        .map(|(role, _)| role)
    }
    fn classify_with_binding(
        &mut self,
        ledger: &Ledger,
        conversation: Uuid,
        runtime: &RuntimeIdentity,
        facts: &ReaderFacts,
        pixels: Option<&HistoricalCapture>,
        blank_start_source: bool,
        end: Instant,
        progress: &mut dyn FnMut() -> Result<()>,
    ) -> Result<(PageUse, Option<Box<HistoricalPageAssociation>>)> {
        progress()?;
        self.pin.current()?;
        ensure!(
            Instant::now() < end && self.runtime.as_ref() == Some(runtime),
            "development target context changed"
        );
        // Retain real native fixture observations even when classification refuses.
        // This diagnostic archive is not a binding or page authority registry.
        if let OutputPin::Fixture(pin) = self.pin.as_ref() {
            let pixels = pixels
                .context("fixture recognition requires a capture")?
                .png();
            let stem = format!("observed-{}-{}", facts.page().page, uuid::Uuid::new_v4());
            let directory = pin.path.parent().context("development plan parent")?;
            let mut file = OpenOptions::new()
                .write(true)
                .create_new(true)
                .mode(0o600)
                .open(directory.join(format!("{stem}.png")))?;
            file.write_all(pixels)?;
            file.sync_all()?;
            let mut receipt = OpenOptions::new()
                .write(true)
                .create_new(true)
                .mode(0o600)
                .open(directory.join(format!("{stem}.json")))?;
            serde_json::to_writer(
                &mut receipt,
                &serde_json::json!({"runtime":format!("{runtime:?}"),"facts":format!("{facts:?}"),"png_sha256":crate::storage::digest(pixels),"page_authority":false}),
            )?;
            receipt.sync_all()?;
        }
        let plan = self.plan.as_ref();
        let creation = plan
            .and_then(|plan| plan.creation_follow_up.as_ref())
            .filter(|_| self.admitted == 2);
        if self.original.is_none() {
            if let Some(plan) = plan {
                let (document, source, order) = creation
                    .map(|second| (second.document, second.source, second.order.as_slice()))
                    .unwrap_or((plan.document, plan.source, plan.order.as_slice()));
                ensure!(
                    stored(facts.page().document) == document
                        && stored(facts.page().page) == source
                        && facts
                            .order()
                            .iter()
                            .copied()
                            .map(stored)
                            .eq(order.iter().copied()),
                    "selected development source/order differs"
                );
            }
            self.original = Some(facts.clone());
        }
        let association = ledger.inspect_page_association(
            conversation,
            stored(facts.page().document),
            stored(facts.page().page),
        )?;
        match association {
            HistoricalPageAssociationInspection::HistoricalCandidate(binding) => {
                let receipt = binding.receipt();
                let source = self.original.as_ref().context("missing request source")?;
                if plan.is_none_or(|plan| plan.creation_follow_up.is_none())
                    && receipt.evidence_origin == self.pin.evidence_origin()
                    && (receipt.matches_resident_producer(
                        &hex(&runtime.adapter_sha256),
                        &hex(&runtime.profile_sha256),
                    ) || self.reopened_binding == Some(binding.binding_revision()))
                    && receipt.matches_resident_placement(
                        stored(source.page().page),
                        facts.order().iter().copied().map(stored),
                    )
                {
                    return Ok((PageUse::RelevantBuddy, Some(binding)));
                }
                return Ok((PageUse::Unresolved, None));
            }
            HistoricalPageAssociationInspection::Unresolved(
                crate::conversation::HistoricalPageAssociationUnresolved::OtherConversation
                | crate::conversation::HistoricalPageAssociationUnresolved::BindingConflicted
                | crate::conversation::HistoricalPageAssociationUnresolved::BindingTombstoned
                | crate::conversation::HistoricalPageAssociationUnresolved::RootConflicted
                | crate::conversation::HistoricalPageAssociationUnresolved::RootTombstoned,
            ) => return Ok((PageUse::Unresolved, None)),
            _ => {}
        }
        let Some(capture) = pixels else {
            // A binding lost during navigation cannot authorize ordinary placement.
            return Ok((PageUse::Unresolved, None));
        };
        use crate::conversation::HistoricalPageAssociationUnresolved::BindingMissing;
        if plan.is_none_or(|plan| plan.recognize_plain_notebook || plan.recognize_original_pdf) {
            let ordinary = matches!(
                association,
                HistoricalPageAssociationInspection::Unresolved(BindingMissing)
            ) && Self::recognizes_ordinary_page(
                Path::new(NATIVE_ROOT),
                (0, 0),
                plan,
                facts,
                capture,
                blank_start_source,
            )
            .unwrap_or_else(|error| {
                log::info!("Native page recognition refused: {error:#}");
                false
            });
            progress()?;
            self.pin.current()?;
            if ordinary {
                log::info!("Recognized ordinary page from native storage and capture");
                return Ok((PageUse::ConfirmedNonBuddy, None));
            }
            return Ok((PageUse::Unresolved, None));
        }
        // The ONLY negative shortcut is an explicit fixture proof matched to real
        // fresh native pixels; an absent binding alone cannot identify an ordinary page.
        let page = stored(facts.page().page);
        let digest = crate::storage::digest(capture.png());
        let confirmed = match creation {
            Some(second) => second.source == page && second.png_sha256 == digest,
            None => plan.is_some_and(|plan| {
                plan.confirmed_non_buddy
                    .iter()
                    .any(|p| p.page == page && p.png_sha256 == digest)
            }),
        };
        if confirmed {
            return Ok((PageUse::ConfirmedNonBuddy, None));
        }
        log::info!("Resident target unresolved: no qualified association or exact fixture proof");
        Ok((PageUse::Unresolved, None))
    }
    fn needs_rendered_capture(&self) -> bool {
        matches!(self.pin.as_ref(), OutputPin::Fixture(_))
    }

    fn record_rendered(
        &mut self,
        runtime: &RuntimeIdentity,
        facts: &ReaderFacts,
        pixels: &HistoricalCapture,
    ) -> Result<()> {
        self.pin.current()?;
        ensure!(
            self.runtime.as_ref() == Some(runtime)
                && pixels.before() == facts
                && pixels.after() == facts,
            "rendered diagnostic context changed"
        );
        let OutputPin::Fixture(pin) = self.pin.as_ref() else {
            log::info!(
                "Installed native output submitted on {} (Reader PID {}, start {})",
                facts.page().page,
                runtime.pid,
                runtime.start_ticks
            );
            return Ok(());
        };
        let stem = format!("rendered-{}-{}", facts.page().page, uuid::Uuid::new_v4());
        let directory = pin.path.parent().context("development plan parent")?;
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(directory.join(format!("{stem}.png")))?;
        file.write_all(pixels.png())?;
        file.sync_all()?;
        let mut receipt = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(directory.join(format!("{stem}.json")))?;
        serde_json::to_writer(
            &mut receipt,
            &serde_json::json!({"runtime":format!("{runtime:?}"),"facts":format!("{facts:?}"),"png_sha256":hex(&pixels.sha256()),"phase":"after-render","page_authority":false,"persistence_verified":false}),
        )?;
        receipt.sync_all()?;
        log::info!(
            "Rendered native diagnostic: {} sha256={}",
            directory.join(format!("{stem}.png")).display(),
            hex(&pixels.sha256())
        );
        self.rendered = true;
        Ok(())
    }
    #[cfg(feature = "installed-resident-output")]
    fn uses_stock_notebook_navigation(&self) -> Result<bool> {
        let OutputPin::Installed(pin) = self.pin.as_ref() else {
            return Ok(false);
        };
        // Admission checked the live platform. Touch checks it again before
        // dispatch. Planning and selecting the route only need the pinned policy.
        pin.current()?;
        Ok(pin.uses_stock_navigation())
    }

    #[cfg(feature = "installed-resident-output")]
    fn requires_stock_append(&self) -> Result<bool> {
        let OutputPin::Installed(pin) = self.pin.as_ref() else {
            return Ok(false);
        };
        pin.current()?;
        Ok(!pin.supports_insert_after())
    }

    #[cfg(feature = "installed-resident-output")]
    fn confirms_notebook_page_deleted(&self, source: &ReaderFacts, target: Uuid) -> Result<bool> {
        let saved = Self::saved_page_table(Path::new(NATIVE_ROOT), source, (0, 0))?;
        Self::notebook_page_deleted(&saved, source, target)
    }

    #[cfg(feature = "installed-resident-output")]
    fn append_stock_notebook(
        &mut self,
        input: RequestInput,
        source: StockAppendSource<'_>,
        data: &std::path::Path,
        runtime: &RuntimeIdentity,
        end: Instant,
        observation: &mut dyn StockNotebookObservation,
    ) -> Result<(RequestInput, remarkable_open_sdk::Uuid, Uuid)> {
        ensure!(
            matches!(self.pin.as_ref(), OutputPin::Installed(_))
                && self.runtime.as_ref() == Some(runtime),
            "stock append requires an admitted installed Reader runtime"
        );
        self.pin.current()?;
        ensure!(
            self.original.as_ref() == Some(source.facts),
            "stock source differs from captured page"
        );
        let (path, before, source_digest) =
            Self::stock_source_scene(Path::new(NATIVE_ROOT), source.facts, (0, 0))?;
        if let Some(prior) = source.after_deleted {
            if !self.confirms_notebook_page_deleted(source.facts, prior)? {
                return Err(anyhow::anyhow!("stock predecessor deletion changed")
                    .context(StockSwipeBeforeDispatch));
            }
        }
        let facts = source.facts;
        let selected = crate::device::stock_notebook::append(
            input,
            source,
            data,
            Some(&source_digest),
            end,
            observation,
            |input, observation, claim| {
                crate::device::stock_notebook::swipe(
                    input,
                    LogicalDirection::Next,
                    end,
                    Some(claim),
                    facts,
                    observation,
                    || self.pin.current(),
                )
            },
        )?;
        ensure!(
            Self::asset_identity(&before)
                == Self::asset_identity(&std::fs::symlink_metadata(&path)?),
            "stock source scene changed during append"
        );
        Ok(selected)
    }

    #[cfg(feature = "installed-resident-output")]
    fn navigate_stock_adjacent(
        &mut self,
        mut input: RequestInput,
        source: &ReaderFacts,
        direction: LogicalDirection,
        runtime: &RuntimeIdentity,
        end: Instant,
        observation: &mut dyn StockNotebookObservation,
    ) -> Result<RequestInput> {
        ensure!(
            matches!(self.pin.as_ref(), OutputPin::Installed(_))
                && self.runtime.as_ref() == Some(runtime),
            "stock navigation requires an admitted installed Reader runtime"
        );
        self.pin.current()?;
        let saved = Self::saved_page_table(Path::new(NATIVE_ROOT), source, (0, 0))?;
        let content = crate::config::inspection::strict_json(&saved)?;
        if content["fileType"] != "notebook"
            || content["orientation"] != "portrait"
            || content["zoomMode"] != "bestFit"
        {
            return Err(
                anyhow::anyhow!("stock navigation requires a portrait best-fit notebook")
                    .context(StockSwipeBeforeDispatch),
            );
        }
        crate::device::stock_notebook::swipe(
            &mut input,
            direction,
            end,
            None,
            source,
            observation,
            || self.pin.current(),
        )?;
        Ok(input)
    }

    fn navigate(
        &mut self,
        mut input: RequestInput,
        direction: LogicalDirection,
        _: &RuntimeIdentity,
        end: Instant,
        pulse: &mut dyn FnMut() -> Result<()>,
    ) -> Result<RequestInput> {
        input.require_quiet()?;
        drop(input);
        struct Emit {
            end: Instant,
        }
        impl DiagnosticGestureEmitter for Emit {
            fn emit(
                &mut self,
                device: &mut evdev::Device,
                events: &[evdev::InputEvent],
            ) -> Result<()> {
                if !(events.len() == 3 && events[1].code() == 57 && events[1].value() == -1) {
                    ensure!(Instant::now() < self.end, "gesture expired");
                }
                device.send_events(events)?;
                Ok(())
            }
        }
        let plan = remarkable_open_sdk::navigation::gesture::plan_gesture(
            remarkable_open_sdk::navigation::gesture::TabletModel::Remarkable2,
            remarkable_open_sdk::navigation::gesture::Orientation::Portrait,
            direction,
        )
        .map_err(|e| anyhow::anyhow!("gesture: {e:?}"))?;
        let mut touch = Touch::diagnostic_scoped_gesture(32760, Box::new(Emit { end }))?;
        let result = (|| -> Result<()> {
            pulse()?;
            self.pin.current()?;
            touch.touch_start(plan.start())?;
            std::thread::sleep(plan.hold_duration());
            for &point in plan.movements() {
                pulse()?;
                self.pin.current()?;
                touch.goto_xy(point)?;
                std::thread::sleep(plan.movement_interval());
            }
            Ok(())
        })();
        let release = touch.touch_stop();
        match (result, release) {
            (Err(primary), Err(release)) => {
                return Err(primary.context(format!("own gesture release also failed: {release:#}")))
            }
            (Err(primary), _) => return Err(primary),
            (Ok(()), Err(release)) => return Err(release),
            _ => {}
        }
        let own = self.keyboard.borrow_mut().owned_sysfs()?;
        let mut fresh = RequestInput::new(self.corner.clone(), own.as_deref())?;
        fresh.require_quiet()?;
        pulse()?;
        Ok(fresh)
    }
    fn opened_renderer(
        &mut self,
        _: &Ledger,
        binding: &HistoricalPageAssociation,
        _: &RuntimeIdentity,
        target: &ReaderFacts,
        first_write: bool,
        end: Instant,
        progress: &mut dyn FnMut() -> Result<()>,
    ) -> Result<Box<dyn ResidentRenderer + '_>> {
        self.prepare_renderer(target, first_write, end, progress, |backend| {
            ensure!(backend.original.is_some(), "development original absent");
            let receipt = binding.receipt();
            ensure!(
                receipt.observed_document == stored(target.page().document)
                    && receipt.observed_page == stored(target.page().page),
                "opened binding does not match the render target"
            );
            Ok(backend.pin.new_page_display().for_receipt(receipt))
        })
    }

    fn renderer(
        &mut self,
        ledger: &Ledger,
        conversation: Uuid,
        _: &RuntimeIdentity,
        target: &ReaderFacts,
        new: bool,
        end: Instant,
        progress: &mut dyn FnMut() -> Result<()>,
    ) -> Result<Box<dyn ResidentRenderer + '_>> {
        self.prepare_renderer(target, new, end, progress, |backend| {
            // Never recreate a lost binding for an already bound first scene.
            let may_create = new && backend.first_notebook.is_none();
            backend.bind(
                ledger,
                conversation,
                target,
                may_create,
                NewPageEvidence::Saved {
                    allow_unwritten: false,
                },
            )
        })
    }
}

#[derive(Clone)]
struct FirstNotebookScene {
    target: ReaderFacts,
    revision: String,
}

/// Both edits compare the full live text in the editor. No caret assumption
/// or keyboard navigation can displace a draft or replace an older exchange.
#[cfg(feature = "installed-resident-output")]
struct SharedInsertion {
    conversation: Uuid,
    page: remarkable_open_sdk::PageKey,
    before: String,
    after: String,
}

#[cfg(feature = "installed-resident-output")]
pub(in crate::workflow) fn first_page_editor(
    binding: &BindingReceipt,
    page: remarkable_open_sdk::PageKey,
    prefix: &str,
) -> Option<Box<dyn ResidentRenderer>> {
    if DisplayFormat::Unified.for_receipt(binding) != DisplayFormat::Unified
        || !prefix.starts_with(&format!(
            "{}\n\n",
            crate::conversation_layout::CONVERSATION_TITLE
        ))
    {
        return None;
    }
    Some(Box::new(SharedInsertion {
        conversation: binding.conversation,
        page,
        before: prefix.to_owned(),
        after: String::new(),
    }))
}

/// The first Shared question can arrive before the heading save. Use the
/// same formatted text for preflight and dispatch, even for a combined reply.
#[cfg(feature = "installed-resident-output")]
pub(in crate::workflow) fn shared_heading_text<'a>(
    editor: &dyn ResidentRenderer,
    text: ResidentOutputText<'a>,
) -> Option<std::borrow::Cow<'a, str>> {
    use std::borrow::Cow;
    let fits = |s: &str| editor.editor_tail_fits(s) == Some(true);
    let body = match text {
        ResidentOutputText::Plain(s) | ResidentOutputText::WriterSourceDraft(s) => Cow::Borrowed(s),
        _ => {
            editor.editor_tail_fits("")?;
            Cow::Owned(unified_stock_reader_text(false, text, fits))
        }
    };
    fits(&body).then_some(body)
}

#[cfg(feature = "installed-resident-output")]
impl ResidentRenderer for SharedInsertion {
    fn editor_tail_fits(&self, text: &str) -> Option<bool> {
        Some(crate::workflow::resident_source::reader_edit_fits(
            &self.before,
            text,
            &self.after,
        ))
    }

    fn render(&mut self, text: &str, lease: &mut DevelopmentTargetLease<'_>) -> Result<()> {
        lease.insert_shared(
            self.conversation,
            remarkable_open_sdk::native_adapter::TextInsertion {
                page: self.page,
                before: self.before.clone(),
                after: self.after.clone(),
                text: text.to_owned(),
            },
        )?;
        self.before.push_str(text);
        Ok(())
    }

    fn render_output(
        &mut self,
        text: ResidentOutputText<'_>,
        lease: &mut DevelopmentTargetLease<'_>,
    ) -> Result<Option<String>> {
        ensure!(
            matches!(
                text,
                ResidentOutputText::ReaderQuestion { .. }
                    | ResidentOutputText::WriterSourceDraft(_)
            ),
            "Expected a Reader question or Writer draft"
        );
        let prefix = unified_stock_reader_text(false, text, |_| true);
        self.render(&prefix, lease)?;
        Ok(Some(prefix))
    }

    fn render_reader_tail(
        &mut self,
        text: &str,
        lease: &mut DevelopmentTargetLease<'_>,
    ) -> Result<Option<String>> {
        self.render(text, lease)?;
        Ok(Some(text.to_owned()))
    }
}

struct Renderer {
    keyboard: Rc<RefCell<Keyboard>>,
    pin: Rc<OutputPin>,
    new: bool,
    display: DisplayFormat,
    first_notebook: Option<FirstNotebookScene>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum DisplayFormat {
    Legacy,
    Unified,
}

impl DisplayFormat {
    fn for_receipt(self, binding: &BindingReceipt) -> Self {
        self.for_binding(binding.acquisition, &binding.source.evidence_procedure)
    }

    fn for_binding(self, acquisition: BindingAcquisition, procedure: &str) -> Self {
        if self == Self::Unified
            && acquisition == BindingAcquisition::Inserted
            && procedure == UNIFIED_BINDING_PROCEDURE
        {
            Self::Unified
        } else {
            Self::Legacy
        }
    }

    fn format(
        self,
        new: bool,
        text: ResidentOutputText<'_>,
        admits_about: impl FnOnce(&str) -> bool,
    ) -> String {
        let (content, about) = match text {
            ResidentOutputText::Plain(text) | ResidentOutputText::WriterSourceDraft(text) => {
                (text.to_owned(), None)
            }
            ResidentOutputText::ReaderQuestion { question, about } => {
                (super::format_question(question), about)
            }
            ResidentOutputText::Reader {
                question,
                answer,
                center,
                about,
            } => {
                let answer = crate::conversation_layout::normalize_line_endings(answer);
                let body = match self {
                    Self::Legacy => {
                        crate::workflow::Workflow::compose_qa(question, &answer, center)
                    }
                    Self::Unified => format_exchange(question, answer),
                };
                (body, about)
            }
        };
        let heading = if new {
            let title = match self {
                Self::Legacy => LEGACY_TITLE,
                Self::Unified => crate::conversation_layout::CONVERSATION_TITLE,
            };
            format!("{title}\n\n")
        } else {
            String::new()
        };
        if let Some(about) = about {
            let described = match about {
                ReaderAbout::PreparedLine(line) => {
                    let label = crate::conversation::target::about_display_text(line);
                    format!("{heading}{label}\n{content}")
                }
                ReaderAbout::Subject(subject) => {
                    let description = match subject {
                        crate::analysis::ReaderSubject::Recognized(subject) => subject.as_str(),
                        crate::analysis::ReaderSubject::Uncertain => {
                            "Uncertain what the selection shows"
                        }
                    };
                    format!("{heading}About: {description}\n{content}")
                }
            };
            if admits_about(&described) {
                return described;
            }
        }
        format!("{heading}{content}")
    }

    fn text_for_keyboard(
        self,
        new: bool,
        output: ResidentOutputText<'_>,
        supports_keys: impl Fn(&str) -> bool,
    ) -> Option<String> {
        let fits = |text: &str| {
            text.len() <= 2048
                && text.chars().count() <= KEYBOARD_MAX_CHARACTERS
                && supports_keys(text)
        };
        let text = self.format(new, output, fits);
        fits(&text).then_some(text)
    }
}

#[cfg(feature = "installed-resident-output")]
pub(in crate::workflow) fn unified_stock_reader_text(
    new_page: bool,
    text: ResidentOutputText<'_>,
    admits_about: impl FnOnce(&str) -> bool,
) -> String {
    DisplayFormat::Unified.format(new_page, text, admits_about)
}

#[cfg(feature = "installed-resident-output")]
pub(in crate::workflow) fn unified_ascii_answer_space(
    binding: &BindingReceipt,
    new_page: bool,
    empty_answer: ResidentOutputText<'_>,
) -> Option<usize> {
    let display = DisplayFormat::Unified.for_receipt(binding);
    if display != DisplayFormat::Unified {
        return None;
    }
    // The keyboard limit applies to this write. A returning page already has its title.
    let body = display.text_for_keyboard(new_page, empty_answer, |text| {
        text.bytes()
            .all(|byte| byte.is_ascii_graphic() || matches!(byte, b' ' | b'\t' | b'\n'))
    })?;
    let space = KEYBOARD_MAX_CHARACTERS - body.len();
    (space > 0).then_some(space)
}

#[cfg(all(test, feature = "installed-resident-output"))]
pub(in crate::workflow) fn fits_test_keyboard(
    text: ResidentOutputText<'_>,
    new_page: bool,
) -> bool {
    test_keyboard_text(text, new_page).is_some()
}

#[cfg(all(test, feature = "installed-resident-output"))]
pub(in crate::workflow) fn test_keyboard_text(
    text: ResidentOutputText<'_>,
    new_page: bool,
) -> Option<String> {
    DisplayFormat::Unified.text_for_keyboard(new_page, text, str::is_ascii)
}

#[cfg(all(test, feature = "installed-resident-output"))]
pub(in crate::workflow) fn fits_test_bound_keyboard(
    binding: &BindingReceipt,
    text: ResidentOutputText<'_>,
    new_page: bool,
) -> bool {
    DisplayFormat::Unified
        .for_receipt(binding)
        .text_for_keyboard(new_page, text, str::is_ascii)
        .is_some()
}

impl ResidentRenderer for Renderer {
    #[cfg(feature = "installed-resident-output")]
    fn insert_local_text(
        &mut self,
        conversation: Uuid,
        edit: remarkable_open_sdk::native_adapter::TextInsertion,
        lease: &mut DevelopmentTargetLease<'_>,
    ) -> Result<()> {
        self.pin.current()?;
        ensure!(
            !self.new && self.display == DisplayFormat::Unified,
            "Expected an existing Buddy conversation"
        );
        lease.insert_local_text(conversation, edit)
    }

    fn render(&mut self, text: &str, lease: &mut DevelopmentTargetLease<'_>) -> Result<()> {
        self.render_output(ResidentOutputText::Plain(text), lease)
            .map(|_| ())
    }

    #[cfg(feature = "installed-resident-output")]
    fn render_reader_tail(
        &mut self,
        text: &str,
        lease: &mut DevelopmentTargetLease<'_>,
    ) -> Result<Option<String>> {
        self.render_after_heading(ResidentOutputText::Plain(text), lease)
    }

    #[cfg(feature = "installed-resident-output")]
    fn render_after_heading(
        &mut self,
        text: ResidentOutputText<'_>,
        lease: &mut DevelopmentTargetLease<'_>,
    ) -> Result<Option<String>> {
        self.new = false;
        self.first_notebook = None;
        self.render_output(text, lease)
    }

    fn render_output(
        &mut self,
        text: ResidentOutputText<'_>,
        lease: &mut DevelopmentTargetLease<'_>,
    ) -> Result<Option<String>> {
        let text = {
            let keyboard = self.keyboard.borrow();
            self.display
                .text_for_keyboard(self.new, text, |value| keyboard.supports_text(value))
                .context("development text/keyboard repertoire bound")?
        };
        #[cfg(feature = "installed-resident-output")]
        use crate::workflow::orchestrator::stock_reader::StockCursor;
        #[cfg(feature = "installed-resident-output")]
        let cursor = lease.cursor;
        #[cfg(feature = "installed-resident-output")]
        let prepare = !matches!(cursor, StockCursor::AfterOwnedPrefix);
        #[cfg(not(feature = "installed-resident-output"))]
        let prepare = true;
        let prepare = prepare.then_some(|pulse: &mut dyn FnMut() -> Result<()>| {
            pulse()?;
            self.pin.current()?;
            #[cfg(feature = "installed-resident-output")]
            if let StockCursor::AfterHeading(steps) = cursor {
                return self
                    .keyboard
                    .try_borrow_mut()?
                    .move_after_stock_heading(steps, pulse);
            }
            if let Some(scene) = &self.first_notebook {
                let current = NativeOutputBackend::blank_notebook_revision(
                    Path::new(NATIVE_ROOT),
                    &scene.target,
                    (0, 0),
                    true,
                )?;
                ensure!(
                    scene.revision == UNWRITTEN_SCENE || current == scene.revision,
                    "first notebook scene changed before typing"
                );
                pulse()?;
            }
            let primary = self.keyboard.borrow_mut().key_cmd_body();
            let release = self.keyboard.borrow_mut().release_all();
            primary?;
            release?;
            pulse()
        });
        let mut released = false;
        let closing = lease.keyboard_input(prepare, |pulse: &mut dyn FnMut() -> Result<()>| {
            let installed = matches!(self.pin.as_ref(), OutputPin::Installed(_));
            let result = (|| -> Result<()> {
                for (ch, start) in text_characters_with_start(&text, installed) {
                    pulse()?;
                    self.pin.current()?;
                    // The next iteration checks input before another character.
                    // For the last one, step checks input after key cleanup.
                    let mut keyboard = self.keyboard.borrow_mut();
                    if start {
                        keyboard.start_keypresses()?;
                    }
                    keyboard.character_to_keypresses(ch, installed)?;
                }
                Ok(())
            })();
            let release = self.keyboard.borrow_mut().release_all();
            result?;
            release?;
            released = true;
            Ok(())
        });
        if released {
            lease.after_text_release(closing)?;
        } else {
            closing?;
        }
        Ok(Some(text))
    }
}

#[cfg(feature = "installed-resident-output")]
pub(in crate::workflow) mod saved_reader {
    use super::*;
    use crate::device::{
        native_page,
        native_text::{self, NativeText},
    };
    use nix::{
        errno::Errno,
        sys::inotify::{AddWatchFlags as Event, InitFlags, Inotify},
    };

    pub(super) struct Watch {
        scene: SceneEvents,
        owner: crate::workflow::history::Owner,
        runtime: RuntimeIdentity,
        baseline: Option<String>,
        previous: Option<NativeText>,
        first_notebook: bool,
        shared_target: Option<crate::device::stock_reader::Selection>,
    }

    #[derive(Debug)]
    pub(in crate::workflow) struct WatchSetupUnavailable;

    impl std::fmt::Display for WatchSetupUnavailable {
        fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            f.write_str("Cannot watch the notebook for a saved scene")
        }
    }

    pub(in crate::workflow) struct SceneEvents {
        events: Inotify,
        path: PathBuf,
        retry: bool,
        lost: bool,
        follow_replacement: bool,
        replacement_pending: bool,
    }

    impl SceneEvents {
        pub(in crate::workflow) fn new(path: PathBuf) -> Result<Self> {
            let events = Inotify::init(InitFlags::IN_NONBLOCK | InitFlags::IN_CLOEXEC)?;
            events.add_watch(
                path.parent().context("Reader save directory unavailable")?,
                Event::IN_ONLYDIR
                    | Event::IN_DONT_FOLLOW
                    | Event::IN_CLOSE_WRITE
                    | Event::IN_MOVED_TO
                    | Event::IN_MOVED_FROM
                    | Event::IN_DELETE
                    | Event::IN_DELETE_SELF
                    | Event::IN_MOVE_SELF,
            )?;
            Ok(Self {
                events,
                path,
                retry: false,
                lost: false,
                follow_replacement: false,
                replacement_pending: false,
            })
        }

        /// The blank preset watches the notebook before stock assigns a new
        /// page ID. Its caller rechecks the full saved baseline before typing.
        pub(in crate::workflow) fn select_created_sibling(&mut self, path: &Path) -> Result<()> {
            ensure!(
                path != self.path.as_path() && path.parent() == self.path.parent(),
                "New conversation scene is outside the watched notebook"
            );
            self.path = path.to_owned();
            self.drain()?;
            Ok(())
        }

        fn drain(&mut self) -> Result<bool> {
            ensure!(!self.lost, "Reader save event continuity lost");
            let event = crate::device::stock_reader::drain_save_events(
                &self.events,
                |event| event.name.as_deref() == self.path.file_name(),
                self.follow_replacement,
            );
            self.lost = event.is_err();
            let event = event?;
            if let Some(saved) = event {
                self.replacement_pending = !saved;
            }
            Ok(event == Some(true))
        }

        pub(in crate::workflow) fn strict_prewrite(&mut self) -> Result<()> {
            self.follow_replacement = false;
            ensure!(!self.replacement_pending, "Reader save scene was removed");
            Ok(())
        }

        /// After input is complete the editor may retire the old scene before
        /// installing the new one. Removal alone is never evidence of a save.
        pub(in crate::workflow) fn submitted_save_ready(&mut self) -> Result<bool> {
            self.follow_replacement = true;
            self.ready()
        }

        /// A clear or keyboard edit may already be saved when we regain control.
        /// Sample immediately unless the editor is between files. Discard a
        /// racing read (including a missing file) and let the save wake us.
        pub(in crate::workflow) fn sample_after_input<T>(
            &mut self,
            read: impl FnOnce() -> Result<T>,
        ) -> Result<Option<T>> {
            self.submitted_save_ready()?;
            if self.replacement_pending {
                return Ok(None);
            }
            let snapshot = read();
            if self.stable()? {
                snapshot.map(Some)
            } else {
                Ok(None)
            }
        }

        pub(in crate::workflow) fn ready(&mut self) -> Result<bool> {
            let saved = self.drain()?;
            let retry = std::mem::take(&mut self.retry);
            Ok(!self.replacement_pending && (retry || saved))
        }

        pub(in crate::workflow) fn stable(&mut self) -> Result<bool> {
            self.retry = self.drain()?;
            Ok(!self.replacement_pending && !self.retry)
        }

        pub(in crate::workflow) fn wait_for_save(
            &mut self,
            deadline: Instant,
            progress: &mut dyn FnMut() -> Result<()>,
        ) -> Result<()> {
            use nix::poll::{poll, PollFd, PollFlags, PollTimeout};
            use std::os::fd::AsFd;

            // The save wakes poll immediately. The usual input cadence is only
            // for cancellation and service health while the file is quiet.
            loop {
                progress()?;
                let remaining = deadline
                    .checked_duration_since(Instant::now())
                    .context("Reader question save deadline expired")?;
                if self.ready()? {
                    return Ok(());
                }
                let tick = remaining.min(crate::device::request_input::INPUT_POLL_INTERVAL);
                let mut fd = [PollFd::new(self.events.as_fd(), PollFlags::POLLIN)];
                match poll(&mut fd, PollTimeout::try_from(tick)?) {
                    Ok(0) | Err(Errno::EINTR) => (),
                    Ok(_) => ensure!(
                        fd[0].revents() == Some(PollFlags::POLLIN),
                        "Reader question save watch lost"
                    ),
                    Err(error) => return Err(error.into()),
                }
            }
        }
    }

    fn current_session(runtime: &RuntimeIdentity) -> Result<String> {
        let session = format!("{}:{}", runtime.pid, runtime.start_ticks);
        ensure!(
            std::fs::read_to_string("/proc/sys/kernel/random/boot_id")?.trim()
                == runtime.boot.to_string()
                && native_page::session_matches(Path::new("/proc"), &session)?,
            "Reader save runtime changed"
        );
        Ok(session)
    }

    fn current_owner(runtime: &RuntimeIdentity) -> Result<crate::workflow::history::Owner> {
        let session = current_session(runtime)?;
        native_page::observed_owner(
            Path::new(NATIVE_ROOT),
            Path::new("/home/root/.config/remarkable/xochitl.conf"),
            session,
        )
    }

    pub(in crate::workflow) fn draft_scene(
        runtime: &RuntimeIdentity,
        target: &ReaderFacts,
    ) -> Result<(SourceObservation, Vec<u8>)> {
        let owner = current_owner(runtime)?;
        ensure!(
            owner.document == target.page().document.to_string()
                && owner.page == target.page().page.to_string(),
            "Reader draft is no longer on the captured page"
        );
        let scene = NativeOutputBackend::page_file(target)?;
        let current = SourceObservation {
            document: stored(target.page().document),
            page: stored(target.page().page),
            session: runtime_session(runtime),
            visit: owner.visit.clone(),
            content_revision: Some(crate::storage::digest(&scene)),
            order_revision: None,
            capability_revision: hex(&runtime.profile_sha256),
            evidence_procedure: "installed-saved-draft-v1".into(),
        };
        ensure!(
            current_owner(runtime)? == owner,
            "Reader draft visit changed"
        );
        Ok((current, scene))
    }

    enum SaveScope {
        CurrentVisit,
        OriginalPage,
    }

    impl Watch {
        pub(super) fn bind_reused_scene(
            &mut self,
            live: &SourceObservation,
            opened: crate::device::stock_reader::Selection,
        ) -> Result<()> {
            ensure!(
                self.owner.visit == live.visit
                    && self.baseline == live.content_revision
                    && self.previous.is_some(),
                "Shared Reader page changed before observation"
            );
            self.shared_target = Some(opened);
            Ok(())
        }

        pub(super) fn new(
            runtime: &RuntimeIdentity,
            target: &ReaderFacts,
            fresh_revision: Option<&str>,
            first_notebook: bool,
        ) -> Result<Self> {
            let owner = current_owner(runtime)?;
            ensure!(
                owner.document == target.page().document.to_string()
                    && owner.page == target.page().page.to_string(),
                "Reader save target is not the open page"
            );
            let mut scene = SceneEvents::new(NativeOutputBackend::page_path(target))
                .context(WatchSetupUnavailable)?;
            let (baseline, previous) =
                baseline(&scene.path, (0, 0), fresh_revision, first_notebook)?;
            ensure!(
                ((baseline.is_some() && previous.is_none()) || !scene.drain()?)
                    && current_owner(runtime)? == owner,
                "Reader save baseline or visit changed before typing"
            );
            Ok(Self {
                scene,
                owner,
                runtime: runtime.clone(),
                baseline,
                previous,
                first_notebook,
                shared_target: None,
            })
        }

        fn read_scene(
            &self,
            expected: SavedText<'_>,
            scope: SaveScope,
        ) -> Result<Option<(String, NativeText)>> {
            let check_owner = || -> Result<()> {
                match scope {
                    SaveScope::CurrentVisit => ensure!(
                        current_owner(&self.runtime)? == self.owner,
                        "Reader save visit changed"
                    ),
                    // Navigation can flush the original page after focus moves.
                    // Its path and baseline were bound before the first key.
                    SaveScope::OriginalPage => ensure!(
                        current_session(&self.runtime)? == self.owner.session,
                        "Reader save session changed"
                    ),
                }
                Ok(())
            };
            check_owner()?;
            let observed = read_revision_at(
                &self.scene.path,
                (0, 0),
                self.baseline.as_deref(),
                self.previous.as_ref(),
                expected,
                self.first_notebook,
                2,
            )?;
            check_owner()?;
            Ok(observed)
        }
    }

    pub(super) fn baseline(
        path: &Path,
        owner: (u32, u32),
        fresh_revision: Option<&str>,
        first_notebook: bool,
    ) -> Result<(Option<String>, Option<NativeText>)> {
        let unwritten = fresh_revision == Some(UNWRITTEN_SCENE);
        let scene = NativeOutputBackend::read_native_asset(path, SCENE_LIMIT, owner, unwritten)?;
        if unwritten {
            let Some(scene) = scene else {
                return Ok((None, None));
            };
            ensure!(first_notebook, "new Reader scene appeared before typing");
            ensure!(
                native_text::recognizes_empty_scene(&scene)?,
                "new Reader scene is not empty"
            );
            return Ok((Some(crate::storage::digest(&scene)), None));
        }
        let scene = scene.context("Reader scene baseline missing")?;
        let revision = crate::storage::digest(&scene);
        if let Some(expected) = fresh_revision {
            ensure!(
                revision == expected
                    && if first_notebook {
                        native_text::recognizes_empty_scene(&scene)?
                    } else {
                        native_text::recognizes_ink_only(&scene)?
                    },
                "Reader save baseline differs from the new page binding"
            );
            return Ok((Some(revision), None));
        }
        let previous = native_text::read(&scene)?;
        ensure!(
            previous
                .text()
                .split_once("\n\n")
                .is_some_and(|(title, _)| title == crate::conversation_layout::CONVERSATION_TITLE),
            "Reader save baseline has no unified conversation title"
        );
        Ok((Some(revision), Some(previous)))
    }

    #[cfg(test)]
    fn read_revision(
        path: &Path,
        owner: (u32, u32),
        baseline: Option<&str>,
        previous: Option<&NativeText>,
        expected: &str,
        first_notebook: bool,
    ) -> Result<Option<String>> {
        Ok(read_revision_at(
            path,
            owner,
            baseline,
            previous,
            SavedText::Exact(expected),
            first_notebook,
            2,
        )?
        .map(|(revision, _)| revision))
    }

    #[derive(Clone, Copy)]
    pub(in crate::workflow) enum SavedText<'a> {
        Exact(&'a str),
        // After the final key release the next edit can share the answer save.
        SubmittedReply(&'a str),
        FirstSharedReply(&'a str),
    }

    #[derive(Debug)]
    pub(in crate::workflow) struct InexactSave;

    impl std::fmt::Display for InexactSave {
        fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            f.write_str("Saved scene does not match the complete exchange")
        }
    }

    pub(in crate::workflow) fn read_revision_at(
        path: &Path,
        owner: (u32, u32),
        baseline: Option<&str>,
        previous: Option<&NativeText>,
        expected: SavedText<'_>,
        first_notebook: bool,
        before_paragraphs: usize,
    ) -> Result<Option<(String, NativeText)>> {
        let Some(bytes) =
            NativeOutputBackend::read_native_asset(path, SCENE_LIMIT, owner, baseline.is_none())?
        else {
            return Ok(None);
        };
        let revision = crate::storage::digest(&bytes);
        if baseline == Some(revision.as_str()) {
            return Ok(None);
        }
        let mut saved = match native_text::read(&bytes) {
            Ok(saved) => saved,
            Err(_)
                if first_notebook
                    && native_text::recognizes_empty_scene(&bytes).unwrap_or(false) =>
            {
                return Ok(None);
            }
            Err(error) => return Err(error),
        };
        let expected = match expected {
            SavedText::Exact(text) => text,
            SavedText::SubmittedReply(text) | SavedText::FirstSharedReply(text) => {
                let complete = previous.map_or(0, scene_characters) + text.chars().count();
                TopInsertion::Draft.project(&mut saved, complete)?;
                text
            }
        };
        Ok(
            matches_reader_save(previous, &saved, expected, false, before_paragraphs)
                .context(InexactSave)?
                .then_some((revision, saved)),
        )
    }

    pub(in crate::workflow) fn scene_characters(page: &NativeText) -> usize {
        page.paragraphs
            .iter()
            .map(|p| p.characters.len() + 1)
            .sum::<usize>()
            .saturating_sub(1)
    }

    // Number of paragraphs before the insertion. Drafts occupy the blank
    // line under the title. Rendered exchanges start on the following line.
    #[derive(Clone, Copy)]
    pub(in crate::workflow) enum TopInsertion {
        Draft = 1,
        Exchange = 2,
    }

    impl TopInsertion {
        // Project only in memory. Callers compare the full original scene or
        // its fingerprint, retaining the actual file digest.
        pub(in crate::workflow) fn project(
            self,
            saved: &mut NativeText,
            complete: usize,
        ) -> Result<()> {
            let mut extra = scene_characters(saved).saturating_sub(complete);
            if extra == 0 {
                return Ok(());
            }
            let [title, spacer, _, ..] = saved.paragraphs.as_slice() else {
                anyhow::bail!("Saved reply heading absent");
            };
            ensure!(
                title
                    .characters
                    .iter()
                    .map(|c| c.value)
                    .eq(crate::conversation_layout::CONVERSATION_TITLE.chars())
                    && (matches!(self, Self::Draft) || spacer.characters.is_empty()),
                "Saved reply heading changed"
            );
            let start = self as usize;
            for (lines, paragraph) in saved.paragraphs[start..].iter_mut().enumerate() {
                if extra <= paragraph.characters.len() {
                    paragraph.characters.drain(..extra);
                    saved.paragraphs.drain(start..start + lines);
                    return Ok(());
                }
                extra -= paragraph.characters.len() + 1;
            }
            anyhow::bail!("Saved reply has no conversation body")
        }

        pub(in crate::workflow) fn read(
            self,
            previous: &NativeText,
            saved: &NativeText,
        ) -> Result<String> {
            let text = saved.text();
            Ok(
                reader_insertion(previous, saved, &text, None, true, self as usize)?
                    .context("Saved stock insertion absent")?
                    .to_owned(),
            )
        }
    }

    // Compare the complete saved page with its pre-render state. A matching
    // answer elsewhere in the old history does not establish a new exchange.
    #[cfg(test)]
    fn matches_saved_exchange(
        previous: Option<&NativeText>,
        saved: &NativeText,
        expected: &str,
    ) -> Result<bool> {
        matches_reader_save(previous, saved, expected, false, 2)
    }

    fn matches_reader_save(
        previous: Option<&NativeText>,
        saved: &NativeText,
        expected: &str,
        allow_mid_paragraph: bool,
        before_paragraphs: usize,
    ) -> Result<bool> {
        let text = saved.text();
        let Some(previous) = previous else {
            ensure!(expected.starts_with(&text), "Reader save text differs");
            return Ok(text == expected);
        };
        Ok(reader_insertion(
            previous,
            saved,
            &text,
            Some(expected),
            allow_mid_paragraph,
            before_paragraphs,
        )?
        .is_some())
    }

    fn reader_insertion<'a>(
        previous: &NativeText,
        saved: &NativeText,
        text: &'a str,
        expected: Option<&str>,
        allow_mid_paragraph: bool,
        before_paragraphs: usize,
    ) -> Result<Option<&'a str>> {
        let before = previous.text();
        let (_, mut history) = before
            .split_once('\n')
            .filter(|(_, rest)| rest.starts_with('\n'))
            .context("Reader save title or input line absent")?;
        for _ in 1..before_paragraphs {
            history = history
                .split_once('\n')
                .context("Saved question paragraph missing")?
                .1;
        }
        if history.is_empty() {
            // A title-only baseline has no earlier exchanges to order.
            let added = text
                .strip_prefix(&before)
                .filter(|added| expected.is_none_or(|expected| expected.starts_with(*added)))
                .context("Reader save changed the submitted text")?;
            ensure!(
                crate::workflow::history::preserves_prior(previous, saved),
                "Reader save changed the prior scene"
            );
            return Ok(expected
                .is_none_or(|expected| added == expected)
                .then_some(added));
        }
        // A distinct exchange must precede older history. The same watch and
        // original baseline also witness cumulative saves of this exchange.
        let title = &before[..before.len() - history.len()];
        let (heading_paragraphs, older_paragraphs) = previous
            .paragraphs
            .split_at_checked(before_paragraphs)
            .context("Reader save header paragraphs absent")?;
        let added = text
            .strip_prefix(title)
            .and_then(|body| body.strip_suffix(history))
            .context("Reader save changed earlier conversation text")?;
        ensure!(
            expected.is_none_or(|expected| expected.starts_with(added))
                && saved.root_layout == previous.root_layout
                && saved.scene_records == previous.scene_records
                && saved.paragraphs.starts_with(heading_paragraphs),
            "Reader save changed the submitted exchange or the prior scene"
        );
        if expected.is_some_and(|expected| added != expected) {
            return Ok(None);
        }
        let old_formatting_preserved = if added.ends_with('\n') {
            saved.paragraphs.ends_with(older_paragraphs)
        } else if allow_mid_paragraph {
            // A partial save can share its last line with the original
            // input line or the first line of the previous exchange.
            saved
                .paragraphs
                .len()
                .checked_sub(older_paragraphs.len())
                .and_then(|start| saved.paragraphs[start..].split_first())
                .zip(older_paragraphs.split_first())
                .is_some_and(|((first, rest), (old_first, old_rest))| {
                    first.style == old_first.style
                        && first.characters.ends_with(&old_first.characters)
                        && rest == old_rest
                })
        } else {
            false
        };
        ensure!(
            old_formatting_preserved,
            "Reader save changed earlier paragraph formatting"
        );
        Ok(Some(added))
    }

    impl ReaderSaveObservation for Watch {
        fn prior_transcript(&self) -> Option<String> {
            self.previous.as_ref().map(NativeText::text)
        }

        fn verify_prewrite(&mut self) -> Result<()> {
            self.scene.strict_prewrite()?;
            let revision = self
                .baseline
                .as_deref()
                .context("Reader scene baseline missing")?;
            ensure!(
                !self.scene.ready()? && current_owner(&self.runtime)? == self.owner,
                "upgraded Reader scene changed"
            );
            let bytes = NativeOutputBackend::read_native_asset(
                &self.scene.path,
                SCENE_LIMIT,
                (0, 0),
                false,
            )?
            .context("upgraded Reader scene absent")?;
            ensure!(
                crate::storage::digest(&bytes) == revision
                    && self.scene.stable()?
                    && current_owner(&self.runtime)? == self.owner,
                "upgraded Reader scene changed"
            );
            Ok(())
        }

        fn check_prefix(&mut self, expected: &str) -> Result<bool> {
            // This is a nonblocking read of the title we already submitted.
            self.scene.follow_replacement = true;
            self.scene.drain()?;
            if self.scene.replacement_pending {
                return Ok(false);
            }
            let snapshot = self.read_scene(SavedText::Exact(expected), SaveScope::CurrentVisit);
            Ok(self.scene.stable()? && snapshot?.is_some())
        }

        fn question_input(&mut self, expected: &str) -> Result<Option<ReaderReplySave>> {
            // A completed save may already have been observed by the prefix
            // listener. Check the stable current file without waiting for an event.
            self.scene.follow_replacement = true;
            self.scene.drain()?;
            if self.scene.replacement_pending {
                return Ok(None);
            }
            let snapshot =
                self.read_scene(SavedText::SubmittedReply(expected), SaveScope::CurrentVisit);
            if !self.scene.stable()? {
                return Ok(None);
            }
            snapshot?
                .map(|(revision, page)| {
                    self.saved_reply(
                        revision,
                        page,
                        Some(crate::conversation::selected_reviewed_save::INSTALLED_SAVED_DRAFT),
                    )
                })
                .transpose()
        }

        fn confirm_question(
            &mut self,
            expected: &str,
            deadline: Instant,
            progress: &mut dyn FnMut() -> Result<()>,
        ) -> Result<()> {
            self.confirm_scene(SavedText::Exact(expected), deadline, progress)
                .map(|_| ())
        }

        fn confirm_writer_draft(
            &mut self,
            expected: &str,
            deadline: Instant,
            progress: &mut dyn FnMut() -> Result<()>,
        ) -> Result<Option<ReaderReplySave>> {
            let (revision, page) =
                self.confirm_scene(SavedText::SubmittedReply(expected), deadline, progress)?;
            let procedure = if self.previous.is_some() {
                crate::conversation::INSTALLED_REUSED_READBACK
            } else {
                crate::conversation::INSTALLED_FIRST_COMPOSER_READBACK
            };
            self.saved_reply(revision, page, Some(procedure)).map(Some)
        }

        fn confirm_saved_prefix(
            &mut self,
            expected: &str,
            deadline: Instant,
            progress: &mut dyn FnMut() -> Result<()>,
        ) -> Result<Option<ReaderReplySave>> {
            let (revision, page) =
                self.confirm_scene(SavedText::Exact(expected), deadline, progress)?;
            self.saved_reply(revision, page, None).map(Some)
        }

        fn observe(&mut self, expected: &str) -> Result<Option<SourceObservation>> {
            Ok(self
                .observe_current_prefix(expected)?
                .map(|save| save.observation))
        }

        fn observe_current_prefix(&mut self, expected: &str) -> Result<Option<ReaderReplySave>> {
            self.read_saved(SavedText::Exact(expected), SaveScope::CurrentVisit)
        }

        fn observe_original_prefix(&mut self, expected: &str) -> Result<Option<ReaderReplySave>> {
            self.read_saved(SavedText::Exact(expected), SaveScope::OriginalPage)
        }

        fn recheck_on_handoff(&mut self) {
            self.scene.retry = true;
        }

        fn observe_released(
            &mut self,
            expected: &str,
            shared_answer: bool,
        ) -> Result<Option<(ReaderReplySave, bool)>> {
            let text = if shared_answer && self.shared_target.is_none() {
                ensure!(
                    self.first_notebook && self.previous.is_none(),
                    "Shared first answer requires a fresh notebook page"
                );
                SavedText::FirstSharedReply(expected)
            } else {
                SavedText::SubmittedReply(expected)
            };
            let Some(mut save) = self.read_saved(text, SaveScope::OriginalPage)? else {
                return Ok(None);
            };
            // The original visit authorized the keys. A different foreground
            // page cannot supply either the saved order or the next listener.
            if let Some(opened) = &self.shared_target {
                crate::device::stock_reader::Notebook::installed()?
                    .for_typed_reply()
                    .check_saved_target(opened)?;
                if shared_answer {
                    save = save.on_reused_page(opened)?;
                }
            }
            let here = current_owner(&self.runtime).is_ok_and(|owner| owner == self.owner);
            if !here {
                if self.shared_target.is_none() {
                    // A deleted page can leave its old scene file behind.
                    check_saved_page(Path::new(NATIVE_ROOT), &self.owner, (0, 0))?;
                }
                current_session(&self.runtime)?;
            }
            Ok(Some((save, here)))
        }
    }

    fn check_saved_page(
        root: &Path,
        owner: &crate::workflow::history::Owner,
        file_owner: (u32, u32),
    ) -> Result<()> {
        let read = |suffix: &str| -> Result<_> {
            let path = root.join(format!("{}.{suffix}", owner.document));
            let data =
                NativeOutputBackend::read_native_asset(&path, 1024 * 1024, file_owner, false)?
                    .context("Original document metadata missing")?;
            Ok(crate::config::inspection::strict_json(&data)?)
        };
        let metadata = read("metadata")?;
        ensure!(
            metadata["type"] == "DocumentType"
                && metadata["deleted"] != true
                && metadata["parent"] != "trash"
                && native_page::saved_page_order(&read("content")?)?
                    .iter()
                    .filter(|(_, id)| *id == owner.page)
                    .count()
                    == 1,
            "Original Reader page is no longer present"
        );
        Ok(())
    }

    impl Watch {
        fn confirm_scene(
            &mut self,
            expected: SavedText<'_>,
            deadline: Instant,
            progress: &mut dyn FnMut() -> Result<()>,
        ) -> Result<(String, NativeText)> {
            self.scene.follow_replacement = true;
            loop {
                progress()?;
                crate::workflow::resident_request::before(
                    deadline,
                    "Conversation page save deadline expired",
                )?;
                self.scene.drain()?;
                if self.scene.replacement_pending {
                    self.scene.wait_for_save(deadline, progress)?;
                    continue;
                }
                let snapshot = self.read_scene(expected, SaveScope::CurrentVisit);
                if !self.scene.stable()? {
                    continue;
                }
                if let Some(saved) = snapshot? {
                    progress()?;
                    return Ok(saved);
                }
                self.scene.wait_for_save(deadline, progress)?;
            }
        }

        fn read_saved(
            &mut self,
            expected: SavedText<'_>,
            scope: SaveScope,
        ) -> Result<Option<ReaderReplySave>> {
            if !self.scene.submitted_save_ready()? {
                return Ok(None);
            }
            let procedure = match expected {
                SavedText::Exact(_) => None,
                SavedText::SubmittedReply(_) => {
                    Some(crate::conversation::INSTALLED_SUBMITTED_READBACK)
                }
                SavedText::FirstSharedReply(_) => {
                    Some(crate::conversation::INSTALLED_FIRST_COMPOSER_READBACK)
                }
            };
            let readback = self.read_scene(expected, scope);
            if !self.scene.stable()? {
                return Ok(None);
            }
            let (revision, page) = match readback {
                Ok(Some(saved)) => saved,
                Ok(None) => return Ok(None),
                // A partial reply and an early draft cannot be split yet.
                // Only a new save event can advance this observation.
                Err(error) if procedure.is_some() && error.is::<InexactSave>() => return Ok(None),
                Err(error) => return Err(error),
            };
            self.saved_reply(revision, page, procedure).map(Some)
        }

        fn saved_reply(
            &self,
            revision: String,
            page: NativeText,
            procedure: Option<&str>,
        ) -> Result<ReaderReplySave> {
            let observation = SourceObservation {
                document: self.owner.document.parse()?,
                page: self.owner.page.parse()?,
                session: format!("{}:{}", self.runtime.boot, self.owner.session),
                visit: self.owner.visit.clone(),
                content_revision: Some(revision),
                order_revision: None,
                capability_revision: hex(&self.runtime.profile_sha256),
                evidence_procedure: if let Some(procedure) = procedure {
                    procedure
                } else if self.previous.is_some() {
                    "installed-quiet-reused-scene-exact-readback-v1"
                } else {
                    "installed-quiet-fresh-scene-exact-readback-v1"
                }
                .into(),
            };
            Ok(ReaderReplySave {
                observation,
                baseline: Some(page),
            })
        }
    }

    #[cfg(test)]
    #[test]
    fn first_stock_result_keeps_the_saved_heading_and_ink() -> Result<()> {
        let paragraph = |text: &str, style| native_text::Paragraph {
            style,
            characters: text
                .chars()
                .map(|value| native_text::Character {
                    value,
                    bold: style != 0,
                    italic: false,
                })
                .collect(),
        };
        let mut heading = native_text::read(include_bytes!(
            "../../../tests/fixtures/native-history/ink-before.rm"
        ))?;
        let title = crate::conversation_layout::CONVERSATION_TITLE;
        heading.paragraphs = vec![paragraph(title, 1), paragraph("", 0), paragraph("", 0)];
        for body in [
            "Q: What is this?\n\nA: A circle.",
            "I couldn't read the request.",
            "Draft: A short note.",
        ] {
            let mut saved = heading.clone();
            saved.paragraphs.truncate(2);
            saved
                .paragraphs
                .extend(body.split('\n').map(|line| paragraph(line, 0)));
            assert!(matches_saved_exchange(Some(&heading), &saved, body)?);

            let mut edited = saved.clone();
            edited.paragraphs[0].style = 0;
            assert!(matches_saved_exchange(Some(&heading), &edited, body).is_err());

            edited = saved.clone();
            edited.scene_records.push(vec![0]);
            assert!(matches_saved_exchange(Some(&heading), &edited, body).is_err());

            saved.paragraphs.insert(2, paragraph(title, 1));
            assert!(matches_saved_exchange(Some(&heading), &saved, body).is_err());
        }
        Ok(())
    }

    #[cfg(test)]
    #[test]
    fn reused_reader_save_preserves_the_whole_prior_scene() -> Result<()> {
        use std::os::unix::fs::DirBuilderExt;

        let before_bytes = include_bytes!("../../../tests/fixtures/native-history/ink-before.rm");
        let appended_bytes =
            include_bytes!("../../../tests/fixtures/native-history/ink-applied.rm");
        let added = "Q: REM15?\n\nA: a+b=c; x^2 +/- 1.\n---\n";
        let root = std::env::temp_dir().join(format!("reader-reused-scene-{}", Uuid::new_v4()));
        std::fs::DirBuilder::new().mode(0o700).create(&root)?;
        let path = root.join("page.rm");
        let result = (|| {
            let metadata = std::fs::metadata(&root)?;
            let owner = (metadata.uid(), metadata.gid());
            std::fs::write(&path, before_bytes)?;
            // Use the captured scene as the witness baseline. The source
            // fixture predates the unified heading used by live admission.
            let revision = crate::storage::digest(before_bytes);
            let before = native_text::read(before_bytes)?;
            assert!(
                read_revision(&path, owner, Some(&revision), Some(&before), added, false)?
                    .is_none()
            );
            std::fs::write(&path, appended_bytes)?;
            assert!(
                read_revision(&path, owner, Some(&revision), Some(&before), added, false).is_err()
            );
            assert_eq!(std::fs::read(&path)?, appended_bytes.as_slice());

            // The first save of a question can already include the next draft.
            use crate::workflow::orchestrator::stock_reader::staged_question_scene;
            let title = crate::conversation_layout::CONVERSATION_TITLE;
            let history = "Q: Old question\n\nA: Earlier answer\n";
            let question = "Q: New question\n";
            let prior = staged_question_scene(&format!("{title}\n\n{history}"));
            let prior_revision = crate::storage::digest(&prior);
            let prior = native_text::read(&prior)?;
            let raw = staged_question_scene(&format!("{title}\nNext draft\n{question}{history}"));
            std::fs::write(&path, &raw)?;
            let (revision, composer) = read_revision_at(
                &path,
                owner,
                Some(&prior_revision),
                Some(&prior),
                SavedText::SubmittedReply(question),
                false,
                2,
            )?
            .context("Question and unsent draft must share a composer readback")?;
            assert_eq!(revision, crate::storage::digest(&raw));
            assert_eq!(composer.text(), format!("{title}\n\n{question}{history}"));

            // A late scene alone is insufficient when the page was deleted.
            let target = crate::workflow::history::Owner {
                document: Uuid::new_v4().to_string(),
                page: Uuid::new_v4().to_string(),
                visit: "1:2".into(),
                session: "17:2".into(),
            };
            std::fs::write(
                root.join(format!("{}.metadata", target.document)),
                br#"{"type":"DocumentType"}"#,
            )?;
            let table = root.join(format!("{}.content", target.document));
            for deleted in [0, 1] {
                let row = serde_json::json!({
                    "id": target.page, "idx": {"value": "a"}, "deleted": {"value": deleted}
                });
                let content = serde_json::json!({"cPages": {"pages": [row]}});
                std::fs::write(&table, serde_json::to_vec(&content)?)?;
                assert_eq!(
                    check_saved_page(&root, &target, owner).is_ok(),
                    deleted == 0
                );
            }
            Ok::<_, anyhow::Error>(())
        })();
        std::fs::remove_dir_all(&root)?;
        result?;

        let before = native_text::read(before_bytes)?;
        let applied = native_text::read(appended_bytes)?;
        let inserted =
            &applied.paragraphs[before.paragraphs.len() - 1..applied.paragraphs.len() - 1];
        let mut partial = before.clone();
        partial
            .paragraphs
            .splice(2..2, inserted[..2].iter().cloned());
        assert!(!matches_saved_exchange(Some(&before), &partial, added)?);
        assert!(matches_saved_exchange(
            Some(&before),
            &partial,
            "Q: REM15?\n\n"
        )?);

        let mut newest = before.clone();
        newest.paragraphs.splice(2..2, inserted.iter().cloned());
        assert!(matches_saved_exchange(Some(&before), &newest, added)?);
        assert!(matches_saved_exchange(Some(&before), &newest, "Q: Another question\n").is_err());
        let mut edited = newest.clone();
        edited.paragraphs[2 + inserted.len()].style ^= 1;
        assert!(matches_saved_exchange(Some(&before), &edited, added).is_err());
        let mut edited = newest.clone();
        edited.paragraphs[2 + inserted.len()..]
            .iter_mut()
            .find(|paragraph| !paragraph.characters.is_empty())
            .context("older exchange fixture has no text")?
            .characters
            .clear();
        assert!(matches_saved_exchange(Some(&before), &edited, added).is_err());
        let mut edited = newest.clone();
        edited.scene_records.pop();
        assert!(matches_saved_exchange(Some(&before), &edited, added).is_err());
        let mut moved = newest;
        moved.root_layout.push(1);
        assert!(matches_saved_exchange(Some(&before), &moved, added).is_err());

        let mut title_only = before.clone();
        title_only.paragraphs.truncate(3);
        title_only.paragraphs[2].characters.clear();
        assert!(matches_saved_exchange(
            None,
            &title_only,
            &title_only.text()
        )?);
        let mut first_exchange = title_only.clone();
        first_exchange
            .paragraphs
            .splice(2..2, inserted.iter().cloned());
        assert!(matches_saved_exchange(
            Some(&title_only),
            &first_exchange,
            added
        )?);

        assert!(!matches_saved_exchange(
            Some(&first_exchange),
            &first_exchange,
            added
        )?);
        let mut repeated_exchange = first_exchange.clone();
        repeated_exchange
            .paragraphs
            .splice(2..2, inserted.iter().cloned());
        assert!(matches_saved_exchange(
            Some(&first_exchange),
            &repeated_exchange,
            added
        )?);
        Ok(())
    }

    #[cfg(test)]
    #[test]
    fn reader_first_scene_save_requires_exact_text_and_cannot_turn_a_deletion_into_a_blank(
    ) -> Result<()> {
        let root = std::env::temp_dir().join(format!("reader-first-scene-{}", Uuid::new_v4()));
        std::fs::create_dir(&root)?;
        let path = root.join("page.rm");
        let root_metadata = std::fs::metadata(&root)?;
        let owner = (root_metadata.uid(), root_metadata.gid());
        let run = (|| {
            let mut events = SceneEvents::new(path.clone())?;
            let (revision, previous) = baseline(&path, owner, Some(UNWRITTEN_SCENE), false)?;
            assert!(revision.is_none() && previous.is_none());
            assert!(read_revision(&path, owner, None, None, "Saved Reader text", false)?.is_none());
            assert!(baseline(&path, owner, None, false).is_err());

            // A late empty save becomes the first request's baseline, not a completed answer.
            std::fs::write(&path, EMPTY_FIRST_SCENE)?;
            let empty_revision = crate::storage::digest(EMPTY_FIRST_SCENE);
            assert!(baseline(&path, owner, Some(UNWRITTEN_SCENE), false).is_err());
            assert_eq!(
                baseline(&path, owner, Some(UNWRITTEN_SCENE), true)?.0,
                Some(empty_revision.clone())
            );
            assert_eq!(
                baseline(&path, owner, Some(&empty_revision), true)?.0,
                Some(empty_revision)
            );
            assert!(read_revision(&path, owner, None, None, "Saved Reader text", true)?.is_none());
            assert!(read_revision(&path, owner, None, None, "Saved Reader text", false).is_err());

            let notebook = root.join("notebook");
            let document =
                remarkable_open_sdk::Uuid::parse("00000000-0000-0000-0000-000000000001").unwrap();
            let target =
                remarkable_open_sdk::Uuid::parse("00000000-0000-0000-0000-000000000002").unwrap();
            let facts = ReaderFacts::new(
                remarkable_open_sdk::PageKey {
                    document,
                    page: target,
                },
                vec![target],
            )
            .map_err(|error| anyhow::anyhow!("fixture page facts: {error:?}"))?;
            test_unwritten_notebook_revision(&notebook, &facts)?;
            let target_scene = NativeOutputBackend::scene_path(&notebook, &facts);
            let ink = include_bytes!("../../../tests/fixtures/notebook-ink/pens-small.rm");
            let typed = include_bytes!("../../../tests/fixtures/native-history/applied.rm");
            for occupied in [ink.as_slice(), typed.as_slice()] {
                std::fs::write(&target_scene, occupied)?;
                let error = test_observe_notebook_revision(&notebook, &facts)
                    .expect_err("saved content must refuse a first binding");
                assert!(error.is::<native_text::PageContainsContent>());
                assert!(baseline(&target_scene, owner, Some(UNWRITTEN_SCENE), true).is_err());
                assert!(baseline(
                    &target_scene,
                    owner,
                    Some(&crate::storage::digest(occupied)),
                    true,
                )
                .is_err());
                assert_eq!(std::fs::read(&target_scene)?, occupied);
            }

            let saved = include_bytes!("../../../tests/fixtures/native-history/applied.rm");
            let expected = native_text::read(saved)?.text();
            std::fs::write(&path, saved)?;
            assert!(events.ready()?);
            assert!(baseline(&path, owner, Some(UNWRITTEN_SCENE), false).is_err());
            assert_eq!(
                read_revision(&path, owner, None, None, &expected, false)?,
                Some(crate::storage::digest(saved))
            );
            assert!(read_revision(&path, owner, None, None, "Different text", false).is_err());
            assert!(events.stable()?);

            std::fs::remove_file(&path)?;
            assert!(events.ready().is_err());
            assert!(read_revision(
                &path,
                owner,
                Some(&crate::storage::digest(saved)),
                None,
                &expected,
                false
            )
            .is_err());
            assert!(baseline(&path, owner, None, false).is_err());
            std::os::unix::fs::symlink(root.join("missing.rm"), &path)?;
            assert!(baseline(&path, owner, Some(UNWRITTEN_SCENE), false).is_err());
            assert!(baseline(
                &root.join("missing/page.rm"),
                owner,
                Some(UNWRITTEN_SCENE),
                false
            )
            .is_err());
            Ok(())
        })();
        std::fs::remove_dir_all(root)?;
        run
    }

    #[cfg(test)]
    #[test]
    fn reader_save_events_ignore_neighbors_and_retry_target_changes() -> Result<()> {
        let root = std::env::temp_dir().join(format!("reader-save-events-{}", Uuid::new_v4()));
        let notebook = root.join("notebook");
        std::fs::create_dir_all(&notebook)?;
        let target = notebook.join("target.rm");
        let neighbor = notebook.join("neighbor.rm");
        let staged = notebook.join("atomic-save.tmp");
        let result = (|| {
            std::fs::write(&target, b"baseline")?;
            let mut events = SceneEvents::new(neighbor.clone())?;
            assert!(events
                .select_created_sibling(&root.join("other.rm"))
                .is_err());
            // The first close of the newly created page precedes the write baseline.
            std::fs::write(&target, b"new blank page")?;
            events.select_created_sibling(&target)?;
            assert!(!events.ready()?);
            std::fs::write(&neighbor, b"unrelated save")?;
            assert!(!events.ready()?);
            std::fs::write(&target, b"first save")?;
            assert!(events.ready()?);
            std::fs::write(&neighbor, b"unrelated save during the read")?;
            assert!(events.stable()?);

            std::fs::write(&target, b"another save")?;
            assert!(events.ready()?);
            std::fs::write(&staged, b"latest save")?;
            std::fs::rename(&staged, &target)?;
            assert!(!events.stable()?);
            assert!(events.ready()?, "target event must survive the final drain");
            assert!(events.stable()?);
            assert!(!events.ready()?);

            let end = Instant::now() + std::time::Duration::from_secs(2);
            let mut checks = 0;
            events.wait_for_save(end, &mut || {
                checks += 1;
                match checks {
                    1 => std::fs::write(&neighbor, b"still waiting for the question")?,
                    2 => std::fs::write(&target, b"saved question")?,
                    _ => (),
                }
                Ok(())
            })?;
            assert_eq!(checks, 2);
            assert!(events
                .wait_for_save(end, &mut || anyhow::bail!("user left the page"))
                .is_err());
            assert!(events
                .wait_for_save(Instant::now(), &mut || Ok(()))
                .is_err());

            let retired = notebook.join("old-target.rm");
            let mut prewrite = SceneEvents::new(target.clone())?;
            events.follow_replacement = true;
            // Stock may retire the old entry before installing its replacement.
            std::fs::rename(&target, &retired)?;
            std::fs::write(&staged, b"same batch replacement")?;
            std::fs::rename(&staged, &target)?;
            assert!(
                prewrite.ready().is_err(),
                "prewrite must refuse a replaced target"
            );
            assert!(events.ready()?);
            assert!(events.stable()?);

            // A prior pending readback must not survive removal of its target.
            std::fs::write(&target, b"updated scene")?;
            assert!(!events.stable()?);
            std::fs::remove_file(&target)?;
            assert!(!events.ready()?);
            assert!(!events.stable()?);
            std::fs::write(&neighbor, b"unrelated replacement")?;
            assert!(!events.ready()?);
            assert!(!events.stable()?);
            assert!(
                events.strict_prewrite().is_err(),
                "still missing after repeated checks"
            );
            events.follow_replacement = true;
            std::fs::write(&staged, b"next batch replacement")?;
            std::fs::rename(&staged, &target)?;
            assert!(events.ready()?);
            assert!(events.stable()?);
            assert_eq!(std::fs::read(&target)?, b"next batch replacement");

            std::fs::rename(&notebook, root.join("other-notebook"))?;
            assert!(events
                .ready()
                .unwrap_err()
                .to_string()
                .contains("continuity lost"));
            assert!(events.stable().is_err());
            Ok(())
        })();
        std::fs::remove_dir_all(root)?;
        result
    }
}

fn text_characters_with_start(
    text: &str,
    installed: bool,
) -> impl Iterator<Item = (char, bool)> + '_ {
    text.chars()
        .enumerate()
        .map(move |(index, ch)| (ch, !installed || index == 0))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(feature = "installed-resident-output")]
    #[test]
    fn stock_source_preflight_keeps_ordinary_refusals_request_scoped() -> Result<()> {
        use std::os::unix::fs::symlink;

        let root = std::env::temp_dir().join(format!("stock-source-preflight-{}", Uuid::new_v4()));
        std::fs::create_dir(&root)?;
        let result = (|| {
            let document =
                remarkable_open_sdk::Uuid::parse("00000000-0000-0000-0000-000000000001").unwrap();
            let page =
                remarkable_open_sdk::Uuid::parse("00000000-0000-0000-0000-000000000002").unwrap();
            let source =
                ReaderFacts::new(remarkable_open_sdk::PageKey { document, page }, vec![page])
                    .unwrap();
            test_unwritten_notebook_revision(&root, &source)?;
            let metadata = std::fs::metadata(&root)?;
            let owner = (metadata.uid(), metadata.gid());
            let read = || NativeOutputBackend::stock_source_scene(&root, &source, owner);
            let ordinary = || NativeOutputBackend::saved_notebook_neighbor(&root, owner, &source);
            assert!(read().unwrap_err().is::<StockSwipeBeforeDispatch>());
            assert!(ordinary()?, "an unwritten page can remain to the right");

            let table = root.join(format!("{document}.content"));
            let saved = std::fs::read(&table)?;
            let mut unsupported: serde_json::Value = serde_json::from_slice(&saved)?;
            unsupported["orientation"] = serde_json::json!("landscape");
            std::fs::write(&table, serde_json::to_vec(&unsupported)?)?;
            assert!(read().unwrap_err().is::<StockSwipeBeforeDispatch>());
            assert!(!ordinary()?);
            let mut lined: serde_json::Value = serde_json::from_slice(&saved)?;
            lined["cPages"]["pages"][0]["template"]["value"] = serde_json::json!("P Lines medium");
            std::fs::write(&table, serde_json::to_vec(&lined)?)?;
            assert!(ordinary()?);
            assert_eq!(source_page::ordinary_page(&lined, &source, true)?, None);
            assert!(test_observe_notebook_revision(&root, &source).is_err());
            assert!(read().unwrap_err().is::<StockSwipeBeforeDispatch>());

            // Native insertion inherits the left page's template. A different
            // template or existing handwriting must never authorize a first write.
            let next =
                remarkable_open_sdk::Uuid::parse("00000000-0000-0000-0000-000000000003").unwrap();
            let target = ReaderFacts::new(
                remarkable_open_sdk::PageKey {
                    document,
                    page: next,
                },
                vec![page, next],
            )
            .unwrap();
            test_unwritten_notebook_revision(&root, &target)?;
            test_lined_paper(&root, &target)?;
            assert_eq!(
                test_observe_notebook_revision(&root, &target)?,
                UNWRITTEN_SCENE
            );
            let inserted = std::fs::read(&table)?;
            let mut mismatch: serde_json::Value = serde_json::from_slice(&inserted)?;
            mismatch["cPages"]["pages"][0]["template"]["value"] = serde_json::json!("Blank");
            std::fs::write(&table, serde_json::to_vec(&mismatch)?)?;
            assert!(test_observe_notebook_revision(&root, &target).is_err());
            std::fs::write(&table, inserted)?;
            let target_scene = NativeOutputBackend::scene_path(&root, &target);
            std::fs::write(
                &target_scene,
                include_bytes!("../../../tests/fixtures/notebook-ink/pens-small.rm"),
            )?;
            assert!(test_observe_notebook_revision(&root, &target)
                .unwrap_err()
                .is::<crate::device::native_text::PageContainsContent>());

            lined["cPages"]["pages"][0]["redir"] = serde_json::json!({"value": 0});
            std::fs::write(&table, serde_json::to_vec(&lined)?)?;
            assert!(!ordinary()?);
            std::fs::write(&table, saved)?;

            let scene = NativeOutputBackend::scene_path(&root, &source);
            symlink("another-file", &scene)?;
            assert!(!read().unwrap_err().is::<StockSwipeBeforeDispatch>());
            std::fs::remove_file(&scene)?;
            let ink = include_bytes!("../../../tests/fixtures/notebook-ink/pens-small.rm");
            std::fs::write(&scene, ink)?;
            assert_eq!(read()?.2, crate::storage::digest(ink));
            assert!(ordinary()?);
            let text = include_bytes!("../../../tests/fixtures/native-history/tagged-deleted.rm");
            std::fs::write(&scene, text)?;
            assert!(ordinary()?, "a title alone never establishes ownership");
            std::fs::write(&scene, &text[..text.len() - 1])?;
            assert!(ordinary().is_err());
            let mut invalid = text.to_vec();
            // A complete block header with a malformed stroke payload.
            invalid.extend_from_slice(&[1, 0, 0, 0, 0, 2, 2, 5, 0]);
            std::fs::write(&scene, invalid)?;
            assert!(ordinary().is_err());
            Ok(())
        })();
        std::fs::remove_dir_all(root)?;
        result
    }

    #[test]
    fn installed_text_starts_once_while_development_starts_each_character() {
        assert_eq!(
            text_characters_with_start("=^", true).collect::<Vec<_>>(),
            [('=', true), ('^', false)]
        );
        assert_eq!(
            text_characters_with_start("=^", false).collect::<Vec<_>>(),
            [('=', true), ('^', true)]
        );
        assert_eq!(text_characters_with_start("", true).next(), None);
    }

    #[test]
    fn page_text_checks_the_exact_destination_and_preserves_a_fitting_answer() {
        let display = DisplayFormat::Unified;
        let draft = "x".repeat(512);
        #[cfg(feature = "installed-resident-output")]
        {
            let mut editor = SharedInsertion {
                conversation: Uuid::new_v4(),
                page: remarkable_open_sdk::PageKey {
                    document: remarkable_open_sdk::Uuid::parse(
                        "00000000-0000-0000-0000-000000000001",
                    )
                    .unwrap(),
                    page: remarkable_open_sdk::Uuid::parse("00000000-0000-0000-0000-000000000002")
                        .unwrap(),
                },
                before: "ReMarkableBuddies\n\n".into(),
                after: String::new(),
            };
            let question = "What is 24 ÷ 6?";
            let about = Some(ReaderAbout::PreparedLine("About: arithmetic"));
            let staged = ResidentOutputText::ReaderQuestion { question, about };
            let combined = ResidentOutputText::Reader {
                question,
                answer: "4",
                center: crate::analysis::SelectionCenter::from_pixels(384.0, 256.0, 768, 1024)
                    .unwrap(),
                about,
            };
            for (body, expected) in [
                (staged, "About: arithmetic\nQ: What is 24 ÷ 6?\n"),
                (combined, "About: arithmetic\nQ: What is 24 ÷ 6?\n\nA: 4\n"),
                (
                    ResidentOutputText::Plain("Q: 24 ÷ 6\n\nA: Retry.\n"),
                    "Q: 24 ÷ 6\n\nA: Retry.\n",
                ),
            ] {
                assert!(display
                    .text_for_keyboard(false, body, str::is_ascii)
                    .is_none());
                assert_eq!(
                    shared_heading_text(&editor, body).as_deref(),
                    Some(expected)
                );
            }
            editor.before.push_str("Q: double that\n");
            let tail = format_answer_after_question("4 × 2 = 8");
            assert_eq!(editor.editor_tail_fits(&tail), Some(true));
            assert_eq!(editor.editor_tail_fits(&draft), Some(true));
            let cited = format_answer_after_question(&format!(
                "{draft}\n\nReferences:\nhttps://example.invalid/result"
            ));
            assert_eq!(editor.editor_tail_fits(&cited), Some(true));
            assert!(display
                .text_for_keyboard(false, ResidentOutputText::Plain(&cited), str::is_ascii)
                .is_none());
            let mut limit = "x".repeat(16_384 - "Q: double that\n".len());
            assert_eq!(editor.editor_tail_fits(&limit), Some(true));
            limit.push('x');
            assert_eq!(editor.editor_tail_fits(&limit), Some(false));
            assert_eq!(editor.editor_tail_fits("x\0"), Some(false));
            editor.after = "x".repeat(
                crate::workflow::resident_source::EDIT_BYTES - editor.before.len() - tail.len(),
            );
            assert_eq!(editor.editor_tail_fits(&tail), Some(true));
            editor.after.push('x');
            assert_eq!(editor.editor_tail_fits(&tail), Some(false));
        }
        let plain = ResidentOutputText::Plain(&draft);
        assert_eq!(
            display
                .text_for_keyboard(false, plain, str::is_ascii)
                .as_deref(),
            Some(draft.as_str())
        );
        assert!(display
            .text_for_keyboard(true, plain, str::is_ascii)
            .is_none());
        assert!(display
            .text_for_keyboard(true, ResidentOutputText::Plain("π"), str::is_ascii)
            .is_none());

        let center =
            crate::analysis::SelectionCenter::from_pixels(384.0, 256.0, 768, 1024).unwrap();
        let subject = crate::analysis::ReaderSubject::Uncertain;
        let question = "Why?";
        let prefix = format!(
            "{}\n\nQ: {question}\n\nA: ",
            crate::conversation_layout::CONVERSATION_TITLE
        );
        let answer = "a".repeat(512 - prefix.len() - 1);
        let longer = format!("{answer}!");
        for about in [
            ReaderAbout::Subject(&subject),
            ReaderAbout::PreparedLine("About: 18 + 7"),
        ] {
            let reader = |answer| ResidentOutputText::Reader {
                question,
                answer,
                center,
                about: Some(about),
            };
            assert_eq!(
                display.text_for_keyboard(true, reader(&answer), str::is_ascii),
                Some(format!("{prefix}{answer}\n"))
            );
            assert!(display
                .text_for_keyboard(true, reader(&longer), str::is_ascii)
                .is_none());
        }
    }

    #[test]
    fn installed_display_uses_the_shared_title_and_exact_role_text() {
        let center =
            crate::analysis::SelectionCenter::from_pixels(384.0, 256.0, 768, 1024).unwrap();
        let question = "What does <Start of Q-A block> mean?";
        let provider_answer = "Keep this literal.\r\n\r\n(0.1, 0.2) is part of the answer.\rDone.";
        let answer = "Keep this literal.\n\n(0.1, 0.2) is part of the answer.\nDone.";
        assert_eq!(
            format_answer_after_question(provider_answer),
            format!("\nA: {answer}\n")
        );
        let subject = crate::analysis::ReaderSubject::Recognized(
            crate::analysis::ReaderSourceSubject::try_from("24 / 6".to_owned()).unwrap(),
        );
        let uncertain = crate::analysis::ReaderSubject::Uncertain;
        let reader = |about| ResidentOutputText::Reader {
            question,
            answer: provider_answer,
            center,
            about,
        };
        let unified = DisplayFormat::Unified
            .for_binding(BindingAcquisition::Inserted, UNIFIED_BINDING_PROCEDURE);
        let older = DisplayFormat::Unified
            .for_binding(BindingAcquisition::Inserted, LEGACY_INSTALLED_BINDING);
        assert_eq!(
            DisplayFormat::Unified.for_binding(
                BindingAcquisition::ExistingAdjacent,
                LEGACY_INSTALLED_BINDING
            ),
            DisplayFormat::Legacy
        );
        assert_eq!(
            DisplayFormat::Legacy
                .for_binding(BindingAcquisition::Inserted, UNIFIED_BINDING_PROCEDURE),
            DisplayFormat::Legacy
        );
        assert_eq!(
            unified.format(true, reader(None), |_| true),
            format!("ReMarkableBuddies\n\nQ: {question}\n\nA: {answer}\n")
        );
        assert_eq!(
            unified.format(false, reader(None), |_| true),
            format!("Q: {question}\n\nA: {answer}\n")
        );
        assert_eq!(
            unified.format(true, reader(Some(ReaderAbout::Subject(&subject))), |_| true),
            format!("ReMarkableBuddies\n\nAbout: 24 / 6\nQ: {question}\n\nA: {answer}\n")
        );
        assert_eq!(
            unified.format(false, reader(Some(ReaderAbout::Subject(&subject))), |_| {
                true
            }),
            format!("About: 24 / 6\nQ: {question}\n\nA: {answer}\n")
        );
        assert_eq!(
            unified.format(
                false,
                reader(Some(ReaderAbout::Subject(&uncertain))),
                |_| true
            ),
            format!("About: Uncertain what the selection shows\nQ: {question}\n\nA: {answer}\n")
        );
        let qa = format!("Q: {question}\n\nA: {answer}\n");
        for about in [
            ReaderAbout::Subject(&subject),
            ReaderAbout::Subject(&uncertain),
            ReaderAbout::PreparedLine("About: circled equation"),
        ] {
            assert_eq!(
                unified.format(false, reader(Some(about)), |body| body.len() <= qa.len()),
                qa
            );
        }
        assert_eq!(
            older.format(true, reader(None), |_| true),
            format!(
                "=== Reader Buddy Answers ===\n\n{}",
                crate::workflow::Workflow::compose_qa(question, answer, center)
            )
        );
        let literal = r"V_1 [R] \_bias";
        let expected = format!("ReMarkableBuddies\n\nAbout: {literal}\n{qa}");
        let fits_exactly = |page: &str| page.len() <= expected.len();
        let raw_subject = crate::analysis::ReaderSubject::Recognized(
            crate::analysis::ReaderSourceSubject::try_from(literal.to_owned()).unwrap(),
        );
        for about in [
            ReaderAbout::PreparedLine(r"About: V\_1 \[R\] \\\_bias"),
            ReaderAbout::Subject(&raw_subject),
        ] {
            assert_eq!(
                unified.format(true, reader(Some(about)), fits_exactly),
                expected
            );
        }
        assert_eq!(
            older.format(
                false,
                reader(Some(ReaderAbout::PreparedLine("About: circled equation"))),
                |_| true
            ),
            format!(
                "About: circled equation\n{}",
                crate::workflow::Workflow::compose_qa(question, answer, center)
            )
        );
        assert_eq!(
            unified.format(true, ResidentOutputText::Plain(""), |_| true),
            "ReMarkableBuddies\n\n"
        );
        assert_eq!(
            unified.format(
                false,
                ResidentOutputText::Plain("Draft\n\nBody\n"),
                |_| panic!("plain content has no About line"),
            ),
            "Draft\n\nBody\n"
        );
    }
}
