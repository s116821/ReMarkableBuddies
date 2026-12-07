//! Read-only catalogue and original-marker selection for a provisioned tablet backup.
use super::*;
use crate::{
    config::{inspection::strict_json, Config},
    storage::recovery::isolated_backup::parse_marker,
};
use base64::{engine::general_purpose::STANDARD, Engine as _};
use std::time::Instant;

mod transfer;
#[cfg(target_os = "linux")]
pub(crate) use transfer::download;
#[cfg(test)]
pub(super) use transfer::download_with;

const MAX_PAGE: usize = 64;
const MAX_REVISIONS: usize = 4096;
const MAX_DRIVE_PAGES: usize = 64;
const MAX_BUDGET_MS: u64 = 60_000;
pub(crate) const MAX_OUTPUT: usize = 32 * 1024;

#[derive(Clone, Copy, Deserialize, Serialize)]
#[serde(rename_all = "kebab-case")]
enum Action {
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
            match request.action {
                Action::List =>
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
    binding: &Binding,
    config_sha256: &str,
    current: impl Fn() -> bool,
) -> Result<Vec<RemoteMarker>> {
    let filter = binding.properties("marker");
    let mut children = BTreeMap::new();
    let mut ids = BTreeSet::from([binding.root.clone()]);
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
            let mut exact = binding.children(&predecessor);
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
    let mut parent = binding.root.clone();
    let mut previous = digest(&serde_json::to_vec(&(
        "isolated-selection-v1",
        binding,
        config_sha256,
    ))?);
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

pub(crate) fn read(
    store: &Arc<Store>,
    config: &Config,
    path: &Path,
    request: &Request,
    deadline: Instant,
) -> std::result::Result<Outcome, Failure> {
    read_with(store, config, path, request, deadline, || {
        GoogleDrive::open(store.paths.credentials.join("drive.json"))
    })
}

pub(super) fn read_with(
    store: &Arc<Store>,
    config: &Config,
    path: &Path,
    request: &Request,
    deadline: Instant,
    open_drive: impl FnOnce() -> Result<GoogleDrive>,
) -> std::result::Result<Outcome, Failure> {
    let mut session = Session::open(store, config, path, request, deadline, open_drive)?;
    let binding = &session.binding;
    let result = match request.action {
        Action::List => {
            let mut remaining = session.ordered.iter().rev();
            if let Some(cursor) = &request.cursor {
                remaining
                    .find(|marker| &marker.summary.reference == cursor)
                    .ok_or(Failure::Conflict)?;
            }
            let revisions = remaining
                .by_ref()
                .take(MAX_PAGE)
                .map(|marker| marker.summary.clone())
                .collect::<Vec<_>>();
            let next_cursor = remaining
                .next()
                .and_then(|_| revisions.last().map(|last| last.reference.clone()));
            Outcome::Listed {
                device: binding.device,
                backup: binding.backup,
                epoch: binding.epoch,
                revisions,
                next_cursor,
            }
        }
        Action::Select => {
            let (revision, raw) = session.marker(request)?;
            let checked = parse_marker(&raw).map_err(|_| Failure::Unavailable)?;
            Outcome::Selected {
                device: session.binding.device,
                backup: session.binding.backup,
                epoch: session.binding.epoch,
                revision,
                marker_b64: STANDARD.encode(raw),
                data_backup: checked.data_backup,
                portable_configuration: checked.portable_configuration,
            }
        }
        Action::Download => return Err(Failure::Unsupported),
    };
    session.check()?;
    Ok(result)
}

struct Session<'a> {
    store: &'a Store,
    path: &'a Path,
    deadline: Instant,
    snapshot: mode::SyncModeSnapshot,
    config_sha256: String,
    binding: Binding,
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
        if !matches!(snapshot.mode, Some(mode::SyncMode::IsolatedBackup { .. })) {
            return Err(Failure::Unsupported);
        }
        let checkpoint = provision::read_current_checkpoint(store, &snapshot)
            .map_err(|_| Failure::Unavailable)?
            .ok_or(Failure::Unavailable)?;
        let binding = &checkpoint.binding;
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

        let mut drive = open_drive().map_err(|_| Failure::Unavailable)?;
        drive.set_request_window(Some(deadline), None);
        drive
            .qualify_isolated_read(&binding.grant, store)
            .map_err(Failure::from_drive)?;
        if !drive
            .observe_isolated_root(&binding.root, &binding.root_properties())
            .map_err(Failure::from_drive)?
        {
            return Err(Failure::Unavailable);
        }
        let ordered =
            catalogue(&mut drive, binding, config_sha256, current).map_err(Failure::from_drive)?;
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
            binding: checkpoint.binding,
            drive,
            ordered,
        })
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
            || !self.drive.original_grant_present(&self.binding.grant)
            || !provision::read_current_checkpoint(self.store, &self.snapshot)
                .is_ok_and(|seen| seen.is_some_and(|value| value.binding == self.binding))
        {
            return Err(Failure::Conflict);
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
