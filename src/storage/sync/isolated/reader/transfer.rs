//! Streaming source for Manager's checked isolated restore stage.
use super::*;
use crate::storage::recovery::isolated_backup::transfer_inventory;
use sha2::{Digest, Sha256};
use std::io::{self, Write};

const INVENTORY_DOMAIN: &[u8] = b"remarkable-buddies-restore-stage-inventory-v1\0";
const MAX_PAYLOAD: u64 = 512 * 1024 * 1024;
const MAX_OBJECT_LIST_CALLS: usize = 8192;

#[derive(Serialize)]
struct Header<'a> {
    report_version: u32,
    operation: &'static str,
    status: &'static str,
    request_operation: Uuid,
    device: Uuid,
    backup: Uuid,
    #[serde(skip_serializing_if = "Option::is_none")]
    epoch: Option<Uuid>,
    #[serde(skip_serializing_if = "Option::is_none")]
    source_reference: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    origin: Option<recovery::ArchiveOrigin>,
    revision: &'a RevisionSummary,
    inventory_sha256: String,
    object_count: u32,
    payload_bytes: u64,
}

#[derive(Clone)]
struct Member {
    reference: ObjectRef,
    descriptor: [u8; 40],
}

impl Member {
    fn new(reference: ObjectRef) -> Result<Self> {
        ensure!(
            valid_digest(&reference.sha256) && reference.bytes <= MAX_MEDIA,
            "invalid transfer member"
        );
        let mut descriptor = [0; 40];
        descriptor[..8].copy_from_slice(&reference.bytes.to_be_bytes());
        for (i, pair) in reference
            .sha256
            .as_bytes()
            .as_chunks::<2>()
            .0
            .iter()
            .enumerate()
        {
            descriptor[8 + i] = u8::from_str_radix(std::str::from_utf8(pair)?, 16)?;
        }
        Ok(Self {
            reference,
            descriptor,
        })
    }
}

struct Output<'a> {
    writer: &'a mut dyn Write,
    deadline: Instant,
}

impl Write for Output<'_> {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        if Instant::now() >= self.deadline {
            return Err(io::Error::new(
                io::ErrorKind::TimedOut,
                "backup transfer deadline",
            ));
        }
        self.writer.write(bytes)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.writer.flush()
    }
}

/// An outer refusal precedes all output. An inner error invalidates the
/// stream, so the caller must exit unsuccessfully without a second frame.
pub(crate) fn download_with(
    store: &Store,
    config: &Config,
    path: &Path,
    request: &Request,
    deadline: Instant,
    output: &mut dyn Write,
    open_drive: impl FnOnce() -> Result<GoogleDrive>,
) -> std::result::Result<Result<()>, Failure> {
    if !request.is_download() {
        return Err(Failure::Unsupported);
    }
    let mut session = Session::open(store, config, path, request, deadline, open_drive)?;
    let (revision, marker_bytes) = session.marker(request)?;
    let marker = parse_marker(&marker_bytes).map_err(|_| Failure::Unavailable)?;
    let mut list_calls = 0;
    let backup_bytes = backup_bytes(&mut session, &marker.data_backup, &mut list_calls)
        .map_err(Failure::from_drive)?;
    let (mut objects, origin) = if request.recovery.is_some() {
        let (objects, origin) = recovery::inventory(&backup_bytes, store.actor_id)?;
        (objects, Some(origin))
    } else {
        let (objects, _) =
            transfer_inventory(&backup_bytes, false).map_err(|_| Failure::Unavailable)?;
        (objects, None)
    };
    objects.sort_unstable_by(|a, b| a.sha256.cmp(&b.sha256));
    if objects
        .windows(2)
        .any(|pair| pair[0].sha256 == pair[1].sha256)
    {
        return Err(Failure::Unavailable);
    }
    let object_count = objects.len() as u32;
    let marker_ref = ObjectRef {
        bytes: marker_bytes.len() as u64,
        sha256: revision.marker_sha256.clone(),
    };
    let members = std::iter::once(marker.data_backup)
        .chain(objects)
        .chain([marker.portable_configuration, marker_ref])
        .map(Member::new)
        .collect::<Result<Vec<_>>>()
        .map_err(|_| Failure::Unavailable)?;
    let mut inventory = Sha256::new();
    inventory.update(INVENTORY_DOMAIN);
    inventory.update(object_count.to_be_bytes());
    let mut payload_bytes = 0;
    for member in &members {
        inventory.update(member.descriptor);
        payload_bytes += member.reference.bytes;
    }
    if payload_bytes > MAX_PAYLOAD {
        return Err(Failure::Unavailable);
    }
    session.check_source()?;
    let (device, backup, epoch, source_reference) = match &session.source {
        ReadSource::Current(binding) => (binding.device, binding.backup, Some(binding.epoch), None),
        ReadSource::Recovery(root) => (
            root.summary.device,
            root.summary.backup,
            None,
            Some(root.summary.reference.clone()),
        ),
        ReadSource::Discovery(_) => return Err(Failure::Unsupported),
    };
    let header = Header {
        report_version: 1,
        operation: "download-isolated-backup",
        status: "streaming",
        request_operation: request.operation,
        device,
        backup,
        epoch,
        source_reference: source_reference.as_deref(),
        origin,
        revision: &revision,
        inventory_sha256: format!("{:x}", inventory.finalize()),
        object_count,
        payload_bytes,
    };
    let mut output = Output {
        writer: output,
        deadline,
    };
    Ok(stream(
        &mut session,
        header,
        &members,
        &backup_bytes,
        &marker_bytes,
        &mut list_calls,
        &mut output,
    ))
}

pub(super) fn backup_bytes(
    session: &mut Session<'_>,
    reference: &ObjectRef,
    calls: &mut usize,
) -> Result<Vec<u8>> {
    let properties = session
        .namespace()
        .map_err(|_| anyhow::anyhow!("backup source absent"))?
        .object_properties(reference);
    let candidate = object_id(session, reference, calls)?;
    let mut bytes = Vec::with_capacity(reference.bytes as usize);
    session
        .drive
        .stream_isolated_object(&candidate, &properties, reference, &mut bytes)?;
    Ok(bytes)
}

fn object_id(
    session: &mut Session<'_>,
    reference: &ObjectRef,
    calls: &mut usize,
) -> Result<String> {
    let properties = session
        .namespace()
        .map_err(|_| anyhow::anyhow!("backup source absent"))?
        .object_properties(reference);
    let mut tokens = BTreeSet::new();
    let mut next = None;
    let mut candidate = None;
    loop {
        ensure!(
            *calls < MAX_OBJECT_LIST_CALLS,
            "backup transfer query allowance exhausted"
        );
        *calls += 1;
        let page = session
            .drive
            .list_properties(&properties, next.as_deref())?;
        for file in page.items {
            id(&file.id)?;
            ensure!(
                !file.trashed && file.app_properties == properties && candidate.is_none(),
                "ambiguous backup member"
            );
            candidate = Some(file.id);
        }
        let Some(token) = page.next else { break };
        ensure!(
            !token.is_empty()
                && token.len() <= 2048
                && tokens.len() + 1 < MAX_DRIVE_PAGES
                && tokens.insert(token.clone()),
            "incomplete backup member listing"
        );
        next = Some(token);
    }
    candidate.context("backup member missing")
}

fn stream(
    session: &mut Session<'_>,
    header: Header<'_>,
    members: &[Member],
    backup: &[u8],
    marker: &[u8],
    list_calls: &mut usize,
    output: &mut Output<'_>,
) -> Result<()> {
    serde_json::to_writer(&mut *output, &header)?;
    output.write_all(b"\n")?;
    let (first, rest) = members.split_first().context("backup descriptor missing")?;
    let (last, remaining) = rest.split_last().context("marker descriptor missing")?;
    output.write_all(&first.descriptor)?;
    output.write_all(backup)?;
    for member in remaining {
        session
            .check()
            .map_err(|_| anyhow::anyhow!("backup transfer unavailable"))?;
        let candidate = object_id(session, &member.reference, list_calls)?;
        let properties = session
            .namespace()
            .map_err(|_| anyhow::anyhow!("backup source absent"))?
            .object_properties(&member.reference);
        output.write_all(&member.descriptor)?;
        session.drive.stream_isolated_object(
            &candidate,
            &properties,
            &member.reference,
            &mut *output,
        )?;
    }
    session
        .check_source()
        .map_err(|_| anyhow::anyhow!("backup transfer unavailable"))?;
    output.write_all(&last.descriptor)?;
    output.write_all(marker)?;
    output.flush()?;
    session
        .check_source()
        .map_err(|_| anyhow::anyhow!("backup transfer unavailable"))
}
