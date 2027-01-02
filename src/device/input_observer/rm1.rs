//! The portrait RM1 event2 controller. No input emission or device grabbing.
use anyhow::{ensure, Result};
use evdev::AbsoluteAxisCode as Axis;
use nix::libc;

pub(super) const MAX_X: i32 = 767;
pub(super) const MAX_Y: i32 = 1023;
const SLOTS: usize = 32;
const AXES: [(Axis, i32); 7] = [
    (Axis::ABS_MT_SLOT, SLOTS as i32 - 1),
    (Axis::ABS_MT_TRACKING_ID, 65535),
    (Axis::ABS_MT_POSITION_X, MAX_X),
    (Axis::ABS_MT_POSITION_Y, MAX_Y),
    (Axis::ABS_MT_TOUCH_MAJOR, 255),
    (Axis::ABS_MT_TOUCH_MINOR, 255),
    (Axis::ABS_MT_PRESSURE, 255),
];

pub(super) fn validate_controller(
    device: u64,
    name: Option<&str>,
    synchronized: bool,
    axes: &[libc::input_absinfo; libc::ABS_CNT],
) -> Result<()> {
    ensure!(
        device == libc::makedev(13, 66) && name == Some("cyttsp5_mt") && synchronized,
        "Unexpected RM1 touch controller"
    );
    // evdev fills unsupported axes with zeroes. Every required maximum is positive.
    for (code, maximum) in AXES {
        let axis = axes[code.0 as usize];
        ensure!(
            (axis.minimum, axis.maximum, axis.fuzz, axis.flat) == (0, maximum, 0, 0),
            "Unexpected RM1 touch axis {code:?}"
        );
    }
    Ok(())
}

pub(super) fn validate_axis(code: Axis, value: i32) -> Result<()> {
    if let Some((_, max)) = AXES.iter().find(|(candidate, _)| *candidate == code) {
        // Only a tracking ID can be negative, to mark an inactive slot.
        let min = if code == Axis::ABS_MT_TRACKING_ID {
            -1
        } else {
            0
        };
        ensure!(
            (min..=*max).contains(&value),
            "Invalid RM1 touch axis {code:?}"
        );
    }
    Ok(())
}

pub(super) fn validate_seed(ids: &[i32], xs: &[i32], ys: &[i32]) -> Result<()> {
    ensure!(
        ids.len() == SLOTS && xs.len() == SLOTS && ys.len() == SLOTS,
        "Incomplete RM1 touch snapshot"
    );
    // An inactive slot may retain a coordinate for its next contact.
    for i in 0..SLOTS {
        validate_axis(Axis::ABS_MT_TRACKING_ID, ids[i])?;
        validate_axis(Axis::ABS_MT_POSITION_X, xs[i])?;
        validate_axis(Axis::ABS_MT_POSITION_Y, ys[i])?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::super::{
        Contact, ContactFrames, ContactReducer, DeviceModel, InputObserver, Interaction, Slot,
        TriggerCorner,
    };
    use super::*;
    use std::time::Duration;

    fn observer() -> InputObserver {
        let mut observer = InputObserver::replay_request(vec![]);
        observer.model = DeviceModel::Remarkable1;
        observer.reducer = ContactReducer::new(TriggerCorner::LowerRight);
        observer.frames = ContactFrames::seeded(vec![Slot::default(); SLOTS], 0).unwrap();
        observer
    }

    #[test]
    fn only_the_observed_controller_and_axis_ranges_are_admitted() {
        let mut axes = [libc::input_absinfo {
            value: 0,
            minimum: 0,
            maximum: 0,
            fuzz: 0,
            flat: 0,
            resolution: 0,
        }; libc::ABS_CNT];
        for (code, max) in [
            (47, 31),
            (53, 767),
            (54, 1023),
            (57, 65535),
            (48, 255),
            (49, 255),
            (58, 255),
        ] {
            axes[code].maximum = max;
        }
        let device = libc::makedev(13, 66);
        let name = Some("cyttsp5_mt");
        validate_controller(device, name, true, &axes).unwrap();
        assert!(validate_controller(libc::makedev(13, 65), name, true, &axes).is_err());
        assert!(validate_controller(device, Some("cyttsp5_mt2"), true, &axes).is_err());
        assert!(validate_controller(device, name, false, &axes).is_err());
        for (code, _) in AXES {
            let mut wrong = axes;
            wrong[code.0 as usize].maximum -= 1;
            assert!(validate_controller(device, name, true, &wrong).is_err());
        }
    }

    #[test]
    fn portrait_endpoints_and_other_tablet_transforms_are_independent() {
        for (model, x, y, expected) in [
            (DeviceModel::Remarkable1, 0, 0, (767, 1023)),
            (DeviceModel::Remarkable1, 767, 1023, (0, 0)),
            (DeviceModel::Remarkable1, 767, 0, (0, 1023)),
            (DeviceModel::Remarkable1, 0, 1023, (767, 0)),
            (DeviceModel::Remarkable2, 702, 468, (384, 768)),
            (DeviceModel::RemarkablePaperPro, 2064, 2832, (767, 1023)),
        ] {
            let contact = Contact {
                slot: 0,
                tracking: 1,
                x,
                y,
            };
            let result = InputObserver::transform(model, vec![contact])[0];
            assert_eq!((result.x, result.y), expected);
        }
    }

    #[test]
    fn slot_31_lower_right_requires_two_seconds_and_a_release() {
        for (x, y, held, qualifies) in [
            (0, 0, 1999, false),
            (0, 0, 2000, true),
            (86, 86, 2000, true),
            (87, 0, 2000, false),
            (0, 87, 2000, false),
            (767, 1023, 2000, false),
        ] {
            let mut observer = observer();
            let mut events = Vec::new();
            observer
                .feed_events(
                    true,
                    false,
                    [
                        ((3, 47, 31), None),
                        ((3, 57, 65535), None),
                        ((3, 53, x), None),
                        ((3, 54, y), None),
                        ((0, 0, 0), Some(Duration::ZERO)),
                    ],
                    &mut events,
                )
                .unwrap();
            observer.finish_poll(&mut events).unwrap();
            assert!(events.is_empty());
            observer
                .feed_events(
                    true,
                    false,
                    [
                        ((3, 57, -1), None),
                        ((0, 0, 0), Some(Duration::from_millis(held))),
                    ],
                    &mut events,
                )
                .unwrap();
            assert_eq!(events.contains(&Interaction::Reader), qualifies);
        }
    }

    #[test]
    fn seeded_hold_is_recognized_for_handoff_but_cannot_start_reader() {
        for repeat in [false, true] {
            let mut observer = observer();
            let mut slots = vec![Slot::default(); SLOTS];
            slots[31] = Slot {
                tracking: Some(15),
                x: Some(0),
                y: Some(0),
            };
            observer.frames = ContactFrames::seeded(slots, 31).unwrap();
            observer.initial_touch = true;
            if repeat {
                observer.follow_reader(TriggerCorner::LowerRight);
            }
            let events = observer.poll().unwrap();
            assert_eq!(events.contains(&Interaction::Invalidated), !repeat);
            assert_eq!(observer.reader_repeat_down(), repeat);
            observer.clock -= Duration::from_secs(3);
            observer.queue_request(true, vec![(3, 57, -1), (0, 0, 0)]);
            assert!(!observer.poll().unwrap().contains(&Interaction::Reader));
        }
    }

    #[test]
    fn competing_finger_or_key_cancels_the_corner_hold() {
        for other_finger in [false, true] {
            let mut observer = observer();
            observer.queue_request(true, vec![(3, 57, 1), (3, 53, 0), (3, 54, 0), (0, 0, 0)]);
            assert!(observer.poll().unwrap().is_empty());
            observer.clock -= Duration::from_secs(3);
            if other_finger {
                observer.queue_request(
                    true,
                    vec![
                        (3, 47, 31),
                        (3, 57, 2),
                        (3, 53, 1),
                        (3, 54, 1),
                        (0, 0, 0),
                        (3, 57, -1),
                        (3, 47, 0),
                    ],
                );
            } else {
                observer.queue_request(false, vec![(1, 106, 1), (0, 0, 0)]);
            }
            observer.queue_request(true, vec![(3, 57, -1), (0, 0, 0)]);
            assert!(!observer.poll().unwrap().contains(&Interaction::Reader));
        }
    }

    #[test]
    fn bad_snapshot_or_transient_invalid_axis_and_lost_frames_are_refused() {
        let ids = [-1; SLOTS];
        let xs = [MAX_X; SLOTS];
        let mut ys = [MAX_Y; SLOTS];
        validate_seed(&ids, &xs, &ys).unwrap();
        assert!(validate_seed(&ids[..31], &xs, &ys).is_err());
        ys[31] += 1;
        assert!(validate_seed(&ids, &xs, &ys).is_err());
        let mut interrupted = observer();
        interrupted.queue_request(false, vec![(0, 3, 0)]);
        assert!(interrupted.poll().is_err());
        for event in [
            (3, 47, 32),
            (3, 53, -1),
            (3, 53, 768),
            (3, 54, -1),
            (3, 54, 1024),
            (3, 57, 65536),
            (3, 57, -2),
            (0, 3, 0),
        ] {
            let mut observer = observer();
            observer.queue_request(true, vec![event, (3, 53, 0), (3, 54, 0), (0, 0, 0)]);
            assert!(observer.poll().is_err());
            assert!(observer.poll().is_err());
        }
    }
}
