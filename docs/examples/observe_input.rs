//! Bounded observation. RM1 observes the lower right and never emits input.
//! On other supported models the optional owned-modifier probe emits Shift down/up.
//! Logs decisions, never typed text or external key values.
#[cfg(target_os = "linux")]
fn main() -> anyhow::Result<()> {
    use remarkable_reader_buddy::device::{
        input_observer::InputObserver, touch::TriggerCorner, DeviceModel,
    };
    use std::time::{Duration, Instant};
    let seconds: u64 = std::env::args()
        .nth(1)
        .unwrap_or_else(|| "30".into())
        .parse()?;
    anyhow::ensure!(
        (1..=60).contains(&seconds),
        "Observer duration must be 1..60 seconds"
    );
    let probe = std::env::args().nth(2);
    anyhow::ensure!(
        probe.as_deref().is_none_or(|s| s == "--owned-modifier"),
        "Unknown observer probe option"
    );
    let corner = match DeviceModel::detect() {
        DeviceModel::Remarkable1 => {
            anyhow::ensure!(probe.is_none(), "RM1 observation is read-only");
            TriggerCorner::LowerRight
        }
        DeviceModel::Remarkable2 | DeviceModel::RemarkablePaperPro => TriggerCorner::UpperRight,
        DeviceModel::Unknown => anyhow::bail!("Unknown input geometry"),
    };
    let mut keyboard = probe.map(|_| remarkable_reader_buddy::Keyboard::new(false, false));
    if keyboard.is_some() {
        std::thread::sleep(Duration::from_secs(1));
    }
    let owned = match keyboard.as_mut() {
        Some(keyboard) => keyboard.owned_sysfs()?,
        None => None,
    };
    let mut observer = InputObserver::new(corner, owned.as_deref())?;
    let (minimum, maximum, selected) = observer.touch_slots()?;
    println!("kernel slots {minimum}..{maximum} selected {selected}");
    let start = Instant::now();
    println!(
        "observer ready; owned_modifier={}; {}s",
        keyboard.is_some(),
        seconds
    );
    if let Some(keyboard) = &mut keyboard {
        let down = keyboard.key_down(evdev::KeyCode::KEY_LEFTSHIFT);
        std::thread::sleep(Duration::from_millis(50));
        let up = keyboard.key_up(evdev::KeyCode::KEY_LEFTSHIFT);
        down?;
        up?;
        println!("owned modifier released");
    }
    while start.elapsed() < Duration::from_secs(seconds) {
        for event in observer.poll()? {
            println!("{}ms {:?}", start.elapsed().as_millis(), event);
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    Ok(())
}

#[cfg(not(target_os = "linux"))]
fn main() {
    eprintln!("Native input observation requires Linux");
}
