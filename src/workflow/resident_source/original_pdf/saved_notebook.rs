//! Saved inputs for an admitted ordinary notebook. No pixels or publication permit.
use super::{open_at, Asset, Directory, SourceProgress, INSTALLED_ROOT, TABLE_BYTES};
use crate::{
    conversation::{Ledger, SelectedAdmission, SourceObservation},
    device::native_page::{ordered_pages, page_deleted},
    storage::{
        selection::SelectionToken,
        sync::selected::{ReaderPhase, ReaderPreferences},
    },
};
use anyhow::{ensure, Context, Result};
use nix::libc;
use remarkable_open_sdk::{native_adapter::ReaderFacts, Uuid};
use serde::Serialize;
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, HashSet},
    ffi::OsStr,
    io,
    os::unix::fs::FileExt,
    path::Path,
    time::Instant,
};

pub(in crate::workflow) const TEMPLATES: &str = "/usr/share/remarkable/templates";
const MAX_PAGES: usize = 256;
const ASSET_BYTES: usize = 16 * 1024 * 1024;
const TOTAL_BYTES: usize = 64 * 1024 * 1024;
const SCENE_HEADER: &[u8; 43] = b"reMarkable .lines file, version=6          ";

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SavedNotebookSource {
    document: Uuid,
    original_pages: Vec<Uuid>,
    shared_order: Option<(Uuid, Vec<Uuid>)>,
    revision: String,
}

impl SavedNotebookSource {
    pub fn document(&self) -> Uuid {
        self.document
    }

    pub fn original_pages(&self) -> &[Uuid] {
        &self.original_pages
    }

    /// Identity of the persisted inputs, independent of render output.
    pub fn revision(&self) -> &str {
        &self.revision
    }

    /// Supply the receiver's independent saved-content field. Native order,
    /// rendered images and effect admission still come from their own guards.
    pub fn bind_content_revision(&self, observation: &mut SourceObservation) -> Result<()> {
        ensure!(
            observation.document.as_bytes() == self.document.as_bytes()
                && self
                    .original_pages
                    .iter()
                    .any(|page| { observation.page.as_bytes() == page.as_bytes() }),
            "Saved notebook revision does not match the observed original page"
        );
        observation.content_revision = Some(self.revision.clone());
        Ok(())
    }
}

/// No branch of this result supplies full-page images, including blank images.
#[derive(Debug)]
pub enum NotebookSourceAcquisition {
    SavedInputs(SavedNotebookSource),
    Unavailable(anyhow::Error),
}

/// The exact source bytes read for an original page's saved revision.
pub struct SavedNotebookPage<'a> {
    pub page: Uuid,
    pub scene: &'a [u8],
    pub template_stem: &'a str,
    pub template_svg: Option<&'a [u8]>,
    pub template_png: Option<&'a [u8]>,
}

pub type SavedNotebookPageConsumer<'a> =
    dyn for<'page> FnMut(SavedNotebookPage<'page>) -> Result<()> + 'a;

/// The service supplies fresh Reader facts and its ordinary ownership ledger.
/// Missing scene data is never evidence of a blank.
pub fn acquire_saved_notebook(
    facts: &ReaderFacts,
    ledger: &Ledger,
    deadline: Instant,
    progress: &mut dyn FnMut() -> Result<()>,
) -> NotebookSourceAcquisition {
    acquire_installed(facts, ledger, deadline, progress, None, None)
}

/// Visit the exact bounded inputs in original order while their handles are pinned.
/// The consumer must discard any outputs if acquisition returns `Unavailable`.
pub fn acquire_saved_notebook_with_pages(
    facts: &ReaderFacts,
    ledger: &Ledger,
    deadline: Instant,
    progress: &mut dyn FnMut() -> Result<()>,
    consume: &mut SavedNotebookPageConsumer<'_>,
) -> NotebookSourceAcquisition {
    acquire_installed(facts, ledger, deadline, progress, Some(consume), None)
}

type SharedNotebook<'a> = (
    &'a SelectedAdmission,
    &'a ReaderPreferences,
    &'a SelectionToken,
);

pub(in crate::workflow) fn acquire_shared_notebook(
    reader: &SelectedAdmission,
    policy: &ReaderPreferences,
    token: &SelectionToken,
    facts: &ReaderFacts,
    progress: &mut dyn FnMut() -> Result<()>,
    consume: Option<&mut SavedNotebookPageConsumer<'_>>,
) -> NotebookSourceAcquisition {
    acquire_installed(
        facts,
        &Ledger::new(reader.writer_store().clone()),
        policy.deadline(),
        progress,
        consume,
        Some((reader, policy, token)),
    )
}

fn selected_exclusions(
    (reader, policy, token): SharedNotebook<'_>,
    document: uuid::Uuid,
    pages: &[uuid::Uuid],
    source: uuid::Uuid,
) -> Result<Vec<uuid::Uuid>> {
    ensure!(
        policy.admitted_document()? == document,
        "Shared notebook document changed"
    );
    let [catalog, preference] = policy.gates();
    let mut reads = policy.reads(ReaderPhase::Submission)?;
    SelectedAdmission::with_gates(&[reader, catalog, preference], |store| {
        let snapshot = policy.verify_snapshot_locked(store, reader, token, &mut reads)?;
        let excluded =
            SelectedAdmission::selected_notebook_page_exclusions(&snapshot, document, pages)?;
        ensure!(
            pages
                .windows(2)
                .any(|pair| pair[0] == source && excluded.contains(&pair[1])),
            "Shared notebook has no verified adjacent Buddy page"
        );
        Ok(excluded)
    })
}

fn acquire_installed(
    facts: &ReaderFacts,
    ledger: &Ledger,
    deadline: Instant,
    progress: &mut dyn FnMut() -> Result<()>,
    consume: Option<&mut SavedNotebookPageConsumer<'_>>,
    shared: Option<SharedNotebook<'_>>,
) -> NotebookSourceAcquisition {
    let result = (|| {
        let mut progress = SourceProgress::new(deadline, progress);
        ensure!(
            facts.order().len() <= MAX_PAGES,
            "Saved notebook page limit"
        );
        let document = uuid::Uuid::from_bytes(*facts.page().document.as_bytes());
        let pages: Vec<_> = facts
            .order()
            .iter()
            .map(|page| uuid::Uuid::from_bytes(*page.as_bytes()))
            .collect();
        progress.boundary()?;
        let before = ledger.notebook_page_associations(document, &pages, || progress.poll())?;
        let check_selected = || {
            let source = uuid::Uuid::from_bytes(*facts.page().page.as_bytes());
            shared
                .map(|shared| selected_exclusions(shared, document, &pages, source))
                .transpose()
        };
        let selected_before = check_selected()?;
        let excluded = before
            .iter()
            .map(|association| {
                Uuid::parse(&association.receipt().observed_page.to_string())
                    .context("Invalid Buddy page identity")
            })
            .chain(selected_before.iter().flatten().map(|page| {
                Uuid::parse(&page.to_string()).context("Invalid selected Buddy page identity")
            }))
            .collect::<Result<HashSet<_>>>()?;
        let mut source =
            with_source_paths(|paths| acquire(paths, facts, &excluded, &mut progress, consume))?;
        let after = ledger.notebook_page_associations(document, &pages, || progress.poll())?;
        ensure!(before == after, "Notebook Buddy ownership changed");
        ensure!(
            selected_before == check_selected()?,
            "Shared notebook Buddy ownership changed"
        );
        progress.check_time()?;
        source.shared_order = shared.map(|_| (facts.page().page, facts.order().to_vec()));
        Ok(source)
    })();
    match result {
        Ok(source) => NotebookSourceAcquisition::SavedInputs(source),
        Err(error) => NotebookSourceAcquisition::Unavailable(error),
    }
}

/// Verify the frozen originals against disk without entering Store admission.
pub(in crate::workflow) fn recheck_shared_originals(
    facts: &ReaderFacts,
    saved: &SavedNotebookSource,
    deadline: Instant,
    progress: &mut dyn FnMut() -> Result<()>,
) -> Result<()> {
    ensure!(
        facts.page().document == saved.document()
            && saved.shared_order.as_ref().is_some_and(
                |(page, order)| *page == facts.page().page && order.as_slice() == facts.order()
            ),
        "Shared source document changed"
    );
    let excluded = facts
        .order()
        .iter()
        .copied()
        .filter(|page| !saved.original_pages().contains(page))
        .collect();
    let mut progress = SourceProgress::new(deadline, progress);
    let mut current =
        with_source_paths(|paths| acquire(paths, facts, &excluded, &mut progress, None))?;
    current.shared_order = saved.shared_order.clone();
    ensure!(current == *saved, "Shared saved notebook changed");
    Ok(())
}

fn with_source_paths<T>(run: impl FnOnce(SourcePaths<'_>) -> Result<T>) -> Result<T> {
    let paths = SourcePaths {
        root: Path::new(INSTALLED_ROOT),
        templates: Path::new(TEMPLATES),
        owner: (0, Some(0)),
        fixture: false,
    };
    #[cfg(all(test, feature = "installed-resident-output"))]
    let fixture = FIXTURE_PATHS.with(|paths| paths.borrow().clone());
    #[cfg(all(test, feature = "installed-resident-output"))]
    let paths = fixture
        .as_ref()
        .map_or(paths, |(root, templates)| SourcePaths {
            root,
            templates,
            owner: (unsafe { libc::geteuid() }, None),
            fixture: true,
        });
    run(paths)
}

#[cfg(all(test, feature = "installed-resident-output"))]
thread_local! {
    static FIXTURE_PATHS: std::cell::RefCell<Option<(std::path::PathBuf, std::path::PathBuf)>> =
        const { std::cell::RefCell::new(None) };
}

#[cfg(all(test, feature = "installed-resident-output"))]
pub(crate) fn with_fixture_paths<T>(root: &Path, templates: &Path, run: impl FnOnce() -> T) -> T {
    struct Reset;
    impl Drop for Reset {
        fn drop(&mut self) {
            FIXTURE_PATHS.with(|paths| paths.borrow_mut().take());
        }
    }

    FIXTURE_PATHS.with(|paths| {
        let mut paths = paths.borrow_mut();
        assert!(paths.is_none());
        *paths = Some((root.to_owned(), templates.to_owned()));
    });
    let _reset = Reset;
    run()
}

fn exists(dir: &Directory, name: &str) -> Result<bool> {
    match open_at(dir.leaf(), OsStr::new(name), libc::O_PATH) {
        Ok(_) => Ok(true),
        Err(error)
            if error
                .downcast_ref::<io::Error>()
                .is_some_and(|error| error.kind() == io::ErrorKind::NotFound) =>
        {
            Ok(false)
        }
        Err(error) => Err(error),
    }
}

struct Inputs<'a, 'p> {
    assets: Vec<(usize, Asset)>,
    missing: Vec<(usize, String)>,
    bytes: usize,
    reads: usize,
    work: usize,
    progress: &'p mut SourceProgress<'a>,
}

impl Inputs<'_, '_> {
    fn read(
        &mut self,
        dirs: &[Directory],
        dir: usize,
        name: String,
        max: usize,
        raw: Option<&mut Vec<u8>>,
    ) -> Result<String> {
        self.progress.poll()?;
        let asset = Asset::open(&dirs[dir], name, max as u64, &mut self.work)?;
        let digest = asset.read(raw, &mut self.reads, &mut self.bytes, self.progress)?;
        self.assets.push((dir, asset));
        Ok(digest)
    }

    fn scene(
        &mut self,
        dirs: &[Directory],
        name: String,
        raw: Option<&mut Vec<u8>>,
    ) -> Result<String> {
        let digest = self
            .read(dirs, 1, name, ASSET_BYTES, raw)
            .context("Original saved scene unavailable; blank has not been proven")?;
        let (_, asset) = self.assets.last().context("Saved scene pin unavailable")?;
        let mut header = [0; SCENE_HEADER.len()];
        ensure!(
            asset.stamp.size > SCENE_HEADER.len() as u64
                && asset.file.read_exact_at(&mut header, 0).is_ok()
                && &header == SCENE_HEADER,
            "Unsupported saved scene; blank has not been proven"
        );
        Ok(digest)
    }

    fn template_asset(
        &mut self,
        dirs: &[Directory],
        dir: usize,
        name: String,
        retain: bool,
    ) -> Result<Option<TemplateAsset>> {
        self.progress.poll()?;
        if exists(&dirs[dir], &name)? {
            let mut bytes = retain.then(Vec::new);
            let digest = self.read(dirs, dir, name, ASSET_BYTES, bytes.as_mut())?;
            return Ok(Some(TemplateAsset { digest, bytes }));
        }
        self.missing.push((dir, name));
        Ok(None)
    }

    fn template_registry(&mut self, dirs: &[Directory], dir: usize) -> Result<Value> {
        let mut bytes = Vec::new();
        self.read(
            dirs,
            dir,
            "templates.json".into(),
            TABLE_BYTES,
            Some(&mut bytes),
        )?;
        Ok(crate::config::inspection::strict_json(&bytes)?)
    }

    fn registered_template(
        &mut self,
        dirs: &[Directory],
        dir: usize,
        registry: &Value,
        stem: &str,
        retain: bool,
    ) -> Result<TemplateInputs> {
        ensure!(
            valid_template_stem(stem),
            "Invalid stock template asset stem"
        );
        let rows = registry["templates"]
            .as_array()
            .context("Missing stock template registry")?;
        ensure!(
            rows.iter().any(|entry| entry["filename"] == stem),
            "Unregistered stock template asset stem"
        );
        let svg = self.template_asset(dirs, dir, format!("{stem}.svg"), retain)?;
        let png = self.template_asset(dirs, dir, format!("{stem}.png"), retain)?;
        // On 3.29 Blank is registered without any background file. A native
        // pattern is part of the revision even though Writer omits the artwork.
        let native_sha256 = if svg.is_none() && png.is_none() {
            let name = format!("{stem}.template");
            if stem == "Blank" {
                ensure!(
                    !exists(&dirs[dir], &name)?,
                    "Unexpected native Blank artwork"
                );
                self.missing.push((dir, name));
                None
            } else {
                let mut bytes = Vec::new();
                let digest = self.read(dirs, dir, name, TABLE_BYTES, Some(&mut bytes))?;
                let paper = crate::config::inspection::strict_json(&bytes)?;
                ensure!(
                    paper["formatVersion"] == 1
                        && paper["orientation"] == "portrait"
                        && paper["items"]
                            .as_array()
                            .is_some_and(|items| !items.is_empty()),
                    "Unsupported native notebook paper"
                );
                Some(digest)
            }
        } else {
            None
        };
        Ok(TemplateInputs {
            svg,
            png,
            native_sha256,
        })
    }

    fn verify(&mut self, dirs: &[Directory]) -> Result<()> {
        self.progress.boundary()?;
        let current = dirs
            .iter()
            .map(|dir| dir.current(&mut self.work))
            .collect::<Result<Vec<_>>>()?;
        for (dir, asset) in &self.assets {
            self.progress.poll()?;
            asset.current(&current[*dir], &mut self.work)?;
        }
        for (dir, name) in &self.missing {
            self.progress.poll()?;
            ensure!(
                !exists(&current[*dir], name)?,
                "Saved notebook input appeared during read"
            );
        }
        self.progress.check_time()
    }
}

pub(in crate::workflow) fn valid_template_stem(stem: &str) -> bool {
    !stem.trim().is_empty()
        && stem.len() < 128
        && stem
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"_ -".contains(&byte))
}

#[cfg(feature = "installed-resident-output")]
pub(crate) fn with_stock_template<T>(
    stem: &str,
    deadline: Instant,
    progress: &mut dyn FnMut() -> Result<()>,
    render: impl FnOnce(Option<&[u8]>, Option<&[u8]>) -> Result<T>,
) -> Result<T> {
    with_template_at(
        Path::new(TEMPLATES),
        (0, Some(0)),
        false,
        stem,
        deadline,
        progress,
        render,
    )
}

#[cfg(feature = "installed-resident-output")]
fn with_template_at<T>(
    path: &Path,
    owner: (u32, Option<u32>),
    fixture: bool,
    stem: &str,
    deadline: Instant,
    progress: &mut dyn FnMut() -> Result<()>,
    render: impl FnOnce(Option<&[u8]>, Option<&[u8]>) -> Result<T>,
) -> Result<T> {
    let mut progress = SourceProgress::new(deadline, progress);
    let mut inputs = Inputs {
        assets: Vec::new(),
        missing: Vec::new(),
        bytes: TOTAL_BYTES,
        reads: 8192,
        work: 16384,
        progress: &mut progress,
    };
    inputs.progress.boundary()?;
    let dirs = [Directory::open(path, owner, fixture, &mut inputs.work)?];
    let registry = inputs.template_registry(&dirs, 0)?;
    let assets = inputs.registered_template(&dirs, 0, &registry, stem, true)?;
    // This separate stock Reader path needs the actual background pixels.
    ensure!(
        assets.svg.is_some() || assets.png.is_some(),
        "Stock template assets absent"
    );
    let rendered = render(
        assets.svg.as_ref().and_then(|asset| asset.bytes.as_deref()),
        assets.png.as_ref().and_then(|asset| asset.bytes.as_deref()),
    )?;
    inputs.verify(&dirs)?;
    Ok(rendered)
}

struct TemplateAsset {
    digest: String,
    bytes: Option<Vec<u8>>,
}

struct TemplateInputs {
    svg: Option<TemplateAsset>,
    png: Option<TemplateAsset>,
    native_sha256: Option<String>,
}

struct SourcePaths<'a> {
    root: &'a Path,
    templates: &'a Path,
    owner: (u32, Option<u32>),
    fixture: bool,
}

#[derive(Serialize)]
struct Original<'a> {
    id: &'a str,
    page_layout: &'a Value,
    scene_sha256: &'a str,
    template_svg_sha256: Option<&'a str>,
    template_png_sha256: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    template_native_sha256: Option<&'a str>,
}

fn acquire(
    paths: SourcePaths<'_>,
    facts: &ReaderFacts,
    excluded: &HashSet<Uuid>,
    progress: &mut SourceProgress<'_>,
    mut consume: Option<&mut SavedNotebookPageConsumer<'_>>,
) -> Result<SavedNotebookSource> {
    let document = facts.page().document;
    ensure!(
        facts.order().len() <= MAX_PAGES,
        "Saved notebook page limit"
    );
    ensure!(
        !excluded.contains(&facts.page().page)
            && excluded.iter().all(|page| facts.order().contains(page)),
        "Invalid Buddy exclusion for the observed source"
    );
    let mut inputs = Inputs {
        assets: Vec::new(),
        missing: Vec::new(),
        bytes: TOTAL_BYTES,
        reads: 8192,
        work: 16384,
        progress,
    };
    inputs.progress.boundary()?;
    let dirs = [
        Directory::open(paths.root, paths.owner, paths.fixture, &mut inputs.work)?,
        Directory::open(
            &paths.root.join(document.to_string()),
            paths.owner,
            paths.fixture,
            &mut inputs.work,
        )?,
        Directory::open(
            paths.templates,
            paths.owner,
            paths.fixture,
            &mut inputs.work,
        )?,
    ];
    let mut content = Vec::new();
    inputs.read(
        &dirs,
        0,
        format!("{document}.content"),
        TABLE_BYTES,
        Some(&mut content),
    )?;
    let mut layout = crate::config::inspection::strict_json(&content)?;
    ensure!(
        layout["fileType"] == "notebook" && layout["formatVersion"] == 2,
        "Unsupported saved notebook document"
    );
    ensure!(
        layout.get("fontName").is_none_or(|font| font == ""),
        "Saved notebook uses an unresolved font asset"
    );
    let order = ordered_pages(&layout)?;
    ensure!(
        order.len() == facts.order().len()
            && order
                .iter()
                .zip(facts.order())
                .all(|(page, id)| page.id == id.to_string() && page.redirect.is_none()),
        "Saved notebook order or backing differs"
    );
    for extension in ["pdf", "epub"] {
        let name = format!("{document}.{extension}");
        ensure!(
            !exists(&dirs[0], &name)?,
            "Saved notebook backing is unsupported"
        );
        inputs.missing.push((0, name));
    }
    let registry = inputs.template_registry(&dirs, 2)?;
    let mut page_rows = BTreeMap::new();
    let source_rows = layout["cPages"]
        .as_object_mut()
        .context("Missing saved page table")?
        .remove("pages")
        .context("Missing saved page rows")?;
    for row in source_rows.as_array().context("Missing saved page rows")? {
        if !page_deleted(row)? {
            let id = row["id"].as_str().context("Missing saved page ID")?;
            ensure!(
                page_rows.insert(id, row.clone()).is_none(),
                "Duplicate saved page"
            );
        }
    }
    layout["cPages"]
        .as_object_mut()
        .expect("validated page table")
        .remove("lastOpened");
    let fields = layout
        .as_object_mut()
        .context("Invalid saved notebook layout")?;
    for field in ["pageCount", "sizeInBytes", "pageTags", "tags"] {
        fields.remove(field);
    }

    let mut template_assets = BTreeMap::new();
    let mut originals = Vec::new();
    for page in facts.order().iter().filter(|page| !excluded.contains(page)) {
        let id = page.to_string();
        let mut page_layout = page_rows
            .remove(id.as_str())
            .context("Missing original row")?;
        let template = page_layout["template"]["value"]
            .as_str()
            .filter(|template| !template.is_empty())
            // This producer only admits explicit cPages assignments.
            .context("Missing explicit original template assignment")?
            .to_owned();
        if !template_assets.contains_key(&template) {
            let assets =
                inputs.registered_template(&dirs, 2, &registry, &template, consume.is_some())?;
            template_assets.insert(template.clone(), assets);
        }
        page_layout
            .as_object_mut()
            .context("Invalid original page layout")?
            .remove("idx");
        let mut scene = consume.is_some().then(Vec::new);
        let scene_sha256 = inputs.scene(&dirs, format!("{id}.rm"), scene.as_mut())?;
        if let (Some(consume), Some(scene)) = (consume.as_mut(), scene.as_deref()) {
            let assets = &template_assets[&template];
            inputs.progress.poll()?;
            consume(SavedNotebookPage {
                page: *page,
                scene,
                template_stem: &template,
                template_svg: assets.svg.as_ref().and_then(|asset| asset.bytes.as_deref()),
                template_png: assets.png.as_ref().and_then(|asset| asset.bytes.as_deref()),
            })?;
            inputs.progress.poll()?;
        }
        originals.push((id, page_layout, scene_sha256, template));
    }
    inputs.verify(&dirs)?;
    let exact = originals
        .iter()
        .map(|(id, layout, digest, template)| {
            let assets = &template_assets[template];
            Original {
                id,
                page_layout: layout,
                scene_sha256: digest,
                template_svg_sha256: assets.svg.as_ref().map(|asset| asset.digest.as_str()),
                template_png_sha256: assets.png.as_ref().map(|asset| asset.digest.as_str()),
                template_native_sha256: assets.native_sha256.as_deref(),
            }
        })
        .collect::<Vec<_>>();
    let revision = format!(
        "{:x}",
        Sha256::digest(serde_json::to_vec(&(
            "saved-notebook-source-v1",
            document.to_string(),
            layout,
            exact,
        ))?)
    );
    Ok(SavedNotebookSource {
        document,
        original_pages: facts
            .order()
            .iter()
            .copied()
            .filter(|page| !excluded.contains(page))
            .collect(),
        shared_order: None,
        revision,
    })
}

#[cfg(test)]
mod tests;
