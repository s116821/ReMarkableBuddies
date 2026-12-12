use super::{
    native_page::{self, NavigationMetadata},
    request_input::RequestInput,
    stock_notebook,
};
use crate::{
    config::inspection::strict_json,
    storage::{digest, Uuid},
    workflow::resident_output::{StockAppendSource, StockNotebookObservation},
};
use anyhow::{ensure, Context, Result};
use remarkable_open_sdk::{
    native_adapter::ReaderFacts, navigation::LogicalDirection, PageKey, Uuid as SdkUuid,
};
use std::{
    borrow::Borrow,
    fs::{self, OpenOptions},
    io::{ErrorKind, Read},
    os::unix::fs::{MetadataExt, OpenOptionsExt},
    path::{Path, PathBuf},
    rc::Rc,
    time::Instant,
};

const ROOT: &str = "/home/root/.local/share/remarkable/xochitl";
const SETTINGS: &str = "/home/root/.config/remarkable/xochitl.conf";
const SCENE_LIMIT: usize = 16 * 1024 * 1024;
pub(crate) use crate::conversation::{
    STOCK_READER_ORIGIN as PROCEDURE, STOCK_READER_READBACK as SAVE_PROCEDURE,
};

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Selection {
    pub(crate) facts: ReaderFacts,
    pub(crate) session: String,
    pub(crate) visit: String,
    pub(crate) template: String,
}

impl Selection {
    fn page_key(saved: &NavigationMetadata) -> Result<PageKey> {
        ensure!(
            saved.index_matches,
            "Saved notebook page and index disagree"
        );
        let id = |value: &str| SdkUuid::parse(value).context("Invalid saved page identity");
        ensure!(
            saved.order.iter().all(|entry| entry.redirect.is_none()),
            "Only ordinary notebook pages are supported"
        );
        Ok(PageKey {
            document: id(&saved.owner.document)?,
            page: id(&saved.owner.page)?,
        })
    }

    fn from_saved(saved: NavigationMetadata, template: String) -> Result<Self> {
        let page = Self::page_key(&saved)?;
        let order = saved
            .order
            .iter()
            .map(|entry| SdkUuid::parse(&entry.id).context("Invalid saved page identity"))
            .collect::<Result<Vec<_>>>()?;
        Ok(Self {
            facts: ReaderFacts::new(page, order).map_err(|err| anyhow::anyhow!("{err:?}"))?,
            session: saved.owner.session,
            visit: saved.owner.visit,
            template,
        })
    }

    pub(crate) fn document(&self) -> Uuid {
        Uuid::from_bytes(*self.facts.page().document.as_bytes())
    }

    pub(crate) fn page(&self) -> Uuid {
        Uuid::from_bytes(*self.facts.page().page.as_bytes())
    }

    pub(crate) fn require_same_visit(&self, current: &Self) -> Result<()> {
        ensure!(
            current.facts.page() == self.facts.page() && current.visit == self.visit,
            "Stock Reader destination changed"
        );
        Ok(())
    }

    pub(crate) fn order(&self) -> Vec<Uuid> {
        self.facts
            .order()
            .iter()
            .map(|page| Uuid::from_bytes(*page.as_bytes()))
            .collect()
    }
}

pub(crate) struct CapturedSource {
    pub(crate) selection: Selection,
    pub(crate) scene: Vec<u8>,
    pub(crate) default_text_layout: bool,
}

fn has_default_text_layout(content: &serde_json::Value) -> bool {
    let number = |name, value| {
        content
            .get(name)
            .is_none_or(|saved| saved.as_f64() == Some(value))
    };
    content.get("fontName").is_none_or(|font| font == "")
        && content
            .get("textAlignment")
            .is_none_or(|alignment| alignment == "justify" || alignment == "left")
        && number("textScale", 1.0)
        && number("lineHeight", 100.0)
}

pub(crate) struct Notebook {
    root: PathBuf,
    settings: PathBuf,
    usage: NotebookUse,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum NotebookUse {
    PageGesture,
    TypedReply,
}

impl Notebook {
    pub(crate) fn installed() -> Result<Self> {
        ensure!(
            stock_notebook::matches_firmware()?,
            "Stock Reader requires RM2 firmware 3.29.2.1"
        );
        Ok(Self {
            root: ROOT.into(),
            settings: SETTINGS.into(),
            usage: NotebookUse::PageGesture,
        })
    }

    /// Typed replies address an already bound page using keyboard input only.
    pub(crate) fn for_typed_reply(self) -> Self {
        Self {
            usage: NotebookUse::TypedReply,
            ..self
        }
    }

    pub(crate) fn select(&self) -> Result<Selection> {
        let session = native_page::xochitl_session(Path::new("/proc"))?;
        self.select_in(&session)
    }

    pub(crate) fn select_in(&self, session: &str) -> Result<Selection> {
        self.select_in_with(session, read_stock_metadata)
    }

    pub(crate) fn select_in_for_write(
        &self,
        session: &str,
        cache: &mut StockMetadataCache,
    ) -> Result<Selection> {
        self.select_in_with(session, |path, limit| cache.read(path, limit))
    }

    fn select_in_with<T: Borrow<serde_json::Value>>(
        &self,
        session: &str,
        read: impl FnMut(&Path, usize) -> Result<T>,
    ) -> Result<Selection> {
        let proc = Path::new("/proc");
        ensure!(
            native_page::session_matches(proc, session)?,
            "Stock session changed"
        );
        let selection = self.saved_selection_with(session.to_owned(), read)?;
        ensure!(
            native_page::session_matches(proc, session)?,
            "Stock session changed during saved selection"
        );
        Ok(selection)
    }

    pub(crate) fn check_session(&self, session: &str) -> Result<()> {
        ensure!(
            native_page::session_matches(Path::new("/proc"), session)?,
            "Stock session changed"
        );
        Ok(())
    }

    #[cfg(test)]
    pub(crate) fn fixture(root: PathBuf) -> Self {
        Self {
            settings: root.join("xochitl.conf"),
            root,
            usage: NotebookUse::PageGesture,
        }
    }

    #[cfg(test)]
    pub(crate) fn saved_selection(&self, session: String) -> Result<Selection> {
        self.saved_selection_with(session, read_stock_metadata)
    }

    fn saved_selection_with<T: Borrow<serde_json::Value>>(
        &self,
        session: String,
        read: impl FnMut(&Path, usize) -> Result<T>,
    ) -> Result<Selection> {
        let (selection, _, ()) = self.read_between_selection_samples(session, read, |_| Ok(()))?;
        Ok(selection)
    }

    fn read_between_selection_samples<T: Borrow<serde_json::Value>, R>(
        &self,
        session: String,
        mut read: impl FnMut(&Path, usize) -> Result<T>,
        read_page: impl FnOnce(&NavigationMetadata) -> Result<R>,
    ) -> Result<(Selection, bool, R)> {
        let sample = |session, read: &mut _| -> Result<_> {
            let mut template = None;
            let mut default_text_layout = false;
            let navigation = native_page::observed_navigation_with(
                &self.root,
                &self.settings,
                session,
                read,
                |saved, meta, content| {
                    template = Some(self.stock_template(&saved.owner.page, meta, content)?);
                    default_text_layout = has_default_text_layout(content);
                    Ok(())
                },
            )?;
            Ok((
                navigation,
                template.context("Saved stock template unavailable")?,
                default_text_layout,
            ))
        };
        let saved = sample(session.clone(), &mut read)?;
        let result = read_page(&saved.0)?;
        let current = sample(session, &mut read)?;
        ensure!(current == saved, "Saved notebook selection changed");
        Ok((Selection::from_saved(saved.0, saved.1)?, saved.2, result))
    }

    fn stock_template(
        &self,
        page: &str,
        meta: &serde_json::Value,
        content: &serde_json::Value,
    ) -> Result<String> {
        ensure!(
            meta["type"] == "DocumentType"
                && meta["deleted"] != true
                && meta["parent"] != "trash"
                && content["fileType"] == "notebook",
            "Stock Reader requires an active notebook"
        );
        if self.usage == NotebookUse::PageGesture {
            ensure!(
                content["orientation"] == "portrait" && content["zoomMode"] == "bestFit",
                "Stock Reader requires a portrait best-fit notebook page"
            );
        }
        let template = content["cPages"]["pages"]
            .as_array()
            .and_then(|pages| {
                pages.iter().find(|row| {
                    row["id"] == page && row["deleted"]["value"] != true && row["redir"].is_null()
                })
            })
            .and_then(|row| row["template"]["value"].as_str())
            .filter(|stem| !stem.trim().is_empty() && stem.len() < 128)
            .context("Stock Reader requires an explicit notebook template")?;
        Ok(template.to_owned())
    }

    /// Verify the original output's saved identity independently of selection.
    pub(crate) fn check_saved_target(&self, target: &Selection) -> Result<()> {
        let document = target.document();
        let page = target.page().to_string();
        let metadata = read_stock_metadata(
            &self.root.join(format!("{document}.metadata")),
            native_page::META_LIMIT,
        )?;
        let content = read_stock_metadata(
            &self.root.join(format!("{document}.content")),
            native_page::META_LIMIT,
        )?;
        let order = native_page::ordered_pages(&content)?;
        ensure!(
            order.iter().all(|entry| entry.redirect.is_none())
                && order
                    .iter()
                    .map(|entry| SdkUuid::parse(&entry.id))
                    .eq(target.facts.order().iter().copied().map(Some),)
                && self.stock_template(&page, &metadata, &content)? == target.template,
            "Submitted stock notebook page changed"
        );
        Ok(())
    }

    pub(crate) fn scene_path(&self, selection: &Selection) -> Result<PathBuf> {
        self.page_scene_path(selection.facts.page())
    }

    fn page_scene_path(&self, page: PageKey) -> Result<PathBuf> {
        let directory = self.root.join(page.document.to_string());
        ensure!(
            fs::symlink_metadata(&directory)?.is_dir(),
            "Notebook scene directory is not regular"
        );
        Ok(directory.join(format!("{}.rm", page.page)))
    }

    pub(crate) fn scene(&self, selection: &Selection) -> Result<Option<Vec<u8>>> {
        self.read_scene(selection.facts.page())
    }

    /// Read only the submitted page. A different open document or page is a
    /// valid departure even when it is a PDF or uses another orientation.
    pub(crate) fn submitted_scene(
        &self,
        document: Uuid,
        page: Uuid,
        session: &str,
        visit: &str,
    ) -> Result<Option<(Selection, Vec<u8>)>> {
        let document = document.to_string();
        let page = page.to_string();
        let sample = || -> Result<Option<Selection>> {
            let current = native_page::read_document_in_session(&self.settings, session, || {
                native_page::session_matches(Path::new("/proc"), session)
            })?;
            if current != document {
                return Ok(None);
            }
            let mut template = None;
            let saved = native_page::observed_navigation_with(
                &self.root,
                &self.settings,
                session.to_owned(),
                &mut read_stock_metadata,
                |saved, meta, content| {
                    ensure!(saved.index_matches, "Submitted page index changed");
                    if saved.owner.document == document
                        && saved.owner.page == page
                        && saved.owner.visit == visit
                    {
                        template = Some(self.stock_template(&saved.owner.page, meta, content)?);
                    }
                    Ok(())
                },
            )?;
            self.check_session(session)?;
            template
                .map(|template| Selection::from_saved(saved, template))
                .transpose()
        };
        let Some(before) = sample()? else {
            return Ok(None);
        };
        let scene = self.scene(&before)?;
        let Some(after) = sample()? else {
            return Ok(None);
        };
        ensure!(
            before == after,
            "Submitted page changed while reading its scene"
        );
        Ok(Some((
            before,
            scene.context("Submitted page scene absent")?,
        )))
    }

    fn read_scene(&self, page: PageKey) -> Result<Option<Vec<u8>>> {
        let path = self.page_scene_path(page)?;
        match regular(&path, SCENE_LIMIT) {
            Ok(bytes) => Ok(Some(bytes)),
            Err(error)
                if error
                    .downcast_ref::<std::io::Error>()
                    .is_some_and(|err| err.kind() == ErrorKind::NotFound) =>
            {
                Ok(None)
            }
            Err(error) => Err(error),
        }
    }

    pub(crate) fn capture(&self, input: &mut RequestInput) -> Result<CapturedSource> {
        input.require_quiet()?;
        let proc_root = Path::new("/proc");
        let session = native_page::xochitl_session(proc_root)?;
        let (selection, default_text_layout, scene) =
            self.read_between_selection_samples(session.clone(), read_stock_metadata, |source| {
                let scene = self
                    .read_scene(Selection::page_key(source)?)?
                    .context("Saved source scene unavailable")?;
                ensure!(
                    native_page::xochitl_session(proc_root)? == session,
                    "Stock notebook session changed"
                );
                Ok(scene)
            })?;
        self.check_session(&session)?;
        input.require_quiet()?;
        Ok(CapturedSource {
            selection,
            scene,
            default_text_layout,
        })
    }

    pub(crate) fn observe_blank_start(
        &self,
        input: &mut RequestInput,
    ) -> Result<(Selection, Option<Vec<u8>>)> {
        input.require_quiet()?;
        let source = self.select()?;
        let scene = self.scene(&source)?;
        ensure!(
            self.select()? == source && self.scene(&source)? == scene,
            "Saved blank-start source changed"
        );
        input.require_quiet()?;
        Ok((source, scene))
    }

    pub(crate) fn open(
        &self,
        source: (&Selection, Option<&[u8]>),
        input: RequestInput,
        data: &Path,
        destination: (Option<SdkUuid>, Option<Uuid>),
        deadline: Instant,
        progress: &mut dyn FnMut() -> Result<()>,
    ) -> Result<(RequestInput, Selection, Option<Uuid>)> {
        self.open_observed(
            source,
            input,
            data,
            destination,
            deadline,
            progress,
            &mut |_| {
                if let Some(previous) = destination.1 {
                    ensure!(
                        self.confirms_page_deleted(source.0, previous)?,
                        "previous stock page deletion changed before opening"
                    );
                }
                Ok(())
            },
        )
    }

    pub(crate) fn confirms_page_deleted(&self, source: &Selection, page: Uuid) -> Result<bool> {
        let mut deleted = false;
        let saved = native_page::observed_navigation_with(
            &self.root,
            &self.settings,
            source.session.clone(),
            &mut read_stock_metadata,
            |saved, meta, content| {
                deleted = self.stock_template(&saved.owner.page, meta, content)? == source.template
                    && native_page::page_marked_deleted(content, page)?;
                Ok(())
            },
        )?;
        Ok(deleted && Selection::from_saved(saved, source.template.clone())? == *source)
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn open_admitted(
        &self,
        captured: &CapturedSource,
        input: RequestInput,
        data: &Path,
        (target, after_deleted): (Option<SdkUuid>, Option<Uuid>),
        deadline: Instant,
        progress: &mut dyn FnMut() -> Result<()>,
        before_handoff: &mut dyn FnMut(Uuid) -> Result<()>,
    ) -> Result<(RequestInput, Selection, Option<Uuid>)> {
        self.open_observed(
            (&captured.selection, Some(&captured.scene)),
            input,
            data,
            (target, after_deleted),
            deadline,
            progress,
            before_handoff,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn open_observed(
        &self,
        (source, scene): (&Selection, Option<&[u8]>),
        mut input: RequestInput,
        data: &Path,
        (target, after_deleted): (Option<SdkUuid>, Option<Uuid>),
        deadline: Instant,
        progress: &mut dyn FnMut() -> Result<()>,
        before_handoff: &mut dyn FnMut(Uuid) -> Result<()>,
    ) -> Result<(RequestInput, Selection, Option<Uuid>)> {
        ensure!(
            self.usage == NotebookUse::PageGesture,
            "A typed reply cannot navigate notebook pages"
        );
        progress()?;
        input.require_quiet()?;
        ensure!(
            self.select()? == *source,
            "Saved source changed before page opening"
        );
        let (target, operation) = if let Some(target) = target {
            let adjacent = ReaderFacts::new(
                PageKey {
                    document: source.facts.page().document,
                    page: target,
                },
                source.facts.order().to_vec(),
            )
            .map_err(|err| anyhow::anyhow!("{err:?}"))?;
            ensure!(
                source
                    .facts
                    .order()
                    .windows(2)
                    .any(|pair| pair == [source.facts.page().page, target]),
                "Bound page is not the immediate successor"
            );
            before_handoff(Uuid::new_v4())?;
            stock_notebook::swipe(&mut input, LogicalDirection::Next, deadline, None, progress)?;
            stock_notebook::wait_for_adjacent_selection(
                &source.facts,
                &adjacent,
                deadline,
                |_| {
                    progress()?;
                    input.require_quiet()?;
                    let selected = self.select()?;
                    ensure!(
                        selected.session == source.session,
                        "Stock notebook session changed"
                    );
                    Ok(selected.facts)
                },
            )?;
            (target, None)
        } else {
            let operation = Uuid::new_v4();
            let mut observe = SavedObservation {
                notebook: self,
                session: &source.session,
                progress,
            };
            let (guard, target, operation) = stock_notebook::append(
                input,
                StockAppendSource {
                    facts: &source.facts,
                    after_deleted,
                    operation: Some(operation),
                },
                data,
                scene.map(digest).as_deref(),
                deadline,
                &mut observe,
                |input, observation, claim| {
                    before_handoff(operation)?;
                    stock_notebook::swipe(
                        input,
                        LogicalDirection::Next,
                        deadline,
                        Some(claim),
                        &mut || observation.progress(),
                    )
                },
            )?;
            input = guard;
            (target, Some(operation))
        };
        input.require_quiet()?;
        let opened = self.select_in(&source.session)?;
        ensure!(
            opened.facts.page().document == source.facts.page().document
                && opened.facts.page().page == target
                && opened
                    .facts
                    .order()
                    .windows(2)
                    .any(|pair| pair == [source.facts.page().page, target]),
            "Stock navigation did not select the requested adjacent page"
        );
        Ok((input, opened, operation))
    }
}

struct SavedObservation<'a> {
    notebook: &'a Notebook,
    session: &'a str,
    progress: &'a mut dyn FnMut() -> Result<()>,
}

impl StockNotebookObservation for SavedObservation<'_> {
    fn progress(&mut self) -> Result<()> {
        (self.progress)()
    }

    fn observe(&mut self, input: &mut RequestInput, deadline: Instant) -> Result<ReaderFacts> {
        ensure!(
            Instant::now() < deadline,
            "Saved notebook observation expired"
        );
        input.require_quiet()?;
        let selection = self.notebook.select()?;
        ensure!(
            selection.session == self.session,
            "Stock notebook session changed"
        );
        Ok(selection.facts)
    }
}

/// One output's two decoded files. Equality uses fresh file bytes on every read.
#[derive(Default)]
pub(crate) struct StockMetadataCache {
    metadata: Option<CachedMetadata>,
    content: Option<CachedMetadata>,
    scratch: Vec<u8>,
    #[cfg(test)]
    decodes: usize,
}

struct CachedMetadata {
    path: PathBuf,
    bytes: Vec<u8>,
    parsed: Rc<serde_json::Value>,
}

impl StockMetadataCache {
    fn read(&mut self, path: &Path, limit: usize) -> Result<Rc<serde_json::Value>> {
        let slot = match path.extension().and_then(|ext| ext.to_str()) {
            Some("metadata") => &mut self.metadata,
            Some("content") => &mut self.content,
            _ => anyhow::bail!("Unknown stock metadata file"),
        };
        regular_into(path, limit, &mut self.scratch)?;
        if let Some(cached) = slot
            .as_ref()
            .filter(|cached| cached.path == path && cached.bytes == self.scratch)
        {
            return Ok(Rc::clone(&cached.parsed));
        }
        let parsed = Rc::new(strict_json(&self.scratch)?);
        #[cfg(test)]
        {
            self.decodes += 1;
        }
        if let Some(old) = slot.replace(CachedMetadata {
            path: path.to_owned(),
            bytes: std::mem::take(&mut self.scratch),
            parsed: Rc::clone(&parsed),
        }) {
            self.scratch = old.bytes;
        }
        Ok(parsed)
    }
}

fn read_stock_metadata(path: &Path, limit: usize) -> Result<serde_json::Value> {
    Ok(strict_json(&regular(path, limit)?)?)
}

fn regular(path: &Path, limit: usize) -> Result<Vec<u8>> {
    let mut bytes = Vec::new();
    regular_into(path, limit, &mut bytes)?;
    Ok(bytes)
}

fn regular_into(path: &Path, limit: usize, bytes: &mut Vec<u8>) -> Result<()> {
    let mut file = OpenOptions::new()
        .read(true)
        .custom_flags(nix::libc::O_NOFOLLOW | nix::libc::O_NONBLOCK)
        .open(path)?;
    let before = file.metadata()?;
    ensure!(
        before.is_file() && before.len() <= limit as u64,
        "Unsupported saved file"
    );
    bytes.clear();
    (&mut file).take(limit as u64 + 1).read_to_end(bytes)?;
    let current = fs::symlink_metadata(path)?;
    ensure!(
        current.is_file()
            && bytes.len() as u64 == before.len()
            && (
                before.dev(),
                before.ino(),
                before.len(),
                before.ctime(),
                before.ctime_nsec(),
                before.mtime(),
                before.mtime_nsec()
            ) == (
                current.dev(),
                current.ino(),
                current.len(),
                current.ctime(),
                current.ctime_nsec(),
                current.mtime(),
                current.mtime_nsec()
            ),
        "Saved notebook file changed during read"
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn stock_saved_selection_requires_matching_native_page_and_index() -> Result<()> {
        let root =
            std::env::temp_dir().join(format!("stock-reader-saved-fixture-{}", Uuid::new_v4()));
        fs::create_dir(&root)?;
        let result = (|| {
            let document = Uuid::new_v4();
            let source = Uuid::new_v4();
            let successor = Uuid::new_v4();
            let notebook = Notebook::fixture(root.clone());
            fs::write(
                &notebook.settings,
                format!("[General]\nLastOpen=@ByteArray({document})\n"),
            )?;
            let meta = root.join(format!("{document}.metadata"));
            let content = root.join(format!("{document}.content"));
            let active = |selected| {
                json!({
                    "fileType": "notebook", "orientation": "portrait", "zoomMode": "bestFit",
                    "cPages": {
                        "lastOpened": {"value": selected, "timestamp": "1:2"},
                        "pages": [
                            {"id": successor, "idx": {"value": "a!"}, "template": {"value": "Blank"}},
                            {"id": source, "idx": {"value": "a"}, "template": {"value": "Blank"}}
                        ]
                    }
                })
            };
            fs::write(&content, serde_json::to_vec(&active(source))?)?;
            fs::write(&meta, br#"{"type":"DocumentType","lastOpenedPage":0}"#)?;
            let mut reads = Vec::new();
            let selected = notebook.saved_selection_with("17:2".into(), |path, limit| {
                reads.push(path.to_owned());
                read_stock_metadata(path, limit)
            })?;
            assert_eq!(
                reads,
                [meta.clone(), content.clone(), meta.clone(), content.clone()]
            );
            assert_eq!(selected.document(), document);
            assert_eq!(selected.order(), [source, successor]);
            assert_eq!(selected.page(), source);

            // Page swipes depend on viewport geometry. Keyboard writes use
            // the selected page and character positions.
            let typed = Notebook::fixture(root.clone()).for_typed_reply();
            let mut typed_cache = StockMetadataCache::default();
            for (orientation, zoom) in [("landscape", "bestFit"), ("portrait", "customFit")] {
                let mut view = active(source);
                view["orientation"] = json!(orientation);
                view["zoomMode"] = json!(zoom);
                fs::write(&content, serde_json::to_vec(&view)?)?;
                assert!(notebook.saved_selection("17:2".into()).is_err());
                let opened = typed.saved_selection("17:2".into())?;
                assert_eq!((opened.document(), opened.page()), (document, source));
                assert_eq!(
                    typed.saved_selection_with("17:2".into(), |path, limit| typed_cache
                        .read(path, limit))?,
                    opened
                );
                typed.check_saved_target(&opened)?;
                view["fileType"] = json!("pdf");
                fs::write(&content, serde_json::to_vec(&view)?)?;
                assert!(typed.saved_selection("17:2".into()).is_err());
                assert!(typed.check_saved_target(&opened).is_err());
            }
            fs::write(&content, serde_json::to_vec(&active(source))?)?;

            // Exercise the output cache through both complete selection samples.
            let mut cache = StockMetadataCache::default();
            for _ in 0..128 {
                let current = notebook
                    .saved_selection_with("17:2".into(), |path, limit| cache.read(path, limit))?;
                selected.require_same_visit(&current)?;
            }
            assert_eq!(cache.decodes, 2);

            // A same-owner byte change is decoded but can still be admitted.
            let mut revision = active(source);
            revision["fixtureChange"] = json!(true);
            fs::write(&content, serde_json::to_vec(&revision)?)?;
            let current = notebook
                .saved_selection_with("17:2".into(), |path, limit| cache.read(path, limit))?;
            selected.require_same_visit(&current)?;
            assert_eq!(cache.decodes, 3);

            // A changed visit revokes the exact write predicate even on the same page.
            revision["cPages"]["lastOpened"]["timestamp"] = json!("1:3");
            fs::write(&content, serde_json::to_vec(&revision)?)?;
            let current = notebook
                .saved_selection_with("17:2".into(), |path, limit| cache.read(path, limit))?;
            assert!(selected.require_same_visit(&current).is_err());
            assert_eq!(cache.decodes, 4);

            fs::write(&content, serde_json::to_vec(&active(source))?)?;
            let files_read = std::cell::Cell::new(0);
            let changed = notebook.read_between_selection_samples(
                "17:2".into(),
                |path, limit| {
                    files_read.set(files_read.get() + 1);
                    read_stock_metadata(path, limit)
                },
                |selection| {
                    assert_eq!(
                        Selection::page_key(selection)?.page.as_bytes(),
                        source.as_bytes()
                    );
                    assert_eq!(files_read.get(), 2);
                    let mut changed = active(source);
                    changed["customZoomOrientation"] = json!("portrait");
                    fs::write(&content, serde_json::to_vec(&changed)?)?;
                    Ok(())
                },
            );
            assert_eq!(files_read.get(), 4);
            assert_eq!(
                changed
                    .expect_err("changed navigation sample was admitted")
                    .to_string(),
                "Saved notebook selection changed"
            );

            for use_cache in [false, true] {
                fs::write(&content, serde_json::to_vec(&active(source))?)?;
                if use_cache {
                    notebook.saved_selection_with("17:2".into(), |path, limit| {
                        cache.read(path, limit)
                    })?;
                }
                let before = cache.decodes;
                let mut files_read = 0;
                let changed_template =
                    notebook.saved_selection_with("17:2".into(), |path, limit| {
                        files_read += 1;
                        if files_read == 4 {
                            let mut changed = active(source);
                            changed["cPages"]["pages"][1]["template"]["value"] = json!("Grid");
                            fs::write(&content, serde_json::to_vec(&changed)?)?;
                        }
                        if use_cache {
                            cache.read(path, limit)
                        } else {
                            read_stock_metadata(path, limit).map(Rc::new)
                        }
                    });
                assert_eq!(files_read, 4);
                assert_eq!(
                    changed_template.unwrap_err().to_string(),
                    "Saved notebook selection changed"
                );
                assert_eq!(cache.decodes - before, usize::from(use_cache));
            }

            let mut ruled_successor = active(successor);
            ruled_successor["cPages"]["pages"][0]["template"]["value"] = json!("P Lines medium");
            fs::write(&content, serde_json::to_vec(&ruled_successor)?)?;
            assert!(notebook.saved_selection("17:2".into()).is_err());
            fs::write(&meta, br#"{"type":"DocumentType","lastOpenedPage":1}"#)?;
            let selected = notebook.saved_selection("17:2".into())?;
            assert_eq!(selected.page(), successor);
            assert_eq!(selected.template, "P Lines medium");
            let retired = Uuid::new_v4();
            assert!(!notebook.confirms_page_deleted(&selected, retired)?);
            let tombstone = json!({"id": retired, "deleted": {"value": true}});
            ruled_successor["cPages"]["pages"]
                .as_array_mut()
                .unwrap()
                .push(tombstone.clone());
            fs::write(&content, serde_json::to_vec(&ruled_successor)?)?;
            assert!(notebook.confirms_page_deleted(&selected, retired)?);
            ruled_successor["cPages"]["pages"]
                .as_array_mut()
                .unwrap()
                .push(tombstone);
            fs::write(&content, serde_json::to_vec(&ruled_successor)?)?;
            assert!(!notebook.confirms_page_deleted(&selected, retired)?);
            fs::write(&notebook.settings, b"[General]\nLastOpen=@ByteArray()\n")?;
            assert!(notebook.saved_selection("17:2".into()).is_err());
            Ok(())
        })();
        for path in fs::read_dir(&root)? {
            fs::remove_file(path?.path())?;
        }
        fs::remove_dir(root)?;
        result
    }
}
