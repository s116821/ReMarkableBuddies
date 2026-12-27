//! Isolated decision model. Only the journal survives loss of either actor.
//! A claim precedes the modeled request. Neither delivery nor its reply is
//! proof of completion, so neither can clear a claim or advance recovery.
use super::restart::Risk;

mod interruption;

// Absolute ticks on one simulated clock. The two groups can drain serially.
const ADMISSION_END: u32 = 10;
const RECOVERY_END: u32 = 240;

#[derive(Debug, Eq, PartialEq)]
enum Journal {
    Fresh,
    StopClaimed,
    StartClaimed,
    Blocked,
}

#[derive(Debug, Eq, PartialEq)]
enum Decision {
    StopEditor,
    StartEditor,
    Wait,
    Restored,
    Refuse,
}

#[derive(Clone, Copy, Eq, PartialEq)]
enum Actor {
    Running,
    ChildRemaining,
    Terminated,
}

#[derive(Clone, Copy, Eq, PartialEq)]
enum Member {
    Draining,
    Drained,
    Starting,
    Verified,
    Replaced,
}

#[derive(Clone, Copy, Eq, PartialEq)]
enum Broker {
    Absent,
    OriginalOwner,
    RestoredOwner,
    ForeignOwner,
}

#[derive(Clone, Copy)]
struct Sample {
    actor: Actor,
    editor: Member,
    sync: Member,
    broker: Broker,
}

impl Journal {
    fn admit(&mut self, now: u32, risks: [Risk; 2]) -> Decision {
        if *self != Self::Fresh || now >= ADMISSION_END || risks != [Risk::Neutral; 2] {
            return Decision::Refuse;
        }
        *self = Self::StopClaimed;
        Decision::StopEditor
    }

    fn recover(&mut self, now: u32, sample: Sample) -> Decision {
        use Member::*;
        if now >= RECOVERY_END || matches!(self, Self::Fresh | Self::Blocked) {
            return Decision::Refuse;
        }
        // A live actor delays a safe transition, never a conflicting observation.
        match (&*self, sample.editor, sample.sync, sample.broker) {
            (Self::StopClaimed, Drained, Drained, Broker::Absent) => {
                if sample.actor != Actor::Terminated {
                    return Decision::Wait;
                }
                *self = Self::StartClaimed;
                Decision::StartEditor
            }
            (Self::StartClaimed, Verified, Verified, Broker::RestoredOwner) => {
                if sample.actor == Actor::Terminated {
                    Decision::Restored
                } else {
                    Decision::Wait
                }
            }
            (
                Self::StopClaimed,
                Draining | Drained,
                Draining,
                Broker::Absent | Broker::OriginalOwner,
            )
            | (Self::StopClaimed, Draining, Drained, Broker::Absent)
            | (
                Self::StartClaimed,
                Drained | Starting | Verified,
                Drained | Starting | Verified,
                Broker::Absent,
            )
            | (Self::StartClaimed, Drained | Starting, Verified, Broker::RestoredOwner) => {
                Decision::Wait
            }
            // A different incarnation or an unowned start cannot later turn
            // into a fresh opportunity just because the groups drain again.
            _ => {
                *self = Self::Blocked;
                Decision::Refuse
            }
        }
    }
}

const SAFE: [Risk; 2] = [Risk::Neutral; 2];
const DRAINED: Sample = Sample {
    actor: Actor::Terminated,
    editor: Member::Drained,
    sync: Member::Drained,
    broker: Broker::Absent,
};
const READY: Sample = Sample {
    actor: Actor::Terminated,
    editor: Member::Verified,
    sync: Member::Verified,
    broker: Broker::RestoredOwner,
};

#[test]
fn both_policies_and_unexpired_admission_precede_the_stop_claim() {
    for risk in [
        Risk::VendorHandler,
        Risk::DirectAction,
        Risk::AutomaticRestart,
    ] {
        for policy in [[risk, Risk::Neutral], [Risk::Neutral, risk]] {
            let mut journal = Journal::Fresh;
            assert_eq!(journal.admit(0, policy), Decision::Refuse);
            assert_eq!(journal, Journal::Fresh);
            assert_eq!(journal.recover(1, DRAINED), Decision::Refuse);
        }
    }
    let mut journal = Journal::Fresh;
    assert_eq!(journal.admit(ADMISSION_END, SAFE), Decision::Refuse);
    assert_eq!(journal, Journal::Fresh);
}

#[test]
fn lost_stop_reply_and_actor_exit_still_require_child_and_both_groups_to_drain() {
    let mut journal = Journal::Fresh;
    assert_eq!(journal.admit(1, SAFE), Decision::StopEditor);
    // The actor disappears before recording any reply. Never repeat the stop.
    assert_eq!(journal.admit(2, SAFE), Decision::Refuse);
    for actor in [Actor::Running, Actor::ChildRemaining] {
        assert_eq!(
            journal.recover(3, Sample { actor, ..DRAINED }),
            Decision::Wait
        );
    }
    for sample in [
        Sample {
            editor: Member::Draining,
            sync: Member::Draining,
            broker: Broker::OriginalOwner,
            ..DRAINED
        },
        Sample {
            editor: Member::Draining,
            ..DRAINED
        },
        Sample {
            sync: Member::Draining,
            ..DRAINED
        },
    ] {
        assert_eq!(journal.recover(90, sample), Decision::Wait);
    }
    assert_eq!(journal.recover(180, DRAINED), Decision::StartEditor);
    assert_eq!(journal.recover(181, READY), Decision::Restored);
}

#[test]
fn exclusive_start_survives_interruption_before_submission_or_after_lost_reply() {
    let mut journal = Journal::Fresh;
    assert_eq!(journal.admit(0, SAFE), Decision::StopEditor);
    assert_eq!(journal.recover(1, DRAINED), Decision::StartEditor);
    assert_eq!(journal, Journal::StartClaimed);
    // Any new helper sees the same journal, even with no observable effect.
    assert_eq!(journal.recover(2, DRAINED), Decision::Wait);
    let starting = Sample {
        editor: Member::Starting,
        ..DRAINED
    };
    assert_eq!(journal.recover(3, starting), Decision::Wait);
    assert_eq!(journal.recover(4, DRAINED), Decision::Wait);
    assert_eq!(journal.admit(5, SAFE), Decision::Refuse);
    assert_eq!(journal.recover(RECOVERY_END, READY), Decision::Refuse);
    let mut expired = Journal::StopClaimed;
    assert_eq!(expired.recover(RECOVERY_END, DRAINED), Decision::Refuse);
}

#[test]
fn only_the_editor_is_requested_and_restoration_waits_for_sync_and_its_broker() {
    let mut journal = Journal::Fresh;
    assert_eq!(journal.admit(0, SAFE), Decision::StopEditor);
    assert_eq!(journal.recover(1, DRAINED), Decision::StartEditor);
    for sync in [Member::Drained, Member::Starting, Member::Verified] {
        let sample = Sample {
            editor: Member::Verified,
            sync,
            ..DRAINED
        };
        assert_eq!(journal.recover(2, sample), Decision::Wait);
    }
    let missing_editor = Sample {
        editor: Member::Drained,
        ..READY
    };
    assert_eq!(journal.recover(2, missing_editor), Decision::Wait);
    assert_eq!(journal.recover(3, READY), Decision::Restored);
    assert_eq!(journal.recover(4, DRAINED), Decision::Wait);
}

#[test]
fn conflicting_observations_never_create_another_attempt() {
    for actor in [Actor::Running, Actor::ChildRemaining, Actor::Terminated] {
        let draining = Sample {
            actor,
            editor: Member::Draining,
            sync: Member::Draining,
            ..DRAINED
        };
        for conflict in [
            Sample {
                editor: Member::Replaced,
                ..draining
            },
            Sample {
                sync: Member::Replaced,
                ..draining
            },
            Sample {
                broker: Broker::ForeignOwner,
                ..draining
            },
            Sample {
                broker: Broker::RestoredOwner,
                ..draining
            },
        ] {
            let mut journal = Journal::StopClaimed;
            assert_eq!(journal.recover(1, conflict), Decision::Refuse);
            assert_eq!(journal.recover(2, DRAINED), Decision::Refuse);
        }
    }
    for (mut journal, sample) in [
        (
            Journal::StopClaimed,
            Sample {
                editor: Member::Starting,
                ..DRAINED
            },
        ),
        (
            Journal::StartClaimed,
            Sample {
                broker: Broker::OriginalOwner,
                ..READY
            },
        ),
        (
            Journal::StartClaimed,
            Sample {
                editor: Member::Replaced,
                ..READY
            },
        ),
        (
            Journal::StartClaimed,
            Sample {
                sync: Member::Replaced,
                ..READY
            },
        ),
        (
            Journal::StartClaimed,
            Sample {
                broker: Broker::ForeignOwner,
                ..READY
            },
        ),
    ] {
        assert_eq!(journal.recover(1, sample), Decision::Refuse);
        assert_eq!(journal.recover(2, DRAINED), Decision::Refuse);
        assert_eq!(journal.recover(3, READY), Decision::Refuse);
    }
}
