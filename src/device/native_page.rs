//! Read-only persisted page candidates. Metadata describes the last-opened page,
//! not proof that the document is still on screen. Continuous input ownership and
//! an established editing contract remain mandatory before `supported` is set.
use crate::workflow::history::{Owner, PageState};
use anyhow::{ensure, Context, Result};
use serde_json::Value;
use std::{
    fs,
    io::Read,
    path::{Path, PathBuf},
};

pub(super) const META_LIMIT: usize = 1024 * 1024;

fn bounded(path: &Path, limit: usize) -> Result<Vec<u8>> {
    let mut bytes = Vec::new();
    fs::File::open(path)?
        .take(limit as u64 + 1)
        .read_to_end(&mut bytes)?;
    ensure!(bytes.len() <= limit, "Native metadata/page exceeds limit");
    Ok(bytes)
}

fn uuid(value: &str) -> bool {
    value.len() == 36
        && value.bytes().enumerate().all(|(i, c)| {
            if matches!(i, 8 | 13 | 18 | 23) {
                c == b'-'
            } else {
                c.is_ascii_hexdigit()
            }
        })
}

fn latest(entries: &[(String, Value)]) -> Result<(String, usize)> {
    let mut chosen = None;
    let mut time = 0;
    let mut ambiguous = false;
    for (id, value) in entries {
        if value["type"] != "DocumentType" || value["deleted"] == true || value["parent"] == "trash"
        {
            continue;
        }
        let Some(opened) = value["lastOpened"].as_str() else {
            continue;
        };
        let opened: u64 = opened.parse().context("Invalid native last-opened time")?;
        if opened == 0 {
            continue;
        }
        ensure!(uuid(id), "Invalid native document ID");
        if opened > time {
            time = opened;
            chosen = Some((
                id.clone(),
                usize::try_from(
                    value["lastOpenedPage"]
                        .as_u64()
                        .context("Missing last-opened page index")?,
                )?,
            ));
            ambiguous = false;
        } else if opened == time {
            ambiguous = true;
        }
    }
    ensure!(!ambiguous, "Ambiguous last-opened document");
    chosen.context("No last-opened document")
}

fn documents(root: &Path) -> Result<Vec<(String, Value)>> {
    let mut entries = Vec::new();
    for entry in fs::read_dir(root)? {
        let entry = entry?;
        let path = entry.path();
        if path.extension().is_none_or(|ext| ext != "metadata") {
            continue;
        }
        ensure!(entries.len() < 4096, "Native document inventory limit");
        let id = path
            .file_stem()
            .and_then(|s| s.to_str())
            .context("Invalid metadata path")?
            .to_owned();
        let value = serde_json::from_slice(&bounded(&path, META_LIMIT)?)?;
        entries.push((id, value));
    }
    Ok(entries)
}

fn last_opened_identity(content: &Value) -> Result<(&str, &str)> {
    let last = &content["cPages"]["lastOpened"];
    let page = last["value"].as_str().context("Missing native page ID")?;
    ensure!(uuid(page), "Invalid native page ID");
    let visit = last["timestamp"]
        .as_str()
        .context("Missing native visit revision")?;
    let (author, revision) = visit
        .split_once(':')
        .context("Invalid native visit revision")?;
    author.parse::<u64>()?;
    revision.parse::<u64>()?;
    Ok((page, visit))
}

/// cPages can persist the deletion bit as an integer (observed on 3.29.2.1).
/// Document metadata uses a different, top-level flag.
pub(crate) fn page_deleted(row: &Value) -> Result<bool> {
    let Some(deleted) = row.get("deleted") else {
        return Ok(false);
    };
    match &deleted["value"] {
        Value::Bool(value) => Ok(*value),
        Value::Number(value) if value.as_u64() == Some(1) => Ok(true),
        Value::Number(value) if value.as_u64() == Some(0) => Ok(false),
        _ => anyhow::bail!("unknown page deletion state"),
    }
}

#[cfg(all(target_os = "linux", feature = "installed-resident-output"))]
pub(crate) fn page_marked_deleted(content: &Value, target: crate::storage::Uuid) -> Result<bool> {
    let target = target.to_string();
    let entries = content["cPages"]["pages"]
        .as_array()
        .context("saved notebook pages absent")?;
    let mut matching = entries.iter().filter(|entry| {
        entry["id"]
            .as_str()
            .is_some_and(|id| id.eq_ignore_ascii_case(&target))
    });
    let Some(entry) = matching.next() else {
        return Ok(false);
    };
    Ok(page_deleted(entry)? && matching.next().is_none())
}

/// Visible (ordering key, page ID) pairs from the saved notebook.
pub(crate) fn saved_page_order(content: &Value) -> Result<Vec<(&str, &str)>> {
    let pages = content["cPages"]["pages"]
        .as_array()
        .context("Missing native page order")?;
    ensure!(
        !pages.is_empty() && pages.len() <= 10000,
        "Native page count limit"
    );
    let mut order = Vec::new();
    for entry in pages {
        if page_deleted(entry)? {
            continue;
        }
        let id = entry["id"].as_str().context("Missing ordered page ID")?;
        let idx = entry["idx"]["value"]
            .as_str()
            .context("Missing page ordering key")?;
        ensure!(
            uuid(id) && !idx.is_empty() && idx.len() <= 256,
            "Invalid page ordering entry"
        );
        order.push((idx, id));
    }
    order.sort_unstable();
    ensure!(
        !order.windows(2).any(|p| p[0].0 == p[1].0),
        "Ambiguous page ordering keys"
    );
    Ok(order)
}

fn page_identity(content: &Value, expected_index: usize) -> Result<(String, String)> {
    let (page, visit) = last_opened_identity(content)?;
    let order = saved_page_order(content)?;
    ensure!(
        order.iter().filter(|(_, id)| *id == page).count() == 1
            && order.get(expected_index).is_some_and(|(_, id)| *id == page),
        "Page metadata is inconsistent or not settled"
    );
    Ok((page.into(), visit.into()))
}

pub fn candidate(root: &Path, session: String) -> Result<PageState> {
    let selected = latest(&documents(root)?)?;
    let result = load_selected(root, session, &selected)?;
    ensure!(
        selected == latest(&documents(root)?)?,
        "Last-opened metadata changed during observation"
    );
    Ok(result)
}

fn parse_last_open(settings: &str) -> Result<Option<String>> {
    let mut section = "";
    let mut found = None;
    for line in settings.lines().map(str::trim) {
        if line.starts_with('[') && line.ends_with(']') {
            section = &line[1..line.len() - 1];
        }
        if !matches!(section, "" | "General") {
            continue;
        }
        if let Some(value) = line.strip_prefix("LastOpen=") {
            ensure!(found.is_none(), "Duplicate LastOpen setting");
            let value = value
                .strip_prefix("@ByteArray(")
                .and_then(|v| v.strip_suffix(')'))
                .context("Unsupported LastOpen encoding")?;
            ensure!(
                value.is_empty() || uuid(value),
                "Invalid LastOpen document ID"
            );
            found = Some((!value.is_empty()).then(|| value.to_owned()));
        }
    }
    found.context("Missing LastOpen setting")
}

fn last_open(settings: &Path) -> Result<Option<String>> {
    let bytes = bounded(settings, META_LIMIT)?;
    parse_last_open(std::str::from_utf8(&bytes)?)
}

/// An explicitly empty LastOpen from the observed stock session.
#[derive(Debug)]
pub(crate) struct NoOpenDocument {
    pub(crate) session: String,
}

impl std::fmt::Display for NoOpenDocument {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("No open document")
    }
}

fn require_open_document(settings: &Path, session: &str) -> Result<String> {
    if let Some(document) = last_open(settings)? {
        return Ok(document);
    }
    // Only a closed notebook needs a new, session-checked reading. Keep
    // ordinary page observation on its existing fast path.
    read_document_in_session(settings, session, || {
        session_matches(Path::new("/proc"), session)
    })
}

pub(crate) fn read_document_in_session(
    settings: &Path,
    session: &str,
    mut session_is_current: impl FnMut() -> Result<bool>,
) -> Result<String> {
    ensure!(
        session_is_current()?,
        "Native session changed before reading LastOpen"
    );
    let document = last_open(settings)?;
    ensure!(
        session_is_current()?,
        "Native session changed while reading LastOpen"
    );
    document.with_context(|| NoOpenDocument {
        session: session.to_owned(),
    })
}

pub fn observed_owner(root: &Path, settings: &Path, session: String) -> Result<Owner> {
    let document = require_open_document(settings, &session)?;
    let metadata: Value = serde_json::from_slice(&bounded(
        &root.join(format!("{document}.metadata")),
        META_LIMIT,
    )?)?;
    let content: Value = serde_json::from_slice(&bounded(
        &root.join(format!("{document}.content")),
        META_LIMIT,
    )?)?;
    let index = usize::try_from(
        metadata["lastOpenedPage"]
            .as_u64()
            .context("Missing page index")?,
    )?;
    let (page, visit) = page_identity(&content, index)?;
    ensure!(
        last_open(settings)?.as_ref() == Some(&document),
        "Open document changed during observation"
    );
    Ok(Owner {
        document,
        page,
        visit,
        session,
    })
}

#[cfg(any(target_os = "linux", test))]
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct OrderedPage {
    pub id: String,
    pub key: String,
    pub redirect: Option<u64>,
}

#[cfg(any(target_os = "linux", test))]
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct NavigationMetadata {
    pub owner: Owner,
    pub order: Vec<OrderedPage>,
    // The independently persisted index can lag cPages during a transition.
    // Such a sample is pending, never a stable current/destination owner.
    pub index_matches: bool,
    // Persisted gesture configuration only, never active-page authority.
    pub orientation: remarkable_open_sdk::navigation::gesture::Orientation,
}

#[cfg(any(target_os = "linux", test))]
pub(crate) fn ordered_pages(content: &Value) -> Result<Vec<OrderedPage>> {
    let entries = content["cPages"]["pages"]
        .as_array()
        .context("Missing navigation page order")?;
    ensure!(
        !entries.is_empty() && entries.len() <= 10000,
        "Navigation page count limit"
    );
    let mut order = Vec::new();
    let mut ids = std::collections::BTreeSet::new();
    for entry in entries {
        if page_deleted(entry)? {
            continue;
        }
        let id = entry["id"].as_str().context("Missing navigation page ID")?;
        let key = entry["idx"]["value"]
            .as_str()
            .context("Missing navigation ordering key")?;
        ensure!(
            uuid(id) && !key.is_empty() && key.len() <= 256 && ids.insert(id),
            "Invalid or duplicate navigation page"
        );
        let redirect = if entry["redir"].is_null() {
            None
        } else {
            let value = entry["redir"]["value"]
                .as_u64()
                .context("Unknown PDF page redirect")?;
            ensure!(
                content["cPages"]["original"]["value"]
                    .as_u64()
                    .is_some_and(|count| value < count),
                "PDF page redirect outside original page count"
            );
            Some(value)
        };
        order.push(OrderedPage {
            id: id.into(),
            key: key.into(),
            redirect,
        });
    }
    order.sort_by(|a, b| a.key.cmp(&b.key));
    ensure!(
        !order.is_empty() && !order.windows(2).any(|p| p[0].key == p[1].key),
        "Ambiguous navigation page order"
    );
    Ok(order)
}

#[cfg(target_os = "linux")]
pub(crate) fn original_pdf_mapping(
    raw: &[u8],
    observed: &remarkable_open_sdk::native_adapter::ReaderFacts,
) -> Result<(u32, u32)> {
    let content =
        crate::config::inspection::strict_json(raw).context("Invalid original PDF page table")?;
    ensure!(
        content["fileType"] == "pdf",
        "Unsupported original document type"
    );
    pdf_mapping(&content, observed, false)?.context("Reader page has no original PDF redirect")
}

#[cfg(all(test, target_os = "linux", feature = "installed-resident-output"))]
fn ordinary_pdf_mapping(
    raw: &[u8],
    observed: &remarkable_open_sdk::native_adapter::ReaderFacts,
) -> Result<Option<(u32, u32)>> {
    Ok(match ordinary_book_mapping(raw, observed, true, false)? {
        Some(OriginalBookPage::Pdf { pages, redirect }) => Some((pages, redirect)),
        _ => None,
    })
}

#[cfg(target_os = "linux")]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum OriginalBookPage {
    Pdf { pages: u32, redirect: u32 },
    Epub,
}

#[cfg(all(target_os = "linux", feature = "installed-resident-output"))]
pub(crate) fn ordinary_book_mapping(
    raw: &[u8],
    observed: &remarkable_open_sdk::native_adapter::ReaderFacts,
    pdf_enabled: bool,
    epub_enabled: bool,
) -> Result<Option<OriginalBookPage>> {
    let content =
        crate::config::inspection::strict_json(raw).context("Invalid original page table")?;
    match content["fileType"].as_str() {
        Some("pdf") if pdf_enabled => Ok(pdf_mapping(&content, observed, true)?
            .map(|(pages, redirect)| OriginalBookPage::Pdf { pages, redirect })),
        // A rendered redirect distinguishes a book page from an inserted note.
        // Only the EPUB spine can identify the sections returned by retrieval.
        Some("epub") if epub_enabled => {
            Ok(rendered_mapping(&content, observed, true)?.map(|_| OriginalBookPage::Epub))
        }
        Some("pdf" | "notebook" | "epub") => Ok(None),
        _ => anyhow::bail!("Unsupported original document type"),
    }
}

#[cfg(target_os = "linux")]
fn pdf_mapping(
    content: &Value,
    observed: &remarkable_open_sdk::native_adapter::ReaderFacts,
    ordinary: bool,
) -> Result<Option<(u32, u32)>> {
    let mapping = if ordinary && is_format_one_pdf(content) {
        legacy_pdf_mapping(content, observed)?
    } else {
        rendered_mapping(content, observed, ordinary)?
    };
    let Some((count, redirect)) = mapping else {
        return Ok(None);
    };
    ensure!(count <= 256, "Invalid original PDF page count");
    Ok(Some((count as u32, redirect as u32)))
}

#[cfg(target_os = "linux")]
pub(crate) fn is_format_one_pdf(content: &Value) -> bool {
    content["fileType"] == "pdf"
        && content.get("cPages").is_none()
        && content["formatVersion"].as_u64() == Some(1)
}

/// A format-1 PDF stores page IDs and their original PDF indices in parallel arrays.
/// The SDK supplies the current page and its order independently.
#[cfg(target_os = "linux")]
pub(crate) fn legacy_pdf_mapping(
    content: &Value,
    observed: &remarkable_open_sdk::native_adapter::ReaderFacts,
) -> Result<Option<(u64, u64)>> {
    let count = content["originalPageCount"]
        .as_u64()
        .filter(|&count| count > 0)
        .context("Invalid original PDF page count")?;
    let pages = content["pages"]
        .as_array()
        .context("Missing format-1 PDF pages")?;
    let redirects = content["redirectionPageMap"]
        .as_array()
        .context("Missing format-1 PDF redirects")?;
    ensure!(
        (1..=10000).contains(&pages.len())
            && content["pageCount"].as_u64() == Some(pages.len() as u64)
            && pages.len() == redirects.len()
            && pages.len() == observed.order().len(),
        "Invalid format-1 PDF page table"
    );

    let mut seen = std::collections::BTreeSet::new();
    let mut current = None;
    for ((page, redirect), live) in pages.iter().zip(redirects).zip(observed.order()) {
        let id = page.as_str().context("Invalid format-1 PDF page ID")?;
        ensure!(
            id == live.to_string(),
            "Original document page order changed"
        );
        let index = redirect.as_i64().context("Invalid format-1 PDF redirect")?;
        if index == -1 {
            continue; // Inserted note page without an underlying PDF page.
        }
        let index = u64::try_from(index).context("Invalid format-1 PDF redirect")?;
        ensure!(
            index < count && seen.insert(index),
            "Invalid or repeated format-1 PDF redirect"
        );
        if *live == observed.page().page {
            current = Some((count, index));
        }
    }
    Ok(current)
}

#[cfg(target_os = "linux")]
fn rendered_mapping(
    content: &Value,
    observed: &remarkable_open_sdk::native_adapter::ReaderFacts,
    allow_null_redirect: bool,
) -> Result<Option<(u64, u64)>> {
    let count = content["cPages"]["original"]["value"]
        .as_u64()
        .filter(|&count| count > 0 && (allow_null_redirect || count <= 256))
        .context("Invalid original document page count")?;
    let order = ordered_pages(content)?;
    // Ordinary navigation accepts explicit null for notes. Selected PDF
    // admission retains its stricter check on every declared redirect.
    ensure!(
        content["cPages"]["pages"]
            .as_array()
            .is_some_and(|pages| pages.iter().all(|page| {
                page.get("redir").is_none_or(|redirect| {
                    (allow_null_redirect && redirect.is_null())
                        || redirect["value"]
                            .as_u64()
                            .is_some_and(|index| index < count)
                })
            })),
        "Invalid original document redirect table"
    );
    ensure!(
        order.len() == observed.order().len()
            && order
                .iter()
                .zip(observed.order())
                .all(|(row, id)| row.id == id.to_string()),
        "Original document page order changed"
    );
    let mut redirects = std::collections::BTreeSet::new();
    ensure!(
        order
            .iter()
            .filter_map(|page| page.redirect)
            .all(|index| redirects.insert(index)),
        "Ambiguous original document redirects"
    );
    let page = observed.page().page.to_string();
    let redirect = order
        .iter()
        .find(|row| row.id == page)
        .context("Reader page is absent from the original document order")?
        .redirect;
    let Some(redirect) = redirect else {
        return Ok(None);
    };
    Ok(Some((count, redirect)))
}

#[cfg(any(target_os = "linux", test))]
fn navigation_metadata(
    document: String,
    session: String,
    metadata: &Value,
    content: &Value,
) -> Result<NavigationMetadata> {
    ensure!(uuid(&document), "Invalid navigation document ID");
    let order = ordered_pages(content)?;
    let (page, visit) = last_opened_identity(content)?;
    let current_index = order
        .iter()
        .position(|entry| entry.id == page)
        .context("Navigation current page absent from order")?;
    let index = usize::try_from(
        metadata["lastOpenedPage"]
            .as_u64()
            .context("Missing navigation current index")?,
    )?;
    ensure!(
        index < order.len(),
        "Navigation current index outside page order"
    );
    Ok(NavigationMetadata {
        owner: Owner {
            document,
            page: page.into(),
            visit: visit.into(),
            session,
        },
        order,
        index_matches: index == current_index,
        orientation: match content["customZoomOrientation"].as_str() {
            Some("portrait") => remarkable_open_sdk::navigation::gesture::Orientation::Portrait,
            // Do not guess handedness from the generic persisted landscape label.
            _ => remarkable_open_sdk::navigation::gesture::Orientation::Unknown,
        },
    })
}

#[cfg(any(target_os = "linux", test))]
pub(crate) fn observed_navigation(
    root: &Path,
    settings: &Path,
    session: String,
) -> Result<NavigationMetadata> {
    observed_navigation_with(
        root,
        settings,
        session,
        &mut |path, limit| -> Result<Value> { Ok(serde_json::from_slice(&bounded(path, limit)?)?) },
        |_, _, _| Ok(()),
    )
}

#[cfg(any(target_os = "linux", test))]
pub(super) fn observed_navigation_with<T: std::borrow::Borrow<Value>>(
    root: &Path,
    settings: &Path,
    session: String,
    read: &mut impl FnMut(&Path, usize) -> Result<T>,
    inspect: impl FnOnce(&NavigationMetadata, &Value, &Value) -> Result<()>,
) -> Result<NavigationMetadata> {
    let document = last_open(settings)?.context("No open navigation document")?;
    let metadata = read(&root.join(format!("{document}.metadata")), META_LIMIT)?;
    let content = read(&root.join(format!("{document}.content")), META_LIMIT)?;
    let (metadata, content) = (metadata.borrow(), content.borrow());
    let result = navigation_metadata(document.clone(), session, metadata, content)?;
    ensure!(
        last_open(settings)?.as_ref() == Some(&document),
        "Navigation document changed during metadata read"
    );
    inspect(&result, metadata, content)?;
    Ok(result)
}

pub fn verified_contract(model: super::DeviceModel, release: &str) -> bool {
    let versions: Vec<_> = release
        .lines()
        .filter_map(|line| line.strip_prefix("IMG_VERSION="))
        .collect();
    model == super::DeviceModel::Remarkable2
        && versions.len() == 1
        && versions[0].trim().trim_matches('"') == "3.28.0.172"
}

pub fn session_matches(proc_root: &Path, session: &str) -> Result<bool> {
    let (pid, expected) = session
        .split_once(':')
        .context("Invalid recorded native session")?;
    ensure!(
        !pid.is_empty() && pid.bytes().all(|c| c.is_ascii_digit()),
        "Invalid recorded PID"
    );
    let expected: u64 = expected.parse()?;
    let path = proc_root.join(pid);
    let comm = bounded(&path.join("comm"), 256)?;
    let stat = String::from_utf8(bounded(&path.join("stat"), 16384)?)?;
    let fields = stat
        .rsplit_once(')')
        .context("Invalid native process stat")?
        .1;
    match comm.as_slice() {
        b"xochitl\n" => {}
        #[cfg(all(target_os = "linux", feature = "installed-resident-output"))]
        b"reader\n" => {
            // The supervisor starts its pinned copy under this name. Only
            // recheck an existing session here, never discover one by name.
            use crate::workflow::resident_supervisor::recovery::LEASE_DIRECTORY;
            let parent = fields
                .split_whitespace()
                .nth(1)
                .and_then(|pid| pid.parse::<u32>().ok());
            let exe = fs::read_link(path.join("exe"))?;
            let session = exe
                .strip_prefix(LEASE_DIRECTORY)
                .ok()
                .and_then(|relative| relative.to_str())
                .and_then(|tail| tail.strip_prefix("session-"))
                .and_then(|leaf| leaf.strip_suffix("/reader"));
            ensure!(
                parent == Some(std::process::id()) && session.is_some_and(uuid),
                "Native reader is not the supervised editor"
            );
        }
        _ => anyhow::bail!("Native process identity changed"),
    }
    let start: u64 = fields
        .split_whitespace()
        .nth(19)
        .context("Missing native start ticks")?
        .parse()?;
    Ok(start == expected)
}

/// LastOpen was observed clearing in the library and following document opens.
/// It persists in the page overview, so input observation is still essential.
/// Never infer editing permission from this read-only result alone.
pub fn observed_candidate(root: &Path, settings: &Path, session: String) -> Result<PageState> {
    let document = require_open_document(settings, &session)?;
    let metadata: Value = serde_json::from_slice(&bounded(
        &root.join(format!("{document}.metadata")),
        META_LIMIT,
    )?)?;
    let index = usize::try_from(
        metadata["lastOpenedPage"]
            .as_u64()
            .context("Missing page index")?,
    )?;
    let result = load_selected(root, session, &(document.clone(), index))?;
    ensure!(
        last_open(settings)?.as_ref() == Some(&document),
        "Open document changed during observation"
    );
    Ok(result)
}

#[cfg(target_os = "linux")]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum OrdinaryPage {
    Notebook,
    OriginalPdf,
    InsertedPdfNote,
}

#[cfg(target_os = "linux")]
pub(crate) fn eligible_page(content: &Value, page: &Value, installed: bool) -> bool {
    let notebook = content["fileType"] == "notebook";
    let live =
        page.get("deleted").is_none() || (installed && matches!(page_deleted(page), Ok(false)));
    live && (!notebook || (page["template"]["value"] == "Blank" && page.get("redir").is_none()))
}

#[cfg(target_os = "linux")]
pub(crate) fn backing_page(
    content: &Value,
    pages: &[Value],
    page: &Value,
    installed: bool,
) -> Result<Option<OrdinaryPage>> {
    if !eligible_page(content, page, installed) {
        return Ok(None);
    }
    match content["fileType"].as_str() {
        Some("notebook") => Ok(Some(OrdinaryPage::Notebook)),
        Some("pdf") => {
            let count = content["cPages"]["original"]["value"]
                .as_u64()
                .context("original PDF page count absent")?;
            let mut redirects = std::collections::HashSet::new();
            for candidate in pages {
                let Some(redirect) = candidate.get("redir") else {
                    continue;
                };
                if installed && redirect.is_null() {
                    continue;
                }
                let index = redirect["value"].as_u64().context("invalid PDF redirect")?;
                if index >= count {
                    return Ok(None);
                }
                if installed && page_deleted(candidate)? {
                    continue;
                }
                if !redirects.insert(index) {
                    return Ok(None);
                }
            }
            if !page["redir"].is_null() {
                Ok(Some(OrdinaryPage::OriginalPdf))
            } else if installed && page.get("template").is_none() && !redirects.is_empty() {
                Ok(Some(OrdinaryPage::InsertedPdfNote))
            } else {
                Ok(None)
            }
        }
        _ => Ok(None),
    }
}

/// The current request guard brackets this read. A blank-looking viewport
/// cannot tell an empty note from an annotation layer over a printed PDF page.
#[cfg(target_os = "linux")]
pub(super) fn prepared_scene_is_empty(root: &Path, owner: &Owner) -> Result<bool> {
    ensure!(
        uuid(&owner.document) && uuid(&owner.page),
        "Invalid page identity"
    );
    let table_path = root.join(format!("{}.content", owner.document));
    let table = bounded(&table_path, META_LIMIT)?;
    let content: Value = serde_json::from_slice(&table)?;
    if last_opened_identity(&content)? != (owner.page.as_str(), owner.visit.as_str()) {
        return Ok(false);
    }
    let rows = content["cPages"]["pages"]
        .as_array()
        .context("Missing page table")?;
    let mut selected = rows.iter().filter(|row| {
        row["id"]
            .as_str()
            .is_some_and(|id| id.eq_ignore_ascii_case(&owner.page))
    });
    let Some(row) = selected.next() else {
        return Ok(false);
    };
    if selected.next().is_some()
        || !matches!(
            backing_page(&content, rows, row, true)?,
            Some(OrdinaryPage::Notebook | OrdinaryPage::InsertedPdfNote)
        )
    {
        return Ok(false);
    }

    let path = root
        .join(&owner.document)
        .join(format!("{}.rm", owner.page));
    let empty = match bounded(&path, 16 * 1024 * 1024) {
        Ok(scene) => {
            super::native_text::recognizes_empty_scene(&scene)?
                && scene == bounded(&path, 16 * 1024 * 1024)?
        }
        Err(error)
            if error
                .downcast_ref::<std::io::Error>()
                .is_some_and(|io| io.kind() == std::io::ErrorKind::NotFound) =>
        {
            !path.try_exists()?
        }
        Err(error) => return Err(error),
    };
    Ok(empty && table == bounded(&table_path, META_LIMIT)?)
}

fn load_selected(root: &Path, session: String, selected: &(String, usize)) -> Result<PageState> {
    ensure!(!session.is_empty(), "Missing native process identity");
    let meta_path = root.join(format!("{}.metadata", selected.0));
    let content_path = root.join(format!("{}.content", selected.0));
    let metadata = bounded(&meta_path, META_LIMIT)?;
    let content = bounded(&content_path, META_LIMIT)?;
    let identity = page_identity(&serde_json::from_slice(&content)?, selected.1)?;
    let path = root.join(&selected.0).join(format!("{}.rm", identity.0));
    let native = bounded(&path, 16 * 1024 * 1024)?;
    let text = super::native_text::read(&native)?;
    ensure!(
        metadata == bounded(&meta_path, META_LIMIT)?
            && content == bounded(&content_path, META_LIMIT)?
            && native == bounded(&path, 16 * 1024 * 1024)?,
        "Native files changed during observation"
    );
    let mut seal = Vec::new();
    for bytes in [metadata, content, native] {
        seal.extend_from_slice(&(bytes.len() as u64).to_le_bytes());
        seal.extend_from_slice(&bytes);
    }
    Ok(PageState {
        owner: Owner {
            document: selected.0.clone(),
            page: identity.0,
            visit: identity.1,
            session,
        },
        content: text,
        seal,
        supported: false,
    })
}

/// PID plus kernel start ticks detects a restart even if a PID is reused.
pub fn xochitl_session(proc_root: &Path) -> Result<String> {
    let mut found = Vec::new();
    for entry in fs::read_dir(proc_root)? {
        let path: PathBuf = entry?.path();
        let Some(pid) = path
            .file_name()
            .and_then(|s| s.to_str())
            .filter(|s| !s.is_empty() && s.bytes().all(|c| c.is_ascii_digit()))
        else {
            continue;
        };
        let Ok(comm) = bounded(&path.join("comm"), 256) else {
            continue;
        };
        if comm != b"xochitl\n" {
            continue;
        }
        let stat = String::from_utf8(bounded(&path.join("stat"), 16384)?)?;
        let fields = stat
            .rsplit_once(')')
            .context("Invalid native process stat")?
            .1;
        let start: u64 = fields
            .split_whitespace()
            .nth(19)
            .context("Missing native process start ticks")?
            .parse()?;
        found.push(format!("{pid}:{start}"));
    }
    ensure!(
        found.len() == 1,
        "Native process identity is unavailable or ambiguous"
    );
    Ok(found.remove(0))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    const DOC: &str = "00000000-0000-0000-0000-000000000001";
    const PAGE: &str = "00000000-0000-0000-0000-000000000002";
    #[cfg(all(target_os = "linux", feature = "installed-resident-output"))]
    #[test]
    fn ordinary_pdf_mapping_treats_null_redirect_as_a_note_page() {
        use remarkable_open_sdk::{native_adapter::ReaderFacts, PageKey, Uuid};

        let document = Uuid::parse(DOC).unwrap();
        let original = Uuid::parse(PAGE).unwrap();
        let note = Uuid::parse("00000000-0000-0000-0000-000000000003").unwrap();
        let facts =
            |page| ReaderFacts::new(PageKey { document, page }, vec![original, note]).unwrap();
        let original_facts = facts(original);
        let note_facts = facts(note);
        let mut content = json!({
            "fileType": "pdf",
            "cPages": {"original": {"value": 1}, "pages": [
                {"id": original.to_string(), "idx": {"value": "a"}, "redir": {"value": 0}},
                {"id": note.to_string(), "idx": {"value": "b"}}
            ]}
        });

        content["cPages"]["original"]["value"] = json!(257);
        let oversized = serde_json::to_vec(&content).unwrap();
        assert_eq!(ordinary_pdf_mapping(&oversized, &note_facts).unwrap(), None);
        assert!(ordinary_pdf_mapping(&oversized, &original_facts).is_err());
        assert!(original_pdf_mapping(&oversized, &original_facts).is_err());
        let reordered = ReaderFacts::new(
            PageKey {
                document,
                page: note,
            },
            vec![note, original],
        )
        .unwrap();
        assert!(ordinary_pdf_mapping(&oversized, &reordered).is_err());
        for file_type in ["notebook", "epub"] {
            let non_pdf = serde_json::to_vec(&json!({"fileType": file_type})).unwrap();
            assert_eq!(ordinary_pdf_mapping(&non_pdf, &note_facts).unwrap(), None);
        }
        let mut ebook = content.clone();
        ebook["fileType"] = json!("epub");
        let ebook = serde_json::to_vec(&ebook).unwrap();
        assert_eq!(
            ordinary_book_mapping(&ebook, &original_facts, false, true).unwrap(),
            Some(OriginalBookPage::Epub)
        );
        assert_eq!(
            ordinary_book_mapping(&ebook, &note_facts, false, true).unwrap(),
            None
        );
        assert_eq!(
            ordinary_book_mapping(&ebook, &original_facts, true, false).unwrap(),
            None
        );
        assert!(ordinary_book_mapping(&ebook, &reordered, false, true).is_err());
        content["cPages"]["original"]["value"] = json!(1);
        let missing = serde_json::to_vec(&content).unwrap();
        assert_eq!(ordinary_pdf_mapping(&missing, &note_facts).unwrap(), None);
        assert_eq!(
            original_pdf_mapping(&missing, &original_facts).unwrap(),
            (1, 0)
        );

        content["cPages"]["pages"][1]["redir"] = Value::Null;
        let explicit_null = serde_json::to_vec(&content).unwrap();
        assert_eq!(
            ordinary_pdf_mapping(&explicit_null, &note_facts).unwrap(),
            None
        );
        assert_eq!(
            ordinary_pdf_mapping(&explicit_null, &original_facts).unwrap(),
            Some((1, 0))
        );
        assert!(original_pdf_mapping(&explicit_null, &original_facts).is_err());

        for redirect in [json!("bad"), json!({"value": null}), json!({"value": 1})] {
            content["cPages"]["pages"][1]["redir"] = redirect;
            let invalid = serde_json::to_vec(&content).unwrap();
            assert!(ordinary_pdf_mapping(&invalid, &original_facts).is_err());
            assert!(ordinary_pdf_mapping(&invalid, &note_facts).is_err());
            assert!(original_pdf_mapping(&invalid, &original_facts).is_err());
        }
    }

    #[test]
    fn navigation_order_handles_inserted_notes_and_rejects_ambiguous_redirects() {
        let note = "00000000-0000-0000-0000-000000000003";
        let third = "00000000-0000-0000-0000-000000000004";
        let content = json!({"cPages":{"lastOpened":{"value":note,"timestamp":"1:5"},"original":{"value":2},"pages":[
            {"id":third,"idx":{"value":"b"},"redir":{"value":1}},
            {"id":PAGE,"idx":{"value":"a"},"redir":{"value":0}},
            {"id":note,"idx":{"value":"ab"}}
        ]}});
        let meta = json!({"lastOpenedPage":1});
        let parsed = navigation_metadata(DOC.into(), "5:6".into(), &meta, &content).unwrap();
        assert_eq!(
            parsed
                .order
                .iter()
                .map(|p| p.id.as_str())
                .collect::<Vec<_>>(),
            [PAGE, note, third]
        );
        assert_eq!(
            parsed.orientation,
            remarkable_open_sdk::navigation::gesture::Orientation::Unknown
        );
        for (label, expected) in [
            (
                json!("portrait"),
                remarkable_open_sdk::navigation::gesture::Orientation::Portrait,
            ),
            (
                json!("landscape"),
                remarkable_open_sdk::navigation::gesture::Orientation::Unknown,
            ),
            (
                json!(null),
                remarkable_open_sdk::navigation::gesture::Orientation::Unknown,
            ),
        ] {
            let mut oriented = content.clone();
            oriented["customZoomOrientation"] = label;
            assert_eq!(
                navigation_metadata(DOC.into(), "5:6".into(), &meta, &oriented)
                    .unwrap()
                    .orientation,
                expected
            );
        }
        assert_eq!(parsed.order[1].redirect, None);
        assert_eq!(parsed.owner.page, note);
        assert_eq!(parsed.owner.visit, "1:5");
        assert!(parsed.index_matches);
        assert!(
            !navigation_metadata(
                DOC.into(),
                "5:6".into(),
                &json!({"lastOpenedPage":0}),
                &content
            )
            .unwrap()
            .index_matches
        );
        for fault in 0..7 {
            let mut bad = content.clone();
            match fault {
                0 => bad["cPages"]["pages"][0]["id"] = json!(PAGE),
                1 => bad["cPages"]["pages"][0]["idx"]["value"] = json!("a"),
                2 => bad["cPages"]["pages"][0]["redir"]["value"] = json!(-1),
                3 => bad["cPages"]["pages"][0]["redir"]["value"] = json!(2),
                4 => bad["cPages"]["lastOpened"]["value"] = json!(DOC),
                5 => bad["cPages"]["lastOpened"]["timestamp"] = json!("1:5:0"),
                _ => bad["cPages"]["pages"][0]["deleted"] = json!({"value":"unknown"}),
            }
            assert!(navigation_metadata(DOC.into(), "5:6".into(), &meta, &bad).is_err());
        }
        let root = std::env::temp_dir().join(format!(
            "reader-navigation-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir(&root).unwrap();
        let settings = root.join("settings.ini");
        let metadata = root.join(format!("{DOC}.metadata"));
        let contents = root.join(format!("{DOC}.content"));
        fs::write(
            &settings,
            format!("[General]\nLastOpen=@ByteArray({DOC})\n"),
        )
        .unwrap();
        fs::write(&metadata, serde_json::to_vec(&meta).unwrap()).unwrap();
        fs::write(&contents, serde_json::to_vec(&content).unwrap()).unwrap();
        assert_eq!(
            observed_navigation(&root, &settings, "5:6".into()).unwrap(),
            parsed
        );
        for path in [settings, metadata, contents] {
            fs::remove_file(path).unwrap();
        }
        fs::remove_dir(root).unwrap();
    }
    #[cfg(target_os = "linux")]
    #[test]
    fn prepared_scene_requires_a_blank_backing_and_no_user_content() {
        let scratch = std::env::temp_dir().join(format!("buddy-blank-{}", uuid::Uuid::new_v4()));
        let root = scratch.as_path();
        fs::create_dir(root).unwrap();
        fs::create_dir(root.join(DOC)).unwrap();
        let scene = root.join(DOC).join(format!("{PAGE}.rm"));
        let table = root.join(format!("{DOC}.content"));
        let owner = Owner {
            document: DOC.into(),
            page: PAGE.into(),
            visit: "1:4".into(),
            session: "boot".into(),
        };
        let cases = [
            (
                "notebook",
                json!({"id":PAGE,"template":{"value":"Blank"}}),
                true,
            ),
            (
                "notebook",
                json!({"id":PAGE,"template":{"value":"Grid"}}),
                false,
            ),
            (
                "notebook",
                json!({"id":PAGE,"template":{"value":"Blank"},"deleted":{"value":true}}),
                false,
            ),
            ("pdf", json!({"id":PAGE,"redir":{"value":1}}), false),
            ("pdf", json!({"id":PAGE}), true),
            ("epub", json!({"id":PAGE}), false),
        ];
        for (kind, selected, eligible) in cases {
            let content = json!({"fileType":kind,"cPages":{
                "lastOpened":{"value":PAGE,"timestamp":"1:4"},
                "original":{"value":2},"pages":[{"id":DOC,"redir":{"value":0}},selected]
            }});
            fs::write(&table, serde_json::to_vec(&content).unwrap()).unwrap();
            assert_eq!(prepared_scene_is_empty(root, &owner).unwrap(), eligible);
            fs::write(&scene, super::super::native_text::EMPTY_FIRST_SCENE).unwrap();
            assert_eq!(prepared_scene_is_empty(root, &owner).unwrap(), eligible);
            fs::write(
                &scene,
                include_bytes!("../../tests/fixtures/notebook-ink/pens-small.rm"),
            )
            .unwrap();
            assert!(!prepared_scene_is_empty(root, &owner).unwrap_or(false));
            fs::remove_file(&scene).unwrap();
        }
        fs::remove_file(table).unwrap();
        fs::remove_dir(root.join(DOC)).unwrap();
        fs::remove_dir(root).unwrap();
    }

    #[test]
    fn metadata_ties_and_unsafe_paths_are_not_guessed() {
        let meta = json!({"type":"DocumentType", "lastOpened":"123", "lastOpenedPage":0});
        assert!(latest(&[(DOC.into(), meta.clone()), (PAGE.into(), meta.clone())]).is_err());
        assert!(latest(&[("../escape".into(), meta.clone())]).is_err());
        assert_eq!(latest(&[(DOC.into(), meta)]).unwrap(), (DOC.into(), 0));
    }

    #[test]
    fn rm1_pdf_overview_does_not_establish_a_current_page() {
        // On RM1, Page overview retained the same LastOpen and index as page one.
        // The format-1 table identifies both pages but records no current visit.
        let root = std::env::temp_dir().join(format!("buddy-rm1-pdf-{}", uuid::Uuid::new_v4()));
        fs::create_dir(&root).unwrap();
        let settings = root.join("xochitl.conf");
        let metadata = root.join(format!("{DOC}.metadata"));
        let contents = root.join(format!("{DOC}.content"));
        let second = "00000000-0000-0000-0000-000000000003";
        let meta = json!({"type":"DocumentType", "lastOpened":"123", "lastOpenedPage":0});
        let pdf = json!({
            "fileType": "pdf", "formatVersion": 1,
            "orientation": "portrait", "customZoomOrientation": "portrait", "zoomMode": "bestFit",
            "pageCount": 2, "originalPageCount": 2,
            "pages": [PAGE, second], "redirectionPageMap": [0, 1]
        });
        fs::write(
            &settings,
            format!("[General]\nLastOpen=@ByteArray({DOC})\n"),
        )
        .unwrap();
        // Stock USB import assigned a page and revision to an unopened notebook
        // while LastOpen still named the PDF. Its marker parses but cannot take
        // the place of a visit to the selected document.
        let notebook = "00000000-0000-0000-0000-000000000004";
        let circle = "00000000-0000-0000-0000-000000000005";
        let square = "00000000-0000-0000-0000-000000000006";
        let ink_meta = root.join(format!("{notebook}.metadata"));
        let ink_table = root.join(format!("{notebook}.content"));
        let unopened = json!({"type":"DocumentType", "lastOpened":"0", "lastOpenedPage":0});
        let ink = json!({"fileType":"notebook", "formatVersion":2, "cPages":{
            "lastOpened":{"value":circle, "timestamp":"1:1"},
            "pages":[
                {"id":circle, "idx":{"value":"ba"}},
                {"id":square, "idx":{"value":"bb"}}
            ]
        }});
        fs::write(&ink_meta, unopened.to_string()).unwrap();
        fs::write(&ink_table, ink.to_string()).unwrap();
        let imported = navigation_metadata(notebook.into(), "5:6".into(), &unopened, &ink).unwrap();
        assert!(imported.index_matches);
        assert_eq!(imported.owner.page, circle);
        assert_eq!(imported.owner.visit, "1:1");
        assert!(latest(&documents(&root).unwrap()).is_err());

        fs::write(&metadata, meta.to_string()).unwrap();
        fs::write(&contents, pdf.to_string()).unwrap();

        assert_eq!(last_open(&settings).unwrap().as_deref(), Some(DOC));
        assert_eq!(latest(&documents(&root).unwrap()).unwrap(), (DOC.into(), 0));
        assert!(observed_owner(&root, &settings, "5:6".into()).is_err());
        assert!(observed_navigation(&root, &settings, "5:6".into()).is_err());

        // Control: the same document and index can resolve a recorded visit.
        let visited = json!({"fileType": "pdf", "cPages": {
            "lastOpened": {"value": PAGE, "timestamp": "1:4"},
            "original": {"value": 2},
            "pages": [
                {"id": PAGE, "idx": {"value": "a"}, "redir": {"value": 0}},
                {"id": second, "idx": {"value": "b"}, "redir": {"value": 1}}
            ]
        }});
        fs::write(&contents, visited.to_string()).unwrap();
        let owner = observed_owner(&root, &settings, "5:6".into()).unwrap();
        let navigation = observed_navigation(&root, &settings, "5:6".into()).unwrap();
        assert_eq!(owner.page, PAGE);
        assert_eq!(owner.visit, "1:4");
        assert_eq!(navigation.owner, owner);
        assert!(navigation.index_matches);

        for path in [settings, metadata, contents, ink_meta, ink_table] {
            fs::remove_file(path).unwrap();
        }
        fs::remove_dir(root).unwrap();
    }

    #[test]
    fn last_opened_index_and_revision_must_agree_with_ordered_page_identity() {
        let mut content = json!({"cPages":{"lastOpened":{"value":PAGE,"timestamp":"1:4"},"pages":[{"id":PAGE,"idx":{"value":"ba"}}]}});
        assert_eq!(
            page_identity(&content, 0).unwrap(),
            (PAGE.into(), "1:4".into())
        );
        assert!(page_identity(&content, 1).is_err());
        content["cPages"]["lastOpened"]["timestamp"] = json!("1:6");
        assert_eq!(page_identity(&content, 0).unwrap().1, "1:6");
        content["cPages"]["lastOpened"]["value"] = json!("../escape");
        assert!(page_identity(&content, 0).is_err());
    }

    #[test]
    fn last_open_only_reads_the_document_setting_and_rejects_unknown_encodings() {
        let settings = format!(
            "[General]\nUserToken=ignored\nLastOpen=@ByteArray({DOC})\n[Other]\nLastOpen=ignored\n"
        );
        assert_eq!(parse_last_open(&settings).unwrap(), Some(DOC.into()));
        assert_eq!(
            parse_last_open("[General]\nLastOpen=@ByteArray()\n").unwrap(),
            None
        );
        assert!(parse_last_open("LastOpen=../escape").is_err());
        assert!(parse_last_open("LastOpen=@ByteArray()\nLastOpen=@ByteArray()").is_err());
        assert!(parse_last_open("[Other]\nLastOpen=@ByteArray()").is_err());
    }

    #[cfg(all(target_os = "linux", feature = "installed-resident-output"))]
    #[test]
    fn saved_session_accepts_only_the_supervised_reader_copy() -> Result<()> {
        use crate::workflow::resident_supervisor::recovery::LEASE_DIRECTORY;
        use std::os::unix::fs::symlink;

        let root = std::env::temp_dir().join(format!("buddy-proc-{}", uuid::Uuid::new_v4()));
        let pid = root.join("17");
        fs::create_dir_all(&pid)?;
        let stat = |parent: u32| {
            fs::write(
                pid.join("stat"),
                format!("17 (reader) S {parent} {}42\n", "0 ".repeat(17)),
            )
        };
        stat(std::process::id())?;
        fs::write(pid.join("comm"), "reader\n")?;
        symlink(
            format!("{LEASE_DIRECTORY}/session-{DOC}/reader"),
            pid.join("exe"),
        )?;
        assert!(session_matches(&root, "17:42")?);
        assert!(!session_matches(&root, "17:41")?);
        assert!(xochitl_session(&root).is_err());
        stat(0)?;
        assert!(session_matches(&root, "17:42").is_err());
        stat(std::process::id())?;
        fs::remove_file(pid.join("exe"))?;
        symlink("/tmp/reader", pid.join("exe"))?;
        assert!(session_matches(&root, "17:42").is_err());
        fs::write(pid.join("comm"), "xochitl\n")?;
        assert!(session_matches(&root, "17:42")?);
        fs::remove_dir_all(root)?;
        Ok(())
    }

    #[test]
    fn native_edit_contract_does_not_silently_enable_untested_firmware() {
        use super::super::DeviceModel;
        assert!(verified_contract(
            DeviceModel::Remarkable2,
            "IMG_VERSION=\"3.28.0.172\"\n"
        ));
        assert!(!verified_contract(
            DeviceModel::Remarkable2,
            "IMG_VERSION=\"3.29.0.1\"\n"
        ));
        assert!(!verified_contract(
            DeviceModel::RemarkablePaperPro,
            "IMG_VERSION=\"3.28.0.172\"\n"
        ));
        assert!(!verified_contract(
            DeviceModel::Remarkable1,
            "IMG_VERSION=\"3.29.1.0\"\n"
        ));
        assert!(!verified_contract(DeviceModel::Remarkable2, ""));
    }
}
