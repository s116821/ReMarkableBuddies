//! Opt-in development observation. No provider, service or page effect.
use super::{
    input_observer::InputObserver,
    request_input::{ReleasedReaderInput, RequestInput, ResidentGesture},
    require_rm1_profile, stock_reader,
    touch::TriggerCorner,
};
use crate::workflow::resident_supervisor::service::vendor::rm1::reader_guard;
use anyhow::{ensure, Result};
use remarkable_open_sdk::navigation::{
    gesture::{plan_navigation_input, NavigationInputPlan, Orientation, PageButton, TabletModel},
    LogicalDirection,
};
use std::time::{Duration, Instant};

const SNAPSHOT: &str = r#"{"observation":"saved-notebook","trigger":"snapshot","rendered":true,"views":4,"prepared":["reader","shared"]}"#;
const RELEASE: &str = r#"{"observation":"saved-notebook","trigger":"reader-release","rendered":true,"views":4,"prepared":["reader","shared"]}"#;

fn check_button_plans(
    mut inspect: impl FnMut() -> Result<()>,
    plan: impl Fn(LogicalDirection) -> Option<NavigationInputPlan>,
) -> Result<()> {
    inspect()?;
    for (direction, expected, code) in [
        (LogicalDirection::Next, PageButton::Right, 106),
        (LogicalDirection::Previous, PageButton::Left, 105),
    ] {
        ensure!(
            matches!(plan(direction), Some(NavigationInputPlan::PageButton(button))
                if button == expected && button.linux_key_code() == code),
            "unexpected RM1 portrait plan"
        );
    }
    inspect()
}

/// Check a requested geometry only. No live orientation, page or dispatch
/// authority is inferred from the button device or the SDK's plans.
pub fn inspect_buttons() -> Result<&'static str> {
    let measure = || -> Result<()> {
        let inspect = InputObserver::rm1_button_inspector()?;
        check_button_plans(inspect, |direction| {
            plan_navigation_input(TabletModel::Remarkable1, Orientation::Portrait, direction).ok()
        })
    };
    measure().map_err(|_| anyhow::anyhow!("RM1 button inspection unavailable"))?;
    Ok(r#"{"observation":"idle-page-buttons","portrait_next":106,"portrait_previous":105}"#)
}

fn remaining(deadline: Instant, now: Instant) -> Result<Duration> {
    ensure!(now < deadline, "RM1 Reader wait expired");
    Ok(deadline - now)
}

fn released_input(ready: bool, released: ReleasedReaderInput) -> Result<RequestInput> {
    ensure!(
        ready
            && released.gesture == ResidentGesture::Reader
            && released.released_boot_second.is_some(),
        "RM1 Reader release unverified"
    );
    Ok(released.input)
}

fn wait_for_release(seconds: u8) -> Result<RequestInput> {
    let deadline = Instant::now() + Duration::from_secs(seconds.into());
    let mut ready = false;
    let mut progress = |observer: Option<&InputObserver>| {
        let timeout = remaining(deadline, Instant::now())?;
        if let Some(observer) = observer {
            if !ready && observer.quiescent() {
                eprintln!("rm1-reader-ready");
                ready = true;
            }
            // Park on the observed descriptors. A timeout cannot manufacture
            // a release or cause an unattended snapshot.
            observer.wait_for_input(timeout)?;
            remaining(deadline, Instant::now())?;
        }
        Ok(())
    };
    let release =
        RequestInput::wait_released_reader(TriggerCorner::LowerRight, false, true, &mut progress)?;
    released_input(ready, release)
}

/// The only successful output is a fixed report. Never propagate filenames,
/// page identities, render data or the source error chain to this command.
pub fn observe(seconds: u8) -> Result<&'static str> {
    ensure!(seconds <= 60, "RM1 wait outside 0..60 seconds");
    let profile = || require_rm1_profile().map_err(|_| anyhow::anyhow!("RM1 profile refused"));
    profile()?;
    let services =
        reader_guard().map_err(|_| anyhow::anyhow!("RM1 original services unavailable"))?;
    let mut input = if seconds == 0 {
        RequestInput::new(TriggerCorner::LowerRight, None)
            .map_err(|_| anyhow::anyhow!("RM1 input unavailable"))?
    } else {
        wait_for_release(seconds).map_err(|_| anyhow::anyhow!("RM1 Reader release not observed"))?
    };
    profile()?;
    stock_reader::observe_rm1_source(&mut input, services)
        .map_err(|_| anyhow::anyhow!("RM1 saved source unavailable"))?;
    profile()?;
    Ok(if seconds == 0 { SNAPSHOT } else { RELEASE })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn both_portrait_button_plans_require_two_current_inspections() {
        let plan = |direction| {
            plan_navigation_input(TabletModel::Remarkable1, Orientation::Portrait, direction).ok()
        };
        for fail_at in [1, 2, 3] {
            let mut calls = 0;
            let result = check_button_plans(
                || {
                    calls += 1;
                    ensure!(calls != fail_at, "lost input");
                    Ok(())
                },
                plan,
            );
            assert_eq!(calls, fail_at.min(2));
            assert_eq!(result.is_ok(), fail_at == 3);
        }
    }

    #[test]
    fn missing_wrong_and_swipe_plans_never_qualify() {
        for bad_direction in [LogicalDirection::Next, LogicalDirection::Previous] {
            for invalid in [
                None,
                Some(NavigationInputPlan::PageButton(match bad_direction {
                    LogicalDirection::Next => PageButton::Left,
                    LogicalDirection::Previous => PageButton::Right,
                })),
                Some(
                    plan_navigation_input(
                        TabletModel::Remarkable2,
                        Orientation::Portrait,
                        bad_direction,
                    )
                    .unwrap(),
                ),
            ] {
                let result = check_button_plans(
                    || Ok(()),
                    |direction| {
                        if direction == bad_direction {
                            invalid.clone()
                        } else {
                            plan_navigation_input(
                                TabletModel::Remarkable1,
                                Orientation::Portrait,
                                direction,
                            )
                            .ok()
                        }
                    },
                );
                assert!(result.is_err());
            }
        }
    }

    #[test]
    fn deadline_does_not_qualify_a_release() {
        let now = Instant::now();
        let end = now + Duration::from_secs(1);
        assert_eq!(remaining(end, now).unwrap(), Duration::from_secs(1));
        assert!(remaining(end, end).is_err());
        assert!(remaining(end, end + Duration::from_nanos(1)).is_err());
        assert!(observe(61).is_err());
    }

    #[test]
    fn only_timed_reader_input_can_use_the_release_path() {
        for (ready, gesture, stamp, admitted) in [
            (false, ResidentGesture::Reader, Some(1), false),
            (true, ResidentGesture::Reader, Some(1), true),
            (true, ResidentGesture::Reader, None, false),
            (true, ResidentGesture::BlankStart, Some(1), false),
            (true, ResidentGesture::Undo, Some(1), false),
            (true, ResidentGesture::Redo, Some(1), false),
        ] {
            let released = ReleasedReaderInput {
                input: RequestInput::scripted(vec![]),
                released_at: Instant::now(),
                released_boot_second: stamp,
                gesture,
            };
            assert_eq!(released_input(ready, released).is_ok(), admitted);
        }
        assert_ne!(SNAPSHOT, RELEASE);
    }
}
