//! Recovery uses the replacement tablet's verified account namespace.
//! Root labels and the immutable notebook's origin describe different facts.
use super::*;
use crate::storage::recovery::isolated_backup::transfer_inventory;

#[derive(Clone, Serialize)]
pub(crate) struct SourceSummary {
    pub(super) reference: String,
    pub(super) device: Uuid,
    pub(super) backup: Uuid,
}

#[derive(Serialize)]
pub(crate) struct ArchiveOrigin {
    actor: Uuid,
    generation: Uuid,
}

pub(super) fn inventory(
    bytes: &[u8],
    destination_actor: Uuid,
) -> std::result::Result<(Vec<ObjectRef>, ArchiveOrigin), Failure> {
    let (objects, origin) = transfer_inventory(bytes, true).map_err(|_| Failure::Unsupported)?;
    let (actor, generation) = origin.ok_or(Failure::Unsupported)?;
    if actor == destination_actor {
        return Err(Failure::Conflict);
    }
    Ok((objects, ArchiveOrigin { actor, generation }))
}

pub(super) struct Root {
    pub(super) summary: SourceSummary,
    id: String,
    properties: Properties,
}

impl Root {
    pub(super) fn namespace(&self) -> BackupNamespace<'_> {
        BackupNamespace {
            backup: self.summary.backup,
            root: &self.id,
        }
    }

    pub(super) fn verify(&self, drive: &mut GoogleDrive) -> Result<()> {
        ensure!(
            drive.observe_isolated_root(&self.id, &self.properties)?,
            "original backup root unavailable"
        );
        Ok(())
    }

    fn parse(file: RemoteFile, scope: &str) -> Result<Self> {
        fn label(properties: &Properties, key: &str) -> Result<Uuid> {
            let raw = properties.get(key).context("missing backup root label")?;
            let uuid = Uuid::parse_str(raw)?;
            ensure!(
                !uuid.is_nil() && uuid.to_string() == *raw,
                "invalid backup root label"
            );
            Ok(uuid)
        }

        id(&file.id)?;
        let backup = label(&file.app_properties, "backup")?;
        let device = label(&file.app_properties, "device")?;
        let grant = file
            .app_properties
            .get("grant")
            .context("missing original grant label")?;
        ensure!(valid_digest(grant), "invalid original grant label");
        let mut exact = BackupNamespace {
            backup,
            root: &file.id,
        }
        .properties("root");
        exact.insert("device".into(), device.to_string());
        exact.insert("grant".into(), grant.clone());
        validate_properties(&exact)?;
        ensure!(
            !file.trashed && file.app_properties == exact,
            "invalid backup recovery root"
        );
        let reference = digest(&serde_json::to_vec(&(scope, &file.id, &exact))?);
        Ok(Self {
            summary: SourceSummary {
                reference,
                device,
                backup,
            },
            id: file.id,
            properties: exact,
        })
    }
}

pub(super) fn roots(
    drive: &mut GoogleDrive,
    scope: &str,
    current: impl Fn() -> bool,
) -> Result<Vec<Root>> {
    let filter = Properties::from([
        ("buddy_isolated".into(), "1".into()),
        ("kind".into(), "root".into()),
    ]);
    let mut roots = Vec::new();
    let mut ids = BTreeSet::new();
    let mut backups = BTreeSet::new();
    let mut pages = BTreeSet::new();
    let mut next = None;
    loop {
        ensure!(current(), "replacement backup custody changed");
        let page = drive.list_properties(&filter, next.as_deref())?;
        ensure!(
            page.items.len() <= 100 && roots.len() + page.items.len() <= MAX_REVISIONS,
            "oversized backup root listing"
        );
        for file in page.items {
            let root = Root::parse(file, scope)?;
            ensure!(
                ids.insert(root.id.clone()) && backups.insert(root.summary.backup),
                "ambiguous backup root"
            );
            roots.push(root);
        }
        let Some(token) = page.next else { break };
        ensure!(
            !token.is_empty()
                && token.len() <= 2048
                && pages.len() + 1 < MAX_DRIVE_PAGES
                && pages.insert(token.clone()),
            "incomplete backup root listing"
        );
        next = Some(token);
    }
    roots.sort_unstable_by_key(|root| root.summary.backup);
    Ok(roots)
}
