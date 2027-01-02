use anyhow::{Context, Result};
use image::GrayImage;
use log::{debug, info};
use std::fs::File;
use std::io::Write;
use std::io::{Read, Seek};
use std::process;

#[derive(Debug)]
pub(super) struct CaptureMappingsChanged;

impl std::fmt::Display for CaptureMappingsChanged {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Capture mappings changed")
    }
}

impl std::error::Error for CaptureMappingsChanged {}

#[cfg(feature = "development-resident-bootstrap")]
mod resident;
mod rm1;

use base64::{engine::general_purpose, Engine as _};
use image::ImageEncoder;

/// A capture binding, never a request to rediscover a process by name.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CaptureIdentity {
    pid: u32,
    start_ticks: u64,
    boot_id: String,
    #[cfg(feature = "development-resident-bootstrap")]
    resident: Option<resident::Binding>,
}

impl CaptureIdentity {
    pub fn new(pid: u32, start_ticks: u64, boot_id: String) -> Result<Self> {
        anyhow::ensure!(
            pid > 0 && start_ticks > 0,
            "Invalid capture process identity"
        );
        anyhow::ensure!(
            boot_id.len() == 36
                && boot_id.bytes().enumerate().all(|(i, b)| {
                    if [8, 13, 18, 23].contains(&i) {
                        b == b'-'
                    } else {
                        b.is_ascii_hexdigit()
                    }
                }),
            "Invalid capture boot ID"
        );
        Ok(Self {
            pid,
            start_ticks,
            boot_id,
            #[cfg(feature = "development-resident-bootstrap")]
            resident: None,
        })
    }

    /// Explicit developer-only copied-reader binding; never process discovery.
    #[cfg(feature = "development-resident-bootstrap")]
    pub fn new_for_resident(
        pid: u32,
        start_ticks: u64,
        boot_id: String,
        candidate_nonce: &str,
        executable_sha256: &str,
    ) -> Result<Self> {
        let mut identity = Self::new(pid, start_ticks, boot_id)?;
        identity.resident = Some(resident::Binding::new(candidate_nonce, executable_sha256)?);
        Ok(identity)
    }

    fn is_resident(&self) -> bool {
        #[cfg(feature = "development-resident-bootstrap")]
        {
            self.resident.is_some()
        }
        #[cfg(not(feature = "development-resident-bootstrap"))]
        {
            false
        }
    }

    fn check(&self) -> Result<()> {
        let boot = bounded_text("/proc/sys/kernel/random/boot_id", 128)?;
        let stat = bounded_text(&format!("/proc/{}/stat", self.pid), 8192)?;
        self.check_sample(boot.trim(), &stat)?;
        #[cfg(feature = "development-resident-bootstrap")]
        if let Some(binding) = &self.resident {
            binding.check_path(self.pid)?;
        }
        Ok(())
    }

    fn check_sample(&self, boot: &str, stat: &str) -> Result<()> {
        let (pid, start, state) = process_stat_for(stat, self.is_resident())?;
        anyhow::ensure!(
            boot == self.boot_id && pid == self.pid && start == self.start_ticks,
            "Capture process identity changed; expected {self:?}"
        );
        anyhow::ensure!(!matches!(state, "Z" | "X" | "x"), "Capture process is dead");
        Ok(())
    }
}

fn process_stat(stat: &str) -> Result<(u32, u64, &str)> {
    process_stat_for(stat, false)
}

fn process_stat_for(stat: &str, copied_reader: bool) -> Result<(u32, u64, &str)> {
    let (prefix, suffix) = stat.rsplit_once(')').context("Malformed process stat")?;
    let (pid, comm) = prefix
        .split_once('(')
        .context("Malformed process stat name")?;
    anyhow::ensure!(
        comm == "xochitl" || (copied_reader && comm == "reader"),
        "Bound capture process name is not admitted"
    );
    let fields: Vec<_> = suffix.split_whitespace().collect();
    anyhow::ensure!(
        fields.len() >= 20 && fields[0].len() == 1,
        "Short process stat"
    );
    anyhow::ensure!("RSDZTWtXxKPI".contains(fields[0]), "Invalid process state");
    Ok((pid.trim().parse()?, fields[19].parse()?, fields[0]))
}

fn bounded_text(path: &str, limit: usize) -> Result<String> {
    let mut bytes = Vec::new();
    File::open(path)?
        .take(limit as u64 + 1)
        .read_to_end(&mut bytes)?;
    anyhow::ensure!(
        bytes.len() <= limit,
        "Capture evidence cap exceeded: {path}"
    );
    Ok(String::from_utf8(bytes)?)
}

const MAPS_CAP: usize = 256 * 1024;
const SCAN_CAP: usize = 65_536;
const MATCH_CAP: usize = 16;

#[derive(Clone, Debug)]
struct AllocationMatch {
    address: u64,
    header: [u8; 8],
    vma: String,
}

// Retained in the error chain, including matches preceding a failed scan.
#[derive(Debug)]
struct DiscoveryEvidence {
    maps: String,
    scanned: usize,
    matches: Vec<AllocationMatch>,
    failure: String,
}

impl std::fmt::Display for DiscoveryEvidence {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "RM2 discovery evidence failure={} scanned={} matches={:?} maps={:?}",
            self.failure, self.scanned, self.matches, self.maps
        )
    }
}
impl std::error::Error for DiscoveryEvidence {}

use super::DeviceModel;

/// Virtual screen width - all screenshots are normalized to this size
pub const SCREENSHOT_VIRTUAL_WIDTH: u32 = 768;
/// Virtual screen height - all screenshots are normalized to this size  
pub const SCREENSHOT_VIRTUAL_HEIGHT: u32 = 1024;

const RM2_RGB32_BYTES: usize = 1404 * 1872 * 4;
/// Fixed experimental envelope size; no variable native layout is admitted.
pub const OWNED_RM2_FRAME_BYTES: usize = RM2_RGB32_BYTES + 316;

/// Both views encode the same validated, owned plane. This is not native proof.
pub struct OwnedRm2Pngs {
    pub native: Vec<u8>,
    pub overview: Vec<u8>,
}

fn owned_rgb32_plane<'a>(
    envelope: &'a [u8],
    expected_nonce: &str,
    expected: &CaptureIdentity,
) -> Result<&'a [u8]> {
    anyhow::ensure!(
        expected_nonce.len() == 32
            && expected_nonce
                .bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b)),
        "Invalid selected frame nonce"
    );
    anyhow::ensure!(
        envelope.len() == OWNED_RM2_FRAME_BYTES,
        "Incomplete or extra owned frame bytes"
    );
    anyhow::ensure!(
        &envelope[..8] == b"RMBRAW01" && &envelope[envelope.len() - 8..] == b"RMBEND01",
        "Invalid owned frame framing"
    );
    anyhow::ensure!(
        &envelope[8..40] == expected_nonce.as_bytes()
            && &envelope[40..76] == expected.boot_id.as_bytes()
            && u64::from_le_bytes(envelope[76..84].try_into()?) == u64::from(expected.pid)
            && u64::from_le_bytes(envelope[84..92].try_into()?) == expected.start_ticks,
        "Owned frame identity mismatch"
    );
    let layout: Vec<u32> = envelope[92..116]
        .as_chunks::<4>()
        .0
        .iter()
        .map(|word| u32::from_le_bytes(*word))
        .collect();
    anyhow::ensure!(
        layout == [1404, 1872, 32, 5616, 4, RM2_RGB32_BYTES as u32],
        "Unsupported owned RGB32 frame layout"
    );
    // Deliberately opaque: native ABI and address authority stay with the
    // separately qualified producer. Equality is closure evidence, not ownership.
    anyhow::ensure!(
        envelope[116..204] == envelope[204..292],
        "Native frame tuples changed"
    );
    anyhow::ensure!(
        envelope[292..300] == envelope[300..308],
        "Native allocation headers changed"
    );
    Ok(&envelope[308..envelope.len() - 8])
}

/// Only attached to a discovery-header EIO whose candidate is absent from a
/// fresh maps sample. It does not identify that candidate as the framebuffer.
#[derive(Debug)]
pub(crate) struct VanishedDiscoveryCandidate;

impl std::fmt::Display for VanishedDiscoveryCandidate {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("RM2 discovery candidate vanished during header read")
    }
}

fn discovery_error(error: std::io::Error, address: u64, maps: Option<&str>) -> anyhow::Error {
    let absent = maps.is_some_and(|maps| {
        !maps.lines().any(|line| {
            let Some((start, end)) = line
                .split_whitespace()
                .next()
                .and_then(|s| s.split_once('-'))
            else {
                return true;
            };
            match (u64::from_str_radix(start, 16), u64::from_str_radix(end, 16)) {
                (Ok(start), Ok(end)) if start < end => start <= address && address < end,
                _ => true, // A malformed sample cannot qualify recovery.
            }
        }) && !maps.trim().is_empty()
    });
    let qualifies = error.raw_os_error() == Some(5) && absent;
    let error = anyhow::Error::from(error);
    if qualifies {
        error.context(VanishedDiscoveryCandidate)
    } else {
        error
    }
}

pub struct Screenshot {
    data: Vec<u8>,
    native_data: Vec<u8>,
    device_model: DeviceModel,
    rm2_bgra: bool,
    identity: Option<CaptureIdentity>,
}

#[cfg(all(test, target_os = "linux", feature = "installed-resident-output"))]
thread_local! {
    static READER_IMAGE_DERIVATIONS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

impl Screenshot {
    #[cfg(all(test, target_os = "linux", feature = "installed-resident-output"))]
    pub(crate) fn reader_image_derivations() -> usize {
        READER_IMAGE_DERIVATIONS.get()
    }

    /// Pure conversion only. The parent must first preserve producer exit zero
    /// and the complete frame hash, and enforce its nonce/deadline/native gates.
    /// No process lookup, device detection, native pointer parsing or memory read.
    pub fn encode_owned_rm2_rgb32(
        envelope: &[u8],
        expected_nonce: &str,
        expected: &CaptureIdentity,
    ) -> Result<OwnedRm2Pngs> {
        let raw = owned_rgb32_plane(envelope, expected_nonce, expected)?;
        let _timing = crate::measurement::Span::new("capture.owned_conversion");
        let native = Self::rm2_bgra_native_image(raw)?;
        let native_png = Self::serialize(&native, "capture.native_png")?;
        let overview = Self::normalize_timed(&native)?;
        let overview_png = Self::serialize(&overview, "capture.overview_png")?;
        Ok(OwnedRm2Pngs {
            native: native_png,
            overview: overview_png,
        })
    }

    pub fn new() -> Result<Screenshot> {
        let device_model = DeviceModel::detect();
        info!("Screen detected device: {}", device_model.name());
        let rm2_bgra = match device_model {
            DeviceModel::Remarkable1 => {
                crate::device::require_rm1_profile()?;
                false
            }
            DeviceModel::Remarkable2 => {
                Self::rm2_uses_bgra(&std::fs::read_to_string("/etc/os-release")?)?
            }
            DeviceModel::RemarkablePaperPro => false,
            DeviceModel::Unknown => anyhow::bail!("Unsupported screenshot device"),
        };
        Ok(Screenshot {
            data: vec![],
            native_data: vec![],
            device_model,
            rm2_bgra,
            identity: None,
        })
    }

    pub fn new_for_process(identity: CaptureIdentity) -> Result<Self> {
        let mut capture = Self::new()?;
        anyhow::ensure!(
            capture.device_model == DeviceModel::Remarkable2 && capture.rm2_bgra,
            "Explicit capture identity requires RM2 BGRA layout"
        );
        identity.check()?;
        capture.identity = Some(identity);
        Ok(capture)
    }

    // Firmware layout change documented by awwaiid/ghostwriter commit dd48e60.
    fn rm2_uses_bgra(os_release: &str) -> Result<bool> {
        let version = os_release
            .lines()
            .find_map(|line| line.strip_prefix("IMG_VERSION="))
            .ok_or_else(|| {
                anyhow::anyhow!("Missing IMG_VERSION; cannot select RM2 framebuffer layout")
            })?;
        let mut parts = version.trim().trim_matches('"').split('.');
        let major: u32 = parts.next().unwrap_or("").parse()?;
        let minor: u32 = parts.next().unwrap_or("").parse()?;
        Ok((major, minor) >= (3, 24))
    }

    fn screen_width(&self) -> u32 {
        match self.device_model {
            DeviceModel::Remarkable1 => rm1::WIDTH,
            DeviceModel::Remarkable2 => 1872,
            DeviceModel::RemarkablePaperPro => 1632,
            DeviceModel::Unknown => 0,
        }
    }

    fn screen_height(&self) -> u32 {
        match self.device_model {
            DeviceModel::Remarkable1 => rm1::HEIGHT,
            DeviceModel::Remarkable2 => 1404,
            DeviceModel::RemarkablePaperPro => 2154,
            DeviceModel::Unknown => 0,
        }
    }

    pub fn bytes_per_pixel(&self) -> usize {
        match self.device_model {
            DeviceModel::Remarkable1 => 2,
            DeviceModel::Remarkable2 => {
                if self.rm2_bgra {
                    4
                } else {
                    2
                }
            }
            DeviceModel::RemarkablePaperPro => 4,
            DeviceModel::Unknown => 0,
        }
    }

    pub fn take_screenshot(&mut self) -> Result<()> {
        let _timing = crate::measurement::Span::new("capture.total");
        let native = self.capture_fresh(Self::capture_native)?;
        let native_data = Self::serialize(&native, "capture.native_png")?;
        let normalized = Self::normalize_timed(&native)?;
        let data = Self::serialize(&normalized, "capture.overview_png")?;
        // Publish only a complete capture. A failed attempt cannot expose old
        // overview pixels paired with a different native frame.
        self.native_data = native_data;
        self.data = data;
        Ok(())
    }

    /// Fresh owned pixels for guards that do not consume encoded images.
    pub fn take_image(&mut self) -> Result<image::DynamicImage> {
        let _timing = crate::measurement::Span::new("capture.total");
        self.capture_fresh(|capture| capture.normalized_image(&capture.capture_raw()?))
    }

    fn capture_fresh(
        &mut self,
        read: impl FnOnce(&Self) -> Result<image::DynamicImage>,
    ) -> Result<image::DynamicImage> {
        self.data.clear();
        self.native_data.clear();
        read(self).inspect_err(|error| {
            // This boundary contains only capture/allocation errors, not provider
            // responses or document text. Keep the source chain even when an
            // outer workflow later logs only the top-level safe refusal.
            debug!("Fresh framebuffer capture failed: {error:#}");
        })
    }

    fn normalize_timed(native: &image::DynamicImage) -> Result<image::DynamicImage> {
        let _timing = crate::measurement::Span::new("capture.resize");
        Self::normalize_native(native)
    }

    fn serialize(image: &image::DynamicImage, phase: &'static str) -> Result<Vec<u8>> {
        let _timing = crate::measurement::Span::new(phase);
        let mut bytes = Vec::new();
        image::codecs::png::PngEncoder::new(&mut bytes).write_image(
            image.as_bytes(),
            image.width(),
            image.height(),
            image.color().into(),
        )?;
        Ok(bytes)
    }

    fn capture_native(&self) -> Result<image::DynamicImage> {
        self.native_image(&self.capture_raw()?)
    }

    fn capture_raw(&self) -> Result<Vec<u8>> {
        match self.device_model {
            DeviceModel::Remarkable1 => return rm1::capture(),
            DeviceModel::Unknown => anyhow::bail!("Unsupported screenshot device"),
            DeviceModel::Remarkable2 | DeviceModel::RemarkablePaperPro => {}
        }
        if self.rm2_bgra {
            let identity = match &self.identity {
                Some(identity) => identity.clone(),
                None => {
                    let pid: u32 = Self::find_xochitl_pid()?.parse()?;
                    let stat = bounded_text(&format!("/proc/{pid}/stat"), 8192)?;
                    let (actual_pid, start, _) = process_stat(&stat)?;
                    anyhow::ensure!(actual_pid == pid, "Process stat PID mismatch");
                    CaptureIdentity::new(
                        pid,
                        start,
                        bounded_text("/proc/sys/kernel/random/boot_id", 128)?
                            .trim()
                            .to_owned(),
                    )?
                }
            };
            identity.check()?;
            #[cfg(all(target_os = "linux", feature = "development-resident-bootstrap"))]
            let executable = identity
                .resident
                .as_ref()
                .map(|binding| binding.pin(identity.pid))
                .transpose()?;
            // Hold this exact process memory handle through discovery and read.
            let mut mem = File::open(format!("/proc/{}/mem", identity.pid))?;
            info!("Capture bound process={identity:?}");
            let captured = Self::capture_bound_rm2(
                || {
                    identity.check()?;
                    #[cfg(all(target_os = "linux", feature = "development-resident-bootstrap"))]
                    if let Some(pin) = &executable {
                        pin.current()?;
                    }
                    Ok(())
                },
                || bounded_text(&format!("/proc/{}/maps", identity.pid), MAPS_CAP),
                |address, bytes| {
                    mem.seek(std::io::SeekFrom::Start(address))?;
                    mem.read_exact(bytes)?;
                    Ok(())
                },
            )
            .with_context(|| format!("Bound RM2 capture {identity:?}"))?;
            #[cfg(all(target_os = "linux", feature = "development-resident-bootstrap"))]
            if let Some(pin) = &executable {
                pin.verify_content()?;
            }
            identity.check()?;
            return Ok(captured);
        }
        // Find xochitl's process
        debug!("screenshot: finding pid");
        let pid = Self::find_xochitl_pid()?;

        // Find framebuffer location in memory
        debug!("screenshot: finding address");
        let skip_bytes = self.find_framebuffer_address(&pid)?;
        info!(
            "Framebuffer address={:#x}, bytes_per_pixel={}",
            skip_bytes,
            self.bytes_per_pixel()
        );

        // Read the framebuffer data
        debug!("screenshot: reading data");
        self.read_framebuffer(&pid, skip_bytes)
    }

    fn capture_bound_rm2(
        mut check: impl FnMut() -> Result<()>,
        mut sample_maps: impl FnMut() -> Result<String>,
        mut read: impl FnMut(u64, &mut [u8]) -> Result<()>,
    ) -> Result<Vec<u8>> {
        check()?;
        let maps = sample_maps()?;
        check()?;
        let selected = Self::scan_rm2_allocation(&maps, SCAN_CAP, MATCH_CAP, |address| {
            let mut header = [0; 8];
            read(address, &mut header).map_err(|error| {
                // A fresh map sample is failure evidence only, never a retry.
                let current = sample_maps().ok();
                match error.downcast::<std::io::Error>() {
                    Ok(error) => discovery_error(error, address, current.as_deref()),
                    Err(error) => error,
                }
            })?;
            Ok(header)
        })?;
        let mut verify = |read: &mut dyn FnMut(u64, &mut [u8]) -> Result<()>| -> Result<()> {
            check()?;
            anyhow::ensure!(sample_maps()? == maps, CaptureMappingsChanged);
            let mut header = [0; 8];
            read(selected.address, &mut header)?;
            anyhow::ensure!(
                header == selected.header,
                "Capture allocation header changed"
            );
            check()?;
            Ok(())
        };
        verify(&mut read)?;
        let mut pixels = vec![0; 1404 * 1872 * 4];
        read(selected.address + 8, &mut pixels)?;
        verify(&mut read)?;
        Ok(pixels)
    }

    fn normalized_image(&self, raw: &[u8]) -> Result<image::DynamicImage> {
        if self.device_model != DeviceModel::Remarkable2 || !self.rm2_bgra {
            return Self::normalize_timed(&self.native_image(raw)?);
        }
        let _timing = crate::measurement::Span::new("capture.fused_conversion");
        anyhow::ensure!(raw.len() == 1404 * 1872 * 4, "Invalid framebuffer length");
        // Identical Nearest coordinates and luminance arithmetic to the native
        // conversion then resize path. Only selected pixels need conversion.
        // Raw bytes still come from a complete fresh framebuffer read.
        let xs = Self::nearest_positions(1404, SCREENSHOT_VIRTUAL_WIDTH);
        let ys = Self::nearest_positions(1872, SCREENSHOT_VIRTUAL_HEIGHT);
        let mut pixels = Vec::with_capacity(
            SCREENSHOT_VIRTUAL_WIDTH as usize * SCREENSHOT_VIRTUAL_HEIGHT as usize,
        );
        for y in ys {
            let offset = y as usize * 1404 * 4;
            let row = &raw[offset..offset + 1404 * 4];
            for x in &xs {
                let offset = *x as usize * 4;
                let pixel = &row[offset..offset + 4];
                pixels.push(
                    ((77 * u32::from(pixel[2])
                        + 150 * u32::from(pixel[1])
                        + 29 * u32::from(pixel[0])
                        + 128)
                        >> 8) as u8,
                );
            }
        }
        Ok(image::DynamicImage::ImageLuma8(
            GrayImage::from_raw(SCREENSHOT_VIRTUAL_WIDTH, SCREENSHOT_VIRTUAL_HEIGHT, pixels)
                .context("Invalid normalized BGRA framebuffer")?,
        ))
    }

    fn native_image(&self, raw: &[u8]) -> Result<image::DynamicImage> {
        let _timing = crate::measurement::Span::new("capture.raw_conversion");
        match self.device_model {
            DeviceModel::Remarkable1 => return rm1::decode(raw),
            DeviceModel::Unknown => anyhow::bail!("Unsupported screenshot device"),
            DeviceModel::Remarkable2 | DeviceModel::RemarkablePaperPro => {}
        }
        anyhow::ensure!(
            raw.len()
                == self.screen_width() as usize
                    * self.screen_height() as usize
                    * self.bytes_per_pixel(),
            "Invalid framebuffer length"
        );
        if self.device_model == DeviceModel::RemarkablePaperPro {
            return Ok(image::DynamicImage::ImageRgba8(
                image::RgbaImage::from_raw(self.screen_width(), self.screen_height(), raw.to_vec())
                    .ok_or_else(|| anyhow::anyhow!("Invalid RGBA framebuffer"))?,
            ));
        }
        if self.rm2_bgra {
            return Self::rm2_bgra_native_image(raw);
        }
        let pixels = raw
            .as_chunks::<2>()
            .0
            .iter()
            .map(|pixel| Self::apply_curves(pixel[1]))
            .collect();
        let image = GrayImage::from_raw(self.screen_width(), self.screen_height(), pixels)
            .ok_or_else(|| anyhow::anyhow!("Invalid legacy framebuffer"))?;
        Ok(image::DynamicImage::ImageLuma8(
            image::imageops::flip_horizontal(&image::imageops::rotate270(&image)),
        ))
    }

    fn rm2_bgra_native_image(raw: &[u8]) -> Result<image::DynamicImage> {
        anyhow::ensure!(
            raw.len() == RM2_RGB32_BYTES,
            "Invalid BGRA framebuffer length"
        );
        let pixels = raw
            .as_chunks::<4>()
            .0
            .iter()
            .map(|pixel| {
                ((77 * u32::from(pixel[2])
                    + 150 * u32::from(pixel[1])
                    + 29 * u32::from(pixel[0])
                    + 128)
                    >> 8) as u8
            })
            .collect();
        Ok(image::DynamicImage::ImageLuma8(
            GrayImage::from_raw(1404, 1872, pixels).context("Invalid BGRA framebuffer")?,
        ))
    }

    fn find_xochitl_pid() -> Result<String> {
        let _timing = crate::measurement::Span::new("capture.pid");
        let output = process::Command::new("pidof").arg("xochitl").output()?;
        let pids = String::from_utf8(output.stdout)?;
        if let Some(pid) = pids.split_whitespace().next() {
            return Ok(pid.to_string());
        }
        anyhow::bail!("No xochitl process found")
    }

    fn find_framebuffer_address(&self, pid: &str) -> Result<u64> {
        let _timing = crate::measurement::Span::new("capture.address");
        match self.device_model {
            DeviceModel::RemarkablePaperPro => {
                // For RMPP (arm64), we need to use the approach from pointer_arm64.go
                let start_address = self.get_memory_range(pid)?;
                let frame_pointer = self.calculate_frame_pointer(pid, start_address)?;
                Ok(frame_pointer)
            }
            DeviceModel::Remarkable2 => {
                // Original RM2 approach
                let output = process::Command::new("sh")
                    .arg("-c")
                    .arg(format!(
                        "grep -C1 '/dev/fb0' /proc/{}/maps | tail -n1 | sed 's/-.*$//'",
                        pid
                    ))
                    .output()?;
                let address_hex = String::from_utf8(output.stdout)?.trim().to_string();
                let address = u64::from_str_radix(&address_hex, 16)?;
                Ok(address + 7)
            }
            DeviceModel::Remarkable1 | DeviceModel::Unknown => {
                anyhow::bail!("Process framebuffer discovery unavailable on this device")
            }
        }
    }

    #[cfg(test)]
    fn locate_rm2_allocation(
        maps: &str,
        read_header: impl FnMut(u64) -> Result<[u8; 8]>,
    ) -> Result<u64> {
        Ok(Self::scan_rm2_allocation(maps, SCAN_CAP, MATCH_CAP, read_header)?.address + 8)
    }

    fn scan_rm2_allocation(
        maps: &str,
        scan_cap: usize,
        match_cap: usize,
        mut read_header: impl FnMut(u64) -> Result<[u8; 8]>,
    ) -> Result<AllocationMatch> {
        let _timing = crate::measurement::Span::new("capture.address");
        anyhow::ensure!(
            maps.len() <= MAPS_CAP,
            "Maps cap exceeded; discovery incomplete"
        );
        let mut evidence = DiscoveryEvidence {
            maps: maps.to_owned(),
            scanned: 0,
            matches: vec![],
            failure: String::new(),
        };
        let result = (|| -> Result<AllocationMatch> {
            const PAGE_SIZE: u64 = 4096;
            let bytes = 1404_u64 * 1872 * 4;
            let allocation_size = (bytes + 8 + PAGE_SIZE - 1) & !(PAGE_SIZE - 1);
            for line in maps.lines() {
                let fields: Vec<_> = line.split_whitespace().collect();
                anyhow::ensure!(fields.len() >= 5, "Malformed capture mapping");
                let (start, end) = fields[0]
                    .split_once('-')
                    .context("Malformed mapping range")?;
                let start = u64::from_str_radix(start, 16)?;
                let end = u64::from_str_radix(end, 16)?;
                anyhow::ensure!(start < end, "Invalid mapping extent");
                let permissions = fields[1].as_bytes();
                anyhow::ensure!(
                    permissions.len() == 4
                        && matches!(permissions[0], b'r' | b'-')
                        && matches!(permissions[1], b'w' | b'-')
                        && matches!(permissions[2], b'x' | b'-')
                        && matches!(permissions[3], b'p' | b's'),
                    "Malformed mapping permissions"
                );
                u64::from_str_radix(fields[2], 16)?;
                let (major, minor) = fields[3]
                    .split_once(':')
                    .context("Malformed mapping device")?;
                u64::from_str_radix(major, 16)?;
                u64::from_str_radix(minor, 16)?;
                fields[4].parse::<u64>()?;
                if fields.len() != 5 || fields[1] != "rw-p" || fields[4] != "0" {
                    continue;
                }
                let Some(last_start) = end.checked_sub(allocation_size) else {
                    continue;
                };
                if start > last_start || start % PAGE_SIZE != 0 || end % PAGE_SIZE != 0 {
                    continue;
                }
                // Linux may coalesce adjacent mmap chunks into one VMA. Check only
                // page-aligned headers whose complete allocation stays in this map.
                for address in (start..=last_start).step_by(PAGE_SIZE as usize) {
                    anyhow::ensure!(
                        evidence.scanned < scan_cap,
                        "Scan cap exceeded; discovery incomplete"
                    );
                    evidence.scanned += 1;
                    let header = read_header(address).with_context(|| format!(
                    "RM2 allocation discovery candidate address={address:#x} sampled_region={start:#x}-{end:#x} permissions={}", fields[1]
                ))?;
                    let previous = u32::from_le_bytes(header[..4].try_into()?);
                    let size = u32::from_le_bytes(header[4..].try_into()?) as u64;
                    if previous == 0 && size & 7 == 2 && size & !7 == allocation_size {
                        anyhow::ensure!(
                            evidence.matches.len() < match_cap,
                            "Match evidence cap exceeded; discovery incomplete"
                        );
                        evidence.matches.push(AllocationMatch {
                            address,
                            header,
                            vma: line.to_owned(),
                        });
                    }
                }
            }
            anyhow::ensure!(
                evidence.matches.len() == 1,
                "Expected one RM2 framebuffer allocation, found {}; refusing ambiguous capture",
                evidence.matches.len()
            );
            let selected = evidence.matches[0].clone();
            info!(
                "RM2 allocation header={:#x} raw={:02x?} vma={}",
                selected.address, selected.header, selected.vma
            );
            Ok(selected)
        })();
        if let Err(error) = &result {
            evidence.failure = format!("{error:#}");
        }
        debug!("{evidence}");
        result.map_err(|error| error.context(evidence))
    }

    // Get memory range for RMPP based on goMarkableStream/pointer_arm64.go
    fn get_memory_range(&self, pid: &str) -> Result<u64> {
        let maps_file_path = format!("/proc/{}/maps", pid);
        debug!("screenshot: reading memory range from {}", maps_file_path);
        let maps_content = std::fs::read_to_string(&maps_file_path)?;

        let mut memory_range = String::new();
        debug!("Scanning for '/dev/dri/card0' in memory");
        for line in maps_content.lines() {
            if line.contains("/dev/dri/card0") {
                memory_range = line.to_string();
                debug!("Found memory range: {}", memory_range);
            }
        }

        if memory_range.is_empty() {
            anyhow::bail!("No mapping found for /dev/dri/card0");
        }

        debug!("Final memory range: {}", memory_range);
        let fields: Vec<&str> = memory_range.split_whitespace().collect();
        let range_field = fields[0];
        let start_end: Vec<&str> = range_field.split('-').collect();

        if start_end.len() != 2 {
            anyhow::bail!("Invalid memory range format");
        }

        let end = u64::from_str_radix(start_end[1], 16)?;
        debug!(
            "range_field: {}\nstart_end: {}\nend: {}",
            range_field, start_end[1], end
        );
        Ok(end)
    }

    // Calculate frame pointer for RMPP based on goMarkableStream/pointer_arm64.go
    fn calculate_frame_pointer(&self, pid: &str, start_address: u64) -> Result<u64> {
        let mem_file_path = format!("/proc/{}/mem", pid);
        let mut file = std::fs::File::open(mem_file_path)?;

        let screen_size_bytes = self.screen_width() as u64
            * self.screen_height() as u64
            * self.bytes_per_pixel() as u64;

        let mut offset: u64 = 0;
        let mut length: u64 = 2;

        while length < screen_size_bytes {
            offset += length - 2;

            file.seek(std::io::SeekFrom::Start(start_address + offset + 8))?;
            let mut header = [0u8; 8];
            file.read_exact(&mut header)?;
            debug!("  ... header: {:?}", header);

            length = (header[0] as u64)
                | ((header[1] as u64) << 8)
                | ((header[2] as u64) << 16)
                | ((header[3] as u64) << 24);
            debug!("  ... length: {}", length);
            if length < 2 {
                anyhow::bail!("Invalid header length");
            }
        }

        Ok(start_address + offset)
    }

    fn read_framebuffer(&self, pid: &str, skip_bytes: u64) -> Result<Vec<u8>> {
        let _timing = crate::measurement::Span::new("capture.read");
        let window_bytes =
            self.screen_width() as usize * self.screen_height() as usize * self.bytes_per_pixel();
        let mut buffer = vec![0u8; window_bytes];
        let mut file = std::fs::File::open(format!("/proc/{}/mem", pid))?;
        file.seek(std::io::SeekFrom::Start(skip_bytes))?;
        file.read_exact(&mut buffer)?;
        Ok(buffer)
    }

    #[cfg(test)]
    fn process_image(&self, data: Vec<u8>) -> Result<Vec<u8>> {
        let _timing = crate::measurement::Span::new("capture.overview");
        // Encode the raw data to PNG
        debug!("Encoding raw image data to PNG");
        let png_data = self.encode_png(&data)?;

        // Resize the PNG to SCREENSHOT_VIRTUAL_WIDTH x SCREENSHOT_VIRTUAL_HEIGHT
        debug!(
            "Resizing image to {}x{}",
            SCREENSHOT_VIRTUAL_WIDTH, SCREENSHOT_VIRTUAL_HEIGHT
        );
        let decode = crate::measurement::Span::new("capture.decode");
        let img = image::load_from_memory(&png_data)?;
        drop(decode);
        let resize = crate::measurement::Span::new("capture.resize");
        let resized_img = Self::normalize_native(&img)?;

        // Encode the resized image back to PNG
        drop(resize);
        let _serialize = crate::measurement::Span::new("capture.overview_png");
        debug!("Re-encoding resized image");
        let mut resized_png_data = Vec::new();
        let encoder = image::codecs::png::PngEncoder::new(&mut resized_png_data);

        // Handle different color types based on device
        match self.device_model {
            DeviceModel::Remarkable1 | DeviceModel::RemarkablePaperPro => {
                encoder.write_image(
                    resized_img.as_rgba8().unwrap().as_raw(),
                    SCREENSHOT_VIRTUAL_WIDTH,
                    SCREENSHOT_VIRTUAL_HEIGHT,
                    image::ExtendedColorType::Rgba8,
                )?;
            }
            DeviceModel::Remarkable2 => {
                encoder.write_image(
                    resized_img.as_luma8().unwrap().as_raw(),
                    SCREENSHOT_VIRTUAL_WIDTH,
                    SCREENSHOT_VIRTUAL_HEIGHT,
                    image::ExtendedColorType::L8,
                )?;
            }
            DeviceModel::Unknown => anyhow::bail!("Unsupported screenshot device"),
        }

        Ok(resized_png_data)
    }

    #[cfg(test)]
    fn encode_png(&self, raw_data: &[u8]) -> Result<Vec<u8>> {
        let _timing = crate::measurement::Span::new("capture.native_png");
        match self.device_model {
            DeviceModel::RemarkablePaperPro => {
                // RMPP uses 32-bit RGBA format
                self.encode_png_rmpp(raw_data)
            }
            DeviceModel::Remarkable2 => {
                // RM2 uses 16-bit grayscale
                self.encode_png_rm2(raw_data)
            }
            DeviceModel::Remarkable1 => Self::serialize(&rm1::decode(raw_data)?, "test.rm1"),
            DeviceModel::Unknown => anyhow::bail!("Unsupported screenshot device"),
        }
    }

    /// Exact image0.25 Nearest sampling for the two native eight-bit formats.
    /// Its zero-support kernel selects floor((out+0.5)*ratio), using f32.
    /// Keep that arithmetic (not an integer approximation) and copy channels
    /// directly instead of constructing an intermediate RGBA float image.
    fn normalize_native(img: &image::DynamicImage) -> Result<image::DynamicImage> {
        let (width, height) = (img.width(), img.height());
        anyhow::ensure!(width > 0 && height > 0, "Empty native capture");
        match img {
            image::DynamicImage::ImageLuma8(source) => {
                let xs = Self::nearest_positions(width, SCREENSHOT_VIRTUAL_WIDTH);
                let ys = Self::nearest_positions(height, SCREENSHOT_VIRTUAL_HEIGHT);
                Ok(image::DynamicImage::ImageLuma8(image::GrayImage::from_fn(
                    SCREENSHOT_VIRTUAL_WIDTH,
                    SCREENSHOT_VIRTUAL_HEIGHT,
                    |x, y| *source.get_pixel(xs[x as usize], ys[y as usize]),
                )))
            }
            image::DynamicImage::ImageRgba8(source) => {
                Ok(image::DynamicImage::ImageRgba8(Self::rgba_overview(source)))
            }
            _ => anyhow::bail!("Unexpected native capture pixel format"),
        }
    }

    pub(crate) fn rgba_overview(source: &image::RgbaImage) -> image::RgbaImage {
        let xs = Self::nearest_positions(source.width(), SCREENSHOT_VIRTUAL_WIDTH);
        let ys = Self::nearest_positions(source.height(), SCREENSHOT_VIRTUAL_HEIGHT);
        image::RgbaImage::from_fn(
            SCREENSHOT_VIRTUAL_WIDTH,
            SCREENSHOT_VIRTUAL_HEIGHT,
            |x, y| *source.get_pixel(xs[x as usize], ys[y as usize]),
        )
    }

    fn nearest_positions(source: u32, destination: u32) -> Vec<u32> {
        (0..destination)
            .map(|position| {
                (((position as f32 + 0.5) * (source as f32 / destination as f32)).floor() as u32)
                    .min(source - 1)
            })
            .collect()
    }

    #[cfg(test)]
    fn encode_png_rm2(&self, raw_data: &[u8]) -> Result<Vec<u8>> {
        anyhow::ensure!(
            raw_data.len() == 1404 * 1872 * self.bytes_per_pixel(),
            "Invalid RM2 framebuffer length"
        );
        if self.rm2_bgra {
            // The monochrome RM2 still stores colored highlights in portrait BGRA.
            let conversion = crate::measurement::Span::new("capture.raw_conversion");
            // Luminance preserves neutral gray exactly and keeps yellow marks light.
            let pixels: Vec<u8> = raw_data
                .as_chunks::<4>()
                .0
                .iter()
                .map(|pixel| {
                    ((77 * u32::from(pixel[2])
                        + 150 * u32::from(pixel[1])
                        + 29 * u32::from(pixel[0])
                        + 128)
                        >> 8) as u8
                })
                .collect();
            let mut png = Vec::new();
            drop(conversion);
            let _serialize = crate::measurement::Span::new("capture.native_serialize");
            image::codecs::png::PngEncoder::new(&mut png).write_image(
                &pixels,
                1404,
                1872,
                image::ExtendedColorType::L8,
            )?;
            return Ok(png);
        }
        let conversion = crate::measurement::Span::new("capture.raw_conversion");
        let raw_u8: Vec<u8> = raw_data
            .as_chunks::<2>()
            .0
            .iter()
            .map(|chunk| u8::from_le_bytes([chunk[1]]))
            .collect();
        let width = self.screen_width();
        let height = self.screen_height();
        let processed: Vec<u8> = raw_u8
            .iter()
            .map(|&value| Self::apply_curves(value))
            .collect();

        let img = GrayImage::from_raw(width, height, processed)
            .ok_or_else(|| anyhow::anyhow!("Failed to create image from raw data"))?;
        let rotated_img = image::imageops::rotate270(&img);
        let final_image = image::imageops::flip_horizontal(&rotated_img);
        drop(conversion);
        let _serialize = crate::measurement::Span::new("capture.native_serialize");
        let mut png_data = Vec::new();
        let encoder = image::codecs::png::PngEncoder::new(&mut png_data);
        encoder.write_image(
            final_image.as_raw(),
            final_image.width(),
            final_image.height(),
            image::ExtendedColorType::L8,
        )?;

        Ok(png_data)
    }

    #[cfg(test)]
    fn encode_png_rmpp(&self, raw_data: &[u8]) -> Result<Vec<u8>> {
        let _serialize = crate::measurement::Span::new("capture.native_serialize");
        let width = self.screen_width();
        let height = self.screen_height();
        let mut png_data = Vec::new();
        let encoder = image::codecs::png::PngEncoder::new(&mut png_data);
        debug!("Encoding {}x{} image", width, height);
        encoder.write_image(raw_data, width, height, image::ExtendedColorType::Rgba8)?;
        Ok(png_data)
    }

    fn apply_curves(value: u8) -> u8 {
        let normalized = value as f32 / 255.0;
        let adjusted = if normalized < 0.045 {
            0.0
        } else if normalized < 0.06 {
            (normalized - 0.045) / (0.06 - 0.045)
        } else {
            1.0
        };
        (adjusted * 255.0) as u8
    }

    /// Full-resolution PNG from the most recent successful `take_screenshot`.
    /// Empty before capture, after a failed capture, or after `take_image`.
    pub fn native_png(&self) -> &[u8] {
        &self.native_data
    }

    pub fn save_image(&self, filename: &str) -> Result<()> {
        let mut png_file = File::create(filename)?;
        png_file.write_all(&self.data)?;
        debug!("PNG image saved to {}", filename);
        Ok(())
    }

    pub fn base64(&self) -> Result<String> {
        let base64_image = general_purpose::STANDARD.encode(&self.data);
        Ok(base64_image)
    }

    /// Overlapping full-width strips preserve small PDF text without splitting
    /// questions or text lines across left/right crops. Order: top to bottom.
    /// Navigation still uses the normalized overview.
    pub fn detail_images_base64(&self) -> Result<Vec<String>> {
        let _timing = crate::measurement::Span::new("capture.detail_strips");
        let img = image::load_from_memory(&self.native_data)?;
        Ok(Self::detail_pngs(&img)?
            .into_iter()
            .map(|bytes| general_purpose::STANDARD.encode(bytes))
            .collect())
    }

    pub(crate) fn detail_pngs(img: &image::DynamicImage) -> Result<Vec<Vec<u8>>> {
        let (w, h) = (img.width(), img.height());
        let th = h * 2 / 5;
        anyhow::ensure!(w > 0 && th > 0, "Empty reader detail strip");
        let mut tiles = Vec::new();
        for y in [0, (h - th) / 2, h - th] {
            let tile = img.crop_imm(0, y, w, th);
            let mut out = std::io::Cursor::new(Vec::new());
            tile.write_to(&mut out, image::ImageFormat::Png)?;
            tiles.push(out.into_inner());
        }
        Ok(tiles)
    }

    /// Pure local preparation from a validated owned PNG; no framebuffer/device query.
    /// Uses the same overview normalization and native detail-strip recipe as Reader.
    pub(crate) fn reader_images_from_owned_png(png: &[u8]) -> Result<Vec<Vec<u8>>> {
        let decoded = image::load_from_memory_with_format(png, image::ImageFormat::Png)?;
        let native = match decoded {
            image::DynamicImage::ImageLuma8(_) | image::DynamicImage::ImageRgba8(_) => decoded,
            image::DynamicImage::ImageRgb8(_) => {
                image::DynamicImage::ImageRgba8(decoded.to_rgba8())
            }
            _ => anyhow::bail!("Unsupported development Reader pixel format"),
        };
        Self::reader_images_from_pixels(&native)
    }

    pub(crate) fn reader_images_from_pixels(native: &image::DynamicImage) -> Result<Vec<Vec<u8>>> {
        #[cfg(all(test, target_os = "linux", feature = "installed-resident-output"))]
        READER_IMAGE_DERIVATIONS.set(READER_IMAGE_DERIVATIONS.get() + 1);
        let overview = Self::serialize(&Self::normalize_native(native)?, "capture.overview_png")?;
        let mut images = vec![overview];
        images.extend(Self::detail_pngs(native)?);
        Ok(images)
    }

    pub fn get_image_data(&self) -> &[u8] {
        &self.data
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn owned_frame_fixture() -> (Vec<u8>, CaptureIdentity, &'static str) {
        let identity = identity_fixture();
        let nonce = "1234567890abcdef1234567890abcdef";
        let mut envelope = Vec::with_capacity(OWNED_RM2_FRAME_BYTES);
        envelope.extend_from_slice(b"RMBRAW01");
        envelope.extend_from_slice(nonce.as_bytes());
        envelope.extend_from_slice(identity.boot_id.as_bytes());
        envelope.extend_from_slice(&u64::from(identity.pid).to_le_bytes());
        envelope.extend_from_slice(&identity.start_ticks.to_le_bytes());
        for word in [1404u32, 1872, 32, 5616, 4, RM2_RGB32_BYTES as u32] {
            envelope.extend_from_slice(&word.to_le_bytes());
        }
        for _ in 0..2 {
            envelope.extend_from_slice(&[0x5a; 88]);
        }
        for _ in 0..2 {
            envelope.extend_from_slice(&[0xa5; 8]);
        }
        envelope.resize(308 + RM2_RGB32_BYTES, 255);
        envelope.extend_from_slice(b"RMBEND01");
        (envelope, identity, nonce)
    }

    #[test]
    fn owned_frame_rejects_short_extra_changed_identity_layout_and_closure() {
        let (mut envelope, identity, nonce) = owned_frame_fixture();
        assert_eq!(envelope.len(), OWNED_RM2_FRAME_BYTES);
        assert!(owned_rgb32_plane(&envelope, nonce, &identity).is_ok());
        for length in [0, 7, 115, 307, OWNED_RM2_FRAME_BYTES - 1] {
            assert!(
                Screenshot::encode_owned_rm2_rgb32(&envelope[..length], nonce, &identity).is_err()
            );
        }
        envelope.push(0);
        assert!(Screenshot::encode_owned_rm2_rgb32(&envelope, nonce, &identity).is_err());
        envelope.pop();
        // Change each identity/layout/closure boundary, restoring between faults.
        for offset in [
            0,
            8,
            40,
            76,
            84,
            92,
            96,
            100,
            104,
            108,
            112,
            116,
            204,
            292,
            300,
            OWNED_RM2_FRAME_BYTES - 8,
        ] {
            envelope[offset] ^= 1;
            assert!(
                Screenshot::encode_owned_rm2_rgb32(&envelope, nonce, &identity).is_err(),
                "offset {offset}"
            );
            envelope[offset] ^= 1;
        }
        for format in [0u32, 5, 6, 16, 17, 18, u32::MAX] {
            envelope[108..112].copy_from_slice(&format.to_le_bytes());
            assert!(owned_rgb32_plane(&envelope, nonce, &identity).is_err());
        }
        envelope[108..112].copy_from_slice(&4u32.to_le_bytes());
        assert!(owned_rgb32_plane(&envelope, "stale-selected-nonce", &identity).is_err());
        let wrong =
            CaptureIdentity::new(43, identity.start_ticks, identity.boot_id.clone()).unwrap();
        assert!(owned_rgb32_plane(&envelope, nonce, &wrong).is_err());
    }

    #[test]
    fn owned_rgb32_pngs_preserve_asymmetric_channels_and_same_plane() {
        let (mut envelope, identity, nonce) = owned_frame_fixture();
        // A colored asymmetry catches BGRA/RGBA reversal; grayscale cannot.
        for pixel in envelope[308..308 + RM2_RGB32_BYTES].as_chunks_mut::<4>().0 {
            pixel.copy_from_slice(&[9, 37, 211, 255]);
        }
        envelope[308..312].copy_from_slice(&[211, 37, 9, 255]);
        let pngs = Screenshot::encode_owned_rm2_rgb32(&envelope, nonce, &identity).unwrap();
        let native = image::load_from_memory(&pngs.native).unwrap();
        let overview = image::load_from_memory(&pngs.overview).unwrap();
        assert_eq!((native.width(), native.height()), (1404, 1872));
        assert_eq!((overview.width(), overview.height()), (768, 1024));
        let expected = ((77 * 211u32 + 150 * 37 + 29 * 9 + 128) >> 8) as u8;
        let reversed = ((77 * 9u32 + 150 * 37 + 29 * 211 + 128) >> 8) as u8;
        assert_ne!(expected, reversed);
        assert_eq!(native.to_luma8().get_pixel(0, 0)[0], reversed);
        assert_eq!(native.to_luma8().get_pixel(1, 0)[0], expected);
        let normalized = Screenshot::normalize_native(&native).unwrap();
        assert_eq!(overview.as_bytes(), normalized.as_bytes());
    }

    fn identity_fixture() -> CaptureIdentity {
        CaptureIdentity::new(42, 123, "02b2347b-03aa-4a85-8dd7-d731aabf6f3e".into()).unwrap()
    }

    fn stat_fixture(pid: u32, start: u64, state: &str) -> String {
        format!(
            "{pid} (xochitl) {state} {} {start}",
            vec!["0"; 18].join(" ")
        )
    }

    #[test]
    fn capture_identity_rejects_replacement_dead_process_and_malformed_samples() {
        let identity = identity_fixture();
        identity
            .check_sample(&identity.boot_id, &stat_fixture(42, 123, "S"))
            .unwrap();
        for (boot, stat) in [
            (identity.boot_id.as_str(), stat_fixture(43, 123, "S")),
            (identity.boot_id.as_str(), stat_fixture(42, 124, "S")),
            (identity.boot_id.as_str(), stat_fixture(42, 123, "Z")),
            (
                "12b2347b-03aa-4a85-8dd7-d731aabf6f3e",
                stat_fixture(42, 123, "S"),
            ),
            (identity.boot_id.as_str(), "42 (xochitl) S 0".into()),
            (
                identity.boot_id.as_str(),
                stat_fixture(42, 123, "S").replace("xochitl", "other (name)"),
            ),
        ] {
            assert!(identity.check_sample(boot, &stat).is_err());
        }
        assert!(CaptureIdentity::new(0, 1, identity.boot_id.clone()).is_err());
        assert!(CaptureIdentity::new(42, 0, identity.boot_id.clone()).is_err());
        assert!(CaptureIdentity::new(42, 1, "not-a-boot".into()).is_err());
    }

    #[cfg(feature = "development-resident-bootstrap")]
    #[test]
    fn copied_reader_name_requires_explicit_bound_mode() {
        let ordinary = identity_fixture();
        let reader = stat_fixture(42, 123, "S").replace("xochitl", "reader");
        assert!(ordinary.check_sample(&ordinary.boot_id, &reader).is_err());
        let identity = CaptureIdentity::new_for_resident(
            42,
            123,
            ordinary.boot_id.clone(),
            "12121212121212121212121212121212",
            &"a".repeat(64),
        )
        .unwrap();
        identity.check_sample(&identity.boot_id, &reader).unwrap();
        identity
            .check_sample(&identity.boot_id, &stat_fixture(42, 123, "S"))
            .unwrap();
        assert!(identity
            .check_sample(&identity.boot_id, &reader.replace("reader", "other"))
            .is_err());
        assert!(identity
            .check_sample(&identity.boot_id, &stat_fixture(42, 124, "S"))
            .is_err());
        assert!(CaptureIdentity::new_for_resident(
            42,
            123,
            ordinary.boot_id.clone(),
            "../escape",
            &"a".repeat(64)
        )
        .is_err());
        assert!(CaptureIdentity::new_for_resident(
            42,
            123,
            ordinary.boot_id,
            &"a".repeat(32),
            &"A".repeat(64)
        )
        .is_err());
    }

    #[test]
    fn bound_capture_refuses_changes_at_each_identity_boundary_and_clears_output() {
        use std::cell::Cell;
        let maps = "1000-a08000 rw-p 00000000 00:00 0\n";
        for failure_at in 1..=6 {
            let checks = Cell::new(0);
            let pixel_reads = Cell::new(0);
            let mut screenshot = Screenshot {
                data: vec![1],
                native_data: vec![2],
                device_model: DeviceModel::Remarkable2,
                rm2_bgra: true,
                identity: None,
            };
            let result = screenshot.capture_fresh(|capture| {
                let raw = Screenshot::capture_bound_rm2(
                    || {
                        checks.set(checks.get() + 1);
                        anyhow::ensure!(checks.get() != failure_at, "replaced process");
                        Ok(())
                    },
                    || Ok(maps.into()),
                    |address, bytes| {
                        if bytes.len() == 8 {
                            bytes.copy_from_slice(&mmap_header(0, 0xa07002));
                        } else {
                            assert_eq!(address, 0x1008);
                            pixel_reads.set(pixel_reads.get() + 1);
                        }
                        Ok(())
                    },
                )?;
                capture.native_image(&raw)
            });
            assert!(result.is_err(), "boundary {failure_at}");
            assert!(screenshot.data.is_empty() && screenshot.native_data.is_empty());
            assert_eq!(pixel_reads.get(), usize::from(failure_at >= 5));
        }
    }

    #[test]
    fn maps_headers_and_short_reads_refuse_before_publication() {
        let maps = "1000-a08000 rw-p 00000000 00:00 0\n";
        for boundary in [2, 3] {
            let mut samples = 0;
            let result = Screenshot::capture_bound_rm2(
                || Ok(()),
                || {
                    samples += 1;
                    Ok(if samples == boundary {
                        maps.replace("rw-p", "r--p")
                    } else {
                        maps.into()
                    })
                },
                |_, bytes| {
                    if bytes.len() == 8 {
                        bytes.copy_from_slice(&mmap_header(0, 0xa07002));
                    }
                    Ok(())
                },
            );
            assert!(result.unwrap_err().to_string().contains("mappings changed"));
        }
        for boundary in [2, 3] {
            let mut headers = 0;
            assert!(Screenshot::capture_bound_rm2(
                || Ok(()),
                || Ok(maps.into()),
                |_, bytes| {
                    if bytes.len() == 8 {
                        headers += 1;
                        bytes.copy_from_slice(&mmap_header(
                            0,
                            if headers == boundary {
                                0xa07003
                            } else {
                                0xa07002
                            },
                        ));
                    }
                    Ok(())
                }
            )
            .unwrap_err()
            .to_string()
            .contains("header changed"));
        }
        assert!(Screenshot::capture_bound_rm2(
            || Ok(()),
            || Ok(maps.into()),
            |_, bytes| {
                if bytes.len() == 8 {
                    bytes.copy_from_slice(&mmap_header(0, 0xa07002));
                    Ok(())
                } else {
                    Err(std::io::Error::from(std::io::ErrorKind::UnexpectedEof).into())
                }
            }
        )
        .is_err());
        assert_eq!(
            Screenshot::capture_bound_rm2(
                || Ok(()),
                || Ok(maps.into()),
                |_, bytes| {
                    if bytes.len() == 8 {
                        bytes.copy_from_slice(&mmap_header(0, 0xa07002));
                    }
                    Ok(())
                }
            )
            .unwrap()
            .len(),
            1404 * 1872 * 4
        );
    }

    #[test]
    fn ambiguous_and_capped_discovery_retains_evidence_without_selecting() {
        let maps = "1000-a09000 rw-p 00000000 00:00 0\n";
        let error = Screenshot::scan_rm2_allocation(maps, 10, 16, |_| Ok(mmap_header(0, 0xa07002)))
            .unwrap_err();
        let evidence = error.downcast_ref::<DiscoveryEvidence>().unwrap();
        assert_eq!(evidence.matches.len(), 2);
        assert_eq!(
            evidence
                .matches
                .iter()
                .map(|m| m.address)
                .collect::<Vec<_>>(),
            [0x1000, 0x2000]
        );
        assert!(evidence
            .matches
            .iter()
            .all(|m| m.vma == maps.trim() && m.header == mmap_header(0, 0xa07002)));
        for (scan, matches) in [(1, 16), (10, 1)] {
            let error = Screenshot::scan_rm2_allocation(maps, scan, matches, |_| {
                Ok(mmap_header(0, 0xa07002))
            })
            .unwrap_err();
            let evidence = error.downcast_ref::<DiscoveryEvidence>().unwrap();
            assert!(evidence.failure.contains("cap exceeded"));
            assert_eq!(
                evidence.matches.len(),
                1,
                "A partial unique match must refuse"
            );
        }
        assert!(
            Screenshot::scan_rm2_allocation(&"x".repeat(MAPS_CAP + 1), 10, 16, |_| panic!(
                "read after cap"
            ))
            .is_err()
        );
        assert!(
            Screenshot::scan_rm2_allocation("bad mapping", 10, 16, |_| panic!(
                "malformed map read"
            ))
            .is_err()
        );
        let mut pixel_reads = 0;
        assert!(Screenshot::capture_bound_rm2(
            || Ok(()),
            || Ok(maps.into()),
            |_, bytes| {
                if bytes.len() == 8 {
                    bytes.copy_from_slice(&mmap_header(0, 0xa07002));
                } else {
                    pixel_reads += 1;
                }
                Ok(())
            }
        )
        .is_err());
        assert_eq!(pixel_reads, 0, "Ambiguity must stop before pixel reading");
        let malformed = "broken r--p 00000000 00:00 0 /file\n1000-a08000 rw-p 00000000 00:00 0\n";
        assert!(
            Screenshot::scan_rm2_allocation(malformed, 10, 16, |_| panic!(
                "read after malformed map"
            ))
            .is_err()
        );
    }

    #[test]
    fn failed_fresh_capture_invalidates_both_previous_encoded_views() {
        let mut screenshot = Screenshot {
            data: vec![1, 2, 3],
            native_data: vec![4, 5, 6],
            device_model: DeviceModel::Remarkable2,
            rm2_bgra: true,
            identity: None,
        };
        assert!(screenshot
            .capture_fresh(|_| anyhow::bail!("read failed"))
            .is_err());
        assert!(screenshot.get_image_data().is_empty());
        assert!(screenshot.native_png().is_empty());
        assert!(screenshot.detail_images_base64().is_err());
        screenshot.data = vec![1];
        screenshot.native_data = vec![2];
        assert!(screenshot
            .capture_fresh(|capture| capture.native_image(&[0; 4]))
            .is_err());
        assert!(screenshot.get_image_data().is_empty());
        assert!(screenshot.native_png().is_empty());
        assert!(screenshot.detail_images_base64().is_err());
    }

    #[test]
    fn first_generation_and_unknown_models_refuse_process_framebuffer_discovery() {
        for device_model in [DeviceModel::Remarkable1, DeviceModel::Unknown] {
            let screenshot = Screenshot {
                data: vec![],
                native_data: vec![],
                device_model,
                rm2_bgra: false,
                identity: None,
            };
            assert!(screenshot
                .find_framebuffer_address("0")
                .unwrap_err()
                .to_string()
                .contains("discovery unavailable"));
            if device_model == DeviceModel::Unknown {
                assert!(screenshot.capture_raw().is_err());
                assert!(screenshot.native_image(&[]).is_err());
            }
        }
    }

    #[test]
    fn owned_pixels_match_previous_png_pipeline_for_all_native_layouts() {
        for (device_model, rm2_bgra) in [
            (DeviceModel::Remarkable1, false),
            (DeviceModel::Remarkable2, true),
            (DeviceModel::Remarkable2, false),
            (DeviceModel::RemarkablePaperPro, false),
        ] {
            let screenshot = Screenshot {
                data: vec![],
                native_data: vec![],
                device_model,
                rm2_bgra,
                identity: None,
            };
            let len = screenshot.screen_width() as usize
                * screenshot.screen_height() as usize
                * screenshot.bytes_per_pixel();
            // Vary all channels (including alpha and both legacy bytes), spatial
            // orientation and every grayscale curve boundary across a full frame.
            let raw: Vec<u8> = (0..len)
                .map(|i| {
                    let n = (i as u32).wrapping_mul(1664525).wrapping_add(1013904223);
                    (n ^ (n >> 13) ^ (n >> 24)) as u8
                })
                .collect();
            let old_native = screenshot.encode_png(&raw).unwrap();
            let oracle = image::load_from_memory(&old_native).unwrap();
            let actual = screenshot.native_image(&raw).unwrap();
            assert_eq!(
                (actual.width(), actual.height(), actual.color()),
                (oracle.width(), oracle.height(), oracle.color())
            );
            assert_eq!(actual.as_bytes(), oracle.as_bytes());
            // Byte-identical native serialization also preserves the existing
            // overlapping-strip consumer's input, including Paper Pro alpha.
            assert_eq!(
                Screenshot::serialize(&actual, "test.native").unwrap(),
                old_native
            );
            let overview = Screenshot::normalize_native(&actual).unwrap();
            let direct = screenshot.normalized_image(&raw).unwrap();
            let library_oracle = oracle.resize_exact(
                SCREENSHOT_VIRTUAL_WIDTH,
                SCREENSHOT_VIRTUAL_HEIGHT,
                image::imageops::FilterType::Nearest,
            );
            assert_eq!(direct.color(), library_oracle.color());
            assert_eq!(direct.as_bytes(), library_oracle.as_bytes());
            assert_eq!(
                Screenshot::serialize(&overview, "test.overview").unwrap(),
                screenshot.process_image(raw.clone()).unwrap()
            );
            for bad in [&raw[..0], &raw[..len - 1]] {
                assert!(screenshot.native_image(bad).is_err());
                assert!(screenshot.normalized_image(bad).is_err());
            }
            let mut oversized = raw;
            oversized.push(0);
            assert!(screenshot.native_image(&oversized).is_err());
            assert!(screenshot.normalized_image(&oversized).is_err());
        }
    }

    #[test]
    fn direct_nearest_matches_library_pixels_and_alpha() {
        // Actual normalized-native dimensions for modern/rotated legacy RM2 and
        // Paper Pro, plus small/upscaled and equal-size boundaries. Varied alpha
        // must remain a copied channel, never premultiplied or discarded.
        for (width, height) in [(1404, 1872), (1632, 2154), (3, 7), (768, 1024)] {
            let rgba = image::RgbaImage::from_fn(width, height, |x, y| {
                let n = x
                    .wrapping_mul(1664525)
                    .wrapping_add(y.wrapping_mul(1013904223));
                image::Rgba([(n >> 24) as u8, (n >> 16) as u8, (n >> 8) as u8, n as u8])
            });
            let gray = image::GrayImage::from_fn(width, height, |x, y| {
                image::Luma([(x.wrapping_mul(31).wrapping_add(y.wrapping_mul(17))) as u8])
            });
            for native in [
                image::DynamicImage::ImageLuma8(gray),
                image::DynamicImage::ImageRgba8(rgba),
            ] {
                let oracle = native.resize_exact(
                    SCREENSHOT_VIRTUAL_WIDTH,
                    SCREENSHOT_VIRTUAL_HEIGHT,
                    image::imageops::FilterType::Nearest,
                );
                let actual = Screenshot::normalize_native(&native).unwrap();
                assert_eq!(actual.color(), oracle.color());
                assert_eq!(actual.as_bytes(), oracle.as_bytes(), "{width}x{height}");
            }
        }
        assert!(Screenshot::normalize_native(&image::DynamicImage::new_luma8(0, 0)).is_err());
        assert!(Screenshot::normalize_native(&image::DynamicImage::new_rgb8(5, 5)).is_err());
    }

    fn mmap_header(previous: u32, size: u32) -> [u8; 8] {
        let mut header = [0; 8];
        header[..4].copy_from_slice(&previous.to_le_bytes());
        header[4..].copy_from_slice(&size.to_le_bytes());
        header
    }

    #[test]
    fn discovery_recovery_requires_eio_and_valid_fresh_absence() {
        let address = 0x64ba1000;
        for (errno, maps, expected) in [
            (5, Some("65297000-65c2a000 rw-p 00000000 00:00 0\n"), true),
            (5, Some("64ba1000-65c2a000 rw-p 00000000 00:00 0\n"), false),
            (13, Some("65297000-65c2a000 rw-p 00000000 00:00 0\n"), false),
            (5, None, false),
            (5, Some(""), false),
            (5, Some("malformed\n"), false),
        ] {
            let error = discovery_error(std::io::Error::from_raw_os_error(errno), address, maps);
            assert_eq!(
                error.downcast_ref::<VanishedDiscoveryCandidate>().is_some(),
                expected
            );
            assert_eq!(
                error
                    .downcast_ref::<std::io::Error>()
                    .unwrap()
                    .raw_os_error(),
                Some(errno)
            );
        }
        // Preserve the failed scan: no valid candidate from an earlier read may
        // escape when a later candidate vanishes.
        let mut reads = 0;
        let result =
            Screenshot::locate_rm2_allocation("1000-a09000 rw-p 00000000 00:00 0\n", |address| {
                reads += 1;
                if address == 0x1000 {
                    Ok(mmap_header(0, 0xa07002))
                } else {
                    Err(discovery_error(
                        std::io::Error::from_raw_os_error(5),
                        address,
                        Some("b00000-c00000 rw-p 00000000 00:00 0\n"),
                    ))
                }
            });
        assert_eq!(reads, 2);
        assert!(result
            .unwrap_err()
            .downcast_ref::<VanishedDiscoveryCandidate>()
            .is_some());
    }

    #[test]
    fn framebuffer_header_can_be_at_start_or_inside_merged_map() {
        for offset in [0, 0x282000] {
            let start = 0x1000;
            let end = start + offset + 0xa07000;
            let maps = format!("{start:x}-{end:x} rw-p 00000000 00:00 0\n");
            let mut reads = 0;
            let found = Screenshot::locate_rm2_allocation(&maps, |address| {
                reads += 1;
                assert_eq!(address % 4096, 0);
                assert!(address + 0xa07000 <= end);
                Ok(if address == start + offset {
                    mmap_header(0, 0xa07002)
                } else {
                    [0; 8]
                })
            })
            .unwrap();
            assert_eq!(found, start + offset + 8);
            assert_eq!(reads, offset / 4096 + 1);
        }
    }

    #[test]
    fn invalid_headers_and_ambiguous_allocations_fail_closed() {
        let maps = "1000-a09000 rw-p 00000000 00:00 0\n";
        for header in [
            mmap_header(1, 0xa07002),
            mmap_header(0, 0xa07003),
            mmap_header(0, 0xa06002),
            [0; 8],
        ] {
            assert!(Screenshot::locate_rm2_allocation(maps, |_| Ok(header)).is_err());
        }
        assert!(
            Screenshot::locate_rm2_allocation(maps, |_| Ok(mmap_header(0, 0xa07002)))
                .unwrap_err()
                .to_string()
                .contains("found 2")
        );
        let mut reads = 0;
        let error = Screenshot::locate_rm2_allocation(maps, |_| {
            reads += 1;
            Err(std::io::Error::from_raw_os_error(5).into())
        })
        .unwrap_err();
        assert_eq!(reads, 1, "Diagnostic context must not retry memory reads");
        assert_eq!(
            error
                .downcast_ref::<std::io::Error>()
                .unwrap()
                .raw_os_error(),
            Some(5)
        );
        let context = error.to_string();
        assert!(context.contains("address=0x1000"));
        assert!(context.contains("sampled_region=0x1000-0xa09000"));
        assert!(context.contains("permissions=rw-p"));
    }

    #[test]
    fn mapping_bounds_permissions_and_alignment_exclude_unsafe_reads() {
        for maps in [
            "1000-a07000 rw-p 00000000 00:00 0", // Allocation would cross end.
            "1000-a08000 rw-p 00000000 00:00 0 [heap]",
            "1000-a08000 rw-s 00000000 00:00 0",
            "1000-a08000 rw-p 00000000 00:00 123 /file",
            "1001-a08000 rw-p 00000000 00:00 0",
            "1000-a08001 rw-p 00000000 00:00 0",
            "a08000-1000 rw-p 00000000 00:00 0",
            "0-0 rw-p 00000000 00:00 0",
        ] {
            assert!(
                Screenshot::locate_rm2_allocation(maps, |_| panic!("unexpected memory read"))
                    .is_err()
            );
        }
    }

    #[test]
    fn firmware_boundary_and_invalid_versions() {
        for (version, expected) in [
            ("3.23.0.1", false),
            ("3.24.0.1", true),
            ("3.28.0.172", true),
            ("4.0.0", true),
        ] {
            assert_eq!(
                Screenshot::rm2_uses_bgra(&format!("IMG_VERSION=\"{version}\"\n")).unwrap(),
                expected
            );
        }
        assert!(Screenshot::rm2_uses_bgra("VERSION=3.28").is_err());
        assert!(Screenshot::rm2_uses_bgra("IMG_VERSION=broken").is_err());
    }

    #[test]
    fn bgra_capture_preserves_portrait_positions_and_gray_levels() {
        let screenshot = Screenshot {
            data: vec![],
            native_data: vec![],
            device_model: DeviceModel::Remarkable2,
            rm2_bgra: true,
            identity: None,
        };
        let mut raw = vec![255; 1404 * 1872 * 4];
        raw[..4].copy_from_slice(&[17, 17, 17, 255]);
        raw[1404 * 4..1404 * 4 + 4].copy_from_slice(&[128, 128, 128, 255]);
        for gray in 0u8..=255 {
            let offset = (usize::from(gray) + 2) * 4;
            raw[offset..offset + 4].copy_from_slice(&[gray, gray, gray, 255]);
        }
        // Actual native yellow highlight sample, then pure blue and red.
        raw[300 * 4..301 * 4].copy_from_slice(&[125, 254, 254, 255]);
        raw[301 * 4..302 * 4].copy_from_slice(&[255, 0, 0, 255]);
        raw[302 * 4..303 * 4].copy_from_slice(&[0, 0, 255, 255]);
        let png = screenshot.encode_png_rm2(&raw).unwrap();
        let img = image::load_from_memory(&png).unwrap().to_luma8();
        assert_eq!(img.dimensions(), (1404, 1872));
        assert_eq!(img.get_pixel(0, 0).0, [17]);
        assert_eq!(img.get_pixel(0, 1).0, [128]);
        assert_eq!(img.get_pixel(1, 0).0, [255]);
        for gray in 0u8..=255 {
            assert_eq!(img.get_pixel(u32::from(gray) + 2, 0).0, [gray]);
        }
        assert_eq!(img.get_pixel(300, 0).0, [239]);
        assert_eq!(img.get_pixel(301, 0).0, [29]);
        assert_eq!(img.get_pixel(302, 0).0, [77]);
        assert!(screenshot.encode_png_rm2(&raw[..raw.len() - 1]).is_err());
        // Repeated gray ramps cover every neutral value after downsampling;
        // the first rows retain the independent known colored/position samples.
        for (i, pixel) in raw
            .as_chunks_mut::<4>()
            .0
            .iter_mut()
            .enumerate()
            .skip(1404 * 2)
        {
            let gray = (i % 256) as u8;
            pixel.copy_from_slice(&[gray, gray, gray, (i % 251) as u8]);
        }
        let direct = screenshot.normalized_image(&raw).unwrap();
        let normalized = image::load_from_memory(&screenshot.process_image(raw).unwrap()).unwrap();
        assert_eq!((normalized.width(), normalized.height()), (768, 1024));
        assert_eq!(direct.as_bytes(), normalized.as_bytes());
    }

    #[test]
    fn detail_tiles_preserve_native_pixels_and_overlap() {
        let mut img = GrayImage::from_pixel(200, 300, image::Luma([255]));
        img.put_pixel(0, 0, image::Luma([17]));
        img.put_pixel(199, 299, image::Luma([23]));
        img.put_pixel(100, 100, image::Luma([128]));
        img.put_pixel(100, 200, image::Luma([64]));
        let mut png = std::io::Cursor::new(Vec::new());
        img.write_to(&mut png, image::ImageFormat::Png).unwrap();
        let screenshot = Screenshot {
            data: vec![],
            native_data: png.into_inner(),
            device_model: DeviceModel::Remarkable2,
            rm2_bgra: true,
            identity: None,
        };
        let tiles: Vec<_> = screenshot
            .detail_images_base64()
            .unwrap()
            .iter()
            .map(|tile| {
                image::load_from_memory(&general_purpose::STANDARD.decode(tile).unwrap())
                    .unwrap()
                    .to_luma8()
            })
            .collect();
        assert_eq!(tiles.len(), 3);
        assert_eq!(tiles[0].get_pixel(0, 0).0, [17]);
        assert_eq!(tiles[2].get_pixel(199, 119).0, [23]);
        for tile in &tiles {
            assert_eq!(tile.dimensions(), (200, 120));
        }
        assert_eq!(tiles[0].get_pixel(100, 100).0, [128]);
        assert_eq!(tiles[1].get_pixel(100, 10).0, [128]);
        assert_eq!(tiles[1].get_pixel(100, 110).0, [64]);
        assert_eq!(tiles[2].get_pixel(100, 20).0, [64]);
    }
}
