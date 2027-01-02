pub mod backend;
#[cfg(any(target_os = "linux", test))]
mod capture_recovery;
pub mod contact_frames;
#[cfg(any(target_os = "linux", test))]
mod history_readiness;
#[cfg(target_os = "linux")]
pub mod input_observer;
pub mod interaction;
pub mod keyboard;
#[cfg(target_os = "linux")]
pub mod native_history;
pub mod native_page;
pub mod native_text;
#[cfg(any(target_os = "linux", test))]
mod navigation_completion;
#[cfg(any(target_os = "linux", test))]
mod owned_pen_window;
#[cfg(any(target_os = "linux", test))]
mod owned_touch_window;
pub mod pen;
#[cfg(any(target_os = "linux", test))]
mod request_guard;
#[cfg(target_os = "linux")]
pub mod request_input;
#[cfg(all(target_os = "linux", feature = "development-rm1-observation"))]
pub mod rm1_preflight;
pub mod screenshot;
#[cfg(any(target_os = "linux", test))]
mod status_readiness;
pub mod status_style;
#[cfg(all(target_os = "linux", feature = "installed-resident-output"))]
pub(crate) mod stock_notebook;
#[cfg(all(target_os = "linux", feature = "installed-resident-output"))]
pub(crate) mod stock_reader;
#[cfg(all(target_os = "linux", feature = "development-input-diagnostics"))]
mod tap_echo_raw;
pub mod touch;
#[cfg(any(target_os = "linux", test))]
mod trigger_dismiss;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DeviceModel {
    Remarkable1,
    Remarkable2,
    RemarkablePaperPro,
    Unknown,
}

impl DeviceModel {
    pub fn detect() -> Self {
        let revision = std::fs::read_to_string("/etc/hwrevision").unwrap_or_default();
        let machine = std::fs::read_to_string("/sys/devices/soc0/machine").unwrap_or_default();
        Self::identify(&revision, &machine)
    }

    fn identify(revision: &str, machine: &str) -> Self {
        // Keep first-generation identity even on unsupported firmware. Never
        // route a contradictory RM1 board through a different output profile.
        let revision = revision.strip_suffix('\n').unwrap_or(revision);
        match revision {
            "reMarkable1 1.0" => Self::Remarkable1,
            _ if machine.trim() == "reMarkable 1.0" => Self::Unknown,
            "reMarkable2 1.0" => Self::Remarkable2,
            "ferrari 1.0" => Self::RemarkablePaperPro,
            _ => Self::Unknown,
        }
    }

    pub fn name(&self) -> &str {
        match self {
            Self::Remarkable1 => "Remarkable1",
            Self::Remarkable2 => "Remarkable2",
            Self::RemarkablePaperPro => "RemarkablePaperPro",
            Self::Unknown => "Unknown",
        }
    }

    #[cfg(target_os = "linux")]
    fn output_nodes(self) -> anyhow::Result<OutputNodes> {
        match self {
            Self::Remarkable2 => Ok(OutputNodes {
                touch: "/dev/input/event2",
                pen: "/dev/input/event1",
            }),
            Self::RemarkablePaperPro => Ok(OutputNodes {
                touch: "/dev/input/event3",
                pen: "/dev/input/event2",
            }),
            Self::Remarkable1 | Self::Unknown => {
                anyhow::bail!("Generic input emission unavailable for {}", self.name())
            }
        }
    }
}

#[cfg(target_os = "linux")]
struct OutputNodes {
    touch: &'static str,
    pen: &'static str,
}

fn matches_rm1_profile(model: DeviceModel, machine: &str, release: &str) -> bool {
    let mut versions = release
        .lines()
        .filter(|line| line.trim_start().starts_with("IMG_VERSION="));
    model == DeviceModel::Remarkable1
        && machine == "reMarkable 1.0\n"
        && versions.next() == Some("IMG_VERSION=\"3.29.1.0\"")
        && versions.next().is_none()
}

/// Admit only read-only RM1 observations. Each observer validates its own
/// device descriptor and geometry independently of this platform check.
pub fn require_rm1_profile() -> anyhow::Result<()> {
    anyhow::ensure!(
        cfg!(all(
            target_os = "linux",
            target_arch = "arm",
            target_endian = "little"
        )) && matches_rm1_profile(
            DeviceModel::detect(),
            &std::fs::read_to_string("/sys/devices/soc0/machine")?,
            &std::fs::read_to_string("/etc/os-release")?,
        ),
        "Unsupported reMarkable 1 observation profile"
    );
    Ok(())
}

#[cfg(all(test, target_os = "linux"))]
mod profile_tests {
    use super::*;
    const MACHINE: &str = "reMarkable 1.0\n";
    const RELEASE: &str = "ID=codex\nIMG_VERSION=\"3.29.1.0\"\n";

    #[test]
    fn rm1_observation_is_independent_of_generic_output() {
        let model = DeviceModel::identify("reMarkable1 1.0\n", MACHINE);
        assert_eq!(model, DeviceModel::Remarkable1);
        assert!(matches_rm1_profile(model, MACHINE, RELEASE));
        assert!(model.output_nodes().is_err());
        assert!(!matches_rm1_profile(model, "reMarkable2 1.0\n", RELEASE));
        for release in [
            "",
            "IMG_VERSION=\"3.29.1.01\"",
            "IMG_VERSION=\"3.29.2.1\"",
            &format!("{RELEASE}{RELEASE}"),
        ] {
            assert!(!matches_rm1_profile(model, MACHINE, release));
        }
        for revision in [
            "",
            "reMarkable1 1.01",
            "reMarkable1 1.0\nreMarkable2 1.0",
            "reMarkable2 1.0",
            "ferrari 1.0",
        ] {
            let unknown = DeviceModel::identify(revision, MACHINE);
            assert_eq!(unknown, DeviceModel::Unknown);
            assert!(!matches_rm1_profile(unknown, MACHINE, RELEASE));
            assert!(unknown.output_nodes().is_err());
        }
    }

    #[test]
    fn existing_output_profiles_remain_distinct() {
        for (revision, model, touch, pen) in [
            (
                "reMarkable2 1.0\n",
                DeviceModel::Remarkable2,
                "/dev/input/event2",
                "/dev/input/event1",
            ),
            (
                "ferrari 1.0",
                DeviceModel::RemarkablePaperPro,
                "/dev/input/event3",
                "/dev/input/event2",
            ),
        ] {
            assert_eq!(DeviceModel::identify(revision, ""), model);
            assert!(!matches_rm1_profile(model, MACHINE, RELEASE));
            let nodes = model.output_nodes().unwrap();
            assert_eq!((nodes.touch, nodes.pen), (touch, pen));
        }
    }
}
