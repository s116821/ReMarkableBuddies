use crate::{
    config::inspection::strict_json,
    device::native_page,
    storage::{conversation_cleanup::Budget, files, Uuid},
};
use anyhow::{ensure, Context, Result};
use serde::Serialize;
use std::{
    collections::BTreeSet,
    fs::{self, Metadata, OpenOptions},
    io::Read,
    os::unix::fs::{MetadataExt, OpenOptionsExt},
    path::{Path, PathBuf},
};

pub(in crate::conversation_maintenance) const ROOT: &str =
    "/home/root/.local/share/remarkable/xochitl";
const FILE_BYTES: u64 = 1024 * 1024;
const TITLE_BYTES: usize = 160;

#[derive(Serialize)]
pub(crate) struct Candidate {
    pub conversation: Uuid,
    pub title: String,
}

#[derive(PartialEq, Eq)]
struct Identity {
    device: u64,
    inode: u64,
    bytes: u64,
    ctime: (i64, i64),
}

pub(crate) struct ObservedFile {
    path: PathBuf,
    owner: u32,
    identity: Identity,
}

fn identity(meta: &Metadata, owner: u32) -> Result<Identity> {
    ensure!(
        meta.is_file()
            && meta.uid() == owner
            && meta.nlink() == 1
            && meta.mode() & 0o022 == 0
            && (1..=FILE_BYTES).contains(&meta.len()),
        "unsupported stock metadata asset"
    );
    Ok(Identity {
        device: meta.dev(),
        inode: meta.ino(),
        bytes: meta.len(),
        ctime: (meta.ctime(), meta.ctime_nsec()),
    })
}

impl ObservedFile {
    pub(in crate::conversation_maintenance) fn check(&self) -> Result<()> {
        files::safe_path(&self.path)?;
        ensure!(
            identity(&fs::symlink_metadata(&self.path)?, self.owner)? == self.identity,
            "stock metadata changed"
        );
        Ok(())
    }

    fn read(path: PathBuf, owner: u32, budget: &mut Budget) -> Result<(serde_json::Value, Self)> {
        files::safe_path(&path)?;
        let file = OpenOptions::new()
            .read(true)
            .custom_flags(nix::libc::O_NOFOLLOW | nix::libc::O_CLOEXEC | nix::libc::O_NONBLOCK)
            .open(&path)?;
        let observed = Self {
            path,
            owner,
            identity: identity(&file.metadata()?, owner)?,
        };
        budget.charge(observed.identity.bytes, 1)?;
        let mut bytes = Vec::new();
        (&file)
            .take(observed.identity.bytes)
            .read_to_end(&mut bytes)?;
        ensure!(
            bytes.len() as u64 == observed.identity.bytes
                && identity(&file.metadata()?, owner)? == observed.identity,
            "stock metadata changed during read"
        );
        observed.check()?;
        Ok((strict_json(&bytes)?, observed))
    }
}

pub(in crate::conversation_maintenance) fn deleted_title(
    root: &Path,
    owner: u32,
    document: Uuid,
    target: Uuid,
    observed: &mut Vec<ObservedFile>,
    budget: &mut Budget,
) -> Result<Option<String>> {
    let (content, file) =
        ObservedFile::read(root.join(format!("{document}.content")), owner, budget)?;
    observed.push(file);
    match content["fileType"].as_str() {
        Some("notebook") => {}
        Some("pdf" | "epub") => return Ok(None),
        _ => anyhow::bail!("unsupported stock document type"),
    }
    let pages = content["cPages"]["pages"]
        .as_array()
        .context("stock page table absent")?;
    ensure!((1..=10000).contains(&pages.len()), "stock page count bound");
    let mut ids = BTreeSet::new();
    let mut deleted = false;
    for row in pages {
        let id = Uuid::parse_str(row["id"].as_str().context("stock page identity absent")?)?;
        ensure!(
            !id.is_nil() && ids.insert(id),
            "ambiguous stock page identity"
        );
        let is_deleted = match row.get("deleted") {
            None => false,
            Some(value) => value["value"]
                .as_bool()
                .context("unknown stock deletion state")?,
        };
        deleted |= id == target && is_deleted;
    }
    if !deleted {
        return Ok(None);
    }
    native_page::saved_page_order(&content)?;
    let (metadata, file) =
        ObservedFile::read(root.join(format!("{document}.metadata")), owner, budget)?;
    observed.push(file);
    ensure!(
        metadata["type"] == "DocumentType",
        "stock document metadata type"
    );
    if metadata["deleted"] == true || metadata["parent"] == "trash" {
        return Ok(None);
    }
    ensure!(
        metadata
            .get("deleted")
            .is_none_or(|value| value.as_bool().is_some()),
        "unknown stock document deletion state"
    );
    let title = metadata["visibleName"].as_str().unwrap_or_default().trim();
    let mut end = title.len().min(TITLE_BYTES);
    while !title.is_char_boundary(end) {
        end -= 1;
    }
    let title = title[..end].trim_end();
    Ok(Some(
        if title.is_empty() || title.chars().any(char::is_control) {
            "Untitled notebook".into()
        } else {
            title.to_owned()
        },
    ))
}
