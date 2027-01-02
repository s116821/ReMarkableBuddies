//! Shared contact-frame policy. Native and simulated input feed complete SYN frames.
use super::touch::TriggerCorner;
use std::time::Duration;

const HOLD: Duration = Duration::from_secs(2);
const FORMATION: Duration = Duration::from_millis(250);
const RELEASE: Duration = Duration::from_millis(500);
const STATIONARY_JITTER: u32 = 8;

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Contact {
    pub slot: u8,
    pub tracking: i32,
    pub x: i32,
    pub y: i32,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Interaction {
    Reader,
    BlankStart,
    Undo,
    Redo,
    Invalidated,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum CornerHoldRejection {
    Short,
    LeftCorner,
    ExtraContact,
    ReplacedContact,
    Interrupted,
}

impl CornerHoldRejection {
    fn label(self) -> &'static str {
        match self {
            Self::Short => "short",
            Self::LeftCorner => "left-corner",
            Self::ExtraContact => "extra-contact",
            Self::ReplacedContact => "replaced-contact",
            Self::Interrupted => "interrupted",
        }
    }
}

struct Session {
    reference: Vec<Contact>,
    current: Vec<Contact>,
    since: Duration,
    reader_down: Option<Duration>,
    reader_held_in_corner: bool,
    // An uninterrupted candidate can only be rejected for a short hold.
    corner_hold: Option<CornerHoldRejection>,
    invalidated: bool,
    blocked: bool,
    qualified: Option<Interaction>,
    releasing: Option<Duration>,
}

pub struct ContactReducer {
    corner: TriggerCorner,
    session: Option<Session>,
    blank_start: bool,
    log_corner_holds: bool,
}
impl ContactReducer {
    pub fn new(corner: TriggerCorner) -> Self {
        Self {
            corner,
            session: None,
            blank_start: false,
            log_corner_holds: false,
        }
    }

    #[cfg(any(target_os = "linux", test))]
    pub(crate) fn enable_blank_start(&mut self) {
        self.blank_start = true;
    }

    #[cfg(any(target_os = "linux", test))]
    pub(super) fn enable_corner_hold_logging(&mut self) {
        self.log_corner_holds = true;
    }

    #[cfg(target_os = "linux")]
    pub(super) fn discard_seeded_corner_hold(&mut self) {
        if let Some(session) = &mut self.session {
            session.corner_hold = None;
        }
    }

    pub fn cancel(&mut self) -> Interaction {
        if let Some(session) = &mut self.session {
            if session.corner_hold == Some(CornerHoldRejection::Short) {
                session.corner_hold = Some(CornerHoldRejection::Interrupted);
            }
            session.blocked = true;
            session.invalidated = true;
        }
        Interaction::Invalidated
    }

    /// Must also be called on a timer with the last frame so stationary contacts
    /// qualify without requiring the hardware to send redundant position events.
    pub fn frame(&mut self, contacts: &[Contact], now: Duration) -> Vec<Interaction> {
        self.frame_at(contacts, now, None)
    }

    // Only Reader measures the interval between hardware reports. Stationary
    // multi-finger gestures still use the timer that qualifies them.
    pub(super) fn frame_at(
        &mut self,
        contacts: &[Contact],
        now: Duration,
        reported: Option<Duration>,
    ) -> Vec<Interaction> {
        let mut contacts = contacts.to_vec();
        contacts.sort_by_key(|c| c.slot);
        let mut events = Vec::new();
        if contacts.is_empty() {
            if let Some(session) = self.session.take() {
                let held = match (session.reader_down, reported) {
                    (Some(down), Some(up)) => up.saturating_sub(down),
                    _ => now.saturating_sub(session.since),
                };
                // Native corner menus act on release. Dispatching earlier lets
                // the release reopen a menu after Reader has dismissed it.
                if !session.blocked && session.reader_held_in_corner && held >= HOLD {
                    return vec![Interaction::Reader];
                }
                if let Some(reason) = session.corner_hold {
                    log::info!("Reader corner hold rejected reason={}", reason.label());
                }
                if !session.blocked
                    && !session.invalidated
                    && session
                        .releasing
                        .is_none_or(|start| now.saturating_sub(start) <= RELEASE)
                {
                    if let Some(action) = session.qualified {
                        events.push(action);
                    } else {
                        events.push(Interaction::Invalidated);
                    }
                } else if !session.invalidated {
                    events.push(Interaction::Invalidated);
                }
            }
            return events;
        }
        let reader_in_corner = matches!(
            contacts.as_slice(),
            [contact] if self.corner.contains(contact.x, contact.y)
        );
        let session = self.session.get_or_insert_with(|| Session {
            reference: contacts.clone(),
            current: contacts.clone(),
            since: now,
            reader_down: reported,
            reader_held_in_corner: reader_in_corner,
            corner_hold: (self.log_corner_holds && reader_in_corner)
                .then_some(CornerHoldRejection::Short),
            invalidated: false,
            blocked: false,
            qualified: None,
            releasing: None,
        });
        session.reader_held_in_corner &= reader_in_corner;
        let same_id = |a: &Contact, b: &Contact| a.slot == b.slot && a.tracking == b.tracking;
        let contains = |list: &[Contact], item: &Contact| list.iter().any(|old| same_id(old, item));
        // Multi-finger gestures require stillness. Reader instead tracks one
        // continuous contact inside the corner, including normal finger drift.
        let moved = contacts.iter().any(|contact| {
            session
                .reference
                .iter()
                .find(|old| same_id(old, contact))
                .is_some_and(|old| {
                    old.x.abs_diff(contact.x) > STATIONARY_JITTER
                        || old.y.abs_diff(contact.y) > STATIONARY_JITTER
                })
        });
        let duplicates = contacts.windows(2).any(|pair| pair[0].slot == pair[1].slot)
            || contacts
                .iter()
                .any(|c| c.tracking < 0 || usize::from(c.slot) >= super::contact_frames::MAX_SLOTS);
        let same = contacts.len() == session.current.len()
            && contacts
                .iter()
                .zip(&session.current)
                .all(|(a, b)| same_id(a, b));
        if session.corner_hold == Some(CornerHoldRejection::Short) {
            session.corner_hold = if contacts.len() > 1 {
                Some(CornerHoldRejection::ExtraContact)
            } else if !same {
                Some(CornerHoldRejection::ReplacedContact)
            } else if !reader_in_corner {
                Some(CornerHoldRejection::LeftCorner)
            } else {
                session.corner_hold
            };
        }
        if duplicates {
            session.blocked = true;
        }
        if !same {
            if session.qualified.is_some() {
                // After qualification, only stationary staggered lifts are valid.
                if contacts.iter().all(|c| contains(&session.current, c)) {
                    session.releasing.get_or_insert(now);
                } else {
                    session.blocked = true;
                }
            } else if session.current.iter().all(|c| contains(&contacts, c)) {
                session.reference = contacts.clone();
                session.since = now;
            } else {
                session.blocked = true;
            }
            session.current = contacts.clone();
        }
        if session
            .releasing
            .is_some_and(|start| now.saturating_sub(start) > RELEASE)
        {
            session.blocked = true;
        }
        let elapsed = now.saturating_sub(session.since);
        if session.qualified.is_none()
            && !session.blocked
            && !session.invalidated
            && !moved
            && elapsed >= HOLD
        {
            session.qualified = match contacts.len() {
                2 => Some(Interaction::Redo),
                3 if self.blank_start => Some(Interaction::BlankStart),
                4 => Some(Interaction::Undo),
                _ => None,
            };
        }
        if !session.invalidated
            && (moved
                || session.blocked
                || (session.qualified.is_none()
                    && !matches!(contacts.len(), 2 | 4)
                    && !(self.blank_start && contacts.len() == 3)
                    && elapsed >= FORMATION))
        {
            session.invalidated = true;
            // A single finger can lose Undo/Redo eligibility while retaining
            // the corner hold. Do not invalidate that same queued Reader lift.
            if reported.is_none() || session.blocked || !session.reader_held_in_corner {
                events.push(Interaction::Invalidated);
            }
        }
        events
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn contacts(n: u8) -> Vec<Contact> {
        (0..n)
            .map(|slot| Contact {
                slot,
                tracking: 10 + i32::from(slot),
                x: 200 + i32::from(slot) * 70,
                y: 600,
            })
            .collect()
    }
    fn ms(n: u64) -> Duration {
        Duration::from_millis(n)
    }
    #[test]
    fn stationary_holds_fire_only_after_full_release_and_rearm() {
        for (count, expected) in [(2, Interaction::Redo), (4, Interaction::Undo)] {
            let mut reducer = ContactReducer::new(TriggerCorner::LowerLeft);
            let points = contacts(count);
            assert!(reducer.frame(&points, ms(0)).is_empty());
            assert!(reducer.frame(&points, ms(1999)).is_empty());
            assert!(reducer.frame(&points, ms(2000)).is_empty());
            assert!(reducer.frame(&points, ms(4000)).is_empty());
            assert_eq!(reducer.frame(&[], ms(4001)), vec![expected]);
            assert!(reducer.frame(&[], ms(5000)).is_empty());
            assert!(reducer.frame(&points, ms(6000)).is_empty());
            assert_eq!(reducer.frame(&[], ms(6100)), vec![Interaction::Invalidated]);
        }
    }

    #[test]
    fn installed_blank_start_requires_a_distinct_complete_release() {
        let points = contacts(3);
        let mut ordinary = ContactReducer::new(TriggerCorner::LowerLeft);
        ordinary.frame(&points, ms(0));
        assert_eq!(
            ordinary.frame(&points, ms(2000)),
            vec![Interaction::Invalidated]
        );
        assert!(ordinary.frame(&[], ms(2400)).is_empty());

        let mut installed = ContactReducer::new(TriggerCorner::LowerLeft);
        installed.enable_blank_start();
        for (index, (count, action)) in [
            (2, Interaction::Redo),
            (3, Interaction::BlankStart),
            (4, Interaction::Undo),
            (3, Interaction::BlankStart),
        ]
        .into_iter()
        .enumerate()
        {
            let start = index as u64 * 3000;
            let points = contacts(count);
            assert!(installed.frame(&points, ms(start)).is_empty());
            assert!(installed.frame(&points, ms(start + 2000)).is_empty());
            assert!(installed.frame(&points[..1], ms(start + 2100)).is_empty());
            assert_eq!(installed.frame(&[], ms(start + 2200)), vec![action]);
            assert!(installed.frame(&[], ms(start + 2300)).is_empty());
        }
    }
    #[test]
    fn staggered_formation_and_lifts_do_not_emit_transient_two_contact_action() {
        let mut reducer = ContactReducer::new(TriggerCorner::LowerLeft);
        for count in 1..=4 {
            assert!(reducer
                .frame(&contacts(count), ms(u64::from(count) * 100))
                .is_empty());
        }
        assert!(reducer.frame(&contacts(4), ms(2400)).is_empty());
        let points = contacts(4);
        for released in 1..4 {
            assert!(reducer
                .frame(&points[released..], ms(2500 + released as u64 * 100))
                .is_empty());
        }
        assert_eq!(reducer.frame(&[], ms(2900)), vec![Interaction::Undo]);
    }
    #[test]
    fn motion_dropout_new_tracking_and_slow_single_contact_invalidate() {
        for variant in 0..4 {
            let mut reducer = ContactReducer::new(TriggerCorner::LowerLeft);
            let mut points = contacts(4);
            reducer.frame(&points, ms(0));
            match variant {
                0 => points[3].x += 20,
                1 => {
                    points.pop();
                }
                2 => points[2].tracking += 99,
                _ => {
                    points = contacts(1);
                }
            }
            assert_eq!(
                reducer.frame(&points, ms(1000)),
                vec![Interaction::Invalidated]
            );
            assert!(reducer.frame(&points, ms(4000)).is_empty());
            assert!(reducer.frame(&[], ms(4100)).is_empty());
        }
        let mut reducer = ContactReducer::new(TriggerCorner::LowerLeft);
        reducer.frame(&contacts(1), ms(0));
        assert_eq!(
            reducer.frame(&contacts(1), ms(250)),
            vec![Interaction::Invalidated]
        );
        reducer.frame(&contacts(2), ms(300));
        assert!(reducer.frame(&contacts(2), ms(3000)).is_empty());
        assert!(reducer.frame(&[], ms(3100)).is_empty());
    }
    #[test]
    fn corner_trigger_survives_history_invalidation_and_requires_release_to_repeat() {
        let mut reducer = ContactReducer::new(TriggerCorner::LowerLeft);
        let corner = [Contact {
            slot: 0,
            tracking: 1,
            x: 30,
            y: 970,
        }];
        reducer.frame(&corner, ms(0));
        assert_eq!(
            reducer.frame(&corner, ms(250)),
            vec![Interaction::Invalidated]
        );
        assert!(reducer.frame(&corner, ms(2000)).is_empty());
        assert!(reducer.frame(&corner, ms(6000)).is_empty());
        assert_eq!(reducer.frame(&[], ms(6001)), vec![Interaction::Reader]);
        assert!(reducer.frame(&[], ms(7000)).is_empty());
        reducer.frame(&corner, ms(8000));
        reducer.frame(&corner, ms(9999));
        assert_eq!(reducer.frame(&[], ms(10000)), vec![Interaction::Reader]);
        reducer.frame(&corner, ms(11000));
        reducer.cancel();
        assert!(reducer.frame(&[], ms(14000)).is_empty());
    }
    #[test]
    fn reader_hold_stays_in_the_corner_for_every_complete_frame() {
        let mut reducer = ContactReducer::new(TriggerCorner::LowerRight);
        reducer.enable_corner_hold_logging();
        let inside = Contact {
            slot: 0,
            tracking: 1,
            x: 684,
            y: 940,
        };
        // Both coordinate changes are smaller than the stationary jitter allowance.
        let outside = Contact { x: 680, ..inside };
        let inside_jitter = Contact {
            x: 681,
            y: 937,
            ..inside
        };

        assert!(reducer.frame(&[inside], ms(0)).is_empty());
        assert_eq!(
            reducer.session.as_ref().unwrap().corner_hold,
            Some(CornerHoldRejection::Short)
        );
        assert_eq!(
            reducer.frame(&[outside], ms(500)),
            vec![Interaction::Invalidated]
        );
        assert!(reducer.frame(&[inside], ms(1000)).is_empty());
        assert_eq!(
            reducer.session.as_ref().unwrap().corner_hold,
            Some(CornerHoldRejection::LeftCorner)
        );
        assert!(reducer.frame(&[], ms(2200)).is_empty());
        assert!(reducer.session.is_none());

        assert!(reducer.frame(&[outside], ms(3000)).is_empty());
        assert_eq!(
            reducer.frame(&[inside], ms(4800)),
            vec![Interaction::Invalidated]
        );
        assert_eq!(reducer.session.as_ref().unwrap().corner_hold, None);
        assert!(reducer.frame(&[], ms(5100)).is_empty());

        assert!(reducer.frame(&[inside], ms(6000)).is_empty());
        assert!(reducer.frame(&[inside_jitter], ms(6100)).is_empty());
        assert_eq!(reducer.frame(&[], ms(8000)), vec![Interaction::Reader]);
        assert!(reducer.frame(&[], ms(8100)).is_empty());

        assert!(reducer.frame(&[inside], ms(9000)).is_empty());
        assert_eq!(
            reducer.session.as_ref().unwrap().corner_hold,
            Some(CornerHoldRejection::Short)
        );
        assert_eq!(reducer.frame(&[], ms(9150)), vec![Interaction::Invalidated]);
        assert!(reducer.session.is_none());
    }

    #[test]
    fn single_finger_can_settle_inside_the_corner_without_arming_other_gestures() {
        let mut reducer = ContactReducer::new(TriggerCorner::LowerRight);
        reducer.enable_corner_hold_logging();
        let start = Contact {
            slot: 0,
            tracking: 1,
            x: 712,
            y: 970,
        };
        let settled = Contact {
            x: 729,
            y: 982,
            ..start
        };
        assert!(reducer.frame(&[start], ms(0)).is_empty());
        assert_eq!(
            reducer.frame(&[settled], ms(100)),
            vec![Interaction::Invalidated]
        );
        assert_eq!(reducer.frame(&[], ms(2200)), vec![Interaction::Reader]);
        assert!(reducer.frame(&[], ms(2300)).is_empty());

        // Drift first reported with the second finger still cancels both actions.
        reducer.frame(&[start], ms(3000));
        let second = Contact {
            slot: 1,
            tracking: 2,
            ..settled
        };
        assert_eq!(
            reducer.frame(&[settled, second], ms(3150)),
            vec![Interaction::Invalidated]
        );
        assert!(reducer.frame(&[settled, second], ms(5400)).is_empty());
        assert_eq!(
            reducer.session.as_ref().unwrap().corner_hold,
            Some(CornerHoldRejection::ExtraContact)
        );
        assert!(reducer.frame(&[], ms(5500)).is_empty());

        // Keeping the same slot does not let a replacement finger finish the hold.
        reducer.frame(&[start], ms(6000));
        reducer.frame(&[settled], ms(6300));
        let replacement = Contact {
            tracking: 3,
            ..settled
        };
        reducer.frame(&[replacement], ms(6500));
        assert_eq!(
            reducer.session.as_ref().unwrap().corner_hold,
            Some(CornerHoldRejection::ReplacedContact)
        );
        assert!(reducer.frame(&[], ms(8500)).is_empty());
    }

    #[test]
    fn prolonged_partial_release_and_event_loss_never_mutate() {
        let mut reducer = ContactReducer::new(TriggerCorner::LowerLeft);
        reducer.frame(&contacts(4), ms(0));
        reducer.frame(&contacts(4), ms(2000));
        reducer.frame(&contacts(2), ms(2100));
        assert_eq!(
            reducer.frame(&contacts(2), ms(2700)),
            vec![Interaction::Invalidated]
        );
        assert!(reducer.frame(&[], ms(2800)).is_empty());
        reducer.frame(&contacts(2), ms(3000));
        assert_eq!(reducer.cancel(), Interaction::Invalidated);
        assert!(reducer.frame(&contacts(2), ms(6000)).is_empty());
        assert!(reducer.frame(&[], ms(6100)).is_empty());
    }
}
