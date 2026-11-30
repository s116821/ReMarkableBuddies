//! Linux-only transport to the ordinary service that already owns the Store.
use super::*;
use anyhow::Context;
use nix::libc;
use std::{
    fs,
    io::Write,
    os::{
        fd::{AsRawFd, FromRawFd, OwnedFd},
        linux::net::SocketAddrExt,
        unix::{
            fs::MetadataExt,
            net::{SocketAddr, UnixListener, UnixStream},
        },
    },
    sync::Arc,
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};

pub(super) const OPT_IN: &str = "REMARKABLE_BUDDIES_PERSONALIZATION_NEXT_REQUEST";
const TIMEOUT: Duration = Duration::from_secs(5);

fn name(path: &Path) -> Result<String> {
    use std::os::unix::ffi::OsStrExt;
    files::safe_path(path)?;
    let identity = digest(path.as_os_str().as_bytes());
    // Include the entire digest. Abstract addresses have no files to clean up
    // after a crash, and a second owner cannot replace a bound listener.
    Ok(format!("rmb-personalization-v1-{identity}"))
}

fn same_executable(peer: &UnixStream) -> Result<()> {
    let mut credentials = libc::ucred {
        pid: 0,
        uid: 0,
        gid: 0,
    };
    let mut len = std::mem::size_of_val(&credentials) as libc::socklen_t;
    // SAFETY: the kernel fills the supplied ucred and its length and borrows
    // the open socket only for this call.
    let status = unsafe {
        libc::getsockopt(
            peer.as_raw_fd(),
            libc::SOL_SOCKET,
            libc::SO_PEERCRED,
            (&mut credentials as *mut libc::ucred).cast(),
            &mut len,
        )
    };
    ensure!(
        status == 0
            && len as usize == std::mem::size_of_val(&credentials)
            && credentials.pid > 0
            && credentials.uid == unsafe { libc::geteuid() },
        "personalization peer credentials differ"
    );
    let current = fs::metadata("/proc/self/exe")?;
    let remote = fs::metadata(format!("/proc/{}/exe", credentials.pid))?;
    ensure!(
        (current.dev(), current.ino()) == (remote.dev(), remote.ino()),
        "personalization peer executable differs"
    );
    Ok(())
}

fn connect(name: &str) -> Result<UnixStream> {
    // SAFETY: a zero-initialized sockaddr_un is valid before populating it.
    let mut addr: libc::sockaddr_un = unsafe { std::mem::zeroed() };
    addr.sun_family = libc::AF_UNIX as libc::sa_family_t;
    ensure!(
        name.len() < addr.sun_path.len(),
        "personalization endpoint name too long"
    );
    for (slot, byte) in addr.sun_path[1..].iter_mut().zip(name.bytes()) {
        *slot = byte as libc::c_char;
    }
    let len =
        (std::mem::offset_of!(libc::sockaddr_un, sun_path) + 1 + name.len()) as libc::socklen_t;
    // SAFETY: socket creates a new descriptor. A full accept queue returns
    // immediately rather than blocking the maintenance command.
    let fd = unsafe {
        libc::socket(
            libc::AF_UNIX,
            libc::SOCK_STREAM | libc::SOCK_CLOEXEC | libc::SOCK_NONBLOCK,
            0,
        )
    };
    if fd < 0 {
        return Err(std::io::Error::last_os_error().into());
    }
    // SAFETY: this function is the unique owner of the new descriptor.
    let fd = unsafe { OwnedFd::from_raw_fd(fd) };
    // SAFETY: addr is initialized and len covers its abstract address.
    if unsafe {
        libc::connect(
            fd.as_raw_fd(),
            (&addr as *const libc::sockaddr_un).cast(),
            len,
        )
    } != 0
    {
        return Err(std::io::Error::last_os_error().into());
    }
    let stream = UnixStream::from(fd);
    stream.set_nonblocking(false)?;
    Ok(stream)
}

fn timeout(deadline: Instant) -> Result<Duration> {
    let remaining = deadline.saturating_duration_since(Instant::now());
    ensure!(
        !remaining.is_zero(),
        "personalization request deadline elapsed"
    );
    Ok(remaining)
}

fn receive(stream: &mut UnixStream, mut bytes: &mut [u8], deadline: Instant) -> Result<()> {
    while !bytes.is_empty() {
        stream.set_read_timeout(Some(timeout(deadline)?))?;
        let size = stream.read(bytes)?;
        ensure!(size != 0, "personalization frame ended early");
        bytes = &mut bytes[size..];
    }
    Ok(())
}

fn send(stream: &mut UnixStream, mut bytes: &[u8], deadline: Instant) -> Result<()> {
    while !bytes.is_empty() {
        stream.set_write_timeout(Some(timeout(deadline)?))?;
        let size = stream.write(bytes)?;
        ensure!(size != 0, "personalization frame could not be delivered");
        bytes = &bytes[size..];
    }
    Ok(())
}

fn receive_frame(stream: &mut UnixStream, deadline: Instant) -> Result<Vec<u8>> {
    let mut size = [0; 4];
    receive(stream, &mut size, deadline)?;
    let size = u32::from_be_bytes(size) as usize;
    ensure!(size <= MAX_IO_BYTES, "personalization frame exceeds bound");
    let mut frame = vec![0; size];
    receive(stream, &mut frame, deadline)?;
    Ok(frame)
}

fn send_frame(stream: &mut UnixStream, input: &[u8], deadline: Instant) -> Result<()> {
    ensure!(
        input.len() <= MAX_IO_BYTES,
        "personalization frame exceeds bound"
    );
    send(stream, &(input.len() as u32).to_be_bytes(), deadline)?;
    send(stream, input, deadline)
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

fn forward_verified(stream: &mut UnixStream, operation: Operation, input: &[u8]) -> Result<Report> {
    let deadline = Instant::now() + TIMEOUT;
    let code = match operation {
        Operation::Set => 1,
        Operation::Disable => 2,
        Operation::Clear => 3,
        Operation::Inspect => anyhow::bail!("inspection is never forwarded"),
    };
    send(stream, &[code], deadline)?;
    send_frame(stream, input, deadline)?;
    let reply: Reply = serde_json::from_slice(&receive_frame(stream, deadline)?)?;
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
    let stream = name(path).and_then(|name| connect(&name));
    let Ok(mut stream) = stream else {
        return Report::new(operation, Status::Busy);
    };
    if same_executable(&stream).is_err() {
        return Report::new(operation, Status::Busy);
    }
    // Once bytes can reach the owner, failure may mean a lost receipt.
    // Never fall back to another writer or repeat the edit.
    forward_verified(&mut stream, operation, input)
        .unwrap_or_else(|_| Report::new(operation, Status::Failed))
}

fn serve(
    mut stream: UnixStream,
    path: &Path,
    source: &super::super::SourceSnapshot,
    store: &Store,
) -> Result<()> {
    same_executable(&stream)?;
    let deadline = Instant::now() + TIMEOUT;
    let mut operation = [0];
    receive(&mut stream, &mut operation, deadline)?;
    let operation = match operation[0] {
        1 => Operation::Set,
        2 => Operation::Disable,
        3 => Operation::Clear,
        _ => anyhow::bail!("unsupported live personalization operation"),
    };
    let input = receive_frame(&mut stream, deadline)?;
    let report = run_edit(
        operation,
        Some(path.to_path_buf()),
        &mut input.as_slice(),
        |config, path, expected, bytes, _| {
            if config.paths != store.paths
                || config.reader.selection.is_some()
                || config.memory.selection.is_some()
            {
                return Err(Report::new(operation, Status::Unsupported));
            }
            let revision = verified(
                operation,
                store.replace_live_personalization(source, path, expected, bytes),
            )?;
            Ok(Published {
                revision,
                activation: "next-request",
                _offline_owner: None,
            })
        },
    );
    send_frame(&mut stream, &serde_json::to_vec(&report)?, deadline)
}

pub struct LivePersonalization {
    listener: UnixListener,
    worker: Option<JoinHandle<()>>,
}

impl Drop for LivePersonalization {
    fn drop(&mut self) {
        // SAFETY: shutdown borrows the open socket and wakes accept on the
        // worker's duplicate of the same Linux listening socket.
        unsafe { libc::shutdown(self.listener.as_raw_fd(), libc::SHUT_RDWR) };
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
            && config.reader.selection.is_none()
            && config.memory.selection.is_none(),
        "unsupported live personalization owner"
    );
    let path = path.to_owned();
    let addr = SocketAddr::from_abstract_name(name(&path)?)?;
    let listener = UnixListener::bind_addr(&addr)?;
    let accepting = listener.try_clone()?;
    let worker = thread::Builder::new()
        .name("buddy-personalization".into())
        .spawn(move || loop {
            match accepting.accept() {
                Ok((stream, _)) => {
                    let _ = serve(stream, &path, &source, &store);
                }
                Err(error) if error.kind() == std::io::ErrorKind::Interrupted => continue,
                Err(_) => break,
            }
        })?;
    Ok(LivePersonalization {
        listener,
        worker: Some(worker),
    })
}
