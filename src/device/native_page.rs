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

const META_LIMIT: usize = 1024 * 1024;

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
        if entry["deleted"]["value"] == true {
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

pub fn observed_owner(root: &Path, settings: &Path, session: String) -> Result<Owner> {
    let document = last_open(settings)?.context("No open document")?;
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

#[cfg(all(
    target_os = "linux",
    feature = "development-resident-bootstrap",
    feature = "development-input-diagnostics"
))]
pub(crate) fn is_format_one_pdf(content: &Value) -> bool {
    content["fileType"] == "pdf"
        && content.get("cPages").is_none()
        && content["formatVersion"].as_u64() == Some(1)
}

/// A format-1 PDF stores page IDs and their original PDF indices in parallel arrays.
/// The SDK supplies the current page and its order independently.
#[cfg(all(
    target_os = "linux",
    feature = "development-resident-bootstrap",
    feature = "development-input-diagnostics"
))]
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

#[cfg(any(target_os = "linux", test))]
fn navigation_metadata(
    document: String,
    session: String,
    metadata: &Value,
    content: &Value,
) -> Result<NavigationMetadata> {
    ensure!(uuid(&document), "Invalid navigation document ID");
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
        let deleted = &entry["deleted"];
        if !deleted.is_null() {
            let value = deleted["value"]
                .as_bool()
                .context("Unknown page deletion state")?;
            if value {
                continue;
            }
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
    let document = last_open(settings)?.context("No open navigation document")?;
    let metadata = serde_json::from_slice(&bounded(
        &root.join(format!("{document}.metadata")),
        META_LIMIT,
    )?)?;
    let content = serde_json::from_slice(&bounded(
        &root.join(format!("{document}.content")),
        META_LIMIT,
    )?)?;
    let result = navigation_metadata(document.clone(), session, &metadata, &content)?;
    ensure!(
        last_open(settings)?.as_ref() == Some(&document),
        "Navigation document changed during metadata read"
    );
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
    ensure!(
        bounded(&path.join("comm"), 256)? == b"xochitl\n",
        "Native process identity changed"
    );
    let stat = String::from_utf8(bounded(&path.join("stat"), 16384)?)?;
    let fields = stat
        .rsplit_once(')')
        .context("Invalid native process stat")?
        .1;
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
    let document = last_open(settings)?.context("No open document")?;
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
    let live = page.get("deleted").is_none() || (installed && page["deleted"]["value"] == false);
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
                if installed && candidate["deleted"]["value"] == true {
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
        assert!(!verified_contract(DeviceModel::Remarkable2, ""));
    }
}
