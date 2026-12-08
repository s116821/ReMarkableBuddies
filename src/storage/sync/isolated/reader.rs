//! Read-only catalogue and original-marker selection for a provisioned tablet backup.
use super::*;
use crate::{
    config::{inspection::strict_json, Config},
    storage::recovery::isolated_backup::{parse_marker, ArchiveOrigin},
};
use base64::{engine::general_purpose::STANDARD, Engine as _};
use std::time::Instant;

mod recovery;
mod transfer;
#[cfg(any(target_os = "linux", test))]
pub(crate) use transfer::download_with;

const MAX_PAGE: usize = 64;
const MAX_REVISIONS: usize = 4096;
const MAX_DRIVE_PAGES: usize = 64;
const MAX_BUDGET_MS: u64 = 60_000;
pub(crate) const MAX_OUTPUT: usize = 32 * 1024;

#[derive(Clone, Copy, Deserialize, Serialize)]
#[serde(rename_all = "kebab-case")]
enum Action {
    Discover,
    List,
    Select,
    Download,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Request {
    control_version: u32,
    operation: Uuid,
    action: Action,
    expected_mode: ExpectedMode,
    budget_ms: u64,
    cursor: Option<String>,
    revision: Option<String>,
    marker_sha256: Option<String>,
    recovery: Option<RecoveryRequest>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RecoveryRequest {
    source_reference: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ExpectedMode {
    actor: Uuid,
    sha256: String,
}

impl Request {
    pub(crate) fn parse(bytes: &[u8]) -> Result<Self> {
        let raw = strict_json(bytes).map_err(|_| anyhow::anyhow!("invalid backup read request"))?;
        let request: Self = serde_json::from_value(raw)?;
        ensure!(
            request.control_version == 1
                && !request.operation.is_nil()
                && (1..=MAX_BUDGET_MS).contains(&request.budget_ms),
            "invalid backup read operation or budget"
        );
        ensure!(
            match (&request.recovery, request.action) {
                (Some(recovery), Action::Discover) => recovery.source_reference.is_none(),
                (Some(recovery), _) => recovery
                    .source_reference
                    .as_deref()
                    .is_some_and(valid_digest),
                (None, Action::Discover) => false,
                (None, _) => true,
            },
            "invalid replacement backup source"
        );
        ensure!(
            match request.action {
                Action::Discover | Action::List =>
                    request.marker_sha256.is_none()
                        && request.revision.is_none()
                        && request.cursor.as_deref().is_none_or(valid_digest),
                Action::Select =>
                    request.marker_sha256.is_none()
                        && request.cursor.is_none()
                        && request.revision.as_deref().is_some_and(valid_digest),
                Action::Download =>
                    request.marker_sha256.as_deref().is_some_and(valid_digest)
                        && request.cursor.is_none()
                        && request.revision.as_deref().is_some_and(valid_digest),
            },
            "invalid backup read selection"
        );
        request.token()?;
        Ok(request)
    }

    fn token(&self) -> Result<mode::SyncModeToken> {
        mode::SyncModeToken::from_maintenance_request(
            self.expected_mode.actor,
            self.expected_mode.sha256.clone(),
        )
    }

    pub(crate) fn deadline(&self, started: Instant) -> Instant {
        started + Duration::from_millis(self.budget_ms)
    }

    pub(crate) fn is_download(&self) -> bool {
        matches!(self.action, Action::Download)
    }

    pub(crate) fn report(&self, outcome: Outcome) -> Report {
        Report {
            action: self.action,
            operation: self.operation,
            outcome,
        }
    }
}

#[derive(Serialize)]
pub(crate) struct Report {
    action: Action,
    operation: Uuid,
    #[serde(flatten)]
    outcome: Outcome,
}

#[derive(Serialize)]
#[serde(tag = "outcome", rename_all = "kebab-case")]
pub(crate) enum Outcome {
    ProviderBindingUnqualified,
    AuthorizationRequired,
    Listed {
        device: Uuid,
        backup: Uuid,
        epoch: Uuid,
        revisions: Vec<RevisionSummary>,
        next_cursor: Option<String>,
    },
    Selected {
        device: Uuid,
        backup: Uuid,
        epoch: Uuid,
        revision: RevisionSummary,
        marker_b64: String,
        data_backup: ObjectRef,
        portable_configuration: ObjectRef,
    },
    RecoverySources {
        sources: Vec<recovery::SourceSummary>,
        next_cursor: Option<String>,
    },
    RecoveryListed {
        source: recovery::SourceSummary,
        revisions: Vec<RevisionSummary>,
        next_cursor: Option<String>,
    },
    RecoverySelected {
        source: recovery::SourceSummary,
        origin: ArchiveOrigin,
        revision: RevisionSummary,
        marker_b64: String,
        data_backup: ObjectRef,
        portable_configuration: ObjectRef,
    },
}

#[derive(Clone, Serialize)]
pub(crate) struct RevisionSummary {
    reference: String,
    marker_sha256: String,
}

struct RemoteMarker {
    id: String,
    properties: Properties,
    summary: RevisionSummary,
}

fn catalogue(
    drive: &mut GoogleDrive,
    namespace: BackupNamespace<'_>,
    mut previous: String,
    current: impl Fn() -> bool,
) -> Result<Vec<RemoteMarker>> {
    let filter = namespace.properties("marker");
    let mut children = BTreeMap::new();
    let mut ids = BTreeSet::from([namespace.root.to_owned()]);
    let mut pages = BTreeSet::new();
    let mut next = None;
    loop {
        ensure!(current(), "backup read custody changed");
        let page = drive.list_properties(&filter, next.as_deref())?;
        ensure!(page.items.len() <= 100, "oversized backup catalogue page");
        for file in page.items {
            let predecessor = file
                .app_properties
                .get("predecessor")
                .context("missing predecessor")?
                .clone();
            let sha256 = file
                .app_properties
                .get("sha256")
                .context("missing marker digest")?
                .clone();
            id(&file.id)?;
            id(&predecessor)?;
            let mut exact = namespace.children(&predecessor);
            exact.insert("sha256".into(), sha256.clone());
            validate_properties(&exact)?;
            ensure!(
                !file.trashed
                    && file.app_properties == exact
                    && valid_digest(&sha256)
                    && children.len() < MAX_REVISIONS
                    && ids.insert(file.id.clone()),
                "invalid isolated catalogue member"
            );
            ensure!(
                children
                    .insert(
                        predecessor,
                        RemoteMarker {
                            id: file.id,
                            properties: exact,
                            summary: RevisionSummary {
                                reference: String::new(),
                                marker_sha256: sha256
                            },
                        }
                    )
                    .is_none(),
                "forked isolated backup ancestry"
            );
        }
        let Some(token) = page.next else {
            break;
        };
        ensure!(
            !token.is_empty()
                && token.len() <= 2048
                && pages.len() + 1 < MAX_DRIVE_PAGES
                && pages.insert(token.clone()),
            "incomplete isolated backup catalogue"
        );
        next = Some(token);
    }

    let mut ordered = Vec::with_capacity(children.len());
    let mut parent = namespace.root.to_owned();
    while let Some(mut marker) = children.remove(&parent) {
        marker.summary.reference = digest(&serde_json::to_vec(&(
            &previous,
            &marker.id,
            &marker.summary.marker_sha256,
        ))?);
        previous = marker.summary.reference.clone();
        parent.clone_from(&marker.id);
        ordered.push(marker);
    }
    ensure!(children.is_empty(), "unreachable isolated backup marker");
    Ok(ordered)
}

#[derive(Debug)]
pub(crate) enum Failure {
    Conflict,
    Unsupported,
    Unavailable,
    AuthorizationRequired,
}

impl Failure {
    fn from_drive(error: anyhow::Error) -> Self {
        if error
            .downcast_ref::<TransportFailure>()
            .is_some_and(|failure| failure.authorization_required)
        {
            Self::AuthorizationRequired
        } else {
            Self::Unavailable
        }
    }
}

pub(crate) fn read_with(
    store: &Arc<Store>,
    config: &Config,
    path: &Path,
    request: &Request,
    deadline: Instant,
    open_drive: impl FnOnce() -> Result<GoogleDrive>,
) -> std::result::Result<Outcome, Failure> {
    let mut session = Session::open(store, config, path, request, deadline, open_drive)?;
    let result = match request.action {
        Action::Discover => session.discover(request.cursor.as_ref())?,
        Action::List => {
            let (revisions, next_cursor) = page(
                session.ordered.iter().rev().map(|marker| &marker.summary),
                request.cursor.as_ref(),
                |marker| &marker.reference,
            )?;
            match &session.source {
                ReadSource::Current(binding) => Outcome::Listed {
                    device: binding.device,
                    backup: binding.backup,
                    epoch: binding.epoch,
                    revisions,
                    next_cursor,
                },
                ReadSource::Recovery(root) => Outcome::RecoveryListed {
                    source: root.summary.clone(),
                    revisions,
                    next_cursor,
                },
                ReadSource::Discovery(_) => return Err(Failure::Unsupported),
            }
        }
        Action::Select => {
            let (revision, raw) = session.marker(request)?;
            let checked = parse_marker(&raw).map_err(|_| Failure::Unavailable)?;
            match &session.source {
                ReadSource::Current(binding) => Outcome::Selected {
                    device: binding.device,
                    backup: binding.backup,
                    epoch: binding.epoch,
                    revision,
                    marker_b64: STANDARD.encode(raw),
                    data_backup: checked.data_backup,
                    portable_configuration: checked.portable_configuration,
                },
                ReadSource::Recovery(root) => {
                    let source = root.summary.clone();
                    let mut calls = 0;
                    let manifest =
                        transfer::backup_bytes(&mut session, &checked.data_backup, &mut calls)
                            .map_err(Failure::from_drive)?;
                    let (_, origin) = recovery::inventory(&manifest, store.actor_id)?;
                    Outcome::RecoverySelected {
                        source,
                        origin,
                        revision,
                        marker_b64: STANDARD.encode(raw),
                        data_backup: checked.data_backup,
                        portable_configuration: checked.portable_configuration,
                    }
                }
                ReadSource::Discovery(_) => return Err(Failure::Unsupported),
            }
        }
        Action::Download => return Err(Failure::Unsupported),
    };
    session.check_source()?;
    Ok(result)
}

fn page<'a, T: Clone + 'a>(
    mut entries: impl Iterator<Item = &'a T>,
    cursor: Option<&String>,
    reference: impl Fn(&T) -> &String,
) -> std::result::Result<(Vec<T>, Option<String>), Failure> {
    if let Some(cursor) = cursor {
        entries
            .find(|entry| reference(entry) == cursor)
            .ok_or(Failure::Conflict)?;
    }
    let results: Vec<_> = entries.by_ref().take(MAX_PAGE).cloned().collect();
    let next = entries
        .next()
        .and_then(|_| results.last().map(&reference).cloned());
    Ok((results, next))
}

enum ReadSource {
    Current(Binding),
    Recovery(recovery::Root),
    Discovery(Vec<recovery::Root>),
}

struct Session<'a> {
    store: &'a Store,
    path: &'a Path,
    deadline: Instant,
    snapshot: mode::SyncModeSnapshot,
    config_sha256: String,
    source: ReadSource,
    grant: String,
    drive: GoogleDrive,
    ordered: Vec<RemoteMarker>,
}

impl<'a> Session<'a> {
    fn open(
        store: &'a Store,
        config: &Config,
        path: &'a Path,
        request: &Request,
        deadline: Instant,
        open_drive: impl FnOnce() -> Result<GoogleDrive>,
    ) -> std::result::Result<Self, Failure> {
        if Instant::now() >= deadline {
            return Err(Failure::Unavailable);
        }
        if config.paths != store.paths
            || config.sync.enabled
            || config.reader.selection.is_some()
            || config.memory.selection.is_some()
            || !store
                .ordinary_isolated_family()
                .map_err(|_| Failure::Unavailable)?
        {
            return Err(Failure::Unsupported);
        }
        let snapshot = store
            .sync_mode_snapshot()
            .map_err(|_| Failure::Unavailable)?;
        if request.token().map_err(|_| Failure::Conflict)? != snapshot.token {
            return Err(Failure::Conflict);
        }
        if request.recovery.is_some()
            && !matches!(snapshot.mode, None | Some(mode::SyncMode::LocalOnly))
            || request.recovery.is_none()
                && !matches!(snapshot.mode, Some(mode::SyncMode::IsolatedBackup { .. }))
        {
            return Err(Failure::Unsupported);
        }
        let checkpoint = if request.recovery.is_none() {
            Some(
                provision::read_current_checkpoint(store, &snapshot)
                    .map_err(|_| Failure::Unavailable)?
                    .ok_or(Failure::Unavailable)?,
            )
        } else {
            None
        };
        let config_sha256 = config
            .source_snapshot
            .as_ref()
            .and_then(|source| source.fingerprint().1)
            .ok_or(Failure::Unavailable)?;
        let current = || {
            files::read(path, MAX_RECORD as u64).is_ok_and(|bytes| digest(&bytes) == config_sha256)
                && store
                    .sync_mode_snapshot()
                    .is_ok_and(|now| now.token == snapshot.token)
        };
        if !current() {
            return Err(Failure::Conflict);
        }

        let mut drive = open_drive().map_err(Failure::from_drive)?;
        drive.set_request_window(Some(deadline), None);
        if let Some(recovery_request) = &request.recovery {
            let grant = drive.binding_digest();
            drive
                .qualify_isolated_read(&grant, store)
                .map_err(Failure::from_drive)?;
            let scope = digest(
                &serde_json::to_vec(&(
                    "isolated-replacement-v1",
                    &snapshot.token,
                    config_sha256,
                    &grant,
                ))
                .map_err(|_| Failure::Unavailable)?,
            );
            let roots =
                recovery::roots(&mut drive, &scope, current).map_err(Failure::from_drive)?;
            let (source, ordered) = if let Some(reference) = &recovery_request.source_reference {
                let root = roots
                    .into_iter()
                    .find(|root| &root.summary.reference == reference)
                    .ok_or(Failure::Conflict)?;
                root.verify(&mut drive).map_err(Failure::from_drive)?;
                let ordered = catalogue(&mut drive, root.namespace(), reference.clone(), current)
                    .map_err(Failure::from_drive)?;
                (ReadSource::Recovery(root), ordered)
            } else {
                (ReadSource::Discovery(roots), Vec::new())
            };
            return Ok(Self {
                store,
                path,
                deadline,
                snapshot,
                config_sha256: config_sha256.to_owned(),
                source,
                grant,
                drive,
                ordered,
            });
        }

        let checkpoint = checkpoint.ok_or(Failure::Unavailable)?;
        let binding = &checkpoint.binding;
        drive
            .qualify_isolated_read(&binding.grant, store)
            .map_err(Failure::from_drive)?;
        if !drive
            .observe_isolated_root(&binding.root, &binding.root_properties())
            .map_err(Failure::from_drive)?
        {
            return Err(Failure::Unavailable);
        }
        let initial = digest(
            &serde_json::to_vec(&("isolated-selection-v1", binding, config_sha256))
                .map_err(|_| Failure::Unavailable)?,
        );
        let ordered = catalogue(&mut drive, binding.namespace(), initial, current)
            .map_err(Failure::from_drive)?;
        if !current() {
            return Err(Failure::Conflict);
        }
        if checkpoint.latest.as_ref().is_some_and(|saved| {
            !ordered.iter().any(|entry| {
                entry.id == saved.id
                    && entry.properties
                        == binding.marker_properties(&saved.predecessor, &saved.marker)
            })
        }) {
            return Err(Failure::Unavailable);
        }

        Ok(Self {
            store,
            path,
            deadline,
            snapshot,
            config_sha256: config_sha256.to_owned(),
            grant: checkpoint.binding.grant.clone(),
            source: ReadSource::Current(checkpoint.binding),
            drive,
            ordered,
        })
    }

    fn namespace(&self) -> std::result::Result<BackupNamespace<'_>, Failure> {
        match &self.source {
            ReadSource::Current(binding) => Ok(binding.namespace()),
            ReadSource::Recovery(root) => Ok(root.namespace()),
            ReadSource::Discovery(_) => Err(Failure::Unsupported),
        }
    }

    fn discover(&mut self, cursor: Option<&String>) -> std::result::Result<Outcome, Failure> {
        let ReadSource::Discovery(roots) = &self.source else {
            return Err(Failure::Unsupported);
        };
        let (sources, next_cursor) =
            page(roots.iter().map(|root| &root.summary), cursor, |source| {
                &source.reference
            })?;
        let selected = sources
            .iter()
            .map(|source| &source.reference)
            .collect::<BTreeSet<_>>();
        for root in roots
            .iter()
            .filter(|root| selected.contains(&root.summary.reference))
        {
            root.verify(&mut self.drive).map_err(Failure::from_drive)?;
        }
        Ok(Outcome::RecoverySources {
            sources,
            next_cursor,
        })
    }

    fn check_source(&mut self) -> std::result::Result<(), Failure> {
        self.check()?;
        if let ReadSource::Recovery(root) = &self.source {
            root.verify(&mut self.drive).map_err(Failure::from_drive)?;
            self.check()?;
        }
        Ok(())
    }

    fn check(&self) -> std::result::Result<(), Failure> {
        if Instant::now() >= self.deadline {
            return Err(Failure::Unavailable);
        }
        if !files::read(self.path, MAX_RECORD as u64)
            .is_ok_and(|bytes| digest(&bytes) == self.config_sha256)
            || !self
                .store
                .sync_mode_snapshot()
                .is_ok_and(|now| now.token == self.snapshot.token)
            || !self.drive.original_grant_present(&self.grant)
        {
            return Err(Failure::Conflict);
        }
        if let ReadSource::Current(binding) = &self.source {
            if !provision::read_current_checkpoint(self.store, &self.snapshot)
                .is_ok_and(|seen| seen.is_some_and(|value| &value.binding == binding))
            {
                return Err(Failure::Conflict);
            }
        }
        if Instant::now() >= self.deadline {
            return Err(Failure::Unavailable);
        }
        Ok(())
    }

    fn marker(
        &mut self,
        request: &Request,
    ) -> std::result::Result<(RevisionSummary, Vec<u8>), Failure> {
        let marker = self
            .ordered
            .iter()
            .find(|marker| Some(&marker.summary.reference) == request.revision.as_ref())
            .ok_or(Failure::Conflict)?;
        if request
            .marker_sha256
            .as_ref()
            .is_some_and(|digest| digest != &marker.summary.marker_sha256)
        {
            return Err(Failure::Conflict);
        }
        let raw = self
            .drive
            .read_isolated_marker(
                &marker.id,
                &marker.properties,
                &marker.summary.marker_sha256,
            )
            .map_err(Failure::from_drive)?;
        Ok((marker.summary.clone(), raw))
    }
}
