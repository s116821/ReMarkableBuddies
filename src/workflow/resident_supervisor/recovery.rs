//! Installed, bounded stock restoration. A release-approved recovery profile is
//! required; none is inferred from live state or shipped before qualification.
use super::{
    open_at, same_file as metadata_equal, service, text, validate_absolute, validate_invocation,
    GroupBaseline, Lease, LeaseRecord, ProcessIdentity,
};
use anyhow::{bail, ensure, Context, Result};
use nix::libc;
use serde::Deserialize;
use service::vendor::CompanionIdentity;
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, BTreeSet},
    ffi::CString,
    fs::{self, File, Metadata},
    io::{Read, Seek},
    os::fd::AsRawFd,
    os::unix::fs::MetadataExt,
    path::{Component, Path, PathBuf},
    thread,
    time::{Duration, Instant},
};

pub mod activation;

pub const LEASE_DIRECTORY: &str = "/run/reader-buddy-resident";

// Firmware and kernel for the packaged RM2 resident recovery and vendor companion.
pub(super) const RM2_RESIDENT_PLATFORM: (&str, &str) = ("3.28.0.172", "5.4.70-v1.6.3-rm11x");
pub(super) const RM2_QT_PLATFORM: (&str, &str) = ("3.29.2.1", "5.4.70-v1.6.4-rm11x");

#[cfg(all(
    feature = "development-resident-bootstrap",
    feature = "development-input-diagnostics"
))]
struct ApprovedOutput {
    firmware: &'static str,
    native_profile_sha256: &'static str,
    adapter_sha256: &'static str,
    #[cfg(feature = "installed-resident-output")]
    supports_insert_after: bool,
    #[cfg(feature = "installed-resident-output")]
    stock_navigation: bool,
}

// The shipped RM2 output approval binds the firmware to both native artifacts.
#[cfg(all(
    feature = "development-resident-bootstrap",
    feature = "development-input-diagnostics"
))]
const PACKAGED_OUTPUT: ApprovedOutput = ApprovedOutput {
    firmware: "3.28.0.172",
    native_profile_sha256: "f49f297717cc09cf21fad47e52d47a4faad0c84f4fed4f98ca69ddb41b96b146",
    adapter_sha256: "8fc60498eb404f5a833d4b4ec4c99b76080f146012c76eb1ea7cb55d44b2b62c",
    #[cfg(feature = "installed-resident-output")]
    supports_insert_after: true,
    #[cfg(feature = "installed-resident-output")]
    stock_navigation: false,
};

#[cfg(feature = "installed-resident-output")]
const QT_EDITOR_OUTPUT: ApprovedOutput = ApprovedOutput {
    firmware: RM2_QT_PLATFORM.0,
    native_profile_sha256: include_str!(
        "../../../cicd/deploy/rm2-resident/qt-editor-profile.sha256"
    )
    .trim_ascii(),
    adapter_sha256: include_str!("../../../cicd/deploy/rm2-resident/qt-editor-plugin.sha256")
        .trim_ascii(),
    supports_insert_after: true,
    stock_navigation: true,
};
#[cfg(feature = "installed-resident-output")]
const QT_EDITOR_EXECUTABLE: &str =
    "dec257e07b443685a612a058119a88ede6dcba5365b81e265180785851ada6cc";

struct Layout {
    recovery: &'static str,
    app: &'static str,
    buddy_unit: &'static str,
    helper_unit: &'static str,
    native_profile: &'static str,
    adapter: &'static str,
}

const LEGACY: Layout = Layout {
    recovery: "/home/root/.local/lib/reader-buddy/resident-recovery.json",
    app: "/home/root/.local/lib/reader-buddy/reader-buddy",
    buddy_unit: "/etc/systemd/system/reader-buddy.service",
    helper_unit: "/etc/systemd/system/reader-buddy-stock-recovery.service",
    native_profile: "/home/root/.local/lib/reader-buddy/resident-profile.json",
    adapter: "/home/root/.local/lib/reader-buddy/libremarkable-resident.so",
};

const PACKAGE: Layout = Layout {
    recovery: "/home/root/.local/lib/remarkable-buddies/resident-recovery.json",
    app: "/home/root/.local/lib/remarkable-buddies/reader-buddy",
    buddy_unit: "/usr/lib/systemd/system/reader-buddy.service",
    helper_unit: "/usr/lib/systemd/system/reader-buddy-stock-recovery.service",
    native_profile: "/home/root/.local/lib/remarkable-buddies/resident-profile.json",
    adapter: "/home/root/.local/lib/remarkable-buddies/libremarkable-resident.so",
};
const QT_PACKAGE: Layout = Layout {
    adapter: "/home/root/.local/lib/remarkable-buddies/qt-plugins/generic/libbuddyeditor.so",
    ..PACKAGE
};
pub(crate) const DEVELOPMENT_OUTPUT_PLAN: &str =
    "/home/root/.local/lib/reader-buddy/development-output/plan.json";
const BUDDY: &str = "reader-buddy.service";
const HELPER: &str = "reader-buddy-stock-recovery.service";
const STOCK: &str = "xochitl.service";
const STOCK_EXE: &str = "/usr/bin/xochitl";
const STOCK_UNIT: &str = "/usr/lib/systemd/system/xochitl.service";
const STOCK_DROPIN: &str =
    "/usr/lib/systemd/system/xochitl.service.d/xochitl-service-override.conf";
const MAX_BYTES: u64 = 128 * 1024 * 1024;
const RECOVERY_SECONDS: u64 = 120;

fn profile_path() -> Result<Option<&'static str>> {
    fn exists(path: &str) -> Result<bool> {
        match fs::symlink_metadata(path) {
            Ok(_) => Ok(true),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(false),
            Err(error) => Err(error.into()),
        }
    }
    match (exists(LEGACY.recovery)?, exists(PACKAGE.recovery)?) {
        (false, false) => Ok(None),
        (true, false) => Ok(Some(LEGACY.recovery)),
        (false, true) => Ok(Some(PACKAGE.recovery)),
        (true, true) => bail!("Conflicting installed recovery profiles"),
    }
}

fn read_profile(path: &str, deadline: Instant) -> Result<(Pinned, Profile, [u8; 32])> {
    let mut pin = Pinned::open(Path::new(path))?;
    let bytes = pin.bytes(32 * 1024, deadline)?;
    let profile = parse_profile(&bytes)?;
    ensure!(
        profile.layout().recovery == path && profile_path()? == Some(path),
        "Recovery profile layout changed or mismatched"
    );
    Ok((pin, profile, sha256(&bytes)))
}

// The only permitted missing directory is the fixed final component below the
// protected /run parent. Missing/replaced/untrusted ancestors never mean absent.
fn installed_directory_identity() -> Result<Option<super::Identity>> {
    installed_directory_identity_at(Path::new(LEASE_DIRECTORY))
}
fn installed_directory_identity_at(path: &Path) -> Result<Option<super::Identity>> {
    ensure!(
        path.parent() == Some(Path::new("/run")),
        "runtime parent mismatch"
    );
    let leaf = path
        .file_name()
        .and_then(|v| v.to_str())
        .context("runtime leaf")?;
    let parent = trusted_file(Path::new("/run"))?;
    let identity = super::Identity::of(&parent.metadata()?);
    ensure!(
        parent.metadata()?.is_dir() && identity.uid == 0 && identity.mode & 0o22 == 0,
        "untrusted runtime directory"
    );
    let observe = || -> Result<Option<super::Identity>> {
        match open_at(&parent, leaf, true, false) {
            Ok(directory) => {
                let metadata = directory.metadata()?;
                ensure!(
                    metadata.uid() == 0 && metadata.mode() & 0o7777 == 0o700,
                    "untrusted installed lease directory"
                );
                Ok(Some(super::Identity::of(&metadata)))
            }
            Err(error) if error.raw_os_error() == Some(libc::ENOENT) => Ok(None),
            Err(error) => Err(error.into()),
        }
    };
    let present = observe()?;
    ensure!(
        super::Identity::of(&trusted_file(Path::new("/run"))?.metadata()?) == identity
            && observe()? == present,
        "runtime directory changed"
    );
    Ok(present)
}

/// Ordinary Linux startup must not bypass an occupied installed activation latch.
/// Absence permits only ordinary startup, not stock stop or native activation.
pub fn refuse_occupied_activation() -> Result<()> {
    if let Some(identity) = installed_directory_identity()? {
        require_unoccupied(Path::new(LEASE_DIRECTORY))?;
        ensure!(
            installed_directory_identity()? == Some(identity),
            "installed lease directory changed"
        );
    }
    #[cfg(all(
        feature = "development-resident-bootstrap",
        feature = "development-input-diagnostics"
    ))]
    if let Some(path) = profile_path()? {
        let (_, profile, _) = read_profile(path, Instant::now() + Duration::from_secs(10))?;
        if profile.version == 4 {
            let directory = profile.runtime_directory()?;
            if installed_directory_identity_at(&directory)?.is_some() {
                require_unoccupied(&directory)?;
            }
        }
    }
    Ok(())
}

pub(super) fn require_unoccupied(path: &Path) -> Result<()> {
    ensure!(
        Lease::reopen_if_present(path)
            .context("installed activation latch refuses ordinary startup")?
            .is_none(),
        "resident activation already consumed this boot; ordinary startup refused"
    );
    Ok(())
}

/// The same fixed occupied path is used by installed activation and recovery.
/// The installer creates it once per boot; service stop must never remove it.
/// A failed publication leaves the directory occupied and cannot authorize stop.
pub fn publish_installed(record: LeaseRecord) -> Result<Lease> {
    publish_installed_at(
        record,
        Path::new(LEASE_DIRECTORY),
        CompanionIdentity::Rm2_3_28_0_172.mount(),
    )
}
fn publish_installed_at(record: LeaseRecord, directory: &Path, mount: &Path) -> Result<Lease> {
    ensure!(
        unsafe { libc::geteuid() } == 0,
        "installed activation requires root"
    );
    ensure!(
        record.group.unit == BUDDY && record.group.mount_path == mount,
        "installed activation context mismatch"
    );
    // Profile admission/stock/service bracketing must precede this call. Publishing
    // alone still grants neither stock-stop nor native-launch authority.
    Lease::publish(directory, record)
}

#[derive(Deserialize)]
#[cfg_attr(test, derive(serde::Serialize))]
#[serde(deny_unknown_fields)]
struct DevelopmentOutputInstallation {
    path: String,
    sha256: [u8; 32],
    nonce: String,
}
#[derive(Deserialize)]
#[cfg_attr(test, derive(serde::Serialize))]
#[serde(deny_unknown_fields)]
struct Profile {
    version: u32,
    #[serde(default)]
    companion: Option<String>,
    #[serde(default)]
    source_mode: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    development_output: Option<DevelopmentOutputInstallation>,
    firmware: String,
    kernel: String,
    native_profile_sha256: [u8; 32],
    adapter_sha256: [u8; 32],
    app_sha256: [u8; 32],
    buddy_unit_sha256: [u8; 32],
    helper_unit_sha256: [u8; 32],
    stock_executable_sha256: [u8; 32],
    stock_unit_sha256: [u8; 32],
    stock_dropin_sha256: [u8; 32],
    #[serde(deserialize_with = "policy_fields")]
    buddy_policy: BTreeMap<String, String>,
    #[serde(deserialize_with = "policy_fields")]
    helper_policy: BTreeMap<String, String>,
    #[serde(deserialize_with = "policy_fields")]
    stock_policy: BTreeMap<String, String>,
}

fn parse_profile(bytes: &[u8]) -> Result<Profile> {
    ensure!(bytes.len() <= 32 * 1024, "installed profile size bound");
    let profile: Profile = serde_json::from_slice(bytes)?;
    profile.validate_definition()?;
    Ok(profile)
}

fn policy_fields<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> std::result::Result<BTreeMap<String, String>, D::Error> {
    struct Fields;
    impl<'de> serde::de::Visitor<'de> for Fields {
        type Value = BTreeMap<String, String>;
        fn expecting(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            formatter.write_str("unique bounded service policy fields")
        }
        fn visit_map<A: serde::de::MapAccess<'de>>(
            self,
            mut map: A,
        ) -> std::result::Result<Self::Value, A::Error> {
            let mut fields = BTreeMap::new();
            while let Some((key, value)) = map.next_entry::<String, String>()? {
                if !service::POLICY.contains(&key.as_str())
                    || value.len() > 4096
                    || value.bytes().any(|b| b.is_ascii_control())
                    || fields.insert(key, value).is_some()
                {
                    return Err(serde::de::Error::custom(
                        "invalid or duplicate recovery policy field",
                    ));
                }
            }
            if fields.len() != service::POLICY.len() {
                return Err(serde::de::Error::custom("missing recovery policy field"));
            }
            Ok(fields)
        }
    }
    deserializer.deserialize_map(Fields)
}

pub(super) struct Pinned {
    path: PathBuf,
    file: File,
    metadata: Metadata,
}
impl Pinned {
    pub(super) fn open(path: &Path) -> Result<Self> {
        let file = trusted_file(path)?;
        let metadata = file.metadata()?;
        ensure!(
            metadata.is_file()
                && metadata.uid() == 0
                && metadata.mode() & 0o22 == 0
                && metadata.nlink() == 1,
            "recovery artifact must be a protected root-owned regular file"
        );
        Ok(Self {
            path: path.to_owned(),
            file,
            metadata,
        })
    }
    pub(super) fn current(&self) -> Result<()> {
        self.current_with(trusted_file)
    }
    fn current_with(&self, reopen: impl FnOnce(&Path) -> Result<File>) -> Result<()> {
        ensure!(
            metadata_equal(&self.metadata, &self.file.metadata()?)
                && metadata_equal(&self.metadata, &reopen(&self.path)?.metadata()?),
            "recovery artifact changed"
        );
        Ok(())
    }
    pub(super) fn bytes(&mut self, limit: u64, deadline: Instant) -> Result<Vec<u8>> {
        // A verified pin has already hashed this descriptor to EOF. Reading the
        // same immutable artifact must start at its beginning, not that cursor.
        self.file.rewind()?;
        let bytes = bounded_bytes(&mut self.file, limit, deadline)?;
        ensure!(
            bytes.len() as u64 == self.metadata.len(),
            "recovery artifact length changed"
        );
        self.current()?;
        check_deadline(deadline)?;
        Ok(bytes)
    }
    pub(super) fn verified(path: &str, digest: [u8; 32], deadline: Instant) -> Result<Self> {
        ensure!(digest != [0; 32], "missing recovery artifact digest");
        let mut pinned = Self::open(Path::new(path))?;
        ensure!(
            hash_reader(&mut pinned.file, MAX_BYTES, deadline)? == digest,
            "recovery artifact digest mismatch: {path}"
        );
        pinned.current()?;
        Ok(pinned)
    }
}

fn trusted_directory(directory: &File) -> Result<super::Identity> {
    let meta = directory.metadata()?;
    ensure!(
        meta.is_dir() && meta.uid() == 0 && meta.mode() & 0o22 == 0,
        "untrusted recovery artifact parent"
    );
    Ok(super::Identity::of(&meta))
}

// Each live pulse opens its own directory tree. A retained handle alone cannot
// tell us whether the name still denotes that directory after checking a sibling.
#[derive(Default)]
struct PulseParents<'a>(BTreeMap<&'a Path, (File, super::Identity)>);

impl<'a> PulseParents<'a> {
    fn open(pins: &'a [Pinned]) -> Result<Self> {
        let mut paths = BTreeSet::new();
        for pin in pins {
            validate_absolute(&pin.path)?;
            paths.extend(pin.path.ancestors().skip(1));
        }
        let mut parents = Self::default();
        // Path ordering places each prefix before its descendants.
        for path in paths {
            let directory = parents.reopen(path, true)?;
            let identity = trusted_directory(&directory)?;
            parents.0.insert(path, (directory, identity));
        }
        Ok(parents)
    }

    fn reopen(&self, path: &Path, directory: bool) -> Result<File> {
        if path == Path::new("/") && directory {
            return Ok(File::open("/")?);
        }
        let parent = path.parent().context("missing artifact parent")?;
        let (handle, _) = self.0.get(parent).context("unknown artifact parent")?;
        let name = path
            .file_name()
            .and_then(|n| n.to_str())
            .context("invalid artifact name")?;
        Ok(open_at(handle, name, directory, false)?)
    }

    fn confirm(&self) -> Result<()> {
        for (path, (_, original)) in self.0.iter().rev() {
            ensure!(
                trusted_directory(&self.reopen(path, true)?)? == *original,
                "recovery artifact parent changed"
            );
        }
        Ok(())
    }
}

fn live_pins_current(pins: &[Pinned]) -> Result<()> {
    let parents = PulseParents::open(pins)?;
    for pin in pins {
        pin.current_with(|path| parents.reopen(path, false))?;
    }
    parents.confirm()
}

pub(super) fn trusted_file(path: &Path) -> Result<File> {
    validate_absolute(path)?;
    let mut directory = File::open("/")?;
    let components: Vec<_> = path.components().skip(1).collect();
    for (index, component) in components.iter().enumerate() {
        trusted_directory(&directory)?;
        let Component::Normal(name) = component else {
            bail!("invalid artifact path")
        };
        directory = open_at(
            &directory,
            name.to_str().context("non-UTF8 artifact path")?,
            index + 1 != components.len(),
            false,
        )?;
    }
    Ok(directory)
}
fn bounded_bytes(file: &mut impl Read, limit: u64, deadline: Instant) -> Result<Vec<u8>> {
    let mut bytes = Vec::new();
    let mut chunk = [0; 65536];
    loop {
        check_deadline(deadline)?;
        let count = file.read(&mut chunk)?;
        if count == 0 {
            break;
        }
        ensure!(
            bytes.len() as u64 + count as u64 <= limit,
            "recovery input exceeds bound"
        );
        bytes.extend_from_slice(&chunk[..count]);
    }
    check_deadline(deadline)?;
    Ok(bytes)
}
fn sha256(bytes: &[u8]) -> [u8; 32] {
    Sha256::digest(bytes).into()
}
fn hash_reader(file: &mut impl Read, limit: u64, deadline: Instant) -> Result<[u8; 32]> {
    let mut hash = Sha256::new();
    let mut chunk = [0; 65536];
    let mut total = 0u64;
    loop {
        check_deadline(deadline)?;
        let count = file.read(&mut chunk)?;
        if count == 0 {
            break;
        }
        total += count as u64;
        ensure!(total <= limit, "recovery executable exceeds bound");
        hash.update(&chunk[..count]);
    }
    check_deadline(deadline)?;
    Ok(hash.finalize().into())
}
fn check_deadline(deadline: Instant) -> Result<()> {
    crate::workflow::resident_request::before(deadline, "stock recovery deadline expired")
}

struct Installation {
    profile: Profile,
    artifacts: Vec<Pinned>,
    digest: [u8; 32],
}
impl Installation {
    fn load(deadline: Instant) -> Result<Self> {
        let path = profile_path()?.context("installed recovery profile absent")?;
        let (file, profile, digest) = read_profile(path, deadline)?;
        let layout = profile.layout();
        profile.check_platform()?;
        let mut artifacts = vec![file];
        for (path, hash) in [
            (layout.app, profile.app_sha256),
            (layout.buddy_unit, profile.buddy_unit_sha256),
            (layout.helper_unit, profile.helper_unit_sha256),
            (STOCK_EXE, profile.stock_executable_sha256),
            (STOCK_UNIT, profile.stock_unit_sha256),
            (STOCK_DROPIN, profile.stock_dropin_sha256),
        ] {
            artifacts.push(Pinned::verified(path, hash, deadline)?);
        }
        if let Some(plan) = &profile.development_output {
            artifacts.push(Pinned::verified(&plan.path, plan.sha256, deadline)?);
        }
        let installation = Self {
            profile,
            artifacts,
            digest,
        };
        installation.current(deadline)?;
        Ok(installation)
    }
    fn require_selected_profile(&self) -> Result<()> {
        ensure!(
            profile_path()? == Some(self.profile.layout().recovery),
            "Installed recovery profile selection changed"
        );
        Ok(())
    }
    fn current(&self, deadline: Instant) -> Result<()> {
        check_deadline(deadline)?;
        self.require_selected_profile()?;
        for artifact in &self.artifacts {
            artifact.current()?;
        }
        check_deadline(deadline)
    }
}

struct Installed {
    profile: Profile,
    artifacts: Vec<Pinned>,
    helper_group: GroupBaseline,
    helper_invocation: String,
    helper_start: u64,
    vendor: Option<service::vendor::OriginalCompanion>,
}
impl Installed {
    fn load(lease: &Lease, deadline: Instant) -> Result<Self> {
        let record = lease.record();
        let installation = Installation::load(deadline)?;
        let mount = installation.profile.vendor().mount();
        ensure!(
            record.group.unit == BUDDY && record.group.mount_path == mount,
            "lease is not installed Buddy activation"
        );
        ensure!(
            installation.digest == record.recovery_profile_sha256,
            "original recovery profile mismatch"
        );
        installation.profile.validate(record)?;
        let Installation {
            profile, artifacts, ..
        } = installation;
        let before = service::observe(HELPER, deadline)?;
        let helper_group = GroupBaseline::capture(mount, HELPER)
            .context("capture stock recovery helper service group")?;
        let after = service::observe(HELPER, deadline)?;
        ensure!(before == after, "helper changed during admission");
        helper_state(&before, helper_group.parent(), &profile.helper_policy)?;
        let app = profile.layout().app;
        verify_process(
            helper_group.parent(),
            app,
            profile.app_sha256,
            &[app, "--resident-stock-recovery"],
            deadline,
        )?;
        let vendor = record
            .companion
            .as_deref()
            .map(|record| {
                service::vendor::OriginalCompanion::load(profile.vendor(), record, deadline)
            })
            .transpose()?;
        let result = Self {
            profile,
            artifacts,
            helper_group,
            helper_invocation: before.invocation().to_owned(),
            helper_start: before.start_micros(),
            vendor,
        };
        result.current(lease, deadline)?;
        Ok(result)
    }
    fn current(&self, lease: &Lease, deadline: Instant) -> Result<()> {
        check_deadline(deadline)?;
        lease.current()?;
        for file in &self.artifacts {
            file.current()?;
        }
        if let Some(vendor) = &self.vendor {
            vendor.policy(deadline)?;
        }
        let before = service::observe(HELPER, deadline)?;
        helper_state(
            &before,
            self.helper_group.parent(),
            &self.profile.helper_policy,
        )?;
        ensure!(
            before.invocation() == self.helper_invocation
                && before.start_micros() == self.helper_start,
            "helper invocation changed"
        );
        self.helper_group.current_caller()?;
        let after = service::observe(HELPER, deadline)?;
        ensure!(before == after, "helper changed during verification");
        check_deadline(deadline)
    }
    fn admit(&self, lease: &Lease, deadline: Instant) -> Result<()> {
        self.current(lease, deadline)?;
        let observation = service::observe_recovery(lease, deadline)?;
        match_observed_policy(
            &observation.policy,
            &self.profile.buddy_policy,
            observation.watchdog,
        )?;
        check_deadline(deadline)
    }
}

fn hex_digest(text: &str) -> [u8; 32] {
    let mut out = [0; 32];
    for (i, pair) in text.as_bytes().as_chunks::<2>().0.iter().enumerate() {
        let nibble = |b: u8| if b <= b'9' { b - b'0' } else { b - b'a' + 10 };
        out[i] = (nibble(pair[0]) << 4) | nibble(pair[1]);
    }
    out
}
impl Profile {
    fn check_platform(&self) -> Result<()> {
        ensure!(
            resident_platform_current_for(&self.firmware, &self.kernel, 256)?,
            "recovery platform mismatch"
        );
        Ok(())
    }

    fn vendor(&self) -> CompanionIdentity {
        if self.version == 6
            && self.companion.as_deref() == Some(service::vendor::QT_EDITOR_PROFILE_ID)
        {
            CompanionIdentity::QtEditorPreview
        } else {
            CompanionIdentity::Rm2_3_28_0_172
        }
    }

    #[cfg(all(
        feature = "development-resident-bootstrap",
        feature = "development-input-diagnostics"
    ))]
    fn output_policy(&self) -> &'static ApprovedOutput {
        #[cfg(feature = "installed-resident-output")]
        match self.vendor() {
            CompanionIdentity::Rm2_3_28_0_172 => &PACKAGED_OUTPUT,
            CompanionIdentity::QtEditorPreview => &QT_EDITOR_OUTPUT,
        }
        #[cfg(not(feature = "installed-resident-output"))]
        {
            &PACKAGED_OUTPUT
        }
    }

    fn layout(&self) -> &'static Layout {
        if self.vendor() == CompanionIdentity::QtEditorPreview {
            &QT_PACKAGE
        } else if self.version == 6 {
            &PACKAGE
        } else {
            &LEGACY
        }
    }

    fn installed_output_definition(&self) -> bool {
        #[cfg(all(
            feature = "development-resident-bootstrap",
            feature = "development-input-diagnostics"
        ))]
        {
            #[cfg(not(feature = "installed-resident-output"))]
            use crate::workflow::resident_output::development::{
                ADAPTER, PROFILE, REPEAT_ADAPTER, REPEAT_PROFILE,
            };
            let matches_output = |firmware, profile, adapter| {
                self.firmware == firmware
                    && self.native_profile_sha256 == hex_digest(profile)
                    && self.adapter_sha256 == hex_digest(adapter)
            };
            let output = self.output_policy();
            let approved_adapter = matches_output(
                output.firmware,
                output.native_profile_sha256,
                output.adapter_sha256,
            );
            #[cfg(feature = "installed-resident-output")]
            let approved_adapter = approved_adapter
                && (self.vendor() != CompanionIdentity::QtEditorPreview
                    || self.stock_executable_sha256 == hex_digest(QT_EDITOR_EXECUTABLE));
            #[cfg(not(feature = "installed-resident-output"))]
            let approved_adapter = {
                const LEGACY_OUTPUT_FIRMWARE: &str = "3.28.0.172";
                approved_adapter
                    || matches_output(LEGACY_OUTPUT_FIRMWARE, PROFILE, ADAPTER)
                    || matches_output(LEGACY_OUTPUT_FIRMWARE, REPEAT_PROFILE, REPEAT_ADAPTER)
            };
            (self.version == 5
                || (self.version == 6 && cfg!(feature = "installed-resident-output")))
                && self.source_mode.as_deref() == Some("resident-installed-output-v1")
                && self.companion.as_deref() == Some(self.vendor().id())
                && self.development_output.is_none()
                && approved_adapter
        }
        #[cfg(not(all(
            feature = "development-resident-bootstrap",
            feature = "development-input-diagnostics"
        )))]
        false
    }

    fn development_definition(&self) -> bool {
        #[cfg(all(
            feature = "development-resident-bootstrap",
            feature = "development-input-diagnostics",
            not(feature = "installed-resident-output")
        ))]
        if self.version == 4
            && self.source_mode.as_deref() == Some("resident-development-output-v1")
            && self.companion.as_deref() == Some(service::vendor::PROFILE_ID)
        {
            if let Some(plan) = &self.development_output {
                use crate::workflow::resident_output::development::{
                    REPEAT_ADAPTER, REPEAT_PROFILE,
                };
                let repeat = self.native_profile_sha256 == hex_digest(REPEAT_PROFILE)
                    && self.adapter_sha256 == hex_digest(REPEAT_ADAPTER);
                return plan.path==DEVELOPMENT_OUTPUT_PLAN && plan.sha256!=[0;32] && uuid::Uuid::parse_str(&plan.nonce).is_ok_and(|id|!id.is_nil()&&id.to_string()==plan.nonce)
                    && (repeat || (self.native_profile_sha256==hex_digest("91ba3d8c200f8bfa3898ef7410595bf4ddff62f25fba3106c7f4ed442938eb5b")
                    && self.adapter_sha256==hex_digest("fe52512fd08f26bc727357106a7e9e5e0bdacdd0f93c8b3a6ba1e0ee63b843fc")));
            }
        }
        false
    }
    fn runtime_directory(&self) -> Result<PathBuf> {
        if self.version == 4 {
            ensure!(
                self.development_definition(),
                "unsupported development installation"
            );
            let nonce = &self.development_output.as_ref().unwrap().nonce;
            return Ok(PathBuf::from(format!(
                "/run/rb-dev-{}",
                nonce.replace('-', "")
            )));
        }
        Ok(PathBuf::from(LEASE_DIRECTORY))
    }
    fn app_argv(&self) -> Vec<&str> {
        let app = self.layout().app;
        if self.development_definition() {
            vec![
                app,
                "--development-resident-output-plan",
                DEVELOPMENT_OUTPUT_PLAN,
            ]
        } else {
            vec![app]
        }
    }

    fn validate(&self, record: &LeaseRecord) -> Result<()> {
        self.validate_definition()?;
        record.validate()?;
        ensure!(
            self.native_profile_sha256 == record.profile_sha256
                && self.adapter_sha256 == record.adapter_sha256
                && self.stock_executable_sha256 == record.stock.executable_sha256
                && self.stock_unit_sha256 == record.stock.unit_sha256
                && self.stock_dropin_sha256 == record.stock.dropin_sha256
                && self.companion.is_some() == record.companion.is_some(),
            "recovery profile differs from admitted activation"
        );
        Ok(())
    }
    fn validate_definition(&self) -> Result<()> {
        for digest in [
            self.native_profile_sha256,
            self.adapter_sha256,
            self.app_sha256,
            self.buddy_unit_sha256,
            self.helper_unit_sha256,
            self.stock_executable_sha256,
            self.stock_unit_sha256,
            self.stock_dropin_sha256,
        ] {
            ensure!(digest != [0; 32], "missing installed artifact digest");
        }
        ensure!(
            ((self.version == 1 && self.companion.is_none() && self.source_mode.is_none())
                || (self.version == 2
                    && self.source_mode.is_none()
                    && self.companion.as_deref() == Some(service::vendor::PROFILE_ID))
                || (self.version == 3
                    && self.source_mode.as_deref() == Some("resident-source-v1")
                    && self.companion.as_deref() == Some(service::vendor::PROFILE_ID))
                || self.development_definition()
                || self.installed_output_definition())
                && (self.version == 4 || self.development_output.is_none())
                && (self.firmware.as_str(), self.kernel.as_str()) == self.vendor().platform(),
            "unsupported recovery profile"
        );
        let layout = self.layout();
        for (policy, fragment, dropins) in [
            (&self.buddy_policy, layout.buddy_unit, ""),
            (&self.helper_policy, layout.helper_unit, ""),
            (&self.stock_policy, STOCK_UNIT, STOCK_DROPIN),
        ] {
            ensure!(
                policy.len() == service::POLICY.len()
                    && service::POLICY.iter().all(|key| policy.contains_key(*key)),
                "incomplete recovery policy"
            );
            require(policy, "FragmentPath", fragment)?;
            require(policy, "DropInPaths", dropins)?;
            require(policy, "NeedDaemonReload", "no")?;
            require(policy, "KillMode", "control-group")?;
            require(policy, "Delegate", "no")?;
            require(policy, "SendSIGKILL", "yes")?;
            require(policy, "RestartForceExitStatus", "")?;
        }
        for policy in [&self.buddy_policy, &self.helper_policy] {
            require(policy, "Restart", "no")?;
            require(policy, "DefaultDependencies", "yes")?;
            ensure!(
                tokens(&policy["Conflicts"])?.contains(&"shutdown.target"),
                "missing shutdown conflict"
            );
        }
        require(&self.buddy_policy, "Type", "notify")?;
        require(&self.buddy_policy, "OnSuccess", HELPER)?;
        require(&self.buddy_policy, "OnFailure", HELPER)?;
        require(&self.buddy_policy, "OnSuccessJobMode", "fail")?;
        require(&self.buddy_policy, "OnFailureJobMode", "fail")?;
        require(&self.buddy_policy, "WatchdogUSec", "2min")?;
        require(&self.helper_policy, "WatchdogUSec", "0")?;
        require(&self.helper_policy, "TimeoutStartUSec", "2min 10s")?;
        require(&self.stock_policy, "TimeoutStopUSec", "1min 30s")?;
        require(&self.helper_policy, "Type", "oneshot")?;
        require(&self.helper_policy, "OnSuccess", "")?;
        require(&self.helper_policy, "OnFailure", "")?;
        for key in ["Conflicts", "After"] {
            ensure!(
                tokens(&self.helper_policy[key])?.contains(&BUDDY),
                "helper ordering absent"
            );
        }
        Ok(())
    }
}
fn require(policy: &BTreeMap<String, String>, key: &str, value: &str) -> Result<()> {
    ensure!(
        policy.get(key).map(String::as_str) == Some(value),
        "recovery policy mismatch: {key}"
    );
    Ok(())
}
pub(super) fn resident_platform_current_for(
    firmware: &str,
    kernel: &str,
    kernel_bound: u64,
) -> Result<bool> {
    Ok(
        firmware_version(&text(Path::new("/etc/os-release"), 16 * 1024)?)? == firmware
            && text(Path::new("/proc/sys/kernel/osrelease"), kernel_bound)?.trim() == kernel,
    )
}

fn firmware_version(input: &str) -> Result<&str> {
    let mut values = input
        .lines()
        .filter_map(|line| line.strip_prefix("IMG_VERSION="));
    let raw = values.next().context("missing firmware image version")?;
    ensure!(values.next().is_none(), "duplicate firmware image version");
    let value = raw
        .strip_prefix('"')
        .and_then(|v| v.strip_suffix('"'))
        .unwrap_or(raw);
    ensure!(
        !value.is_empty() && value.bytes().all(|b| b.is_ascii_digit() || b == b'.'),
        "invalid firmware image version"
    );
    Ok(value)
}
fn tokens(value: &str) -> Result<Vec<&str>> {
    service::policy_unit_tokens(value)
}
fn match_policy(
    actual: &service::PolicySnapshot,
    expected: &BTreeMap<String, String>,
) -> Result<()> {
    match_observed_policy(actual, expected, service::WatchdogObservation::Runtime)
}
fn match_observed_policy(
    actual: &service::PolicySnapshot,
    expected: &BTreeMap<String, String>,
    watchdog: service::WatchdogObservation,
) -> Result<()> {
    for key in service::POLICY {
        let wanted = expected.get(*key).context("missing expected policy")?;
        let got = actual.property(key).context("missing actual policy")?;
        let same = if matches!(*key, "Conflicts" | "After" | "OnSuccess" | "OnFailure") {
            tokens(got)? == tokens(wanted)?
        } else if *key == "WatchdogUSec" {
            watchdog.matches(got, wanted)
        } else {
            got == wanted
        };
        ensure!(same, "loaded recovery policy mismatch: {key}");
    }
    Ok(())
}
fn helper_state(
    s: &service::Snapshot,
    process: &ProcessIdentity,
    policy: &BTreeMap<String, String>,
) -> Result<()> {
    match_policy(&s.policy(), policy)?;
    for (key, value) in [
        ("Id", HELPER),
        ("LoadState", "loaded"),
        ("ActiveState", "activating"),
        ("SubState", "start"),
        ("ControlPID", "0"),
    ] {
        ensure!(
            s.property(key) == Some(value),
            "unexpected recovery helper state: {key}"
        );
    }
    ensure!(
        s.main_pid() == process.pid
            && s.property("ExecMainPID") == Some(process.pid.to_string().as_str())
            && s.start_micros() != 0
            && s.control_group() == format!("/system.slice/{HELPER}"),
        "helper process mismatch"
    );
    validate_invocation(s.invocation())?;
    Ok(())
}

pub(super) fn verify_process(
    process: &ProcessIdentity,
    executable: &str,
    digest: [u8; 32],
    argv: &[&str],
    deadline: Instant,
) -> Result<()> {
    ensure!(
        ProcessIdentity::read(process.pid)? == *process,
        "process incarnation changed"
    );
    let base = PathBuf::from(format!("/proc/{}", process.pid));
    ensure!(
        fs::read_link(base.join("exe"))? == Path::new(executable),
        "running executable path mismatch"
    );
    // This one intentional kernel magic-link open hashes the actual running
    // executable. Ordinary installation paths always use no-follow traversal.
    let mut file = File::open(base.join("exe"))?;
    let metadata = file.metadata()?;
    ensure!(
        metadata.is_file() && metadata.uid() == 0 && metadata.mode() & 0o22 == 0,
        "untrusted running executable"
    );
    ensure!(
        hash_reader(&mut file, MAX_BYTES, deadline)? == digest
            && metadata_equal(&metadata, &file.metadata()?),
        "running executable bytes mismatch"
    );
    let mut cmdline = File::open(base.join("cmdline"))?;
    let bytes = bounded_bytes(&mut cmdline, 16 * 1024, deadline)?;
    let expected: Vec<_> = argv
        .iter()
        .flat_map(|arg| arg.as_bytes().iter().copied().chain([0]))
        .collect();
    ensure!(bytes == expected, "running process argv mismatch");
    let env = bounded_bytes(&mut File::open(base.join("environ"))?, 64 * 1024, deadline)?;
    ensure!(
        !env.split(|b| *b == 0)
            .any(|entry| entry.starts_with(b"LD_") || entry.starts_with(b"DYLD_")),
        "loader override in running process"
    );
    ensure!(
        fs::read_link(base.join("exe"))? == Path::new(executable)
            && metadata_equal(&metadata, &File::open(base.join("exe"))?.metadata()?)
            && ProcessIdentity::read(process.pid)? == *process,
        "running process changed during verification"
    );
    check_deadline(deadline)
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum StockState {
    Ready,
    Startable,
    Pending,
    Stopping,
}
fn stock_state(s: &service::Snapshot) -> Result<StockState> {
    ensure!(
        s.property("Id") == Some(STOCK) && s.property("LoadState") == Some("loaded"),
        "stock unit not loaded"
    );
    let active = s.property("ActiveState").context("missing stock state")?;
    let sub = s.property("SubState").context("missing stock substate")?;
    let job = s.property("Job").context("missing stock job")?;
    // systemd 255.21's service state table. This permits waiting only: the
    // backend must bind it to the original stock before it can lead to a start.
    if active == "deactivating" {
        ensure!(
            matches!(
                sub,
                "stop"
                    | "stop-watchdog"
                    | "stop-sigterm"
                    | "stop-sigkill"
                    | "stop-post"
                    | "final-watchdog"
                    | "final-sigterm"
                    | "final-sigkill"
            ),
            "unknown stock shutdown substate"
        );
        ensure!(
            s.property("ControlPID") != Some("1"),
            "invalid stock control PID"
        );
        return Ok(StockState::Stopping);
    }
    ensure!(
        s.property("ControlPID") == Some("0"),
        "stock control process active"
    );
    if active == "active" && sub == "running" && job.is_empty() && s.main_pid() > 1 {
        ensure!(
            s.property("ExecMainPID") == Some(s.main_pid().to_string().as_str())
                && s.start_micros() != 0,
            "stock main-process evidence incomplete"
        );
        validate_invocation(s.invocation())?;
        ensure!(
            s.control_group() == format!("/system.slice/{STOCK}"),
            "stock service group mismatch"
        );
        return Ok(StockState::Ready);
    }
    if ((active == "inactive" && sub == "dead") || (active == "failed" && sub == "failed"))
        && job.is_empty()
        && s.main_pid() == 0
    {
        return Ok(StockState::Startable);
    }
    // Do not guess the kind of an existing PID1 job or replace it with a start.
    // Waiting is bounded; only the final independently verified state can succeed.
    if active == "activating" || !job.is_empty() {
        return Ok(StockState::Pending);
    }
    bail!("stock state does not permit restoration")
}

/// A verified original shutdown may settle before this helper's FIRST start.
/// The systemd timestamp is sampled here, never converted from proc start ticks.
#[derive(Debug, Eq, PartialEq)]
struct StoppingIdentity {
    invocation: String,
    pid: u32,
    start_micros: u64,
}
impl StoppingIdentity {
    fn capture(s: &service::Snapshot, original: &super::StockBaseline) -> Result<Self> {
        ensure!(
            stock_state(s)? == StockState::Stopping,
            "stock is not stopping"
        );
        ensure!(
            s.invocation() == original.invocation
                && s.property("ExecMainPID") == Some(original.process.pid.to_string().as_str())
                && (s.main_pid() == 0 || s.main_pid() == original.process.pid)
                && s.start_micros() != 0
                && s.control_group() == format!("/system.slice/{STOCK}"),
            "shutdown is not the original stock incarnation"
        );
        Ok(Self {
            invocation: s.invocation().to_owned(),
            pid: original.process.pid,
            start_micros: s.start_micros(),
        })
    }
    fn terminal(&self, s: &service::Snapshot) -> Result<()> {
        ensure!(
            stock_state(s)? == StockState::Startable,
            "stock shutdown is not terminal"
        );
        let retained = s.invocation() == self.invocation
            && s.property("ExecMainPID") == Some(self.pid.to_string().as_str())
            && s.start_micros() == self.start_micros;
        let cleared = s.invocation().is_empty()
            && s.property("ExecMainPID") == Some("0")
            && s.start_micros() == 0
            && s.property("ActiveState") == Some("inactive")
            && s.property("SubState") == Some("dead");
        ensure!(
            retained || cleared,
            "stock identity changed or partially cleared after shutdown"
        );
        Ok(())
    }
}

/// Service-level result only, never UI readiness or document-persistence proof.
#[derive(Debug)]
pub struct RestoredStock {
    pub process: ProcessIdentity,
    pub invocation: String,
    pub start_requested: bool,
    pub companion: Option<RestoredCompanion>,
}

/// Observed original vendor service, separate from reader/UI readiness.
#[derive(Debug)]
pub struct RestoredCompanion {
    pub process: ProcessIdentity,
    pub invocation: String,
}

#[derive(Debug)]
pub enum RecoveryOutcome {
    /// A no-op observation, not proof of stock readiness or past nonactivation.
    NoRecordedActivation,
    Restored(RestoredStock),
}

fn reclaim_recovered_copies(
    lease: &Lease,
    vendor: CompanionIdentity,
    deadline: Instant,
) -> Result<()> {
    let leaf = format!("session-{}", lease.record().activation());
    let directory = match open_at(&lease.directory, &leaf, true, false) {
        Ok(directory) => directory,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(error.into()),
    };
    let metadata = directory.metadata()?;
    ensure!(
        metadata.uid() == 0 && metadata.mode() & 0o7777 == 0o700,
        "untrusted recovered session directory"
    );
    let qt_editor = vendor == CompanionIdentity::QtEditorPreview;
    for (name, digest, nested) in [
        ("reader", lease.record().stock.executable_sha256, false),
        (
            if qt_editor {
                "libbuddyeditor.so"
            } else {
                "adapter.so"
            },
            lease.record().adapter_sha256,
            qt_editor,
        ),
    ] {
        let plugins;
        let parent = if nested {
            plugins = match open_at(&directory, "generic", true, false) {
                Ok(dir) => dir,
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
                Err(error) => return Err(error.into()),
            };
            let info = plugins.metadata()?;
            ensure!(
                info.uid() == 0 && info.mode() & 0o7777 == 0o700,
                "untrusted recovered plugin directory"
            );
            &plugins
        } else {
            &directory
        };
        let mut file = match open_at(parent, name, false, false) {
            Ok(file) => file,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
            Err(error) => return Err(error.into()),
        };
        let before = file.metadata()?;
        ensure!(
            before.is_file()
                && before.uid() == 0
                && before.mode() & 0o22 == 0
                && before.nlink() == 1,
            "untrusted recovered session copy"
        );
        ensure!(
            hash_reader(&mut file, MAX_BYTES, deadline)? == digest
                && metadata_equal(&before, &open_at(parent, name, false, false)?.metadata()?)
                && (!nested
                    || super::Identity::of(&parent.metadata()?)
                        == super::Identity::of(
                            &open_at(&directory, "generic", true, false)?.metadata()?
                        ))
                && super::Identity::of(&metadata)
                    == super::Identity::of(
                        &open_at(&lease.directory, &leaf, true, false)?.metadata()?
                    ),
            "recovered session copy changed"
        );
        let name = CString::new(name)?;
        if unsafe { libc::unlinkat(parent.as_raw_fd(), name.as_ptr(), 0) } != 0 {
            return Err(std::io::Error::last_os_error()).context("reclaim recovered session copy");
        }
    }
    Ok(())
}

/// Fixed installed operation. No provider/config/Store startup and no arbitrary
/// unit/path overrides. Errors retain the activation record and any queued job.
pub fn run_installed() -> Result<RecoveryOutcome> {
    ensure!(
        unsafe { libc::geteuid() } == 0,
        "stock recovery requires root"
    );
    let deadline = Instant::now() + Duration::from_secs(RECOVERY_SECONDS);
    let directory = PathBuf::from(LEASE_DIRECTORY);
    #[cfg(all(
        feature = "development-resident-bootstrap",
        feature = "development-input-diagnostics"
    ))]
    let directory = match profile_path()? {
        Some(path) => read_profile(path, deadline)?.1.runtime_directory()?,
        None => directory,
    };
    let identity =
        installed_directory_identity_at(&directory)?.context("installed lease directory absent")?;
    let lease = Lease::reopen_if_present(&directory)?;
    ensure!(
        installed_directory_identity_at(&directory)? == Some(identity),
        "installed lease directory changed"
    );
    let Some(lease) = lease else {
        check_deadline(deadline)?;
        return Ok(RecoveryOutcome::NoRecordedActivation);
    };
    let installed = Installed::load(&lease, deadline)?;
    let mut backend = Native {
        installed,
        lease,
        restored_companion: None,
    };
    let restored = restore(&mut backend, deadline)?;
    if backend.installed.profile.installed_output_definition() {
        backend.admit(deadline)?;
        let stock = backend.stock(deadline)?;
        ensure!(
            stock_state(&stock)? == StockState::Ready
                && stock.invocation() == restored.invocation
                && ProcessIdentity::read(stock.main_pid())? == restored.process,
            "stock changed before activation retirement"
        );
        backend.companion_current(deadline)?;
        check_deadline(deadline)?;
        #[cfg(all(
            feature = "development-resident-bootstrap",
            feature = "development-input-diagnostics"
        ))]
        super::writer_request::discard(&backend.lease)?;
        backend.lease.archive_recovered()?;
        log::info!(
            "Archived recovered activation {}",
            backend.lease.record().activation()
        );
        if let Err(error) =
            reclaim_recovered_copies(&backend.lease, backend.installed.profile.vendor(), deadline)
        {
            log::warn!("Could not reclaim recovered session copies: {error:#}");
        }
    }
    Ok(RecoveryOutcome::Restored(restored))
}

// Private test seam runs the same sequencing; callers cannot inject a command,
// substitute a filesystem or manufacture an admitted installed profile.
trait Backend {
    fn original_stock(&self) -> &super::StockBaseline;
    fn admit(&mut self, deadline: Instant) -> Result<()>;
    fn stock(&mut self, deadline: Instant) -> Result<service::Snapshot>;
    fn start(&mut self, deadline: Instant) -> Result<()>;
    fn empty_stock_group(&mut self, deadline: Instant) -> Result<()>;
    fn companion_stopped(&mut self, deadline: Instant) -> Result<bool>;
    fn companion_current(&mut self, deadline: Instant) -> Result<Option<RestoredCompanion>>;
    fn verify(
        &mut self,
        snapshot: &service::Snapshot,
        deadline: Instant,
    ) -> Result<ProcessIdentity>;
    fn pace(&mut self, deadline: Instant) {
        thread::sleep(
            Duration::from_millis(100).min(deadline.saturating_duration_since(Instant::now())),
        );
    }
}
struct Native {
    installed: Installed,
    lease: Lease,
    restored_companion: Option<service::baseline::ServiceBaseline>,
}
impl Native {
    fn stock_group(&self, deadline: Instant) -> Result<Option<super::Identity>> {
        let original = &self.lease.record().group.context;
        let mount = self.installed.profile.vendor().mount();
        let before = super::GroupContext::read(mount)?;
        ensure!(&before.identity == original, "stock group context changed");
        let identity = empty_group(&before.slice)?;
        let after = super::GroupContext::read(mount)?;
        ensure!(
            &after.identity == original && empty_group(&after.slice)? == identity,
            "stock group changed during emptiness check"
        );
        check_deadline(deadline)?;
        Ok(identity)
    }
}
impl Backend for Native {
    fn original_stock(&self) -> &super::StockBaseline {
        &self.lease.record().stock
    }
    fn admit(&mut self, deadline: Instant) -> Result<()> {
        self.installed.admit(&self.lease, deadline)
    }
    fn stock(&mut self, deadline: Instant) -> Result<service::Snapshot> {
        let snapshot = service::observe(STOCK, deadline)?;
        // Only a completely cleared runtime can need this extra observation.
        // Derive the typed observation only after actual group absence and an
        // unchanged service bracket have both been established.
        let watchdog = if snapshot.uninitialized_watchdog() {
            ensure!(
                self.stock_group(deadline)?.is_none(),
                "cleared stock group still exists"
            );
            ensure!(
                service::observe(STOCK, deadline)?.same_observation(&snapshot),
                "stock changed across group check"
            );
            snapshot.watchdog_observation(super::GroupObservation::OriginalAbsent)
        } else {
            service::WatchdogObservation::Runtime
        };
        match_observed_policy(
            &snapshot.policy(),
            &self.installed.profile.stock_policy,
            watchdog,
        )?;
        Ok(snapshot)
    }
    fn start(&mut self, deadline: Instant) -> Result<()> {
        service::start_stock(deadline)
    }
    fn empty_stock_group(&mut self, deadline: Instant) -> Result<()> {
        self.stock_group(deadline).map(|_| ())
    }
    fn companion_stopped(&mut self, deadline: Instant) -> Result<bool> {
        self.installed
            .vendor
            .as_ref()
            .map_or(Ok(true), |vendor| vendor.stopped(deadline))
    }
    fn companion_current(&mut self, deadline: Instant) -> Result<Option<RestoredCompanion>> {
        match (&self.installed.vendor, &self.restored_companion) {
            (None, None) => Ok(None),
            (Some(vendor), Some(running)) => {
                vendor.verify_running(running, deadline)?;
                Ok(Some(RestoredCompanion {
                    process: running.group().parent().clone(),
                    invocation: running.original().invocation().into(),
                }))
            }
            _ => bail!("missing restored companion evidence"),
        }
    }
    fn verify(
        &mut self,
        snapshot: &service::Snapshot,
        deadline: Instant,
    ) -> Result<ProcessIdentity> {
        let group = GroupBaseline::capture_process(
            self.installed.profile.vendor().mount(),
            STOCK,
            snapshot.main_pid(),
        )?;
        verify_process(
            group.parent(),
            STOCK_EXE,
            self.installed.profile.stock_executable_sha256,
            &[STOCK_EXE, "--system"],
            deadline,
        )?;
        group.current_process()?;
        ensure!(
            ProcessIdentity::read(group.parent.pid)? == group.parent,
            "restored stock process changed"
        );
        let after = self.stock(deadline)?;
        ensure!(
            snapshot == &after && stock_state(&after)? == StockState::Ready,
            "stock changed during verification"
        );
        if let Some(vendor) = &self.installed.vendor {
            let running = vendor.restored(deadline, &mut || {
                self.installed.admit(&self.lease, deadline)?;
                group.current_process()?;
                ensure!(
                    service::observe(STOCK, deadline)? == *snapshot,
                    "stock changed while restoring sync"
                );
                check_deadline(deadline)
            })?;
            self.restored_companion = Some(running);
        }
        Ok(group.parent)
    }
}
fn restore(backend: &mut impl Backend, deadline: Instant) -> Result<RestoredStock> {
    let mut requested = false;
    let mut observed_pending = false;
    let mut stopping: Option<StoppingIdentity> = None;
    loop {
        check_deadline(deadline)?;
        backend.admit(deadline)?;
        let snapshot = backend.stock(deadline)?;
        match stock_state(&snapshot)? {
            StockState::Ready => {
                let process = backend.verify(&snapshot, deadline)?;
                backend.admit(deadline)?;
                let companion = backend.companion_current(deadline)?;
                // Admission can take time; do not report a now-replaced stock.
                ensure!(
                    backend.stock(deadline)? == snapshot,
                    "stock changed at recovery completion"
                );
                check_deadline(deadline)?;
                return Ok(RestoredStock {
                    process,
                    invocation: snapshot.invocation().to_owned(),
                    start_requested: requested,
                    companion,
                });
            }
            StockState::Startable => {
                ensure!(
                    !requested && !observed_pending,
                    "stock start did not reach running; no retry"
                );
                if let Some(identity) = &stopping {
                    identity.terminal(&snapshot)?;
                }
                backend.admit(deadline)?;
                if !backend.companion_stopped(deadline)? {
                    backend.pace(deadline);
                    continue;
                }
                backend.empty_stock_group(deadline)?;
                ensure!(
                    backend.stock(deadline)?.same_observation(&snapshot),
                    "stock changed before start request"
                );
                ensure!(
                    backend.companion_stopped(deadline)?,
                    "original companion changed before stock start"
                );
                check_deadline(deadline)?;
                requested = true;
                backend.start(deadline)?;
            }
            StockState::Pending => {
                observed_pending = true;
            }
            StockState::Stopping => {
                let identity = StoppingIdentity::capture(&snapshot, backend.original_stock())?;
                if let Some(original) = &stopping {
                    ensure!(original == &identity, "stock shutdown identity changed");
                } else {
                    stopping = Some(identity);
                }
                // Neither requested nor observed_pending is ever reset here.
            }
        }
        backend.pace(deadline);
    }
}

fn empty_group(slice: &File) -> Result<Option<super::Identity>> {
    match open_at(slice, STOCK, true, false) {
        Ok(group) => {
            ensure!(!super::populated(&group)?, "stock group still populated");
            Ok(Some(super::Identity::of(&group.metadata()?)))
        }
        Err(error) if error.raw_os_error() == Some(libc::ENOENT) => Ok(None),
        Err(error) => Err(error.into()),
    }
}

#[cfg(test)]
mod tests;
