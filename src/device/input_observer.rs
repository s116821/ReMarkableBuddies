//! Read-only input ownership observation. No input grab, injection or device
//! name based exclusion; caller supplies the exact owned uinput sysfs path.
mod rm1;
#[cfg(feature = "development-rm1-observation")]
mod rm1_buttons;

use super::{
    contact_frames::{ContactFrames, Observation, Slot},
    interaction::{Contact, ContactReducer, Interaction},
    touch::TriggerCorner,
    DeviceModel,
};
use anyhow::{ensure, Context, Result};
use evdev::{raw_stream::RawDevice, AbsoluteAxisCode, EventType, MiscCode, SynchronizationCode};
use std::{
    collections::BTreeMap,
    fs::{self, OpenOptions},
    os::{
        fd::{AsFd, AsRawFd, BorrowedFd},
        unix::fs::{FileTypeExt, MetadataExt, OpenOptionsExt},
    },
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

// Linux input.h EVIOCGMTSLOTS(len): first i32 is the requested MT axis,
// remaining i32 values receive every kernel slot's state.
nix::ioctl_read_buf!(mt_slots, b'E', 0x0a, i32);
// Linux input.h EVIOCSCLOCKID chooses the timestamp clock for this open client.
nix::ioctl_write_ptr!(set_event_clock, b'E', 0xa0, nix::libc::c_int);

#[derive(Clone, Debug, PartialEq, Eq)]
struct Identity {
    inode: u64,
    device: u64,
    sysfs: PathBuf,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct DescriptorIdentity {
    inode: u64,
    device: u64,
}

pub(super) fn descriptor_identity(fd: BorrowedFd<'_>) -> Result<DescriptorIdentity> {
    // A duplicate of the live descriptor gives File::metadata (fstat), not a
    // pathname lookup. Closing this duplicate does not close the original reader.
    let metadata = fs::File::from(fd.try_clone_to_owned()?).metadata()?;
    ensure!(
        metadata.file_type().is_char_device(),
        "Input descriptor is not a character device"
    );
    Ok(DescriptorIdentity {
        inode: metadata.ino(),
        device: metadata.rdev(),
    })
}

#[derive(Clone, Copy)]
struct OwnedPen {
    index: usize,
    writer: DescriptorIdentity,
    started: Duration,
}

struct OwnedTouch {
    window: OwnedPen,
    point: (i32, i32),
    decoder: ContactFrames,
}

fn inventory() -> Result<BTreeMap<PathBuf, Identity>> {
    let mut result = BTreeMap::new();
    for entry in fs::read_dir("/dev/input")? {
        let entry = entry?;
        let name = entry.file_name();
        let Some(name) = name.to_str() else { continue };
        if !name
            .strip_prefix("event")
            .is_some_and(|n| !n.is_empty() && n.bytes().all(|c| c.is_ascii_digit()))
        {
            continue;
        }
        let metadata = entry.metadata()?;
        result.insert(
            entry.path(),
            Identity {
                inode: metadata.ino(),
                device: metadata.rdev(),
                sysfs: fs::canonicalize(Path::new("/sys/class/input").join(name).join("device"))?,
            },
        );
    }
    ensure!(!result.is_empty(), "No native input devices");
    Ok(result)
}

fn seed(device: &RawDevice, model: DeviceModel) -> Result<ContactFrames> {
    Ok(seed_retained(device, model, None)?.0)
}

fn seed_retained(
    device: &RawDevice,
    model: DeviceModel,
    mut retained: Option<&mut Vec<u8>>,
) -> Result<(ContactFrames, (i32, i32, i32))> {
    let axes = device.get_abs_state()?;
    if model == DeviceModel::Remarkable1 {
        rm1::validate_controller(
            descriptor_identity(device.as_fd())?.device,
            device.name(),
            device
                .supported_events()
                .contains(EventType::SYNCHRONIZATION),
            &axes,
        )?;
    }
    let axis = axes[AbsoluteAxisCode::ABS_MT_SLOT.0 as usize];
    ensure!(
        axis.minimum == 0 && (0..super::contact_frames::MAX_SLOTS as i32).contains(&axis.maximum),
        "Unsupported touch slot range {}..{}",
        axis.minimum,
        axis.maximum
    );
    let count = axis.maximum as usize + 1;
    if let Some(bytes) = retained.as_mut() {
        for value in [
            axis.value,
            axis.minimum,
            axis.maximum,
            axis.fuzz,
            axis.flat,
            axis.resolution,
        ] {
            bytes.extend_from_slice(&value.to_le_bytes());
        }
        ensure!(24 + 4 * (count + 1) * 4 <= 1024, "Raw seed cap");
    }
    let mut read_axis = |code: i32| -> Result<Vec<i32>> {
        let mut values = vec![0i32; count + 1];
        values[0] = code;
        // SAFETY: owned live fd; ioctl writes at most the supplied initialized
        // i32 slice. nix constructs the architecture-specific request length.
        let result = unsafe { mt_slots(device.as_raw_fd(), &mut values) };
        if let Some(bytes) = retained.as_mut() {
            for value in &values {
                bytes.extend_from_slice(&value.to_le_bytes());
            }
        }
        result?;
        Ok(values[1..].to_vec())
    };
    let ids = read_axis(57)?;
    ensure!(
        ids.iter().all(|id| *id >= -1),
        "Invalid initial tracking ID"
    );
    let xs = read_axis(53)?;
    let ys = read_axis(54)?;
    if model == DeviceModel::Remarkable1 {
        rm1::validate_seed(&ids, &xs, &ys)?;
    }
    ensure!(
        ids == read_axis(57)?,
        "Contacts changed during initial snapshot"
    );
    let initial = (axis.value, xs[0], ys[0]);
    let slots = ids
        .iter()
        .zip(xs)
        .zip(ys)
        .map(|((&id, x), y)| Slot {
            tracking: (id >= 0).then_some(id),
            x: Some(x),
            y: Some(y),
        })
        .collect();
    Ok((
        ContactFrames::seeded(slots, usize::try_from(axis.value)?)
            .context("Incomplete initial touch state")?,
        initial,
    ))
}

// A matching key, contact, or loss packet still goes through the observer.
pub(super) fn resident_passive_event(kind: u16, code: u16) -> bool {
    let kind = EventType(kind);
    matches!(kind, EventType::LED | EventType::SOUND | EventType::REPEAT)
        || (kind == EventType::MISC && MiscCode(code) == MiscCode::MSC_TIMESTAMP)
}

struct Source {
    device: RawDevice,
    touch: bool,
    identity: Identity,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum GestureClock {
    Unavailable,
    FirstEvent,
    Ready,
    LostAtSetup,
}

pub struct InputObserver {
    sources: Vec<Source>,
    inventory: BTreeMap<PathBuf, Identity>,
    frames: ContactFrames,
    reducer: ContactReducer,
    model: DeviceModel,
    clock: Instant,
    gesture_clock: GestureClock,
    reader_corner: Option<TriggerCorner>,
    reader_release_second: Option<u64>,
    lost: bool,
    initial_key: bool,
    initial_touch: bool,
    reader_repeat: Option<ReaderRepeat>,
    owned_pen: Option<OwnedPen>,
    owned_touch: Option<OwnedTouch>,
    #[cfg(feature = "development-input-diagnostics")]
    pub(super) raw_evidence: Option<super::tap_echo_raw::Evidence>,
    #[cfg(test)]
    scripted_polls: Option<std::collections::VecDeque<Result<Vec<Interaction>>>>,
    #[cfg(test)]
    replay: Option<Replay>,
}

/// Only an already released Reader request can consume a second corner press.
/// Check every complete frame, including a press and lift read in one batch.
struct ReaderRepeat {
    corner: TriggerCorner,
    held: Option<(u8, i32)>,
    down_hint: bool,
    since_swipe_check: bool,
}

impl ReaderRepeat {
    fn accepts(&mut self, contacts: &[Contact]) -> bool {
        let down_hint = std::mem::take(&mut self.down_hint);
        match contacts {
            [] => {
                self.held = None;
                !down_hint
            }
            [finger] if self.corner.contains(finger.x, finger.y) => {
                self.since_swipe_check = true;
                let id = (finger.slot, finger.tracking);
                *self.held.get_or_insert(id) == id
            }
            _ => false,
        }
    }
}

// Replace only OS reads for Linux regression tests. Raw event decoding,
// window completion, observer loss and the caller's cancellation remain real.
#[cfg(test)]
#[derive(Default)]
struct Replay {
    batches: Vec<(bool, Vec<super::owned_pen_window::Event>)>,
    next_touch: Option<Vec<super::owned_pen_window::Event>>,
    pen: std::collections::VecDeque<Vec<super::owned_pen_window::Event>>,
}

impl InputObserver {
    /// Mutation guards cannot wait for a gesture to qualify or be released.
    /// Even an unfinished contact frame means the cursor is no longer owned.
    pub fn quiescent(&self) -> bool {
        self.owned_pen.is_none() && self.owned_touch.is_none() && self.quiescent_state()
    }

    /// After a successful request poll, report whether a touch frame is pending
    /// and whether the last complete frame contains a contact.
    pub(super) fn nonquiet_touch_frame(&self) -> Option<(bool, bool)> {
        if self.reader_repeat_down() && self.frames.ready_for_timer() {
            return None;
        }
        (!self.quiescent()).then(|| {
            (
                !self.frames.ready_for_timer(),
                self.frames
                    .contacts()
                    .is_some_and(|contacts| !contacts.is_empty()),
            )
        })
    }

    fn quiescent_state(&self) -> bool {
        !self.lost
            && !self.initial_key
            && !self.initial_touch
            && self.frames.ready_for_timer()
            && self
                .frames
                .contacts()
                .is_some_and(|contacts| contacts.is_empty())
    }

    pub(super) fn follow_reader(&mut self, corner: TriggerCorner) {
        self.reader_repeat.get_or_insert(ReaderRepeat {
            corner,
            held: None,
            down_hint: false,
            since_swipe_check: false,
        });
    }

    pub(super) fn continue_request(&mut self, previous: &Self) {
        self.reader_repeat = previous.reader_repeat.as_ref().map(|repeat| ReaderRepeat {
            corner: repeat.corner.clone(),
            since_swipe_check: repeat.since_swipe_check,
            // The new descriptor's snapshot can predate the last old poll.
            // Validate its own seed, then track lifts and presses in order.
            held: None,
            down_hint: false,
        });
    }

    pub(super) fn reader_repeat_down(&self) -> bool {
        self.reader_repeat
            .as_ref()
            .is_some_and(|r| r.held.is_some())
    }

    #[cfg(feature = "installed-resident-output")]
    pub(super) fn take_reader_repeat(&mut self) -> bool {
        self.reader_repeat
            .as_mut()
            .is_some_and(|repeat| std::mem::take(&mut repeat.since_swipe_check))
    }

    pub(crate) fn wait_for_input(&self, timeout: Duration) -> Result<()> {
        self.wait_for_activity(timeout, None).map(|_| ())
    }

    pub(crate) fn wait_for_activity(
        &self,
        timeout: Duration,
        visit: Option<BorrowedFd<'_>>,
    ) -> Result<bool> {
        use nix::poll::{poll, PollFd, PollFlags, PollTimeout};
        let mut fds = self
            .sources
            .iter()
            .map(|source| PollFd::new(source.device.as_fd(), PollFlags::POLLIN))
            .collect::<Vec<_>>();
        if let Some(fd) = visit {
            fds.push(PollFd::new(fd, PollFlags::POLLIN));
        }
        match poll(&mut fds, PollTimeout::try_from(timeout)?) {
            Ok(ready) => Ok(ready > 0),
            Err(nix::errno::Errno::EINTR) => Ok(false),
            Err(error) => Err(error.into()),
        }
    }

    pub fn new(corner: TriggerCorner, owned_sysfs: Option<&Path>) -> Result<Self> {
        Self::open(corner, owned_sysfs, false)
    }

    /// Report slot bounds and the selected slot from the same read-only observer.
    pub fn touch_slots(&self) -> Result<(i32, i32, i32)> {
        let source = self
            .sources
            .iter()
            .find(|s| s.touch)
            .context("Touch device missing")?;
        let slot = source.device.get_abs_state()?[AbsoluteAxisCode::ABS_MT_SLOT.0 as usize];
        Ok((slot.minimum, slot.maximum, slot.value))
    }

    pub(super) fn open(
        corner: TriggerCorner,
        owned_sysfs: Option<&Path>,
        timestamp_release: bool,
    ) -> Result<Self> {
        let model = DeviceModel::detect();
        let touch_path = match model {
            DeviceModel::Remarkable1 => {
                super::require_rm1_profile()?;
                ensure!(
                    owned_sysfs.is_none(),
                    "RM1 observation cannot exclude input"
                );
                Path::new("/dev/input/event2")
            }
            DeviceModel::Remarkable2 => Path::new("/dev/input/event2"),
            DeviceModel::RemarkablePaperPro => Path::new("/dev/input/event3"),
            DeviceModel::Unknown => anyhow::bail!("Unknown input geometry"),
        };
        let inventory_before = inventory()?;
        let owned = owned_sysfs.map(fs::canonicalize).transpose()?;
        let mut sources = Vec::new();
        let mut frames = None;
        let mut initial_key = false;
        let mut initial_touch = false;
        let mut gesture_clock = GestureClock::Unavailable;
        for (path, identity) in &inventory_before {
            if owned.as_ref() == Some(&identity.sysfs) {
                ensure!(path != touch_path, "Cannot exclude the touch device");
                continue;
            }
            let file = OpenOptions::new()
                .read(true)
                .custom_flags(nix::libc::O_NONBLOCK)
                .open(path)?;
            let touch = path == touch_path;
            // Select this descriptor's clock before seeding or reading events.
            // The RM1 diagnostic requires BOOTTIME so a wall-clock adjustment
            // cannot qualify a short hold. Preserve the other models' fallback.
            if touch && (timestamp_release || model == DeviceModel::Remarkable1) {
                match unsafe { set_event_clock(file.as_raw_fd(), &nix::libc::CLOCK_BOOTTIME) } {
                    Ok(_) => gesture_clock = GestureClock::FirstEvent,
                    Err(error) if model == DeviceModel::Remarkable1 => {
                        return Err(error).context("RM1 touch observation requires CLOCK_BOOTTIME");
                    }
                    Err(_) => {}
                }
            }
            let device = RawDevice::from_fd(file.into())?;
            if touch {
                let state = seed(&device, model)?;
                initial_touch = !state.contacts().context("Unknown touch state")?.is_empty();
                frames = Some(state);
            } else {
                initial_key |= device.get_key_state()?.iter().next().is_some();
            }
            let opened = descriptor_identity(device.as_fd())?;
            ensure!(
                opened.inode == identity.inode && opened.device == identity.device,
                "Opened input descriptor changed"
            );
            sources.push(Source {
                device,
                touch,
                identity: identity.clone(),
            });
        }
        ensure!(
            inventory_before == inventory()?,
            "Input devices changed while opening observer"
        );
        Ok(Self {
            sources,
            inventory: inventory_before,
            frames: frames.context("Touch device missing")?,
            reducer: ContactReducer::new(corner),
            model,
            clock: Instant::now(),
            gesture_clock,
            reader_corner: None,
            reader_release_second: None,
            lost: false,
            initial_key,
            initial_touch,
            reader_repeat: None,
            owned_pen: None,
            owned_touch: None,
            #[cfg(feature = "development-input-diagnostics")]
            raw_evidence: None,
            #[cfg(test)]
            scripted_polls: None,
            #[cfg(test)]
            replay: None,
        })
    }

    fn transform(model: DeviceModel, mut contacts: Vec<Contact>) -> Vec<Contact> {
        if model == DeviceModel::Remarkable1 {
            // The validated controller already uses the virtual grid, inverted
            // on both axes. Keep stored frames raw for timer and repeat checks.
            for contact in &mut contacts {
                contact.x = rm1::MAX_X - contact.x;
                contact.y = rm1::MAX_Y - contact.y;
            }
            return contacts;
        }
        let (width, height) = match model {
            DeviceModel::RemarkablePaperPro => (2065, 2833),
            _ => (1404, 1872),
        };
        for c in &mut contacts {
            c.x = (i64::from(c.x) * 768 / width) as i32;
            c.y = (i64::from(c.y) * 1024 / height) as i32;
            if model == DeviceModel::Remarkable2 {
                c.y = 1024 - c.y;
            }
        }
        contacts
    }

    pub(super) fn enable_blank_start(&mut self) {
        self.reducer.enable_blank_start();
    }

    pub(super) fn listen_for_reader(&mut self, corner: TriggerCorner) {
        self.reader_corner = Some(corner);
        self.reducer.enable_corner_hold_logging();
    }

    pub(super) fn reader_release_second(&self) -> Option<u64> {
        self.reader_release_second
    }

    pub(super) fn lost_initial_clock_frame(&self) -> bool {
        self.lost && self.gesture_clock == GestureClock::LostAtSetup
    }

    /// Call frequently, including while waiting for persistence. A failed poll
    /// permanently invalidates this observer and the caller's saved history.
    /// Process every Invalidated event before considering any action returned
    /// in the same batch: separate input devices have no shared event order.
    pub fn poll(&mut self) -> Result<Vec<Interaction>> {
        self.poll_observer(false)
    }

    pub(super) fn poll_request(&mut self) -> Result<Vec<Interaction>> {
        let events = self.poll_observer(true)?;
        // A nonblocking read can end between the contact and SYN_REPORT.
        // Take one more ready batch before judging a possible corner repeat.
        // A still-incomplete frame remains nonquiet for the request guard.
        if events.is_empty() && self.reader_repeat.is_some() && !self.frames.ready_for_timer() {
            return self.poll_observer(true);
        }
        Ok(events)
    }

    fn poll_observer(&mut self, resident_request: bool) -> Result<Vec<Interaction>> {
        self.reader_release_second = None;
        if self.lost {
            anyhow::bail!("Native input observer permanently lost; recreate before waiting");
        }
        let result = if self.owned_pen.is_some() || self.owned_touch.is_some() {
            Err(anyhow::anyhow!("Input observer is inside owned pen window"))
        } else {
            self.poll_inner(resident_request)
        };
        if result.is_err() {
            self.lost = true;
            self.reducer.cancel();
        }
        result
    }

    pub(super) fn begin_owned_pen(&mut self, writer: DescriptorIdentity) -> Result<()> {
        let result = (|| {
            ensure!(
                self.poll()?.is_empty() && self.quiescent(),
                "Input before owned pen window"
            );
            let indices: Vec<_> = self
                .sources
                .iter()
                .enumerate()
                .filter_map(|(index, source)| {
                    (!source.touch
                        && source.identity.inode == writer.inode
                        && source.identity.device == writer.device)
                        .then_some(index)
                })
                .collect();
            ensure!(
                indices.len() == 1,
                "Pen writer does not identify one observed source"
            );
            let index = indices[0];
            ensure!(
                descriptor_identity(self.sources[index].device.as_fd())? == writer,
                "Pen reader/writer descriptor mismatch"
            );
            self.owned_pen = Some(OwnedPen {
                index,
                writer,
                started: self.clock.elapsed(),
            });
            Ok(())
        })();
        if result.is_err() {
            self.lost = true;
            self.reducer.cancel();
        }
        result
    }

    pub(super) fn has_owned_pen(&self) -> bool {
        self.owned_pen.is_some()
    }

    pub(super) fn finish_owned_pen(&mut self) -> Result<()> {
        let window = self.owned_pen.context("No owned pen window")?;
        let result = super::owned_pen_window::finish(
            &mut WindowAdapter {
                observer: self,
                window,
                touch: false,
                resident_request: false,
            },
            window.started,
        );
        self.owned_pen = None;
        if result.is_err() {
            self.lost = true;
            self.reducer.cancel();
        }
        result
    }

    pub(super) fn begin_owned_touch(
        &mut self,
        writer: DescriptorIdentity,
        point: (i32, i32),
    ) -> Result<()> {
        self.begin_owned_touch_with_policy(writer, point, false)
    }

    #[cfg(feature = "installed-resident-output")]
    pub(super) fn begin_owned_swipe(
        &mut self,
        writer: DescriptorIdentity,
        point: (i32, i32),
    ) -> Result<()> {
        self.begin_owned_touch_with_policy(writer, point, true)
    }

    fn begin_owned_touch_with_policy(
        &mut self,
        writer: DescriptorIdentity,
        point: (i32, i32),
        resident_request: bool,
    ) -> Result<()> {
        let result = (|| {
            // RequestInput has already polled at the swipe boundary, where a
            // repeat can still wait for release without losing the observer.
            if !resident_request {
                ensure!(self.poll()?.is_empty(), "Input before owned touch window");
            }
            ensure!(self.quiescent(), "Input before owned touch window");
            let indices: Vec<_> = self
                .sources
                .iter()
                .enumerate()
                .filter_map(|(index, source)| {
                    (source.touch
                        && source.identity.inode == writer.inode
                        && source.identity.device == writer.device)
                        .then_some(index)
                })
                .collect();
            ensure!(
                indices.len() == 1,
                "Touch writer does not identify one observed source"
            );
            let index = indices[0];
            ensure!(
                descriptor_identity(self.sources[index].device.as_fd())? == writer,
                "Touch reader/writer descriptor mismatch"
            );
            #[allow(unused_mut)]
            let mut decoder = self.frames.clone();
            #[cfg(feature = "development-input-diagnostics")]
            if let Some(evidence) = self.raw_evidence.as_mut() {
                evidence.source = Some((writer.inode, writer.device));
                let (fresh, initial) = seed_retained(
                    &self.sources[index].device,
                    self.model,
                    Some(&mut evidence.seed),
                )?;
                evidence.seed_point = Some(initial);
                let fresh = super::tap_echo_raw::fresh_decoder(point, fresh, initial)?;
                ensure!(
                    descriptor_identity(self.sources[index].device.as_fd())? == writer,
                    "Diagnostic reader changed during seed"
                );
                decoder = fresh;
                evidence.active = true;
            }
            self.owned_touch = Some(OwnedTouch {
                window: OwnedPen {
                    index,
                    writer,
                    started: self.clock.elapsed(),
                },
                point,
                decoder,
            });
            Ok(())
        })();
        if result.is_err() {
            self.lost = true;
            self.reducer.cancel();
        }
        result
    }

    pub(super) fn finish_owned_touch(&mut self) -> Result<()> {
        let mut owned = self.owned_touch.take().context("No owned touch window")?;
        let result = super::owned_touch_window::finish(
            &mut WindowAdapter {
                observer: self,
                window: owned.window,
                touch: true,
                resident_request: false,
            },
            owned.window.started,
            owned.point,
            &mut owned.decoder,
        );
        if result.is_err() {
            self.lost = true;
            self.reducer.cancel();
        }
        result
    }

    #[cfg(feature = "installed-resident-output")]
    pub(super) fn abandon_unstarted_swipe(&mut self) -> Result<()> {
        self.owned_touch.take().context("No owned swipe window")?;
        Ok(())
    }

    #[cfg(feature = "installed-resident-output")]
    pub(super) fn finish_owned_swipe(
        &mut self,
        points: &[(i32, i32)],
        tracking: i32,
    ) -> Result<()> {
        let mut owned = self.owned_touch.take().context("No owned swipe window")?;
        let result = super::owned_touch_window::finish_swipe(
            &mut WindowAdapter {
                observer: self,
                window: owned.window,
                touch: true,
                resident_request: true,
            },
            owned.window.started,
            points,
            tracking,
            &mut owned.decoder,
        );
        if result.is_err() {
            self.lost = true;
            self.reducer.cancel();
        }
        result
    }

    fn poll_inner(&mut self, resident_request: bool) -> Result<Vec<Interaction>> {
        #[cfg(test)]
        if let Some(polls) = self.scripted_polls.as_mut() {
            return polls.pop_front().expect("unexpected diagnostic poll");
        }
        let mut output = Vec::new();
        if std::mem::take(&mut self.initial_touch) {
            let contacts = self
                .frames
                .contacts()
                .context("Unknown initial touch state")?;
            if self.reader_repeat.is_some() {
                // The previous request observer covered this descriptor handoff.
                self.reduce_frame(contacts, None, &mut output);
            } else {
                self.reducer
                    .frame(&Self::transform(self.model, contacts), self.clock.elapsed());
                // The snapshot does not tell us where this contact began.
                self.reducer.discard_seeded_corner_hold();
                output.push(self.reducer.cancel());
            }
        }
        if std::mem::take(&mut self.initial_key) {
            output.push(self.reducer.cancel());
        }
        #[cfg(test)]
        if let Some(replay) = self.replay.as_mut() {
            let batches = std::mem::take(&mut replay.batches);
            if let Some(next) = replay.next_touch.take() {
                replay.batches.push((true, next));
            }
            for (touch, events) in batches {
                self.feed_events(
                    touch,
                    resident_request,
                    events.into_iter().map(|event| (event, None)),
                    &mut output,
                )?;
            }
            self.finish_poll(&mut output)?;
            return Ok(output);
        }
        ensure!(self.inventory == inventory()?, "Input device set changed");
        for index in 0..self.sources.len() {
            let source = &mut self.sources[index];
            let events: Vec<_> = match source.device.fetch_events() {
                Ok(events) => events.collect(),
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => continue,
                Err(e) => return Err(e.into()),
            };
            #[cfg(feature = "development-input-diagnostics")]
            if source.touch {
                if let Some(evidence) = self.raw_evidence.as_mut().filter(|e| e.active) {
                    evidence.capture(2, &events)?;
                }
            }
            ensure!(events.len() <= 8192, "Input observer event limit");
            let touch = source.touch;
            // The RM1 diagnostic measures complete frames at their reported
            // times even if a long hold and its release reach us in one poll.
            let timestamp_touch =
                touch && (self.reader_corner.is_some() || self.model == DeviceModel::Remarkable1);
            self.feed_events(
                touch,
                resident_request,
                events.into_iter().map(|event| {
                    let kind = event.event_type().0;
                    let code = event.code();
                    let reported = if timestamp_touch && kind == 0 && code == 0 {
                        // evdev represents the raw timeval relative to UNIX_EPOCH
                        // even when the descriptor's selected clock is BOOTTIME.
                        event.timestamp().duration_since(std::time::UNIX_EPOCH).ok()
                    } else {
                        None
                    };
                    ((kind, code, event.value()), reported)
                }),
                &mut output,
            )?;
        }
        self.finish_poll(&mut output)?;
        Ok(output)
    }

    fn feed_events(
        &mut self,
        touch: bool,
        resident_request: bool,
        events: impl IntoIterator<Item = (super::owned_pen_window::Event, Option<Duration>)>,
        output: &mut Vec<Interaction>,
    ) -> Result<()> {
        for ((kind, code, value), reported) in events {
            if touch && self.gesture_clock == GestureClock::FirstEvent {
                // Even a passive timestamp ends the first-event boundary.
                self.gesture_clock = if (kind, code) == (0, 3) {
                    GestureClock::LostAtSetup
                } else {
                    GestureClock::Ready
                };
            }
            if resident_request && resident_passive_event(kind, code) {
                continue;
            }
            if !touch {
                if (resident_request || self.model == DeviceModel::Remarkable1)
                    && EventType(kind) == EventType::SYNCHRONIZATION
                    && SynchronizationCode(code) == SynchronizationCode::SYN_DROPPED
                {
                    anyhow::bail!("Lost native input frame");
                }
                if kind != 0 || code == 3 {
                    output.push(self.reducer.cancel());
                }
                continue;
            }
            if self.model == DeviceModel::Remarkable1 && kind == EventType::ABSOLUTE.0 {
                rm1::validate_axis(AbsoluteAxisCode(code), value)?;
            }
            // Finger-count hints are checked against the complete slots.
            // Other buttons are unrelated actions and invalidate history.
            if kind == 1 && !matches!(code, 330 | 325 | 333 | 334 | 335 | 328) {
                output.push(self.reducer.cancel());
            }
            if kind == 1 && matches!(code, 330 | 325) && value != 0 {
                if let Some(repeat) = &mut self.reader_repeat {
                    repeat.down_hint = true;
                }
            }
            match self.frames.feed(kind, code, value) {
                Observation::Pending => {}
                Observation::Lost => anyhow::bail!("Lost native contact frame"),
                Observation::Frame(contacts) => self.reduce_frame(contacts, reported, output),
            }
        }
        Ok(())
    }

    fn reduce_frame(
        &mut self,
        contacts: Vec<Contact>,
        reported: Option<Duration>,
        output: &mut Vec<Interaction>,
    ) {
        let contacts = Self::transform(self.model, contacts);
        if let Some(repeat) = &mut self.reader_repeat {
            if !repeat.accepts(&contacts) {
                output.push(Interaction::Invalidated);
            }
            return;
        }
        let actions = self
            .reducer
            .frame_at(&contacts, self.clock.elapsed(), reported);
        if actions.contains(&Interaction::Reader) {
            // Only BOOTTIME identifies the release relative to this boot.
            if self.gesture_clock == GestureClock::Ready {
                self.reader_release_second = reported.map(|at| at.as_secs());
            }
            if let Some(corner) = self.reader_corner.take() {
                // Later frames may already be in this same read.
                self.follow_reader(corner);
            }
        }
        output.extend(actions);
    }

    fn finish_poll(&mut self, output: &mut Vec<Interaction>) -> Result<()> {
        let contacts = self
            .frames
            .contacts()
            .context("Unknown complete contact frame")?;
        if self.frames.ready_for_timer() {
            self.reduce_frame(contacts, None, output);
        }
        Ok(())
    }

    #[cfg(test)]
    pub(super) fn replay_owned(batches: Vec<(bool, Vec<super::owned_pen_window::Event>)>) -> Self {
        let mut observer = Self::scripted(vec![]);
        observer.scripted_polls = None;
        observer.replay = Some(Replay {
            batches,
            next_touch: None,
            pen: [vec![
                (1, 320, 1),
                (1, 330, 1),
                (3, 24, 20),
                (0, 0, 0),
                (3, 24, 0),
                (1, 330, 0),
                (1, 320, 0),
                (0, 0, 0),
            ]]
            .into(),
        });
        observer.owned_pen = Some(OwnedPen {
            index: 0,
            writer: DescriptorIdentity {
                inode: 1,
                device: 1,
            },
            started: observer.clock.elapsed(),
        });
        observer
    }

    #[cfg(test)]
    pub(super) fn replay_owned_touch(
        batches: Vec<(bool, Vec<super::owned_pen_window::Event>)>,
        events: Vec<super::owned_pen_window::Event>,
    ) -> Self {
        let mut observer = Self::replay_owned(batches);
        let window = observer.owned_pen.take().unwrap();
        observer.replay.as_mut().unwrap().pen = vec![events].into();
        observer.frames = ContactFrames::seeded(
            vec![Slot {
                tracking: None,
                x: Some(702),
                y: Some(1),
            }],
            0,
        )
        .unwrap();
        observer.owned_touch = Some(OwnedTouch {
            window,
            point: (702, 1),
            decoder: observer.frames.clone(),
        });
        observer
    }

    #[cfg(test)]
    pub(super) fn replay_corner_release(
        held: Duration,
        other_device: Vec<super::owned_pen_window::Event>,
    ) -> Self {
        let down = vec![(3, 57, 7), (3, 53, 1390), (3, 54, 15), (0, 0, 0)];
        let lift = vec![(3, 57, -1), (0, 0, 0)];
        let mut observer = Self::replay_request(vec![(true, down)]);
        observer.reducer = ContactReducer::new(TriggerCorner::LowerRight);
        assert!(observer.poll().unwrap().is_empty());
        observer.clock -= held;
        observer.replay.as_mut().unwrap().batches = vec![(false, other_device), (true, lift)];
        observer
    }

    #[cfg(test)]
    pub(super) fn replay_seeded_release() -> Self {
        let mut observer =
            Self::replay_request(vec![(true, vec![(3, 47, 0), (3, 57, -1), (0, 0, 0)])]);
        observer.frames = ContactFrames::seeded(
            vec![Slot {
                tracking: Some(7),
                x: Some(80),
                y: Some(90),
            }],
            0,
        )
        .unwrap();
        observer.initial_touch = true;
        observer
    }

    #[cfg(test)]
    pub(super) fn queue_request(
        &mut self,
        touch: bool,
        events: Vec<super::owned_pen_window::Event>,
    ) {
        self.replay.as_mut().unwrap().batches.push((touch, events));
    }

    #[cfg(test)]
    pub(super) fn queue_split_touch(
        &mut self,
        mut events: Vec<super::owned_pen_window::Event>,
        at: usize,
    ) {
        self.replay.as_mut().unwrap().next_touch = Some(events.split_off(at));
        self.queue_request(true, events);
    }

    #[cfg(test)]
    pub(super) fn replay_request(
        batches: Vec<(bool, Vec<super::owned_pen_window::Event>)>,
    ) -> Self {
        let mut observer = Self::scripted(vec![]);
        observer.frames = ContactFrames::seeded(vec![Slot::default(); 2], 0).unwrap();
        observer.scripted_polls = None;
        observer.replay = Some(Replay {
            batches,
            ..Replay::default()
        });
        observer
    }

    #[cfg(test)]
    pub(super) fn scripted(polls: Vec<Result<Vec<Interaction>>>) -> Self {
        Self {
            sources: Vec::new(),
            inventory: BTreeMap::new(),
            frames: ContactFrames::seeded(vec![Slot::default()], 0).unwrap(),
            reducer: ContactReducer::new(TriggerCorner::LowerLeft),
            model: DeviceModel::Remarkable2,
            clock: Instant::now(),
            gesture_clock: GestureClock::Unavailable,
            reader_corner: None,
            reader_release_second: None,
            lost: false,
            initial_key: false,
            initial_touch: false,
            reader_repeat: None,
            owned_pen: None,
            owned_touch: None,
            #[cfg(feature = "development-input-diagnostics")]
            raw_evidence: None,
            scripted_polls: Some(polls.into()),
            replay: None,
        }
    }
}

struct WindowAdapter<'a> {
    observer: &'a mut InputObserver,
    window: OwnedPen,
    touch: bool,
    resident_request: bool,
}
impl super::owned_touch_window::TouchWindowIo for WindowAdapter<'_> {
    fn commit_decoder(&mut self, decoder: &ContactFrames) {
        // Preserve updated ABS state before processing any later external input.
        self.observer.frames = decoder.clone();
    }
}
impl super::owned_pen_window::WindowIo for WindowAdapter<'_> {
    fn now(&self) -> Duration {
        self.observer.clock.elapsed()
    }
    fn validate_source(&mut self) -> Result<()> {
        ensure!(!self.observer.lost, "Owned input observer was lost");
        #[cfg(test)]
        if self.observer.replay.is_some() {
            return Ok(());
        }
        ensure!(
            self.observer.inventory == inventory()?,
            "Input inventory changed during owned pen window"
        );
        let source = self
            .observer
            .sources
            .get(self.window.index)
            .context("Owned pen source missing")?;
        ensure!(
            source.touch == self.touch
                && descriptor_identity(source.device.as_fd())? == self.window.writer,
            "Owned pen descriptor identity changed"
        );
        Ok(())
    }
    fn next_events(&mut self) -> Result<Option<Vec<super::owned_pen_window::Event>>> {
        #[cfg(test)]
        if let Some(replay) = self.observer.replay.as_mut() {
            return Ok(replay.pen.pop_front());
        }
        let source = &mut self.observer.sources[self.window.index];
        match source.device.fetch_events() {
            Ok(events) => {
                #[cfg(feature = "development-input-diagnostics")]
                if let Some(evidence) = self.observer.raw_evidence.as_mut() {
                    return Ok(Some(evidence.tee(1, events)?));
                }
                Ok(Some(
                    events
                        .take(super::owned_pen_window::MAX_EVENTS + 1)
                        .map(|event| (event.event_type().0, event.code(), event.value()))
                        .collect(),
                ))
            }
            Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => Ok(None),
            Err(error) => Err(error.into()),
        }
    }
    fn released_snapshot(&mut self) -> Result<()> {
        #[cfg(test)]
        if self.observer.replay.is_some() {
            // The regression specifically models a gesture already released:
            // a kernel state snapshot alone cannot detect its queued events.
            return Ok(());
        }
        for source in &self.observer.sources {
            if source.touch {
                ensure!(
                    seed(&source.device, self.observer.model)?
                        .contacts()
                        .context("Unknown current touch state")?
                        .is_empty(),
                    "Touch held across owned pen window"
                );
            } else {
                ensure!(
                    source.device.get_key_state()?.iter().next().is_none(),
                    "Input key held after owned pen release"
                );
            }
        }
        Ok(())
    }
    fn check_other_input(&mut self) -> Result<()> {
        ensure!(
            self.observer.poll_inner(self.resident_request)?.is_empty()
                && self.observer.quiescent_state(),
            "External or delayed input during owned pen window"
        );
        Ok(())
    }
}

#[cfg(test)]
mod gesture_clock_tests {
    use super::*;

    #[test]
    fn held_reader_repeat_survives_handoff_but_cannot_trigger_again_on_return_to_idle() {
        let mut active = InputObserver::replay_request(vec![]);
        active.follow_reader(TriggerCorner::LowerRight);
        // RM2 (1262, 143) lands at (690, 946) in the wider corner.
        let down = vec![(3, 57, 7), (3, 53, 1262), (3, 54, 143), (0, 0, 0)];
        active.queue_request(true, down.clone());
        assert!(active.poll_request().unwrap().is_empty());
        let reopen = || {
            let mut next = InputObserver::replay_request(vec![]);
            next.reducer = ContactReducer::new(TriggerCorner::LowerRight);
            next.frames = active.frames.clone();
            next.initial_touch = true;
            next
        };
        let mut renewed = reopen();
        renewed.continue_request(&active);
        assert!(renewed.poll_request().unwrap().is_empty());
        assert!(renewed.reader_repeat_down());
        assert!(!renewed.quiescent());
        let mut with_key = reopen();
        with_key.initial_key = true;
        with_key.continue_request(&active);
        assert_eq!(with_key.poll_request().unwrap(), [Interaction::Invalidated]);

        let mut overlap = reopen();
        let mut idle = reopen();
        assert_eq!(idle.poll_request().unwrap(), [Interaction::Invalidated]);
        let lift = vec![(3, 57, -1), (0, 0, 0)];
        // The old observer has reached the next press while the new one
        // still has the previous finger in its opening snapshot.
        let mut next_press = lift.clone();
        next_press.extend([(3, 57, 8), (3, 53, 1390), (3, 54, 15), (0, 0, 0)]);
        active.queue_request(true, next_press.clone());
        assert!(active.poll_request().unwrap().is_empty());
        overlap.queue_request(true, next_press);
        overlap.continue_request(&active);
        assert!(overlap.poll_request().unwrap().is_empty());
        assert!(overlap.reader_repeat_down());
        idle.clock -= Duration::from_secs(2);
        idle.queue_request(true, lift.clone());
        assert!(idle.poll_request().unwrap().is_empty());
        idle.queue_request(true, down);
        assert!(idle.poll_request().unwrap().is_empty());
        idle.clock -= Duration::from_secs(2);
        idle.queue_request(true, lift);
        assert_eq!(idle.poll_request().unwrap(), [Interaction::Reader]);
    }

    #[test]
    fn lost_first_clocked_frame_reseeds_before_accepting_a_fresh_gesture() {
        use crate::device::request_input::{RequestInput, ResidentGesture};
        let mut opened = Vec::new();
        let released = RequestInput::wait_for_gesture_with(
            TriggerCorner::LowerRight,
            true,
            true,
            false,
            &mut |_| Ok(()),
            |clock| {
                opened.push(clock);
                match opened.len() {
                    1 => {
                        let mut idle = InputObserver::replay_request(vec![(true, vec![(0, 3, 0)])]);
                        idle.gesture_clock = GestureClock::FirstEvent;
                        Ok(idle)
                    }
                    2 => Ok(InputObserver::scripted(vec![
                        Ok(vec![Interaction::BlankStart]),
                        Ok(vec![]),
                    ])),
                    3 => Ok(InputObserver::scripted(vec![Ok(vec![])])),
                    _ => panic!("unexpected input reopen"),
                }
            },
        )
        .unwrap();
        assert_eq!(opened, [true, false, false]);
        assert_eq!(released.gesture, ResidentGesture::BlankStart);
        assert_eq!(released.released_boot_second, None);

        // A drop after the first intact touch frame remains fatal.
        let mut established =
            InputObserver::replay_request(vec![(true, vec![(0, 0, 0), (0, 3, 0)])]);
        established.gesture_clock = GestureClock::FirstEvent;
        assert!(established.poll().is_err());
        assert!(!established.lost_initial_clock_frame());

        let timestamp = (EventType::MISC.0, MiscCode::MSC_TIMESTAMP.0, 17);
        let mut established =
            InputObserver::replay_request(vec![(true, vec![timestamp, (0, 3, 0)])]);
        established.gesture_clock = GestureClock::FirstEvent;
        assert!(established.poll_request().is_err());
        assert!(!established.lost_initial_clock_frame());
    }

    #[test]
    fn queued_corner_frames_measure_the_hold_at_release_and_preserve_boot_time_only_when_known() {
        for (held_ms, boot_clock, expected) in [
            (1_999, true, false),
            (2_000, true, true),
            (2_000, false, true),
        ] {
            let mut observer = InputObserver::replay_request(vec![]);
            observer.reducer = ContactReducer::new(TriggerCorner::LowerRight);
            observer.listen_for_reader(TriggerCorner::LowerRight);
            if boot_clock {
                observer.gesture_clock = GestureClock::FirstEvent;
            }
            let mut events = Vec::new();
            let down = Duration::from_millis(116_900);
            let lift = down + Duration::from_millis(held_ms);
            // Down, normal drift within the corner, and lift all arrive in
            // one poll. The 1,999 ms case also crosses two second boundaries.
            observer
                .feed_events(
                    true,
                    true,
                    [
                        ((3, 57, 7), None),
                        ((3, 53, 1390), None),
                        ((3, 54, 15), None),
                        ((0, 0, 0), Some(down)),
                        ((3, 53, 1360), None),
                        ((0, 0, 0), Some(down + Duration::from_millis(100))),
                        ((3, 57, -1), None),
                        ((0, 0, 0), Some(lift)),
                    ],
                    &mut events,
                )
                .unwrap();
            observer.finish_poll(&mut events).unwrap();
            if expected {
                assert_eq!(events, [Interaction::Reader]);
            } else {
                assert!(!events.contains(&Interaction::Reader));
            }
            assert_eq!(
                observer.reader_release_second(),
                (boot_clock && expected).then_some(118)
            );
        }
    }
}
