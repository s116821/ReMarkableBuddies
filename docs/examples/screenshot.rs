//! Capture without initializing input devices or requiring provider credentials.
use remarkable_reader_buddy::device::screenshot::CaptureIdentity;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Output {
    Overview,
    ImageOnly,
    Native,
}

fn main() -> anyhow::Result<()> {
    env_logger::Builder::from_env(
        env_logger::Env::default().default_filter_or("info,remarkable_reader_buddy=debug"),
    )
    .format_timestamp_millis()
    .init();
    let (path, output, identity) = parse_args(std::env::args_os().skip(1))?;
    let mut screenshot = match identity {
        Some(identity) => remarkable_reader_buddy::Screenshot::new_for_process(identity)?,
        None => remarkable_reader_buddy::Screenshot::new()?,
    };
    if output == Output::ImageOnly {
        // Saving is outside capture.total, matching the owned-pixel status path.
        screenshot.take_image()?.save(path)?;
        return Ok(());
    }
    screenshot.take_screenshot()?;
    if output == Output::Native {
        std::fs::write(path, screenshot.native_png())?;
        return Ok(());
    }
    screenshot.save_image(&path)
}

fn parse_args(
    mut args: impl Iterator<Item = std::ffi::OsString>,
) -> anyhow::Result<(String, Output, Option<CaptureIdentity>)> {
    let path = args.next().ok_or_else(|| {
        anyhow::anyhow!(
            "Usage: screenshot FILE [--image-only | --native] [--pid PID --start-ticks TICKS --boot-id UUID]"
        )
    })?;
    let mut output = Output::Overview;
    let (mut pid, mut start, mut boot) = (None, None, None);
    while let Some(flag) = args.next() {
        let flag = flag
            .to_str()
            .ok_or_else(|| anyhow::anyhow!("Invalid flag"))?;
        if matches!(flag, "--image-only" | "--native") {
            anyhow::ensure!(output == Output::Overview, "Select only one capture mode");
            output = if flag == "--native" {
                Output::Native
            } else {
                Output::ImageOnly
            };
            continue;
        }
        let value = args
            .next()
            .ok_or_else(|| anyhow::anyhow!("Missing flag value"))?;
        let value = value
            .to_str()
            .ok_or_else(|| anyhow::anyhow!("Invalid flag value"))?;
        match flag {
            "--pid" if pid.is_none() => pid = Some(value.parse::<u32>()?),
            "--start-ticks" if start.is_none() => start = Some(value.parse::<u64>()?),
            "--boot-id" if boot.is_none() => boot = Some(value.to_owned()),
            _ => anyhow::bail!("Unknown or duplicate screenshot flag"),
        }
    }
    let path = path
        .to_str()
        .ok_or_else(|| anyhow::anyhow!("Output path must be UTF-8"))?;
    let identity = match (pid, start, boot) {
        (None, None, None) => None,
        (Some(pid), Some(start), Some(boot)) => Some(CaptureIdentity::new(pid, start, boot)?),
        _ => anyhow::bail!("Capture identity requires --pid, --start-ticks and --boot-id together"),
    };
    Ok((path.to_owned(), output, identity))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(values: &[&str]) -> anyhow::Result<(String, Output, Option<CaptureIdentity>)> {
        parse_args(values.iter().map(std::ffi::OsString::from))
    }

    #[test]
    fn helper_accepts_complete_binding_and_legacy_arguments() {
        assert!(parse(&["frame.png"]).unwrap().2.is_none());
        assert_eq!(
            parse(&["frame.png", "--image-only"]).unwrap().1,
            Output::ImageOnly
        );
        assert_eq!(parse(&["frame.png", "--native"]).unwrap().1, Output::Native);
        let (_, output, identity) = parse(&[
            "frame.png",
            "--pid",
            "42",
            "--image-only",
            "--boot-id",
            "02b2347b-03aa-4a85-8dd7-d731aabf6f3e",
            "--start-ticks",
            "123",
        ])
        .unwrap();
        assert!(output == Output::ImageOnly && identity.is_some());
    }

    #[test]
    fn partial_duplicate_unknown_and_malformed_bindings_refuse_without_discovery() {
        for values in [
            vec![],
            vec!["frame.png", "--pid", "42"],
            vec!["frame.png", "--start-ticks", "123"],
            vec!["frame.png", "--boot-id", "bad"],
            vec!["frame.png", "--pid", "42", "--pid", "43"],
            vec!["frame.png", "--image-only", "--image-only"],
            vec!["frame.png", "--native", "--native"],
            vec!["frame.png", "--native", "--image-only"],
            vec!["frame.png", "--image-only", "--native"],
            vec!["frame.png", "--other", "42"],
            vec!["frame.png", "--pid", "not-number"],
            vec!["frame.png", "--pid"],
            vec![
                "frame.png",
                "--pid",
                "0",
                "--start-ticks",
                "123",
                "--boot-id",
                "02b2347b-03aa-4a85-8dd7-d731aabf6f3e",
            ],
        ] {
            assert!(parse(&values).is_err(), "{values:?}");
        }
    }
}
