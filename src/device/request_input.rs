//! Read-only input ownership for one resident request, including activation.
//! This guard has no page identity, output capability or input-injection method.
use super::interaction::Interaction;
use super::{input_observer::InputObserver, touch::TriggerCorner};
use anyhow::{ensure, Result};
use std::{
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

pub(crate) const INPUT_POLL_INTERVAL: Duration = Duration::from_millis(10);

/// Run the service checks. Some(observer) permits an event wait after
/// a quiet pass. None marks setup or a release and must never park.
pub type ResidentProgress<'a> = dyn FnMut(Option<&InputObserver>) -> Result<()> + 'a;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum InputProgress {
    Quiet,
    Canceled,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ResidentGesture {
    Reader,
    BlankStart,
    Undo,
    Redo,
}

/// A genuine resident gesture release plus overlapping request input ownership.
/// No public constructor accepts a boolean or legacy held-contact trigger.
pub struct ReleasedReaderInput {
    pub(crate) input: RequestInput,
    pub(crate) released_at: Instant,
    pub(crate) released_boot_second: Option<u64>,
    pub(crate) gesture: ResidentGesture,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Interruption {
    ObservedAction,
    NonquietContact {
        pending_frame: bool,
        committed_contact: bool,
    },
    InputLost,
}

impl Interruption {
    fn label(self) -> &'static str {
        match self {
            Self::ObservedAction => "observed-action",
            Self::NonquietContact { .. } => "nonquiet-contact",
            Self::InputLost => "input-loss",
        }
    }
}

pub struct RequestInput {
    observer: InputObserver,
    corner: TriggerCorner,
    owned_sysfs: Option<PathBuf>,
    first_interruption: Option<Interruption>,
    lost: bool,
}

impl RequestInput {
    pub(crate) fn wait_released_reader(
        corner: TriggerCorner,
        blank_start: bool,
        timestamp_release: bool,
        progress: &mut ResidentProgress<'_>,
    ) -> Result<ReleasedReaderInput> {
        Self::wait_released(corner, blank_start, timestamp_release, false, progress)
    }

    pub(crate) fn wait_released(
        corner: TriggerCorner,
        blank_start: bool,
        timestamp_release: bool,
        history: bool,
        progress: &mut ResidentProgress<'_>,
    ) -> Result<ReleasedReaderInput> {
        Self::wait_for_gesture_with(
            corner.clone(),
            blank_start,
            timestamp_release,
            history,
            progress,
            |clock| InputObserver::open(corner.clone(), None, clock),
        )
    }

    pub(super) fn wait_for_gesture_with(
        corner: TriggerCorner,
        blank_start: bool,
        timestamp_release: bool,
        history: bool,
        progress: &mut ResidentProgress<'_>,
        mut open: impl FnMut(bool) -> Result<InputObserver>,
    ) -> Result<ReleasedReaderInput> {
        let mut use_clock = timestamp_release;
        loop {
            let mut input = open(use_clock)?;
            if blank_start {
                input.enable_blank_start();
            }
            let result =
                Self::wait_released_with(&mut input, corner.clone(), history, progress, || {
                    open(false)
                });
            match result {
                Ok(Some(released)) => return Ok(released),
                // A competing action invalidated this release. Start fresh:
                // the old observer may already be filtering corner repeats.
                Ok(None) => continue,
                Err(_) if use_clock && input.lost_initial_clock_frame() => {
                    // No gesture was observed. Reseed once without the clock.
                    use_clock = false;
                }
                Err(error) => return Err(error),
            }
        }
    }
    fn wait_released_with(
        prior: &mut InputObserver,
        corner: TriggerCorner,
        history: bool,
        progress: &mut ResidentProgress<'_>,
        mut fresh: impl FnMut() -> Result<InputObserver>,
    ) -> Result<Option<ReleasedReaderInput>> {
        prior.listen_for_reader(corner.clone());
        progress(None)?;
        loop {
            let events = prior.poll_request()?;
            let primary = events.iter().copied().find_map(|event| match event {
                Interaction::Reader => Some((event, ResidentGesture::Reader)),
                Interaction::BlankStart => Some((event, ResidentGesture::BlankStart)),
                _ => None,
            });
            let gesture = primary.or_else(|| match events.as_slice() {
                [Interaction::Undo] if history && prior.quiescent() => {
                    Some((Interaction::Undo, ResidentGesture::Undo))
                }
                [Interaction::Redo] if history && prior.quiescent() => {
                    Some((Interaction::Redo, ResidentGesture::Redo))
                }
                _ => None,
            });
            if let Some((event, gesture)) = gesture {
                let released_at = Instant::now();
                let released_boot_second = prior.reader_release_second();
                progress(None)?;
                let reader = gesture == ResidentGesture::Reader;
                if reader {
                    prior.follow_reader(corner.clone());
                }
                let clear = |input: &InputObserver| {
                    if reader {
                        input.nonquiet_touch_frame().is_none()
                    } else {
                        input.quiescent()
                    }
                };
                if events != [event] || !clear(prior) {
                    return Ok(None);
                }
                let mut next = fresh()?;
                let prior_quiet = prior.poll_request()?.is_empty() && clear(prior);
                let history_gesture =
                    matches!(gesture, ResidentGesture::Undo | ResidentGesture::Redo);
                if prior_quiet && reader {
                    next.continue_request(prior);
                }
                if !prior_quiet || !next.poll_request()?.is_empty() || !clear(&next) {
                    if history_gesture {
                        continue;
                    }
                    return Ok(None);
                }
                progress(None)?;
                if reader {
                    log::info!("Reader corner hold released");
                }
                return Ok(Some(ReleasedReaderInput {
                    released_at,
                    released_boot_second,
                    gesture,
                    input: Self {
                        observer: next,
                        corner,
                        owned_sysfs: None,
                        first_interruption: None,
                        lost: false,
                    },
                }));
            }
            // Idle input is not a request. It cannot authorize activation or
            // manufacture release; loss is fatal rather than a Touch fallback.
            // One fresh progress check for this poll. Only an idle pass
            // may park on the input descriptors. A release never waits.
            progress(Some(prior))?;
        }
    }
    /// Construct a guard for a released request or explicitly selected activation.
    /// The first poll checks seeded contacts and activity since descriptor creation.
    pub fn new(corner: TriggerCorner, owned_sysfs: Option<&Path>) -> Result<Self> {
        Ok(Self {
            observer: InputObserver::new(corner.clone(), owned_sysfs)?,
            corner,
            owned_sysfs: owned_sysfs.map(Path::to_path_buf),
            first_interruption: None,
            lost: false,
        })
    }

    /// Explicit development output excludes only its actual owned virtual keyboard,
    /// with overlapping old/new observers. Cancellation/loss is never renewed.
    #[cfg(feature = "development-resident-bootstrap")]
    pub(crate) fn bind_owned_keyboard(&mut self, path: &Path) -> Result<()> {
        self.require_quiet()?;
        let mut next = InputObserver::new(self.corner.clone(), Some(path)).inspect_err(|_| {
            self.record_interruption(Interruption::InputLost);
            self.lost = true;
        })?;
        self.require_quiet()?;
        next.continue_request(&self.observer);
        let events = match next.poll_request() {
            Ok(events) => events,
            Err(error) => {
                self.record_interruption(Interruption::InputLost);
                self.lost = true;
                return Err(error);
            }
        };
        ensure!(
            self.observe_activity(&events, next.nonquiet_touch_frame()),
            "input changed during owned keyboard handoff"
        );
        self.observer = next;
        self.owned_sysfs = Some(path.to_path_buf());
        Ok(())
    }

    pub fn poll(&mut self) -> Result<InputProgress> {
        // Poll even after cancellation so a later observer failure stays fatal.
        self.sample_quiet()?;
        Ok(self.progress_state())
    }

    // Read-only startup can wait on an abandoned guard without renewing its
    // authority. Sampling never clears sticky cancellation or input loss.
    pub(crate) fn sample_quiet(&mut self) -> Result<bool> {
        ensure!(!self.lost, "Resident request input integrity lost");
        let events = match self.observer.poll_request() {
            Ok(events) => events,
            Err(error) => {
                self.record_interruption(Interruption::InputLost);
                self.lost = true;
                return Err(error);
            }
        };
        Ok(self.observe_activity(&events, self.observer.nonquiet_touch_frame()))
    }

    fn progress_state(&self) -> InputProgress {
        if self.first_interruption.is_some() {
            InputProgress::Canceled
        } else {
            InputProgress::Quiet
        }
    }

    fn observe_activity(
        &mut self,
        events: &[Interaction],
        nonquiet_touch: Option<(bool, bool)>,
    ) -> bool {
        if !events.is_empty() {
            self.record_interruption(Interruption::ObservedAction);
        } else if let Some((pending_frame, committed_contact)) = nonquiet_touch {
            self.record_interruption(Interruption::NonquietContact {
                pending_frame,
                committed_contact,
            });
        }
        events.is_empty() && nonquiet_touch.is_none()
    }

    fn record_interruption(&mut self, reason: Interruption) {
        if self.first_interruption.is_none() {
            self.first_interruption = Some(reason);
            if let Interruption::NonquietContact {
                pending_frame,
                committed_contact,
            } = reason
            {
                log::info!(
                    "Resident request input interrupted reason={} pending_frame={pending_frame} committed_contact={committed_contact}",
                    reason.label()
                );
            } else {
                log::info!(
                    "Resident request input interrupted reason={}",
                    reason.label()
                );
            }
        }
    }

    pub(crate) fn require_quiet(&mut self) -> Result<()> {
        ensure!(
            self.poll()? == InputProgress::Quiet,
            "Input canceled resident activation"
        );
        Ok(())
    }

    #[cfg(feature = "development-rm1-observation")]
    pub(super) fn require_rm1_quiet(&mut self) -> Result<()> {
        // Track every corner frame even for a snapshot. On release this preserves
        // repeats already seen by either observer during the handoff.
        self.observer.follow_reader(self.corner.clone());
        self.require_quiet()?;
        // The installed Reader tolerates a repeat. RM1 preparation must cancel
        // even if a complete second tap was drained in a single poll.
        if self.observer.take_reader_repeat() {
            self.record_interruption(Interruption::ObservedAction);
            anyhow::bail!("Extra corner contact during RM1 preparation");
        }
        Ok(())
    }

    #[cfg(feature = "installed-resident-output")]
    pub(crate) fn integrity_lost(&self) -> bool {
        self.lost
    }

    #[cfg(feature = "installed-resident-output")]
    pub(super) fn wait_for_swipe_release(
        &mut self,
        end: Instant,
        progress: &mut dyn FnMut() -> Result<()>,
    ) -> Result<bool> {
        // Only a physical swipe needs an empty touch device. Native insertion
        // and model work can continue with a repeat down.
        self.require_quiet()?;
        while self.observer.reader_repeat_down() {
            progress()?;
            let remaining = end
                .checked_duration_since(Instant::now())
                .ok_or_else(|| anyhow::anyhow!("Reader touch still held at swipe deadline"))?;
            self.observer
                .wait_for_input(remaining.min(INPUT_POLL_INTERVAL))?;
            self.require_quiet()?;
        }
        // Also cover a complete tap drained in one poll or by an earlier observation.
        Ok(self.observer.take_reader_repeat())
    }

    #[cfg(feature = "installed-resident-output")]
    pub(super) fn with_owned_swipe(
        &mut self,
        writer: super::input_observer::DescriptorIdentity,
        points: &[(i32, i32)],
        tracking: i32,
        effect: impl FnOnce() -> Result<()>,
    ) -> Result<()> {
        use super::stock_notebook::StockSwipeBeforeDispatch;

        let result = (|| {
            let &start = points
                .first()
                .ok_or_else(|| anyhow::anyhow!("Missing owned swipe path"))?;
            self.observer.begin_owned_swipe(writer, start)?;
            let sent = effect();
            if sent
                .as_ref()
                .is_err_and(|error| error.is::<StockSwipeBeforeDispatch>())
            {
                self.observer.abandon_unstarted_swipe()?;
                // The original observer must still detect dropped or foreign
                // events. There is no owned contact to account for.
                self.poll()?;
                return sent;
            }
            let observed = self.observer.finish_owned_swipe(points, tracking);
            sent.and(observed)
        })();
        if result
            .as_ref()
            .is_err_and(|error| !error.is::<StockSwipeBeforeDispatch>())
        {
            self.record_interruption(Interruption::InputLost);
            self.lost = true;
        }
        result?;
        self.require_quiet()
    }

    /// Renew descriptors after activation without an unobserved input gap.
    /// The request's cancellation and integrity state cannot be reset here.
    pub(crate) fn reacquire(&mut self) -> Result<InputProgress> {
        let corner = self.corner.clone();
        let owned = self.owned_sysfs.clone();
        self.reacquire_with(|| InputObserver::new(corner, owned.as_deref()))
    }

    fn reacquire_with(
        &mut self,
        create: impl FnOnce() -> Result<InputObserver>,
    ) -> Result<InputProgress> {
        let result = (|| {
            if self.poll()? == InputProgress::Canceled {
                return Ok(InputProgress::Canceled);
            }
            let mut fresh = create()?;
            self.poll()?;
            fresh.continue_request(&self.observer);
            let events = fresh.poll_request()?;
            self.observe_activity(&events, fresh.nonquiet_touch_frame());
            self.observer = fresh;
            Ok(self.progress_state())
        })();
        if result.is_err() {
            self.record_interruption(Interruption::InputLost);
            self.lost = true;
        }
        result
    }

    #[cfg(test)]
    pub(crate) fn scripted(polls: Vec<Result<Vec<super::interaction::Interaction>>>) -> Self {
        Self {
            observer: InputObserver::scripted(polls),
            corner: TriggerCorner::LowerLeft,
            owned_sysfs: None,
            first_interruption: None,
            lost: false,
        }
    }

    #[cfg(test)]
    pub(crate) fn replay(batches: Vec<(bool, Vec<super::owned_pen_window::Event>)>) -> Self {
        let mut guard = Self::scripted(vec![]);
        guard.observer = InputObserver::replay_request(batches);
        guard
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::device::interaction::Interaction;

    fn quiet() -> Result<Vec<Interaction>> {
        Ok(vec![])
    }

    fn released_reader_guard() -> RequestInput {
        release_reader(InputObserver::replay_corner_release(
            Duration::from_secs(2),
            vec![],
        ))
    }

    fn release_reader(mut prior: InputObserver) -> RequestInput {
        let released = RequestInput::wait_released_with(
            &mut prior,
            TriggerCorner::LowerRight,
            false,
            &mut |idle| {
                assert!(
                    idle.is_none(),
                    "completed hold did not release the Reader request"
                );
                Ok(())
            },
            || Ok(InputObserver::replay_request(vec![])),
        )
        .unwrap()
        .expect("clean Reader release");
        assert_eq!(released.gesture, ResidentGesture::Reader);
        released.input
    }

    fn corner_down(slot: i32, tracking: i32) -> Vec<(u16, u16, i32)> {
        vec![
            (3, 47, slot),
            (3, 57, tracking),
            (3, 53, 1390),
            (3, 54, 15),
            (1, 330, 1),
            (0, 0, 0),
        ]
    }

    const CORNER_UP: [(u16, u16, i32); 3] = [(3, 57, -1), (1, 330, 0), (0, 0, 0)];

    #[cfg(feature = "development-rm1-observation")]
    #[test]
    fn rm1_preparation_refuses_a_second_tap_drained_with_the_release() {
        let mut prior = InputObserver::replay_corner_release(Duration::from_secs(2), vec![]);
        let mut tap = corner_down(0, 8);
        tap.extend(CORNER_UP);
        prior.queue_request(true, tap);
        let mut guard = release_reader(prior);
        assert!(guard.require_rm1_quiet().is_err());
        assert_eq!(guard.poll().unwrap(), InputProgress::Canceled);
    }

    #[cfg(feature = "development-rm1-observation")]
    #[test]
    fn rm1_preparation_refuses_held_and_completed_contacts_between_checks() {
        for held in [false, true] {
            let mut snapshot = RequestInput::replay(vec![]);
            snapshot.corner = TriggerCorner::LowerRight;
            for mut guard in [snapshot, released_reader_guard()] {
                guard.require_rm1_quiet().unwrap();
                guard.require_rm1_quiet().unwrap();
                let mut touch = corner_down(0, 8);
                if !held {
                    touch.extend(CORNER_UP);
                }
                guard.observer.queue_request(true, touch);
                assert!(guard.require_rm1_quiet().is_err());
                assert!(guard.require_rm1_quiet().is_err());
                assert!(!guard.integrity_lost());
            }
        }
    }

    #[test]
    fn released_reader_ignores_short_and_held_corner_repeats() {
        let mut guard = released_reader_guard();
        for tracking in [8, 9] {
            let mut tap = corner_down(0, tracking);
            tap.extend(CORNER_UP);
            guard.observer.queue_request(true, tap);
            assert_eq!(guard.poll().unwrap(), InputProgress::Quiet);
            assert!(guard.observer.quiescent());
        }
        #[cfg(feature = "installed-resident-output")]
        {
            let end = Instant::now() + Duration::from_secs(1);
            assert!(guard.wait_for_swipe_release(end, &mut || Ok(())).unwrap());
            assert!(!guard.wait_for_swipe_release(end, &mut || Ok(())).unwrap());
        }

        guard.observer.queue_split_touch(corner_down(0, 10), 3);
        assert_eq!(guard.poll().unwrap(), InputProgress::Quiet);
        assert!(!guard.observer.quiescent());
        guard
            .observer
            .queue_split_touch(vec![(3, 53, 1380), (0, 0, 0)], 1);
        assert_eq!(guard.poll().unwrap(), InputProgress::Quiet);
        assert_eq!(guard.poll().unwrap(), InputProgress::Quiet);
        guard.observer.queue_split_touch(CORNER_UP.to_vec(), 1);
        assert_eq!(guard.poll().unwrap(), InputProgress::Quiet);
        assert!(guard.observer.quiescent());
        assert_eq!(guard.first_interruption, None);
    }

    #[test]
    fn released_reader_still_refuses_other_input_during_corner_repeats() {
        let mut excursion = vec![(3, 53, 80), (0, 0, 0), (3, 53, 1390), (0, 0, 0)];
        excursion.extend(CORNER_UP);
        for (case, touch, events) in [
            ("outside and back in one poll", true, excursion),
            ("second contact", true, corner_down(1, 9)),
            (
                "replacement without lift",
                true,
                vec![(3, 57, 9), (0, 0, 0)],
            ),
            ("partial frame", true, vec![(3, 53, 1380)]),
            ("key", false, vec![(1, 28, 1), (0, 0, 0)]),
            ("pen", false, vec![(1, 320, 1), (3, 24, 20), (0, 0, 0)]),
        ] {
            let mut guard = released_reader_guard();
            guard.observer.queue_request(true, corner_down(0, 8));
            assert_eq!(guard.poll().unwrap(), InputProgress::Quiet, "{case}");
            guard.observer.queue_request(touch, events);
            assert_eq!(guard.poll().unwrap(), InputProgress::Canceled, "{case}");
            assert_eq!(guard.poll().unwrap(), InputProgress::Canceled, "{case}");
        }

        // Even if the finger lifts in the second read, its excursion counts.
        let mut outside = released_reader_guard();
        let mut touch = corner_down(0, 8);
        touch.extend([(3, 53, 80), (0, 0, 0)]);
        touch.extend(CORNER_UP);
        outside.observer.queue_split_touch(touch, 3);
        assert_eq!(outside.poll().unwrap(), InputProgress::Canceled);
        assert_eq!(
            outside.first_interruption,
            Some(Interruption::ObservedAction)
        );

        let mut guard = released_reader_guard();
        guard.observer.queue_request(true, corner_down(0, 8));
        assert_eq!(guard.poll().unwrap(), InputProgress::Quiet);
        guard
            .observer
            .queue_split_touch(vec![(3, 53, 1380), (0, 3, 0)], 1);
        assert!(guard.poll().is_err());
        assert!(guard.poll().is_err());
        assert_eq!(guard.first_interruption, Some(Interruption::InputLost));
    }

    #[test]
    fn resident_corner_release_distinguishes_feedback_from_input_and_loss() {
        use evdev::{EventType, MiscCode};

        let key_down = (EventType::KEY.0, 28, 1);
        let key_repeat = (EventType::KEY.0, 28, 2);
        let dropped = (EventType::SYNCHRONIZATION.0, 3, 0);
        let passive = vec![
            (EventType::LED.0, 0, 1),
            (EventType::SOUND.0, 0, 1),
            (EventType::REPEAT.0, 0, 250),
            (EventType::MISC.0, MiscCode::MSC_TIMESTAMP.0, 17),
        ];
        for (seconds, interruption) in [
            (1, None),
            (3, None),
            (3, Some(key_down)),
            (3, Some(key_repeat)),
            (3, Some(dropped)),
        ] {
            let mut reports = passive.clone();
            reports.extend(interruption);
            reports.push((0, 0, 0));
            let mut prior =
                InputObserver::replay_corner_release(Duration::from_secs(seconds), reports.clone());
            let result = RequestInput::wait_released_with(
                &mut prior,
                TriggerCorner::LowerRight,
                false,
                &mut |idle| {
                    ensure!(idle.is_none(), "gesture ended without a request");
                    Ok(())
                },
                || {
                    Ok(InputObserver::replay_request(vec![(
                        false,
                        passive.clone(),
                    )]))
                },
            );
            if seconds == 1 || interruption.is_some() {
                assert!(result.is_err(), "unexpected release after {interruption:?}");
            } else {
                let mut released = result
                    .unwrap()
                    .expect("device feedback should allow the Reader hold");
                assert_eq!(released.gesture, ResidentGesture::Reader);
                assert_eq!(released.input.poll().unwrap(), InputProgress::Quiet);
            }

            // Exercise the same raw reports after a request has already started.
            let mut active = RequestInput::scripted(vec![]);
            active.observer = InputObserver::replay_request(vec![(false, reports)]);
            match interruption {
                None => assert_eq!(active.poll().unwrap(), InputProgress::Quiet),
                Some(event) if event == dropped => assert!(active.poll().is_err()),
                Some(_) => assert_eq!(active.poll().unwrap(), InputProgress::Canceled),
            }
        }
    }

    #[test]
    fn cancellation_is_sticky_but_does_not_mask_later_observer_loss() {
        for interaction in [
            Interaction::Reader,
            Interaction::Undo,
            Interaction::Redo,
            Interaction::Invalidated,
        ] {
            for sampled in [false, true] {
                let mut guard = RequestInput::scripted(vec![
                    Ok(vec![interaction]),
                    quiet(),
                    quiet(),
                    Err(anyhow::anyhow!("lost observer")),
                ]);
                if sampled {
                    assert!(!guard.sample_quiet().unwrap());
                    assert!(guard.sample_quiet().unwrap());
                } else {
                    assert_eq!(guard.poll().unwrap(), InputProgress::Canceled);
                    assert_eq!(guard.poll().unwrap(), InputProgress::Canceled);
                }
                assert_eq!(guard.poll().unwrap(), InputProgress::Canceled);
                assert!(guard.poll().is_err());
                assert!(guard.poll().is_err());
                assert_eq!(guard.first_interruption, Some(Interruption::ObservedAction));
            }
        }
    }

    #[test]
    fn passive_device_packets_do_not_cancel_resident_input() {
        use evdev::{EventType, MiscCode};

        let timestamp = (EventType::MISC.0, MiscCode::MSC_TIMESTAMP.0, 17);
        let mut unfiltered =
            InputObserver::replay_request(vec![(false, vec![timestamp, (0, 0, 0)])]);
        assert_eq!(unfiltered.poll().unwrap(), [Interaction::Invalidated]);

        let mut guard = RequestInput::replay(vec![
            (true, vec![timestamp]), // No SYN_REPORT has arrived on this descriptor.
            (
                false,
                vec![
                    timestamp,
                    (EventType::LED.0, 0, 1),
                    (EventType::SOUND.0, 1, 0),
                    (EventType::REPEAT.0, 0, 100),
                    (0, 0, 0),
                ],
            ),
        ]);
        assert_eq!(guard.poll().unwrap(), InputProgress::Quiet);
        assert_eq!(guard.first_interruption, None);

        // The same packets cannot hide the genuine key event in their batch.
        let mut guard = RequestInput::replay(vec![(
            false,
            vec![
                timestamp,
                (EventType::KEY.0, 28, 1),
                (EventType::LED.0, 0, 1),
                (0, 0, 0),
            ],
        )]);
        assert_eq!(guard.poll().unwrap(), InputProgress::Canceled);
        assert_eq!(guard.first_interruption, Some(Interruption::ObservedAction));
    }

    #[test]
    fn touch_contact_cancels_without_waiting_for_a_gesture() {
        for (suffix, pending_frame, committed_contact) in [
            (vec![], true, false),
            (vec![(0, 0, 0)], false, true),
            (vec![(0, 0, 0), (3, 57, -1)], true, true),
        ] {
            let mut frame = vec![(3, 47, 0), (3, 57, 1), (3, 53, 80), (3, 54, 90)];
            frame.extend(suffix);
            let mut guard = RequestInput::replay(vec![(true, frame)]);
            assert_eq!(guard.poll().unwrap(), InputProgress::Canceled);
            assert_eq!(guard.poll().unwrap(), InputProgress::Canceled);
            assert_eq!(
                guard.first_interruption,
                Some(Interruption::NonquietContact {
                    pending_frame,
                    committed_contact,
                })
            );
        }
    }

    #[test]
    fn dropped_raw_input_is_integrity_loss() {
        for touch in [true, false] {
            let mut guard = RequestInput::replay(vec![(touch, vec![(0, 3, 0)])]);
            assert!(guard.poll().is_err());
            assert!(guard.poll().is_err());
            assert_eq!(guard.first_interruption, Some(Interruption::InputLost));
        }
    }

    #[test]
    fn replacement_overlaps_old_and_new_observers_and_keeps_cancellation() {
        for source in ["quiet", "old", "new"] {
            let mut guard = RequestInput::scripted(vec![
                quiet(),
                Ok(if source == "old" {
                    vec![Interaction::Invalidated]
                } else {
                    vec![]
                }),
            ]);
            let observed = guard
                .reacquire_with(|| {
                    Ok(InputObserver::scripted(vec![
                        Ok(if source == "new" {
                            vec![Interaction::Invalidated]
                        } else {
                            vec![]
                        }),
                        quiet(),
                    ]))
                })
                .unwrap();
            let expected = if source == "quiet" {
                InputProgress::Quiet
            } else {
                InputProgress::Canceled
            };
            assert_eq!(observed, expected);
            assert_eq!(guard.poll().unwrap(), expected);
        }
    }

    #[test]
    fn replacement_failure_permanently_invalidates_guard_without_retry() {
        for source in ["old-before", "create", "old-after", "new"] {
            let mut guard = RequestInput::scripted(vec![
                if source == "old-before" {
                    Err(anyhow::anyhow!("old-before"))
                } else {
                    quiet()
                },
                if source == "old-after" {
                    Err(anyhow::anyhow!("old-after"))
                } else {
                    quiet()
                },
            ]);
            assert!(guard
                .reacquire_with(|| {
                    ensure!(source != "create", "creation failed");
                    Ok(InputObserver::scripted(vec![if source == "new" {
                        Err(anyhow::anyhow!("new"))
                    } else {
                        quiet()
                    }]))
                })
                .is_err());
            assert!(guard.poll().is_err());
            assert!(guard.reacquire_with(|| panic!("must not retry")).is_err());
        }
    }

    #[test]
    fn canceled_guard_cannot_renew_into_a_new_request() {
        let mut guard = RequestInput::scripted(vec![Ok(vec![Interaction::Reader]), quiet()]);
        assert_eq!(guard.poll().unwrap(), InputProgress::Canceled);
        assert_eq!(
            guard.reacquire_with(|| panic!("canceled renewal")).unwrap(),
            InputProgress::Canceled
        );
    }
    #[test]
    fn resident_release_handoff_requires_quiet_overlap_without_touch_fallback() {
        for fault in ["none", "repeat", "held", "loss"] {
            let repeat = fault == "repeat";
            let events = if fault == "loss" {
                vec![Err(anyhow::anyhow!("lost observer"))]
            } else {
                vec![quiet(), quiet(), Ok(vec![Interaction::Reader]), quiet()]
            };
            let mut prior = InputObserver::scripted(events);
            if repeat {
                prior = InputObserver::replay_corner_release(Duration::from_secs(2), vec![]);
                let mut tap = corner_down(0, 8);
                tap.extend(CORNER_UP);
                prior.queue_request(true, tap);
            } else if fault == "held" {
                prior = InputObserver::replay_request(vec![(
                    true,
                    vec![(3, 47, 0), (3, 57, 1), (3, 53, 80), (3, 54, 90)],
                )]);
            }
            let mut polls = Vec::new();
            let result = RequestInput::wait_released_with(
                &mut prior,
                if repeat {
                    TriggerCorner::LowerRight
                } else {
                    TriggerCorner::LowerLeft
                },
                false,
                &mut |idle| {
                    polls.push(idle.is_some());
                    ensure!(polls.len() < 20, "bounded fixture idle");
                    Ok(())
                },
                || {
                    if repeat {
                        return Ok(InputObserver::replay_request(vec![(
                            true,
                            corner_down(0, 9),
                        )]));
                    }
                    Ok(InputObserver::scripted(vec![quiet(), quiet(), quiet()]))
                },
            );
            if fault == "none" {
                // Setup, two quiet polls, release, handoff. Only quiet polls may wait.
                assert_eq!(polls, [false, true, true, false, false]);
            }
            if fault == "none" || repeat {
                let mut input = result.unwrap().expect("quiet handoff").input;
                assert_eq!(input.poll().unwrap(), InputProgress::Quiet);
                if repeat {
                    assert!(input.observer.reader_repeat_down());
                    input.observer.queue_request(true, CORNER_UP.to_vec());
                    assert_eq!(input.poll().unwrap(), InputProgress::Quiet);
                    assert!(input.observer.quiescent());
                }
            } else {
                assert!(result.is_err(), "{fault}");
            }
        }

        // Competing input can arrive with the lift or on either observer
        // during handoff. Only the next independent hold may start a request.
        for conflict in ["lift", "old", "new", "blank"] {
            let mut first = InputObserver::replay_corner_release(Duration::from_secs(2), vec![]);
            let mut observers = match conflict {
                "lift" => {
                    first.queue_request(false, vec![(1, 28, 1), (0, 0, 0)]);
                    vec![first]
                }
                "blank" => vec![InputObserver::scripted(vec![Ok(vec![
                    Interaction::BlankStart,
                    Interaction::Invalidated,
                ])])],
                _ => vec![
                    InputObserver::scripted(vec![
                        Ok(vec![Interaction::Reader]),
                        if conflict == "old" {
                            Ok(vec![Interaction::Invalidated])
                        } else {
                            quiet()
                        },
                    ]),
                    InputObserver::scripted(vec![Ok(vec![Interaction::Invalidated])]),
                ],
            };
            observers.push(InputObserver::replay_corner_release(
                Duration::from_secs(2),
                vec![],
            ));
            observers.push(InputObserver::replay_request(vec![]));
            let mut observers = observers.into_iter();
            let mut release = RequestInput::wait_for_gesture_with(
                TriggerCorner::LowerRight,
                true,
                false,
                false,
                &mut |idle| {
                    assert!(idle.is_none(), "expected a complete release");
                    Ok(())
                },
                |_| Ok(observers.next().expect("unexpected observer open")),
            )
            .unwrap();
            assert!(observers.next().is_none(), "{conflict}");
            assert_eq!(release.gesture, ResidentGesture::Reader);
            assert_eq!(release.input.poll().unwrap(), InputProgress::Quiet);
        }

        for (event, gesture) in [
            (Interaction::Undo, ResidentGesture::Undo),
            (Interaction::Redo, ResidentGesture::Redo),
        ] {
            for (history, mixed, interrupted) in [
                (false, false, false),
                (true, true, false),
                (true, false, true),
                (true, false, false),
            ] {
                let mut events = vec![event];
                if mixed {
                    events.push(Interaction::Invalidated);
                }
                let mut prior = InputObserver::scripted(vec![Ok(events), quiet(), quiet()]);
                let result = RequestInput::wait_released_with(
                    &mut prior,
                    TriggerCorner::LowerLeft,
                    history,
                    &mut |idle| {
                        ensure!(idle.is_none(), "No history gesture accepted");
                        Ok(())
                    },
                    || {
                        Ok(InputObserver::scripted(vec![
                            if interrupted {
                                Ok(vec![Interaction::Invalidated])
                            } else {
                                quiet()
                            },
                            quiet(),
                        ]))
                    },
                );
                if history && !mixed && !interrupted {
                    let mut released = result.unwrap().expect("quiet history release");
                    assert_eq!(released.gesture, gesture);
                    assert_eq!(released.input.poll().unwrap(), InputProgress::Quiet);
                } else {
                    assert!(result.is_err());
                }
            }
        }
    }
    #[test]
    fn resident_release_refuses_seeded_and_dropped_raw_input() {
        for dropped in [false, true] {
            let raw = if dropped {
                vec![(0, 3, 0)]
            } else {
                vec![(3, 47, 0), (3, 57, 1), (3, 53, 80), (3, 54, 90), (0, 0, 0)]
            };
            let mut prior = if dropped {
                InputObserver::replay_request(vec![(true, raw)])
            } else {
                InputObserver::replay_seeded_release()
            };
            let mut polls = 0;
            let mut opens = 0;
            assert!(RequestInput::wait_released_with(
                &mut prior,
                TriggerCorner::LowerLeft,
                false,
                &mut |_| {
                    polls += 1;
                    ensure!(polls < 10, "bounded raw input fixture");
                    Ok(())
                },
                || {
                    opens += 1;
                    Ok(InputObserver::scripted(vec![]))
                },
            )
            .is_err());
            assert_eq!(opens, 0);
        }
    }
}
