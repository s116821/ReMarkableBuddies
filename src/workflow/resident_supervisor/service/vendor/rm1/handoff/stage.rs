//! Private, single-publication stage for the two-process RM1 rehearsal.
use super::{before, LIMIT};
use crate::workflow::resident_supervisor::{
    open_at,
    recovery::{trusted_file, Pinned},
    same_file, Identity,
};
use anyhow::{ensure, Context, Result};
use nix::libc;
use sha2::{Digest, Sha256};
use std::{
    fs::{self, File, Metadata},
    io::{Read, Write},
    os::unix::fs::MetadataExt,
    path::{Path, PathBuf},
    time::Instant,
};

const PROGRAM: &str = "rm1_pair_handoff";
const RECORD: &str = "pair.json";

fn stage_nonce(executable: &Path) -> Result<&str> {
    // Match the raw spelling before Path components could normalize "." or "//".
    let nonce = executable
        .to_str()
        .and_then(|s| s.strip_prefix("/home/root/rem62-pair-"))
        .and_then(|s| s.strip_suffix("/rm1_pair_handoff"))
        .context("wrong RM1 handoff path")?;
    ensure!(
        nonce.len() == 20
            && nonce
                .bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b)),
        "invalid RM1 handoff nonce"
    );
    Ok(nonce)
}

fn check_record(identity: &Identity, links: u64, len: u64) -> Result<()> {
    ensure!(
        identity.uid == 0
            && identity.mode == (libc::S_IFREG | 0o600)
            && links == 1
            && (1..=LIMIT).contains(&len),
        "untrusted RM1 handoff record"
    );
    Ok(())
}

// The external receipt identifies the published object across process exits.
// Use fixed-width fields and a domain tag so it cannot be confused with the
// raw content checksum. Reads can change atime, so it is deliberately omitted.
fn receipt(stage: &Identity, file: &Metadata, bytes: &[u8]) -> String {
    let mut hash = Sha256::new();
    hash.update(b"buddy:rm1:original-pair:v1\0");
    for value in [stage.device, stage.inode, file.dev(), file.ino()] {
        hash.update(value.to_be_bytes());
    }
    hash.update(file.ctime().to_be_bytes());
    hash.update(file.ctime_nsec().to_be_bytes());
    hash.update(bytes);
    format!("{:x}", hash.finalize())
}

pub(super) struct RecordPin<'a> {
    stage: &'a Stage,
    reader: File,
    original: Metadata,
}

impl RecordPin<'_> {
    pub(super) fn current(&self) -> Result<()> {
        self.stage.check_named(&self.reader, &self.original)
    }
}

pub(super) struct Stage {
    nonce: String,
    path: PathBuf,
    directory: File,
    identity: Identity,
    executable: Pinned,
}

impl Stage {
    pub(super) fn open() -> Result<Self> {
        let executable = std::env::current_exe()?;
        let nonce = stage_nonce(&executable)?.to_owned();
        let path = executable.parent().context("missing RM1 stage")?.to_owned();
        // trusted_file walks from / with O_NOFOLLOW and checks every ancestor.
        let directory = trusted_file(&path)?;
        let identity = Identity::of(&directory.metadata()?);
        let stage = Self {
            nonce,
            path,
            directory,
            identity,
            executable: Pinned::open(&executable)?,
        };
        stage.current()?;
        Ok(stage)
    }

    pub(super) fn nonce(&self) -> &str {
        &self.nonce
    }

    pub(super) fn current(&self) -> Result<()> {
        let retained = self.directory.metadata()?;
        ensure!(
            self.identity.uid == 0
                && self.identity.mode == (libc::S_IFDIR | 0o700)
                && retained.nlink() != 0
                && Identity::of(&retained) == self.identity
                && Identity::of(&trusted_file(&self.path)?.metadata()?) == self.identity,
            "RM1 handoff directory changed"
        );
        let named = open_at(&self.directory, PROGRAM, false, false)?.metadata()?;
        ensure!(
            stage_nonce(&std::env::current_exe()?)? == self.nonce
                && named.is_file()
                && named.mode() & 0o100 != 0
                && same_file(&named, &fs::metadata("/proc/self/exe")?),
            "RM1 handoff executable changed"
        );
        self.executable.current()
    }

    fn check_named(&self, retained: &File, original: &Metadata) -> Result<()> {
        let named = open_at(&self.directory, RECORD, false, false)?;
        ensure!(
            same_file(original, &retained.metadata()?) && same_file(original, &named.metadata()?),
            "RM1 handoff record changed"
        );
        self.current()
    }

    pub(super) fn publish(&self, bytes: &[u8]) -> Result<String> {
        ensure!(
            (1..=LIMIT).contains(&(bytes.len() as u64)),
            "invalid RM1 handoff size"
        );
        self.current()?;
        // O_CREAT | O_EXCL, mode 0600. A failed publication is never retried,
        // truncated or removed here, even when only a partial record remains.
        let mut writer = open_at(&self.directory, RECORD, false, true)?;
        writer.write_all(bytes)?;
        writer.sync_all()?;
        self.directory.sync_all()?;
        let original = writer.metadata()?;
        check_record(&Identity::of(&original), original.nlink(), original.len())?;
        let reader = open_at(&self.directory, RECORD, false, false)?;
        ensure!(
            same_file(&original, &reader.metadata()?),
            "RM1 handoff publication replaced"
        );
        let mut saved = Vec::with_capacity(bytes.len());
        reader
            .take(bytes.len() as u64 + 1)
            .read_to_end(&mut saved)?;
        ensure!(saved == bytes, "RM1 handoff publication incomplete");
        self.check_named(&writer, &original)?;
        Ok(receipt(&self.identity, &original, bytes))
    }

    pub(super) fn read(
        &self,
        expected: &str,
        deadline: Instant,
    ) -> Result<(RecordPin<'_>, Vec<u8>)> {
        before(deadline)?;
        self.current()?;
        let reader = open_at(&self.directory, RECORD, false, false)?;
        let original = reader.metadata()?;
        check_record(&Identity::of(&original), original.nlink(), original.len())?;
        let mut bytes = Vec::with_capacity(original.len() as usize);
        (&reader).take(original.len() + 1).read_to_end(&mut bytes)?;
        ensure!(
            bytes.len() as u64 == original.len()
                && receipt(&self.identity, &original, &bytes) == expected,
            "unexpected RM1 handoff publication"
        );
        let pin = RecordPin {
            stage: self,
            reader,
            original,
        };
        pin.current()?;
        before(deadline)?;
        Ok((pin, bytes))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_fixed_program_inside_one_canonical_stage_is_admitted() {
        let path = "/home/root/rem62-pair-0123456789abcdefabcd/rm1_pair_handoff";
        assert_eq!(
            stage_nonce(Path::new(path)).unwrap(),
            "0123456789abcdefabcd"
        );
        for changed in [
            path.replace("/home/root", "/tmp"),
            path.replace("pair-", "pair-/../"),
            path.replace("0123", "012"),
            path.replace("0123", "01234"),
            path.replace("9a", "9A"),
            path.replace("cdef", "cdgf"),
            path.replace("/rm1_", "//rm1_"),
            path.replace("/rm1_", "/./rm1_"),
            path.replace(PROGRAM, "other"),
            format!("{path} (deleted)"),
        ] {
            assert!(stage_nonce(Path::new(&changed)).is_err());
        }
    }

    #[test]
    fn external_receipt_distinguishes_identical_copies_and_stages() {
        let dir = std::env::temp_dir().join(format!("rm1-handoff-{}", uuid::Uuid::new_v4()));
        fs::create_dir(&dir).unwrap();
        let mut stage = Identity::of(&dir.metadata().unwrap());
        let bytes = b"same bytes";
        let publish = |name: &str| {
            let path = dir.join(name);
            fs::write(&path, bytes).unwrap();
            path.metadata().unwrap()
        };
        let original = publish("original");
        let copy = publish("copy");
        fs::remove_dir_all(&dir).unwrap();
        let expected = receipt(&stage, &original, bytes);
        assert_eq!(receipt(&stage, &original, bytes), expected);
        assert_ne!(receipt(&stage, &copy, bytes), expected);
        assert_ne!(receipt(&stage, &original, b"changed"), expected);
        stage.inode += 1;
        assert_ne!(receipt(&stage, &original, bytes), expected);
    }

    #[test]
    fn record_must_be_private_single_linked_and_bounded() {
        let mut identity = Identity {
            device: 1,
            inode: 2,
            uid: 0,
            mode: libc::S_IFREG | 0o600,
        };
        check_record(&identity, 1, 1).unwrap();
        check_record(&identity, 1, LIMIT).unwrap();
        for (links, len) in [(0, 1), (2, 1), (1, 0), (1, LIMIT + 1)] {
            assert!(check_record(&identity, links, len).is_err());
        }
        identity.uid = 1000;
        assert!(check_record(&identity, 1, 1).is_err());
        identity.uid = 0;
        for mode in [
            libc::S_IFDIR | 0o600,
            libc::S_IFREG | 0o640,
            libc::S_IFREG | 0o4600,
        ] {
            identity.mode = mode;
            assert!(check_record(&identity, 1, 1).is_err());
        }
    }
}
