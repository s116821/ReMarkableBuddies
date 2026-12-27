use super::{
    native_page::{self, NavigationMetadata},
    native_text,
    request_input::RequestInput,
    stock_notebook,
};
use crate::{
    config::inspection::strict_json,
    storage::{digest, Uuid},
    workflow::resident_output::{StockAppendSource, StockNotebookObservation},
};
use anyhow::{ensure, Context, Result};
use nix::{
    errno::Errno,
    sys::inotify::{AddWatchFlags as Event, InitFlags, Inotify, InotifyEvent, WatchDescriptor},
};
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

#[cfg(feature = "development-rm1-observation")]
mod rm1;
#[cfg(feature = "development-rm1-observation")]
pub(super) use rm1::observe_rm1_source;

const ROOT: &str = "/home/root/.local/share/remarkable/xochitl";
const SETTINGS: &str = "/home/root/.config/remarkable/xochitl.conf";
const PDF_LIMIT: usize = 8 * 1024 * 1024;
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
    pub(crate) pdf: Option<PdfLayout>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct PdfLayout {
    pub(crate) count: usize,
    pub(crate) index: Option<usize>,
    redirects: Vec<(String, u64)>,
}

impl PdfLayout {
    fn read(
        page: &str,
        order: &[native_page::OrderedPage],
        content: &serde_json::Value,
    ) -> Result<Self> {
        let count = content["cPages"]["original"]["value"]
            .as_u64()
            .filter(|count| (1..=256).contains(count))
            .context("Invalid original PDF page count")? as usize;
        ensure!(
            content["transform"].is_null()
                || content["transform"]
                    == serde_json::json!({
                        "m11": 1, "m12": 0, "m13": 0, "m21": 0, "m22": 1, "m23": 0,
                        "m31": 0, "m32": 0, "m33": 1
                    }),
            "Unsupported stock PDF view transform"
        );
        let mut seen = std::collections::BTreeSet::new();
        let redirects = order
            .iter()
            .filter_map(|row| row.redirect.map(|index| (row.id.clone(), index)))
            .collect::<Vec<_>>();
        ensure!(
            redirects.iter().all(|(_, index)| seen.insert(*index)),
            "Ambiguous original PDF redirects"
        );
        let index = redirects
            .iter()
            .find(|(id, _)| id == page)
            .map(|(_, index)| *index as usize);
        Ok(Self {
            count,
            index,
            redirects,
        })
    }
}

impl Selection {
    fn page_key(saved: &NavigationMetadata) -> Result<PageKey> {
        ensure!(
            saved.index_matches,
            "Saved notebook page and index disagree"
        );
        let id = |value: &str| SdkUuid::parse(value).context("Invalid saved page identity");
        Ok(PageKey {
            document: id(&saved.owner.document)?,
            page: id(&saved.owner.page)?,
        })
    }

    fn from_saved(
        saved: NavigationMetadata,
        (template, pdf): (String, Option<PdfLayout>),
    ) -> Result<Self> {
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
            pdf,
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
    pub(crate) pdf: Option<Vec<u8>>,
}

impl CapturedSource {
    pub(crate) fn revision(&self) -> Result<String> {
        let ink = digest(&self.scene);
        let Some(bytes) = &self.pdf else {
            return Ok(ink);
        };
        let index = self
            .selection
            .pdf
            .as_ref()
            .and_then(|layout| layout.index)
            .context("Missing captured PDF redirect")?;
        Ok(digest(&serde_json::to_vec(&(
            "stock-pdf-source-v1",
            index,
            digest(bytes),
            ink,
        ))?))
    }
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

/// Completed saves can prompt a fresh visit check. They carry no page identity.
pub(crate) struct VisitEvents {
    events: Inotify,
    settings: WatchDescriptor,
    settings_name: std::ffi::OsString,
    documents: WatchDescriptor,
}

impl VisitEvents {
    pub(crate) fn descriptor(&self) -> std::os::fd::BorrowedFd<'_> {
        std::os::fd::AsFd::as_fd(&self.events)
    }

    pub(crate) fn new(notebook: &Notebook) -> Result<Self> {
        let events = Inotify::init(InitFlags::IN_NONBLOCK | InitFlags::IN_CLOEXEC)?;
        let mask = Event::IN_ONLYDIR
            | Event::IN_DONT_FOLLOW
            | Event::IN_CLOSE_WRITE
            | Event::IN_MOVED_TO
            | Event::IN_DELETE_SELF
            | Event::IN_MOVE_SELF;
        let settings = events.add_watch(
            notebook
                .settings
                .parent()
                .context("Reader settings directory unavailable")?,
            mask,
        )?;
        let documents = events.add_watch(&notebook.root, mask)?;
        let settings_name = notebook
            .settings
            .file_name()
            .context("Reader settings name unavailable")?;
        Ok(Self {
            events,
            settings,
            settings_name: settings_name.to_owned(),
            documents,
        })
    }

    pub(crate) fn changed(&self) -> Result<bool> {
        drain_saves(&self.events, |event| {
            event.name.as_deref().is_some_and(|name| {
                !event.mask.contains(Event::IN_ISDIR)
                    && ((event.wd == self.settings && name == self.settings_name.as_os_str())
                        || (event.wd == self.documents
                            && matches!(
                                Path::new(name)
                                    .extension()
                                    .and_then(std::ffi::OsStr::to_str),
                                Some("content" | "metadata")
                            )))
            })
        })
    }
}

/// Drain one bounded batch, including any removal or loss after a matching save.
pub(crate) fn drain_saves(
    events: &Inotify,
    relevant: impl Fn(&InotifyEvent) -> bool,
) -> Result<bool> {
    Ok(drain_save_events(events, relevant, false)? == Some(true))
}

/// The last completed save or removal of the matching directory entry.
pub(crate) fn drain_save_events(
    events: &Inotify,
    relevant: impl Fn(&InotifyEvent) -> bool,
    follow_replacement: bool,
) -> Result<Option<bool>> {
    let mut saved = None;
    // Each nonblocking read is bounded by nix's inotify buffer.
    for _ in 0..8 {
        let batch = match events.read_events() {
            Ok(batch) => batch,
            Err(Errno::EAGAIN) => return Ok(saved),
            Err(error) => return Err(error.into()),
        };
        for event in batch {
            ensure!(
                !event.mask.intersects(
                    Event::IN_Q_OVERFLOW
                        | Event::IN_IGNORED
                        | Event::IN_DELETE_SELF
                        | Event::IN_MOVE_SELF
                        | Event::IN_UNMOUNT
                ),
                "Reader save event continuity lost"
            );
            if relevant(&event) {
                let complete = (!follow_replacement || !event.mask.contains(Event::IN_ISDIR))
                    && event
                        .mask
                        .intersects(Event::IN_CLOSE_WRITE | Event::IN_MOVED_TO);
                ensure!(
                    complete
                        || (follow_replacement
                            && !event.mask.contains(Event::IN_ISDIR)
                            && event
                                .mask
                                .intersects(Event::IN_MOVED_FROM | Event::IN_DELETE)),
                    "Reader save scene was removed"
                );
                saved = Some(complete);
            }
        }
    }
    anyhow::bail!("Reader save event traffic exceeded readback bound")
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum NotebookUse {
    PageGesture,
    TypedReply,
    #[cfg(feature = "development-rm1-observation")]
    Rm1Observation,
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
                    template =
                        Some(self.stock_page(&saved.owner.page, &saved.order, meta, content)?);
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

    fn stock_page(
        &self,
        page: &str,
        order: &[native_page::OrderedPage],
        meta: &serde_json::Value,
        content: &serde_json::Value,
    ) -> Result<(String, Option<PdfLayout>)> {
        let is_pdf = cfg!(feature = "stock-pdf-qualification")
            && self.usage == NotebookUse::PageGesture
            && content["fileType"] == "pdf";
        ensure!(
            meta["type"] == "DocumentType"
                && meta["deleted"] != true
                && meta["parent"] != "trash"
                && (content["fileType"] == "notebook" || is_pdf),
            "Stock Reader requires an active notebook"
        );
        if self.usage != NotebookUse::TypedReply {
            ensure!(
                content["orientation"] == "portrait" && content["zoomMode"] == "bestFit",
                "Stock Reader requires a portrait best-fit notebook page"
            );
        }
        let pdf = if is_pdf {
            Some(PdfLayout::read(page, order, content)?)
        } else {
            ensure!(
                order.iter().all(|row| row.redirect.is_none()),
                "Notebook has PDF redirects"
            );
            None
        };
        if pdf.as_ref().is_some_and(|pdf| pdf.index.is_some()) {
            return Ok(("Blank".into(), pdf));
        }
        let template = content["cPages"]["pages"]
            .as_array()
            .and_then(|pages| {
                pages.iter().find(|row| {
                    row["id"] == page
                        && matches!(native_page::page_deleted(row), Ok(false))
                        && row["redir"].is_null()
                })
            })
            .and_then(|row| row["template"]["value"].as_str())
            .filter(|stem| !stem.trim().is_empty() && stem.len() < 128)
            .context("Stock Reader requires an explicit notebook template")?;
        #[cfg(feature = "development-rm1-observation")]
        if self.usage == NotebookUse::Rm1Observation {
            ensure!(template == "Blank", "RM1 preflight requires Blank paper");
        }
        Ok((template.to_owned(), pdf))
    }

    fn saved_page_layout(
        &self,
        target: &Selection,
        expected_order: Option<&[SdkUuid]>,
    ) -> Result<(String, Option<PdfLayout>)> {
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
        if let Some(expected) = expected_order {
            ensure!(
                order
                    .iter()
                    .map(|entry| SdkUuid::parse(&entry.id))
                    .eq(expected.iter().copied().map(Some)),
                "Submitted stock notebook page changed"
            );
        }
        self.stock_page(&page, &order, &metadata, &content)
    }

    /// Verify the original output's saved identity independently of selection.
    pub(crate) fn check_saved_target(&self, target: &Selection) -> Result<()> {
        ensure!(
            self.saved_page_layout(target, Some(target.facts.order()))?
                == (target.template.clone(), target.pdf.clone()),
            "Submitted stock notebook page changed"
        );
        Ok(())
    }

    /// Determine the stored document type without consulting the foreground page.
    pub(crate) fn is_saved_notebook(&self, document: Uuid) -> Result<bool> {
        let content = read_stock_metadata(
            &self.root.join(format!("{document}.content")),
            native_page::META_LIMIT,
        )?;
        Ok(content["fileType"] == "notebook")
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
                        template = Some(self.stock_page(
                            &saved.owner.page,
                            &saved.order,
                            meta,
                            content,
                        )?);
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
        let captured = self.read_saved_capture_with(&session, || {
            ensure!(
                native_page::xochitl_session(proc_root)? == session,
                "Stock notebook session changed"
            );
            Ok(())
        })?;
        self.check_session(&session)?;
        input.require_quiet()?;
        Ok(captured)
    }

    #[cfg(test)]
    pub(crate) fn read_saved_capture(&self, session: &str) -> Result<CapturedSource> {
        self.read_saved_capture_with(session, || Ok(()))
    }

    fn read_saved_capture_with(
        &self,
        session: &str,
        check_session: impl FnOnce() -> Result<()>,
    ) -> Result<CapturedSource> {
        let (selection, default_text_layout, (scene, pdf)) = self.read_between_selection_samples(
            session.to_owned(),
            read_stock_metadata,
            |source| {
                let scene = self
                    .read_scene(Selection::page_key(source)?)?
                    .context("Saved source scene unavailable")?;
                let original_pdf = source
                    .order
                    .iter()
                    .any(|row| row.id == source.owner.page && row.redirect.is_some());
                let pdf = if original_pdf {
                    ensure!(
                        native_text::recognizes_ink_only(&scene)?,
                        "Saved PDF source contains managed text"
                    );
                    Some(self.pdf_bytes(&source.owner.document)?)
                } else {
                    None
                };
                check_session()?;
                Ok((scene, pdf))
            },
        )?;
        ensure!(
            selection.pdf.is_none() || pdf.is_some(),
            "Stock PDF source lacks an original redirect"
        );
        Ok(CapturedSource {
            selection,
            scene,
            pdf,
            default_text_layout,
        })
    }

    pub(crate) fn observe_blank_start(
        &self,
        input: &mut RequestInput,
    ) -> Result<(Selection, Option<Vec<u8>>)> {
        input.require_quiet()?;
        let source = self.select()?;
        ensure!(
            source.pdf.is_none(),
            "Stock blank-start requires a notebook"
        );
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
        self.open_admitted(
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
        let mut layout = None;
        let saved = native_page::observed_navigation_with(
            &self.root,
            &self.settings,
            source.session.clone(),
            &mut read_stock_metadata,
            |saved, meta, content| {
                layout = Some(self.stock_page(&saved.owner.page, &saved.order, meta, content)?);
                deleted = native_page::page_marked_deleted(content, page)?;
                Ok(())
            },
        )?;
        Ok(deleted
            && Selection::from_saved(saved, layout.context("Saved source layout unavailable")?)?
                == *source)
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn open_admitted(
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
            stock_notebook::swipe(
                &mut input,
                LogicalDirection::Next,
                deadline,
                None,
                &source.facts,
                &mut SavedObservation {
                    notebook: self,
                    session: &source.session,
                    progress,
                },
                || Ok(()),
            )?;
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
                        &source.facts,
                        observation,
                        || Ok(()),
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
        match (&source.pdf, &opened.pdf) {
            (None, None) => {}
            (Some(before), Some(after)) => ensure!(
                after.index.is_none()
                    && before.count == after.count
                    && before.redirects == after.redirects,
                "Stock PDF redirects or destination changed"
            ),
            _ => anyhow::bail!("Stock document kind changed"),
        }
        Ok((input, opened, operation))
    }

    fn pdf_bytes(&self, document: &str) -> Result<Vec<u8>> {
        regular(&self.root.join(format!("{document}.pdf")), PDF_LIMIT)
    }

    pub(crate) fn check_captured_pdf(&self, captured: &CapturedSource) -> Result<()> {
        if let Some(bytes) = &captured.pdf {
            let document = captured.selection.document().to_string();
            ensure!(
                self.pdf_bytes(&document)? == *bytes,
                "Original stock PDF changed"
            );
            ensure!(
                self.scene(&captured.selection)?.as_deref() == Some(captured.scene.as_slice()),
                "Original stock PDF ink changed"
            );
        }
        Ok(())
    }

    /// Writer exports the source page captured before opening the conversation.
    pub(crate) fn check_writer_source(&self, captured: &CapturedSource) -> Result<()> {
        if captured.pdf.is_some() {
            let expected = captured
                .selection
                .pdf
                .as_ref()
                .context("Missing captured PDF layout")?;
            let (_, layout) = self.saved_page_layout(&captured.selection, None)?;
            let layout = layout.context("Original stock PDF page unavailable")?;
            ensure!(
                expected.index.is_some()
                    && layout.index == expected.index
                    && layout.count == expected.count,
                "Original stock PDF page mapping changed"
            );
            return self.check_captured_pdf(captured);
        }
        ensure!(
            captured.selection.pdf.is_none()
                && self.scene(&captured.selection)?.as_deref() == Some(captured.scene.as_slice()),
            "Saved source ink changed before note export"
        );
        Ok(())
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
            let visits = VisitEvents::new(&notebook)?;
            let input = crate::device::input_observer::InputObserver::scripted(vec![]);
            let visit_ready =
                || input.wait_for_activity(std::time::Duration::ZERO, Some(visits.descriptor()));
            assert!(!visit_ready()?);
            assert!(!visits.changed()?);
            fs::write(
                &notebook.settings,
                format!("[General]\nLastOpen=@ByteArray({document})\n"),
            )?;
            assert!(visit_ready()?);
            assert!(visits.changed()?);
            assert!(!visit_ready()?);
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
            let temp = root.join("pending");
            fs::write(&temp, serde_json::to_vec(&active(source))?)?;
            assert!(!visits.changed()?);
            fs::rename(&temp, &content)?;
            assert!(visits.changed()?);
            fs::write(&meta, br#"{"type":"DocumentType","lastOpenedPage":0}"#)?;
            assert!(visits.changed()?);
            assert!(!visits.changed()?);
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
