//! Device side effects shared by production and local execution.
use anyhow::{Context, Result};
use base64::{engine::general_purpose::STANDARD, Engine};
use std::time::Duration;

use super::{
    keyboard::Keyboard,
    pen::Pen,
    screenshot::Screenshot,
    touch::{Touch, TriggerCorner},
};
use crate::workflow::xochitl_integration::NavigationDirection;
#[cfg(target_os = "linux")]
use crate::workflow::xochitl_integration::XochitlIntegration;
use crate::{
    conversation::SourceObservation,
    storage::Uuid,
    workflow::exchange_history::{PageBackend, UserPresentationTarget},
};

#[derive(Clone, Default)]
pub struct Frame {
    pub png: Vec<u8>,
    pub details: Vec<String>,
}

impl Frame {
    pub fn base64(&self) -> String {
        STANDARD.encode(&self.png)
    }
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AcquisitionKind {
    Unsupported,
    LegacyUnqualified,
    Sdk,
    Development,
}

/// The acquisition owner's exact frame and viewport, retained with the active request.
#[derive(Clone, Debug, PartialEq)]
pub struct MarkedSourceBinding {
    pub source: SourceObservation,
    pub overview_sha256: String,
    pub dimensions: [u32; 2],
    pub viewport_revision: String,
    pub overview_to_source: [f64; 6],
}

pub enum MarkedEraseSubmission<'a> {
    Refused,
    Accepted {
        operation: Uuid,
        readback: Box<dyn FnOnce() -> bool + 'a>,
    },
    Uncertain,
}

/// Exact bounded operation, prepared without writes. Acceptance must recheck
/// the active source, viewport and footprint without waiting or re-entering Store.
pub struct PreparedMarkedErase<'a>(pub Box<dyn FnOnce() -> MarkedEraseSubmission<'a> + 'a>);

impl<'a> PreparedMarkedErase<'a> {
    pub(crate) fn submit(self) -> MarkedEraseSubmission<'a> {
        (self.0)()
    }
}

pub trait DeviceBackend {
    #[cfg(all(
        target_os = "linux",
        feature = "development-resident-bootstrap",
        feature = "development-input-diagnostics"
    ))]
    fn configure_installed_resident_output(
        &mut self,
        _pin: crate::workflow::resident_supervisor::recovery::activation::InstalledOutput,
    ) -> Result<TriggerCorner> {
        anyhow::bail!("installed native output backend unavailable")
    }
    #[cfg(all(
        target_os = "linux",
        feature = "development-resident-bootstrap",
        feature = "development-input-diagnostics"
    ))]
    fn configure_development_resident_output(
        &mut self,
        _plan: &std::path::Path,
    ) -> Result<Option<TriggerCorner>> {
        anyhow::bail!("development native output backend unavailable")
    }

    /// Historical resident capture does not enable native output. A qualified
    /// adapter must explicitly override this and own every returned render lease.
    #[cfg(target_os = "linux")]
    fn resident_output_backend(
        &mut self,
    ) -> Option<&mut dyn crate::workflow::resident_output::ResidentOutputBackend> {
        None
    }

    /// Must be selected before acquisition; failed SDK capture cannot downgrade.
    fn acquisition_kind(&self) -> AcquisitionKind {
        AcquisitionKind::Unsupported
    }
    fn capture_sdk(&mut self) -> Result<remarkable_open_sdk::capture::CapturedBatch> {
        anyhow::bail!("SDK acquisition unavailable")
    }
    fn capture_sdk_with_marked_source(
        &mut self,
    ) -> Result<(
        remarkable_open_sdk::capture::CapturedBatch,
        Option<MarkedSourceBinding>,
    )> {
        Ok((self.capture_sdk()?, None))
    }
    fn prepare_marked_question_erase(
        &mut self,
        _binding: &MarkedSourceBinding,
        _operation: Uuid,
        _region: [i32; 4],
    ) -> Option<PreparedMarkedErase<'_>> {
        None
    }
    /// Advertise a supported user-only edit on the bound destination.
    /// Implementations must know the destination owner supports this edit
    /// before navigation. Destination identity alone cannot supply capability.
    fn marked_question_destination(&self) -> Option<UserPresentationTarget> {
        None
    }
    /// The same bound successor positively supports an exact pair edit.
    fn marked_answer_destination(&self) -> Option<UserPresentationTarget> {
        None
    }
    /// Returns the existing page owner only after the bound destination is active.
    fn exchange_page_backend(&mut self) -> Option<&mut dyn PageBackend> {
        None
    }
    /// Separate development evidence; never a synthetic SDK batch or legacy fallback.
    fn capture_development(
        &mut self,
    ) -> Result<remarkable_open_sdk::development_capture::ReadOnlyDevelopmentCapture> {
        anyhow::bail!("Development capture unavailable")
    }
    /// Optional editing contract. Unsupported backends retain normal Reader
    /// behavior and cannot arm history. Expected text must be fully persisted.
    fn history_snapshot(
        &mut self,
        _expected: Option<&str>,
    ) -> Result<Option<crate::workflow::history::PageState>> {
        Ok(None)
    }
    fn history_mutate(
        &mut self,
        _command: crate::workflow::history::Command,
        _expected: &str,
    ) -> Result<crate::workflow::history::PageState> {
        anyhow::bail!("Native Q&A history is unavailable")
    }
    fn history_discard(&mut self) {}
    fn wait_for_interactions(
        &mut self,
        timeout: Option<Duration>,
    ) -> Result<Vec<super::interaction::Interaction>> {
        anyhow::ensure!(timeout.is_none(), "Bounded input observation unavailable");
        self.wait_for_trigger()?;
        Ok(vec![super::interaction::Interaction::Reader])
    }
    /// Real input backends override this to report each successful idle poll.
    fn wait_for_interactions_with_progress(
        &mut self,
        timeout: Option<Duration>,
        progress: &mut dyn FnMut() -> Result<()>,
    ) -> Result<Vec<super::interaction::Interaction>> {
        let events = self.wait_for_interactions(timeout)?;
        progress()?;
        Ok(events)
    }
    fn capture(&mut self) -> Result<Frame>;
    fn detail_images(&self) -> Result<Vec<String>>;
    fn check_request_guard(&mut self) -> Result<()> {
        Ok(())
    }
    fn finish_request_guard(&mut self) -> Result<()> {
        self.check_request_guard()
    }
    fn record_failure(&mut self, _failure: crate::workflow::indicator::Failure) {}

    fn wait_for_trigger(&mut self) -> Result<()>;
    fn wait_for_trigger_with_progress(
        &mut self,
        progress: &mut dyn FnMut() -> Result<()>,
    ) -> Result<()> {
        self.wait_for_trigger()?;
        progress()
    }
    fn prepare_reader_trigger(&mut self) -> Result<()>;
    #[cfg(target_os = "linux")]
    fn wait_for_resident_reader(
        &mut self,
        _timestamp_release: bool,
        _stock_blank_start: Option<bool>,
        _history: bool,
        _progress: &mut dyn FnMut() -> Result<()>,
    ) -> Result<super::request_input::ReleasedReaderInput> {
        anyhow::bail!("Resident released-input handoff unavailable")
    }
    /// The real device offers its observer only on an idle pass. Backends
    /// that already own the wait keep their existing progress callback.
    #[cfg(target_os = "linux")]
    fn wait_for_resident_activity(
        &mut self,
        timestamp_release: bool,
        stock_blank_start: Option<bool>,
        history: bool,
        progress: &mut super::request_input::ResidentProgress<'_>,
    ) -> Result<super::request_input::ReleasedReaderInput> {
        self.wait_for_resident_reader(timestamp_release, stock_blank_start, history, &mut || {
            progress(None)
        })
    }
    fn navigate(&mut self, direction: NavigationDirection) -> Result<NavigationCompletion>;
    fn render_text(&mut self, text: &str) -> Result<()>;
    fn body_mode(&mut self) -> Result<()>;
    fn line(&mut self, from: (i32, i32), to: (i32, i32)) -> Result<()>;
    fn erase(&mut self, from: (i32, i32), to: (i32, i32)) -> Result<()>;
    fn bitmap(&mut self, bitmap: &[Vec<bool>]) -> Result<()>;
    fn progress(&mut self, message: Option<&str>) -> Result<()>;
    fn status_stroke(&mut self, stroke: crate::workflow::indicator::Stroke) -> Result<()>;
    fn status_clear(&mut self, strokes: &[crate::workflow::indicator::Stroke]) -> Result<()>;
    fn status_style_begin(&mut self) -> Result<bool> {
        Ok(true)
    }
    fn status_style_end(&mut self) -> Result<()> {
        Ok(())
    }
    fn monotonic(&self) -> Duration;
    fn status_suppressed(&mut self) {}
    /// Positive saved-content check for an unbound, explicitly prepared successor.
    fn prepared_scene_is_empty(&mut self) -> Result<bool> {
        Ok(false)
    }
    fn delay(&mut self, duration: Duration);
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NavigationCompletion {
    /// Composite verified-layout readiness; not a native render acknowledgement.
    Settled,
    /// No requested neighbor, or a guarded unchanged source after one attempt.
    NoMovement,
    /// Existing unsupported-layout heuristic; caller still supplies its settling wait.
    Legacy,
}

pub struct RealDevice {
    #[cfg(all(
        target_os = "linux",
        feature = "development-resident-bootstrap",
        feature = "development-input-diagnostics"
    ))]
    development_output: Option<crate::workflow::resident_output::development::NativeOutputBackend>,

    #[cfg(target_os = "linux")]
    resident_corner: TriggerCorner,
    #[cfg(target_os = "linux")]
    request: Option<NativeRequest>,
    status_style: Option<super::status_style::Lease>,
    status_journal: Option<super::status_style::Journal>,
    status_style_supported: bool,
    legacy_status_diagnostics: bool,
    status_wait_cancellation: super::status_style::WaitCancellation,
    #[cfg(target_os = "linux")]
    status_wait_input: Option<super::input_observer::InputObserver>,
    debug_dump: bool,
    clock: std::time::Instant,
    #[cfg(target_os = "linux")]
    history: super::native_history::NativeHistory,
    screenshot: Screenshot,
    status_screenshot: Screenshot,
    pen: Pen,
    keyboard: Keyboard,
    touch: Touch,
}

#[cfg(target_os = "linux")]
struct NativeNavigation<'a> {
    device: &'a mut RealDevice,
    input: Option<super::input_observer::InputObserver>,
}

#[cfg(target_os = "linux")]
impl super::navigation_completion::NavigationIo for NativeNavigation<'_> {
    fn observe(&mut self) -> Result<super::navigation_completion::Frame> {
        use super::native_page;
        use std::path::Path;
        let root = Path::new("/home/root/.local/share/remarkable/xochitl");
        let settings = Path::new("/home/root/.config/remarkable/xochitl.conf");
        let session = native_page::xochitl_session(Path::new("/proc"))?;
        let before = native_page::observed_navigation(root, settings, session.clone())?;
        let image = self.device.status_screenshot.take_image()?.to_luma8();
        anyhow::ensure!(
            native_page::xochitl_session(Path::new("/proc"))? == session,
            "Navigation session changed during capture"
        );
        let after = native_page::observed_navigation(root, settings, session)?;
        Ok(super::navigation_completion::Frame {
            before,
            after,
            image,
        })
    }
    fn swipe(
        &mut self,
        direction: NavigationDirection,
        orientation: remarkable_open_sdk::navigation::gesture::Orientation,
    ) -> Result<()> {
        // The successor observer and source capture have already overlapped
        // the retained request. Only the deliberate physical gesture is unobserved.
        self.device.finish_request_guard()?;
        XochitlIntegration::swipe_with_orientation(&mut self.device.touch, direction, orientation)
    }
    fn now(&self) -> Duration {
        self.device.clock.elapsed()
    }
    fn pace(&mut self, duration: Duration) {
        std::thread::sleep(duration);
    }
    fn begin_guard(&mut self) -> Result<()> {
        let owned = self.device.keyboard.owned_sysfs()?;
        self.input = Some(super::input_observer::InputObserver::new(
            TriggerCorner::LowerLeft,
            owned.as_deref(),
        )?);
        Ok(())
    }
    fn check_request(&mut self) -> Result<()> {
        self.device.check_request_guard()
    }
    fn guard(&mut self) -> Result<()> {
        self.device.check_request_guard()?;
        let input = self
            .input
            .as_mut()
            .context("Navigation input observer unavailable")?;
        anyhow::ensure!(
            input.poll()?.is_empty() && input.quiescent(),
            "Input cancelled navigation ownership"
        );
        Ok(())
    }
    fn end_guard(&mut self) {
        self.input = None;
    }
    fn finish_guard(&mut self, owner: &crate::workflow::history::Owner) -> Result<()> {
        self.device.check_request_guard()?;
        let input = self
            .input
            .take()
            .context("Missing navigation observer at handoff")?;
        let mut request = NativeRequest { input, pin: None };
        request.pin = Some(super::request_guard::RequestGuard::from_observed(
            owner.clone(),
            &mut request,
        )?);
        self.device.request = Some(request);
        Ok(())
    }
}

#[cfg(target_os = "linux")]
struct NativeRequest {
    input: super::input_observer::InputObserver,
    pin: Option<super::request_guard::RequestGuard<crate::workflow::history::Owner>>,
}
#[cfg(target_os = "linux")]
impl super::request_guard::RequestIo for NativeRequest {
    type Owner = crate::workflow::history::Owner;
    fn owner(&mut self) -> Result<Self::Owner> {
        use std::path::Path;
        let session = super::native_page::xochitl_session(Path::new("/proc"))?;
        super::native_page::observed_owner(
            Path::new("/home/root/.local/share/remarkable/xochitl"),
            Path::new("/home/root/.config/remarkable/xochitl.conf"),
            session,
        )
    }
    fn input_clear(&mut self) -> Result<()> {
        anyhow::ensure!(
            self.input.poll()?.is_empty() && self.input.quiescent(),
            "External input cancelled captured request"
        );
        Ok(())
    }
}
#[cfg(target_os = "linux")]
impl NativeRequest {
    fn new(keyboard: &mut Keyboard) -> Result<Self> {
        let owned_keyboard = keyboard.owned_sysfs()?;
        let mut request = Self {
            input: super::input_observer::InputObserver::new(
                TriggerCorner::LowerLeft,
                owned_keyboard.as_deref(),
            )?,
            pin: None,
        };
        request.pin = Some(super::request_guard::RequestGuard::begin(&mut request)?);
        Ok(request)
    }
    fn check(&mut self) -> Result<()> {
        let mut pin = self.pin.take().context("Request pin missing")?;
        let result = pin.check(self);
        self.pin = Some(pin);
        result
    }
}

#[cfg(target_os = "linux")]
struct NativeStatusObservation<'a>(&'a mut RealDevice);

#[cfg(target_os = "linux")]
impl super::capture_recovery::ObservationIo for NativeStatusObservation<'_> {
    type Owner = crate::workflow::history::Owner;
    type Frame = super::status_style::Observation;
    fn now(&self) -> Duration {
        self.0.clock.elapsed()
    }
    fn owner(&mut self) -> Result<Self::Owner> {
        let _timing = crate::measurement::Span::new("status.capture.owner_guard");
        use std::path::Path;
        let session = super::native_page::xochitl_session(Path::new("/proc"))?;
        super::native_page::observed_owner(
            Path::new("/home/root/.local/share/remarkable/xochitl"),
            Path::new("/home/root/.config/remarkable/xochitl.conf"),
            session,
        )
    }
    fn check_input(&mut self) -> Result<()> {
        super::status_style::StyleIo::check_wait(self.0)
    }
    fn capture(&mut self) -> Result<Self::Frame> {
        self.0.observe_status_once()
    }
}

#[cfg(target_os = "linux")]
struct NativeTriggerDismiss<'a> {
    device: &'a mut RealDevice,
    input: super::input_observer::InputObserver,
    observations: usize,
    owner_pin: Option<(super::status_style::Identity, Option<Vec<u8>>)>,
}

#[cfg(target_os = "linux")]
struct NativeTriggerObservation<'a, 'b>(&'a mut NativeTriggerDismiss<'b>);
#[cfg(target_os = "linux")]
impl super::capture_recovery::ObservationIo for NativeTriggerObservation<'_, '_> {
    type Owner = (super::status_style::Identity, Option<Vec<u8>>);
    type Frame = super::trigger_dismiss::Snapshot;
    fn now(&self) -> Duration {
        self.0.device.clock.elapsed()
    }
    fn owner(&mut self) -> Result<Self::Owner> {
        use std::{io::Read, path::Path};
        let root = Path::new("/home/root/.local/share/remarkable/xochitl");
        let owner = || {
            let session = super::native_page::xochitl_session(Path::new("/proc"))?;
            super::native_page::observed_owner(
                root,
                Path::new("/home/root/.config/remarkable/xochitl.conf"),
                session,
            )
        };
        let before = owner()?;
        let path = root
            .join(&before.document)
            .join(format!("{}.rm", before.page));
        let native = || -> Result<Option<Vec<u8>>> {
            match std::fs::symlink_metadata(&path) {
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
                Err(error) => return Err(error.into()),
                Ok(metadata) => anyhow::ensure!(
                    metadata.is_file() && metadata.len() <= 8 * 1024 * 1024,
                    "Unsupported trigger native page file"
                ),
            }
            let mut bytes = Vec::new();
            std::fs::File::open(&path)?
                .take(8 * 1024 * 1024 + 1)
                .read_to_end(&mut bytes)?;
            anyhow::ensure!(
                bytes.len() <= 8 * 1024 * 1024,
                "Trigger native page exceeds bound"
            );
            Ok(Some(bytes))
        };
        let bytes = native()?;
        anyhow::ensure!(
            owner()? == before,
            "Trigger owner changed during native read"
        );
        let current = (
            super::status_style::Identity {
                document: before.document,
                page: before.page,
                visit: before.visit,
                session: before.session,
            },
            bytes,
        );
        if let Some(pin) = &self.0.owner_pin {
            anyhow::ensure!(
                pin == &current,
                "Trigger original owner/native content changed"
            );
        } else {
            self.0.owner_pin = Some(current.clone());
        }
        Ok(current)
    }

    fn check_input(&mut self) -> Result<()> {
        super::trigger_dismiss::DismissIo::guard(self.0)
    }
    fn capture(&mut self) -> Result<Self::Frame> {
        let (identity, native) = self.owner()?;
        let image = self.0.device.status_screenshot.take_image()?.to_luma8();
        Ok(super::trigger_dismiss::Snapshot {
            identity,
            native,
            image,
        })
    }
}

#[cfg(target_os = "linux")]
impl super::trigger_dismiss::DismissIo for NativeTriggerDismiss<'_> {
    fn observe(&mut self, deadline: Duration) -> Result<super::trigger_dismiss::Snapshot> {
        let snapshot =
            super::capture_recovery::observe_until(&mut NativeTriggerObservation(self), deadline)?;
        let image = &snapshot.image;
        if self.device.debug_dump {
            let stage = if self.observations == 0 {
                "before"
            } else {
                "latest"
            };
            image.save(format!(
                "/tmp/reader-buddy-trigger-{}-{stage}.png",
                std::process::id()
            ))?;
        }
        self.observations += 1;
        Ok(snapshot)
    }
    fn guard(&mut self) -> Result<()> {
        self.device.status_wait_cancellation.check()?;
        anyhow::ensure!(
            self.input.poll()?.is_empty() && self.input.quiescent(),
            "Input cancelled trigger dismissal"
        );
        Ok(())
    }
    fn tap_once(&mut self, point: (i32, i32)) -> Result<()> {
        anyhow::ensure!(
            point == super::trigger_dismiss::OUTSIDE_POINT,
            "Unknown dismissal point"
        );
        anyhow::ensure!(
            super::native_page::verified_contract(
                super::DeviceModel::detect(),
                &std::fs::read_to_string("/etc/os-release")?
            ),
            "Unqualified trigger dismissal firmware/device"
        );
        let writer = self.device.touch.input_identity()?;
        self.input
            .begin_owned_touch(writer, self.device.touch.native_point(point))?;
        let down = self.device.touch.touch_start(point);
        if down.is_ok() {
            std::thread::sleep(Duration::from_millis(100));
        }
        // These execute even when the initial write partially failed.
        let release = self.device.touch.touch_stop();
        let rearm = self.input.finish_owned_touch();
        match (down.and(release), rearm) {
            (Err(error), Err(rearm)) => {
                Err(error.context(format!("Trigger touch observation also failed: {rearm:#}")))
            }
            (Err(error), _) | (_, Err(error)) => Err(error),
            (Ok(()), Ok(())) => Ok(()),
        }
    }
    fn now(&self) -> Duration {
        self.device.clock.elapsed()
    }
    fn pace(&mut self, duration: Duration) {
        std::thread::sleep(duration);
    }
}

fn require_reader_profile(machine: &[u8]) -> Result<()> {
    anyhow::ensure!(
        !matches!(machine, b"reMarkable 1.0" | b"reMarkable 1.0\n"),
        "The reMarkable 1 Reader capture and navigation profile is unqualified"
    );
    Ok(())
}

impl RealDevice {
    fn observe_status_once(&mut self) -> Result<super::status_style::Observation> {
        let _timing = crate::measurement::Span::new("status.observe");
        self.status_wait_cancellation.check()?;
        use super::{
            native_page,
            status_style::{Identity, Observation},
        };
        use std::{io::Read, path::Path};
        let root = Path::new("/home/root/.local/share/remarkable/xochitl");
        let settings = Path::new("/home/root/.config/remarkable/xochitl.conf");
        let session = native_page::xochitl_session(Path::new("/proc"))?;
        let owner = native_page::observed_owner(root, settings, session.clone())?;
        let image = self.status_screenshot.take_image()?.to_luma8();
        let mut bytes = Vec::new();
        std::fs::File::open(root.join(format!("{}.content", owner.document)))?
            .take(1024 * 1024 + 1)
            .read_to_end(&mut bytes)?;
        anyhow::ensure!(
            bytes.len() <= 1024 * 1024,
            "Status document metadata exceeds bound"
        );
        let content: serde_json::Value = serde_json::from_slice(&bytes)?;
        let preferences = serde_json::from_value(content["extraMetadata"].clone())?;
        let after_session = native_page::xochitl_session(Path::new("/proc"))?;
        anyhow::ensure!(
            after_session == session
                && native_page::observed_owner(root, settings, after_session)? == owner,
            "Page changed during status observation"
        );
        Ok(Observation {
            identity: Identity {
                document: owner.document,
                page: owner.page,
                visit: owner.visit,
                session: owner.session,
            },
            preferences,
            image,
        })
    }

    /// Explicit historical diagnostic opt-in. Normal Reader never enables status ink.
    pub fn current_tool_probe(corner: TriggerCorner, debug_dump: bool) -> Result<Self> {
        let mut device = Self::new(false, corner, debug_dump)?;
        device.legacy_status_diagnostics = true;
        Ok(device)
    }

    fn guard_current_input(&mut self, erasing: bool, points: &[(i32, i32)]) -> Result<()> {
        let _timing = crate::measurement::Span::new("status.path.guard");
        use crate::workflow::indicator::{BOTTOM, LEFT, RIGHT, TOP};
        anyhow::ensure!(
            !points.is_empty()
                && points
                    .iter()
                    .all(|&(x, y)| (LEFT + 8..=RIGHT - 8).contains(&x)
                        && (TOP + 8..=BOTTOM - 8).contains(&y)),
            "Current-tool input exceeds reserved status geometry"
        );
        use super::status_style::StyleIo;
        let lease = self
            .status_style
            .take()
            .context("Current-tool input requires a lease")?;
        let result = (|| {
            // begin_wait reuses an existing observer: pending events from the
            // provider/cadence interval must be checked before it is discarded.
            self.begin_wait()?;
            self.check_wait()?;
            if erasing {
                lease.verify_current_erasure(self)?;
            } else {
                lease.verify_current(self)?;
            }
            self.check_wait()
        })();
        self.status_style = Some(lease);
        self.status_wait_cancellation.record(result)?;
        // Retain descriptors, but authorize a narrowly identified owned source
        // only for the immediate injection/release interval. Other sources keep
        // every pending event; the same physical pen remains unattributable here.
        #[cfg(target_os = "linux")]
        {
            let result = (|| {
                let writer = self.pen.input_identity()?;
                self.status_wait_input
                    .as_mut()
                    .context("Status observer missing before injection")?
                    .begin_owned_pen(writer)
            })();
            self.status_wait_cancellation.record(result)?;
        }
        Ok(())
    }
    fn rearm_current_input(&mut self) -> Result<()> {
        let _timing = crate::measurement::Span::new("status.path.rearm");
        {
            use super::status_style::StyleIo;
            #[cfg(target_os = "linux")]
            if let Some(observer) = self.status_wait_input.as_mut() {
                if observer.has_owned_pen() {
                    let result = observer.finish_owned_pen();
                    self.status_wait_cancellation.record(result)?;
                }
            }
            self.begin_wait()?;
            self.check_wait()?;
        }
        Ok(())
    }
    fn inject_status_path(&mut self, points: &[(i32, i32)], erasing: bool) -> Result<()> {
        self.guard_current_input(erasing, points)?;
        let inject = |device: &mut Self| {
            let _timing = crate::measurement::Span::new("status.path.inject");
            if erasing {
                device.pen.erase_path_screen(points)
            } else {
                device.pen.draw_path_screen(points)
            }
        };
        super::status_style::guarded_injection(
            self,
            |device| &mut device.status_wait_cancellation,
            inject,
            Self::rearm_current_input,
        )
    }
    /// Read-only production pre-lease readiness, exposed for bounded diagnostic
    /// examples. This does not establish a lease or emit tool/pen input.
    pub fn ready_status_observation(&mut self) -> Result<Option<super::status_style::Observation>> {
        #[cfg(target_os = "linux")]
        {
            use super::{input_observer::InputObserver, status_style::StyleIo};
            // No device mutation occurs in this scope. Observe every input source,
            // including our devices; any activity invalidates the pending baseline.
            let mut input = InputObserver::new(TriggerCorner::LowerLeft, None)
                .context("Status readiness input observation failed")?;
            let started = std::time::Instant::now();
            let debug_dump = self.debug_dump;
            super::status_readiness::wait_ready(
                || self.observe(),
                || {
                    anyhow::ensure!(
                        input.poll()?.is_empty() && input.quiescent(),
                        "Input cancelled status readiness"
                    );
                    Ok(())
                },
                || started.elapsed(),
                std::thread::sleep,
                debug_dump,
            )
        }
        #[cfg(not(target_os = "linux"))]
        Ok(None)
    }

    pub fn new(no_draw: bool, corner: TriggerCorner, debug_dump: bool) -> Result<Self> {
        let machine = std::fs::read("/sys/devices/soc0/machine").unwrap_or_default();
        require_reader_profile(&machine)?;

        anyhow::ensure!(
            !std::path::Path::new("/var/cache/reader-buddy/status-style-recovery.json")
                .try_exists()?,
            "Unresolved status style recovery; deliberate recovery is required before Reader input"
        );
        if let Err(error) = std::fs::create_dir_all("/var/cache/reader-buddy") {
            log::warn!("Failed to create cache directory: {error}");
        }
        Ok(Self {
            #[cfg(target_os = "linux")]
            resident_corner: corner.clone(),
            #[cfg(all(
                target_os = "linux",
                feature = "development-resident-bootstrap",
                feature = "development-input-diagnostics"
            ))]
            development_output: None,

            #[cfg(target_os = "linux")]
            request: None,
            status_style: None,
            legacy_status_diagnostics: false,
            debug_dump,
            status_journal: None,
            status_wait_cancellation: super::status_style::WaitCancellation::default(),
            #[cfg(target_os = "linux")]
            status_wait_input: None,
            status_style_supported: !no_draw
                && std::fs::read_to_string("/etc/os-release").is_ok_and(|release| {
                    super::native_page::verified_contract(super::DeviceModel::detect(), &release)
                }),
            clock: std::time::Instant::now(),
            #[cfg(target_os = "linux")]
            history: super::native_history::NativeHistory::new(corner.clone()),
            screenshot: Screenshot::new()?,
            status_screenshot: Screenshot::new()?,
            #[cfg(target_os = "linux")]
            pen: Pen::try_new(no_draw)?,
            #[cfg(not(target_os = "linux"))]
            pen: Pen::new(no_draw),
            #[cfg(target_os = "linux")]
            keyboard: Keyboard::try_new(no_draw, false)?,
            #[cfg(not(target_os = "linux"))]
            keyboard: Keyboard::new(no_draw, false),
            #[cfg(target_os = "linux")]
            touch: Touch::try_new(no_draw, corner)?,
            #[cfg(not(target_os = "linux"))]
            touch: Touch::new(no_draw, corner),
        })
    }
}

impl DeviceBackend for RealDevice {
    #[cfg(all(
        target_os = "linux",
        feature = "development-resident-bootstrap",
        feature = "development-input-diagnostics"
    ))]
    fn configure_installed_resident_output(
        &mut self,
        pin: crate::workflow::resident_supervisor::recovery::activation::InstalledOutput,
    ) -> Result<TriggerCorner> {
        anyhow::ensure!(
            self.development_output.is_none(),
            "native output already selected"
        );
        self.development_output = Some(
            crate::workflow::resident_output::development::NativeOutputBackend::installed(
                pin,
                self.resident_corner.clone(),
            )?,
        );
        Ok(self.resident_corner.clone())
    }
    #[cfg(all(
        target_os = "linux",
        feature = "development-resident-bootstrap",
        feature = "development-input-diagnostics"
    ))]
    fn configure_development_resident_output(
        &mut self,
        plan: &std::path::Path,
    ) -> Result<Option<TriggerCorner>> {
        anyhow::ensure!(
            self.development_output.is_none(),
            "development output already selected"
        );
        let backend = crate::workflow::resident_output::development::NativeOutputBackend::load(
            plan,
            self.resident_corner.clone(),
        )?;
        let startup_corner = backend.startup_activation_corner();
        self.development_output = Some(backend);
        Ok(startup_corner)
    }
    #[cfg(target_os = "linux")]
    fn resident_output_backend(
        &mut self,
    ) -> Option<&mut dyn crate::workflow::resident_output::ResidentOutputBackend> {
        #[cfg(all(
            feature = "development-resident-bootstrap",
            feature = "development-input-diagnostics"
        ))]
        if let Some(backend) = self.development_output.as_mut() {
            return Some(backend);
        }
        None
    }

    fn acquisition_kind(&self) -> AcquisitionKind {
        AcquisitionKind::LegacyUnqualified
    }
    #[cfg(target_os = "linux")]
    fn history_snapshot(
        &mut self,
        expected: Option<&str>,
    ) -> Result<Option<crate::workflow::history::PageState>> {
        self.history.snapshot(&mut self.keyboard, expected)
    }
    #[cfg(target_os = "linux")]
    fn history_mutate(
        &mut self,
        command: crate::workflow::history::Command,
        expected: &str,
    ) -> Result<crate::workflow::history::PageState> {
        self.history.mutate(&mut self.keyboard, command, expected)
    }
    #[cfg(target_os = "linux")]
    fn history_discard(&mut self) {
        self.history.discard();
    }
    #[cfg(target_os = "linux")]
    fn wait_for_interactions(
        &mut self,
        timeout: Option<Duration>,
    ) -> Result<Vec<super::interaction::Interaction>> {
        self.history
            .wait(&mut self.keyboard, &mut self.touch, timeout)
    }
    #[cfg(target_os = "linux")]
    fn wait_for_interactions_with_progress(
        &mut self,
        timeout: Option<Duration>,
        progress: &mut dyn FnMut() -> Result<()>,
    ) -> Result<Vec<super::interaction::Interaction>> {
        self.history
            .wait_with_progress(&mut self.keyboard, &mut self.touch, timeout, progress)
    }
    fn check_request_guard(&mut self) -> Result<()> {
        self.status_wait_cancellation.check()?;
        #[cfg(target_os = "linux")]
        if let Some(request) = self.request.as_mut() {
            let result = request.check();
            self.status_wait_cancellation.record(result)?;
        }
        Ok(())
    }
    fn finish_request_guard(&mut self) -> Result<()> {
        self.check_request_guard()?;
        #[cfg(target_os = "linux")]
        {
            self.request = None;
        }
        Ok(())
    }
    fn capture(&mut self) -> Result<Frame> {
        self.check_request_guard()?;
        #[cfg(target_os = "linux")]
        if self.status_style_supported && self.request.is_none() {
            match NativeRequest::new(&mut self.keyboard) {
                Ok(request) => self.request = Some(request),
                Err(error) => {
                    self.status_wait_cancellation.latch();
                    return Err(error);
                }
            }
        }
        let result = self.screenshot.take_screenshot();
        self.status_wait_cancellation.record(result)?;
        self.check_request_guard()?;
        Ok(Frame {
            png: self.screenshot.get_image_data().to_vec(),
            details: Vec::new(),
        })
    }
    fn detail_images(&self) -> Result<Vec<String>> {
        self.screenshot.detail_images_base64()
    }
    fn wait_for_trigger(&mut self) -> Result<()> {
        self.touch.wait_for_trigger()
    }
    #[cfg(target_os = "linux")]
    fn wait_for_trigger_with_progress(
        &mut self,
        progress: &mut dyn FnMut() -> Result<()>,
    ) -> Result<()> {
        self.touch.wait_for_trigger_with_progress(progress)
    }
    #[cfg(target_os = "linux")]
    fn wait_for_resident_reader(
        &mut self,
        timestamp_release: bool,
        stock_blank_start: Option<bool>,
        history: bool,
        progress: &mut dyn FnMut() -> Result<()>,
    ) -> Result<super::request_input::ReleasedReaderInput> {
        self.wait_for_resident_activity(
            timestamp_release,
            stock_blank_start,
            history,
            &mut |idle| {
                progress()?;
                if let Some(input) = idle {
                    input.wait_for_input(super::request_input::INPUT_POLL_INTERVAL)?;
                }
                Ok(())
            },
        )
    }

    #[cfg(target_os = "linux")]
    fn wait_for_resident_activity(
        &mut self,
        timestamp_release: bool,
        stock_blank_start: Option<bool>,
        history: bool,
        progress: &mut super::request_input::ResidentProgress<'_>,
    ) -> Result<super::request_input::ReleasedReaderInput> {
        self.status_wait_cancellation.check()?;
        anyhow::ensure!(
            self.request.is_none() && self.status_style.is_none(),
            "Legacy request/style cannot cross resident activation"
        );
        self.history.discard();
        let blank_start = stock_blank_start.unwrap_or_else(|| {
            #[cfg(all(
                feature = "development-resident-bootstrap",
                feature = "development-input-diagnostics"
            ))]
            {
                self.development_output
                    .as_ref()
                    .is_some_and(|backend| backend.accepts_blank_start())
            }
            #[cfg(not(all(
                feature = "development-resident-bootstrap",
                feature = "development-input-diagnostics"
            )))]
            {
                false
            }
        });
        super::request_input::RequestInput::wait_released(
            self.resident_corner.clone(),
            blank_start,
            timestamp_release && blank_start,
            history,
            progress,
        )
    }
    fn prepare_reader_trigger(&mut self) -> Result<()> {
        let _timing = crate::measurement::Span::new("reader.trigger_dismiss");
        self.status_wait_cancellation.check()?;
        #[cfg(target_os = "linux")]
        let result = (|| {
            anyhow::ensure!(
                self.status_style.is_none(),
                "Trigger dismissal during active status lease"
            );
            let input = super::input_observer::InputObserver::new(TriggerCorner::LowerLeft, None)?;
            super::trigger_dismiss::dismiss(
                &mut NativeTriggerDismiss {
                    device: self,
                    input,
                    observations: 0,
                    owner_pin: None,
                },
                &mut super::status_style::WaitCancellation::default(),
            )
            .map(|_| ())
        })();
        #[cfg(not(target_os = "linux"))]
        let result = Err(anyhow::anyhow!(
            "Native trigger dismissal observation unavailable"
        ));
        self.status_wait_cancellation.record(result)
    }
    fn navigate(&mut self, direction: NavigationDirection) -> Result<NavigationCompletion> {
        #[cfg(not(target_os = "linux"))]
        let _ = direction;
        self.check_request_guard()?;
        let _timing = crate::measurement::Span::new("device.navigation");
        #[cfg(target_os = "linux")]
        self.history.other_edit();
        #[cfg(target_os = "linux")]
        if self.status_style_supported {
            let result = super::navigation_completion::navigate(
                &mut NativeNavigation {
                    device: self,
                    input: None,
                },
                direction,
            );
            if result.is_err() {
                self.status_wait_cancellation.latch();
            }
            return result;
        }
        Err(anyhow::anyhow!(
            "Navigation requires a supported current document orientation and source layout"
        ))
    }
    fn render_text(&mut self, text: &str) -> Result<()> {
        self.check_request_guard()?;
        let _timing = crate::measurement::Span::new("device.text_input");
        log::debug!(
            "timing_text run={} characters={}",
            crate::measurement::context(),
            text.chars().count()
        );
        #[cfg(target_os = "linux")]
        self.history.note_render(text);
        let result = self.keyboard.string_to_keypresses(text);
        self.status_wait_cancellation.record(result)?;
        self.check_request_guard()
    }
    fn body_mode(&mut self) -> Result<()> {
        self.check_request_guard()?;
        let _timing = crate::measurement::Span::new("device.body_mode");
        #[cfg(target_os = "linux")]
        self.history.other_edit();
        let result = self.keyboard.key_cmd_body();
        self.status_wait_cancellation.record(result)?;
        self.check_request_guard()
    }
    fn line(&mut self, from: (i32, i32), to: (i32, i32)) -> Result<()> {
        anyhow::ensure!(
            self.legacy_status_diagnostics,
            "Source status ink is retired"
        );
        self.inject_status_path(&[from, to], false)
    }
    fn erase(&mut self, from: (i32, i32), to: (i32, i32)) -> Result<()> {
        self.pen.erase_rectangle(from, to)
    }
    fn bitmap(&mut self, bitmap: &[Vec<bool>]) -> Result<()> {
        self.pen.draw_bitmap(bitmap)
    }
    fn progress(&mut self, message: Option<&str>) -> Result<()> {
        match message {
            Some(text) => self.keyboard.progress(text),
            None => self.keyboard.progress_end(),
        }
    }
    fn status_stroke(&mut self, stroke: crate::workflow::indicator::Stroke) -> Result<()> {
        anyhow::ensure!(
            self.legacy_status_diagnostics,
            "Source status ink is retired"
        );
        let _timing = crate::measurement::Span::new("status.stroke_input");
        log::debug!("Status stroke {stroke:?} at {:?}", self.clock.elapsed());
        let points = stroke.points();
        self.inject_status_path(&points, false)
    }
    fn status_style_begin(&mut self) -> Result<bool> {
        if !self.legacy_status_diagnostics {
            return Ok(false);
        }
        use super::status_style::{Journal, Lease, Recovery};
        let _timing = crate::measurement::Span::new("status.acquire");
        use std::path::Path;
        const RECORD: &str = "/var/cache/reader-buddy/status-style-recovery.json";
        if self.status_style.is_some() {
            return Ok(true);
        }
        if Path::new(RECORD).try_exists()? {
            match Recovery::read(Path::new(RECORD)) {
                Ok(record) => log::error!("Unresolved status style recovery for document {}; phase {:?}, original slot {}, grid {:?}, Fineliner {:?}; deliberate recovery required", record.identity.document, record.phase, record.original_slot, record.original_grid, record.original_fine.map(|(color,width)| (super::status_style::COLORS[color],width+1))),
                Err(error) => log::error!("Invalid or incomplete status style recovery record: {error}; deliberate recovery required"),
            }
            anyhow::bail!("Unresolved status style recovery; further tablet input stopped");
        }
        if !self.status_style_supported {
            return Ok(false);
        }
        let Some(observed) = self.ready_status_observation()? else {
            log::debug!("Status readiness unavailable; no lease or input");
            return Ok(false);
        };
        let prepared = Lease::prepare_current(observed, self.debug_dump)?;
        let Some(mut lease) = prepared else {
            return Ok(false);
        };
        self.status_journal = Some(Journal::create(Path::new(RECORD), &lease.recovery)?);
        let started = std::time::Instant::now();
        if let Err(error) = lease.acquire(self) {
            self.status_style = Some(lease);
            self.status_wait_cancellation.latch();
            return Err(error.context("Status acquisition failed; recovery record retained"));
        }
        log::info!("Status style acquired in {:?}", started.elapsed());
        self.status_style = Some(lease);
        self.rearm_current_input()?;
        Ok(true)
    }
    fn status_style_end(&mut self) -> Result<()> {
        let _timing = crate::measurement::Span::new("status.restore");
        if self.status_style.is_some() {
            self.rearm_current_input()?;
        }
        let Some(mut lease) = self.status_style.take() else {
            return Ok(());
        };
        let started = std::time::Instant::now();
        let restored = if lease.cleanup_pending() {
            lease.finish_cleanup(self)
        } else {
            lease.restore(self)
        };
        if let Err(error) = restored {
            self.status_style = Some(lease);
            return Err(
                error.context("Status preference restoration failed; further input stopped")
            );
        }
        {
            use super::status_style::StyleIo;
            if let Err(error) = self.check_wait() {
                self.status_style = Some(lease);
                return Err(error);
            }
        }
        self.status_journal
            .take()
            .context("Missing owned recovery journal")?
            .finish()?;
        #[cfg(target_os = "linux")]
        {
            self.status_wait_input = None;
        }
        log::info!("Status style restored in {:?}", started.elapsed());
        Ok(())
    }
    fn status_clear(&mut self, strokes: &[crate::workflow::indicator::Stroke]) -> Result<()> {
        anyhow::ensure!(
            self.legacy_status_diagnostics,
            "Source status ink is retired"
        );
        let _timing = crate::measurement::Span::new("status.cleanup");
        let mut lease = self
            .status_style
            .take()
            .context("Cleanup requires owned style lease")?;
        let started = std::time::Instant::now();
        let restored = {
            let _timing = crate::measurement::Span::new("status.cleanup.restore_tools");
            lease.prepare_cleanup(self)
        };
        self.status_style = Some(lease);
        restored.context("Restore original tools before status cleanup")?;
        log::info!(
            "Status tools restored before erasure in {:?}",
            started.elapsed()
        );
        log::debug!("Clearing {} owned status paths", strokes.len());
        let _erasure_timing = crate::measurement::Span::new("status.cleanup.erase_and_verify");
        for stroke in strokes {
            let points = stroke.points();
            self.inject_status_path(&points, true)?;
        }
        std::thread::sleep(Duration::from_millis(100));
        let clean = self.status_screenshot.take_image()?;
        anyhow::ensure!(
            crate::workflow::indicator::eligible(&clean),
            "Native status cleanup left marks or the corner changed; further input stopped"
        );
        Ok(())
    }
    fn monotonic(&self) -> Duration {
        self.clock.elapsed()
    }
    fn status_suppressed(&mut self) {
        log::debug!("Status mark suppressed: occupied, unsupported, or unknown state");
    }
    #[cfg(target_os = "linux")]
    fn prepared_scene_is_empty(&mut self) -> Result<bool> {
        use super::request_guard::RequestIo;
        let request = self.request.as_mut().context("No guarded Reader page")?;
        request.check()?;
        let owner = request.owner()?;
        let empty = super::native_page::prepared_scene_is_empty(
            std::path::Path::new("/home/root/.local/share/remarkable/xochitl"),
            &owner,
        );
        request.check()?;
        Ok(empty.unwrap_or_else(|error| {
            log::debug!("Prepared blank page unavailable: {error:#}");
            false
        }))
    }
    fn delay(&mut self, duration: Duration) {
        std::thread::sleep(duration);
    }
}

impl super::status_style::StyleIo for RealDevice {
    fn monotonic(&self) -> Duration {
        self.clock.elapsed()
    }
    fn pace(&mut self, duration: Duration) {
        std::thread::sleep(duration);
    }
    fn begin_wait(&mut self) -> Result<()> {
        self.status_wait_cancellation.check()?;
        #[cfg(target_os = "linux")]
        {
            if self.status_wait_input.is_some() {
                return self.check_wait();
            }
            match super::input_observer::InputObserver::new(TriggerCorner::LowerLeft, None) {
                Ok(input) => {
                    self.status_wait_input = Some(input);
                    Ok(())
                }
                Err(error) => self.status_wait_cancellation.record(Err(error)),
            }
        }
        #[cfg(not(target_os = "linux"))]
        self.status_wait_cancellation.record(Err(anyhow::anyhow!(
            "Native status input observation unavailable"
        )))
    }
    fn check_wait(&mut self) -> Result<()> {
        let _timing = crate::measurement::Span::new("status.input_guard");
        self.status_wait_cancellation.check()?;
        #[cfg(target_os = "linux")]
        {
            let result = (|| {
                let input = self
                    .status_wait_input
                    .as_mut()
                    .context("Status wait observer missing")?;
                anyhow::ensure!(
                    input.poll()?.is_empty() && input.quiescent(),
                    "Input cancelled status transition"
                );
                Ok(())
            })();
            self.status_wait_cancellation.record(result)
        }
        #[cfg(not(target_os = "linux"))]
        self.status_wait_cancellation.record(Err(anyhow::anyhow!(
            "Native status input observation unavailable"
        )))
    }
    fn end_wait(&mut self) {
        // Preserve pending events across the entire current-tool lease.
    }
    fn checkpoint(&mut self, record: &super::status_style::Recovery) -> Result<()> {
        let _timing = crate::measurement::Span::new("status.checkpoint");
        self.status_journal
            .as_mut()
            .context("Missing owned recovery journal")?
            .append(record)
    }
    fn observe(&mut self) -> Result<super::status_style::Observation> {
        #[cfg(target_os = "linux")]
        if self.status_wait_input.is_some() {
            let result = super::capture_recovery::observe(&mut NativeStatusObservation(self));
            if result.is_err() {
                self.status_wait_cancellation.latch();
            }
            return result;
        }
        // No established observer means no recovery, including early prelease
        // observations. Never create/reset an observer to qualify a retry.
        self.observe_status_once()
    }
    fn press(&mut self, _: (u32, u32)) -> Result<()> {
        anyhow::bail!("Native status leases forbid menu input")
    }
}

#[cfg(test)]
mod tests {
    use super::require_reader_profile;

    #[test]
    fn rm1_requires_its_own_reader_profile() {
        for machine in [b"reMarkable 1.0".as_slice(), b"reMarkable 1.0\n"] {
            let error = require_reader_profile(machine).unwrap_err();
            assert!(error.to_string().contains("reMarkable 1 Reader"));
        }
        for machine in [
            b"reMarkable2 1.0\n".as_slice(),
            b"ferrari 1.0\n",
            b"reMarkable 1.01\n",
            b"",
        ] {
            require_reader_profile(machine).unwrap();
        }
    }
}
