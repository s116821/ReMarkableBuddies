//! Opt-in development observation. No provider, service or page effect.
use super::{
    input_observer::InputObserver,
    request_input::{ReleasedReaderInput, RequestInput, ResidentGesture},
    require_rm1_profile, stock_reader,
    touch::TriggerCorner,
};
use anyhow::{ensure, Result};
use std::time::{Duration, Instant};

const SNAPSHOT: &str = r#"{"observation":"saved-notebook","trigger":"snapshot","rendered":true}"#;
const RELEASE: &str =
    r#"{"observation":"saved-notebook","trigger":"reader-release","rendered":true}"#;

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
    let mut input = if seconds == 0 {
        RequestInput::new(TriggerCorner::LowerRight, None)
            .map_err(|_| anyhow::anyhow!("RM1 input unavailable"))?
    } else {
        wait_for_release(seconds).map_err(|_| anyhow::anyhow!("RM1 Reader release not observed"))?
    };
    profile()?;
    stock_reader::observe_rm1_source(&mut input)
        .map_err(|_| anyhow::anyhow!("RM1 saved source unavailable"))?;
    profile()?;
    Ok(if seconds == 0 { SNAPSHOT } else { RELEASE })
}

#[cfg(test)]
mod tests {
    use super::*;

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
