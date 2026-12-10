//! Linux-only transport to the ordinary service that already owns the Store.
use super::*;
use crate::mode_maintenance::{observe_live_drive, LiveDriveObservation, LiveDriveRequest};
use anyhow::Context;
use serde_json::value::RawValue;
use std::{
    fs,
    os::{
        linux::net::SocketAddrExt,
        unix::{ffi::OsStrExt, fs::MetadataExt, net::SocketAddr},
    },
    sync::Arc,
    thread::{self, JoinHandle},
};
use tokio::{
    io::{AsyncRead, AsyncReadExt, AsyncWriteExt},
    net::{UnixListener, UnixStream},
    runtime::{Builder, Runtime},
    sync::{oneshot, Semaphore},
    task::JoinSet,
};

pub(super) const OPT_IN: &str = "REMARKABLE_BUDDIES_PERSONALIZATION_NEXT_REQUEST";
const MAX_CLIENTS: usize = 8;
const MAX_EDIT: usize = MAX_IO_BYTES + 128;
const MAX_DRIVE_MESSAGE: usize = crate::mode_maintenance::MAX_OUTPUT;

pub(super) fn address(path: &Path) -> Result<SocketAddr> {
    files::safe_path(path)?;
    let identity = digest(path.as_os_str().as_bytes());
    Ok(SocketAddr::from_abstract_name(format!(
        "rmb-personalization-v1-{identity}"
    ))?)
}

fn same_executable(peer: &UnixStream) -> Result<()> {
    let credentials = peer.peer_cred()?;
    // SAFETY: geteuid reads the process credential and takes no arguments.
    ensure!(
        credentials.uid() == unsafe { nix::libc::geteuid() },
        "personalization peer UID differs"
    );
    let pid = credentials
        .pid()
        .filter(|pid| *pid > 0)
        .context("personalization peer PID absent")?;
    let current = fs::metadata("/proc/self/exe")?;
    let remote = fs::metadata(format!("/proc/{pid}/exe"))?;
    ensure!(
        (current.dev(), current.ino()) == (remote.dev(), remote.ino()),
        "personalization peer executable differs"
    );
    Ok(())
}

fn runtime() -> Result<Runtime> {
    Ok(Builder::new_current_thread().enable_io().build()?)
}

async fn read_bounded(reader: impl AsyncRead + Unpin, limit: usize) -> Result<Vec<u8>> {
    let mut bytes = Vec::new();
    reader
        .take((limit + 1) as u64)
        .read_to_end(&mut bytes)
        .await?;
    ensure!(
        bytes.len() <= limit,
        "personalization message exceeds bound"
    );
    Ok(bytes)
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Edit<'a> {
    operation: Operation,
    #[serde(borrow)]
    input: &'a RawValue,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct DriveStatus {
    drive_status: LiveDriveRequest,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Reply {
    report_version: u32,
    operation: Operation,
    status: Status,
    disk_reload_verified: bool,
    runtime_activation: String,
    config_sha256: Option<String>,
    personalization: Option<Personalization>,
}

async fn send_edit(stream: &mut UnixStream, operation: Operation, input: &[u8]) -> Result<Report> {
    let request = serde_json::to_vec(&Edit {
        operation,
        input: serde_json::from_slice(input)?,
    })?;
    ensure!(
        request.len() <= MAX_EDIT,
        "personalization edit exceeds bound"
    );
    stream.write_all(&request).await?;
    stream.shutdown().await?;
    let reply: Reply = serde_json::from_slice(&read_bounded(stream, MAX_IO_BYTES).await?)?;
    ensure!(
        reply.report_version == 1 && reply.operation == operation,
        "personalization reply differs"
    );
    if reply.status != Status::Ok {
        return Ok(Report::new(operation, reply.status));
    }
    ensure!(
        reply.disk_reload_verified
            && reply.runtime_activation == "next-request"
            && reply.config_sha256.as_deref().is_some_and(valid_digest),
        "personalization readback unverified"
    );
    reply
        .personalization
        .as_ref()
        .context("personalization readback missing")?
        .validate()?;
    Ok(Report {
        report_version: 1,
        operation,
        status: Status::Ok,
        disk_reload_verified: true,
        runtime_activation: "next-request",
        config_sha256: reply.config_sha256,
        personalization: reply.personalization,
    })
}

pub(super) fn forward(operation: Operation, path: &Path, input: &[u8]) -> Report {
    let (Ok(runtime), Ok(address)) = (runtime(), address(path)) else {
        return Report::new(operation, Status::Busy);
    };
    runtime.block_on(async {
        let Ok(mut stream) = UnixStream::connect_addr(&address.into()).await else {
            return Report::new(operation, Status::Busy);
        };
        if same_executable(&stream).is_err() {
            return Report::new(operation, Status::Busy);
        }
        // The wired maintenance caller already bounds the command. If it
        // closes after submission, the edit may still complete. Never replay it.
        send_edit(&mut stream, operation, input)
            .await
            .unwrap_or_else(|_| Report::new(operation, Status::Failed))
    })
}

pub(crate) fn forward_drive_status(
    path: &Path,
    request: &LiveDriveRequest,
) -> Result<Result<LiveDriveObservation, crate::config::basic::Status>> {
    let socket = address(path)?;
    let bytes = serde_json::to_vec(&DriveStatus {
        drive_status: request.clone(),
    })?;
    runtime()?.block_on(async {
        let mut stream = UnixStream::connect_addr(&socket.into()).await?;
        same_executable(&stream)?;
        stream.write_all(&bytes).await?;
        stream.shutdown().await?;
        Ok(serde_json::from_slice(
            &read_bounded(stream, MAX_DRIVE_MESSAGE).await?,
        )?)
    })
}

struct Owner {
    path: PathBuf,
    source: crate::config::SourceSnapshot,
    store: Arc<Store>,
    writer: Arc<Semaphore>,
}

impl Owner {
    fn edit(&self, operation: Operation, input: &[u8]) -> Report {
        let report = run_edit(
            operation,
            Some(self.path.clone()),
            &mut &input[..],
            |config, path, expected, bytes, _| {
                if config.paths != self.store.paths
                    || config.sync.enabled
                    || config.reader.selection.is_some()
                    || config.memory.selection.is_some()
                {
                    return Err(Report::new(operation, Status::Unsupported));
                }
                let revision = verified(
                    operation,
                    self.store
                        .replace_live_personalization(&self.source, path, expected, bytes),
                )?;
                Ok(Published {
                    revision,
                    activation: "next-request",
                    _offline_owner: None,
                })
            },
        );
        if let Some(preference) = report
            .personalization
            .as_ref()
            .and_then(|value| value.snapshot().ok())
        {
            self.source.publish_preference(preference);
        }
        report
    }
}

async fn serve(mut stream: UnixStream, owner: Arc<Owner>) -> Result<()> {
    let bytes = read_bounded(&mut stream, MAX_EDIT).await?;
    let reply = match serde_json::from_slice::<DriveStatus>(&bytes) {
        Ok(status) => {
            ensure!(
                bytes.len() <= MAX_DRIVE_MESSAGE,
                "Drive status request exceeds bound"
            );
            let observation = tokio::task::spawn_blocking(move || {
                observe_live_drive(&owner.path, &owner.store, status.drive_status)
            })
            .await?;
            let reply = serde_json::to_vec(&observation)?;
            ensure!(
                reply.len() <= MAX_DRIVE_MESSAGE,
                "Drive status report exceeds bound"
            );
            reply
        }
        Err(_) => serve_edit(serde_json::from_slice(&bytes)?, owner).await?,
    };
    stream.write_all(&reply).await?;
    Ok(())
}

async fn serve_edit(edit: Edit<'_>, owner: Arc<Owner>) -> Result<Vec<u8>> {
    ensure!(
        edit.operation != Operation::Inspect,
        "inspection never uses live publication"
    );
    let operation = edit.operation;
    let input = edit.input.get().as_bytes().to_owned();
    // A stalled sender has no permit. A complete message is admitted once,
    // and the permit covers the Store publication and preference handoff.
    let writer = owner.writer.clone().acquire_owned().await?;
    let report = tokio::task::spawn_blocking(move || {
        let _writer = writer;
        owner.edit(operation, &input)
    })
    .await?;
    let reply = serde_json::to_vec(&report)?;
    ensure!(
        reply.len() <= MAX_IO_BYTES,
        "personalization report exceeds bound"
    );
    Ok(reply)
}

async fn accept(listener: UnixListener, owner: Arc<Owner>, mut stop: oneshot::Receiver<()>) {
    let mut clients = JoinSet::new();
    loop {
        tokio::select! {
            _ = &mut stop => break,
            result = listener.accept() => match result {
                Ok((stream, _)) => {
                    if clients.len() < MAX_CLIENTS && same_executable(&stream).is_ok() {
                        clients.spawn(serve(stream, owner.clone()));
                    }
                }
                Err(error) if error.kind() == std::io::ErrorKind::Interrupted => {}
                Err(_) => break,
            },
            _ = clients.join_next(), if !clients.is_empty() => {}
        }
    }
    clients.shutdown().await;
}

pub struct LivePersonalization {
    stop: Option<oneshot::Sender<()>>,
    worker: Option<JoinHandle<()>>,
}

impl Drop for LivePersonalization {
    fn drop(&mut self) {
        if let Some(stop) = self.stop.take() {
            let _ = stop.send(());
        }
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

pub fn start_live(config: &Config, store: Arc<Store>) -> Result<LivePersonalization> {
    let source = config
        .source_snapshot
        .clone()
        .context("live configuration absent")?;
    let (path, revision) = source.fingerprint();
    ensure!(
        revision.is_some()
            && config.paths == store.paths
            && !config.sync.enabled
            && config.reader.selection.is_none()
            && config.memory.selection.is_none(),
        "unsupported live personalization owner"
    );
    let listener = std::os::unix::net::UnixListener::bind_addr(&address(path)?)?;
    listener.set_nonblocking(true)?;
    let runtime = runtime()?;
    let listener = {
        let _entered = runtime.enter();
        UnixListener::from_std(listener)?
    };
    let owner = Arc::new(Owner {
        path: path.to_owned(),
        source,
        store,
        writer: Arc::new(Semaphore::new(1)),
    });
    let (stop, stopped) = oneshot::channel();
    let worker = thread::Builder::new()
        .name("buddy-personalization".into())
        .spawn(move || runtime.block_on(accept(listener, owner, stopped)))?;
    Ok(LivePersonalization {
        stop: Some(stop),
        worker: Some(worker),
    })
}
