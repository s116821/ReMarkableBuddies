//! Translate the bounded PID1 property subset into the existing snapshot format.
use anyhow::{bail, ensure, Context, Result};
use std::{collections::HashMap, fmt::Write};
use zbus::{OwnedObjectPath, OwnedVariant, Type};

pub(super) type Selected = Vec<(&'static str, String)>;

// Borrow the full GetAll reply. Only the fields used by this snapshot need
// owned values for the typed conversions below.
pub(super) fn selected(
    mut fields: HashMap<&str, zbus::Variant<'_>>,
    keys: &[&'static str],
    size: &mut usize,
) -> Result<Selected> {
    ensure!(!keys.is_empty(), "empty D-Bus service property selection");
    let mut record = Vec::with_capacity(keys.len());
    // Preserve the key=value plus newline budget and the separator between units.
    if *size != 0 {
        *size += 1;
    }
    for &key in keys {
        let value = fields
            .remove(key)
            .context("missing D-Bus service property")?;
        let value = property(key, value.try_into_owned()?)?;
        ensure!(
            !value.bytes().any(|byte| byte.is_ascii_control()),
            "control byte in D-Bus service property"
        );
        *size += key.len() + value.len() + 2;
        ensure!(*size <= super::LIMIT, "service observation exceeds bound");
        record.push((key, value));
    }
    Ok(record)
}

#[cfg(feature = "development-resident-bootstrap")]
pub(super) struct BootstrapProperties {
    pub(super) runtime_max_us: u64,
    pub(super) exec_path: String,
    pub(super) exec_argv: Vec<String>,
    pub(super) policy: std::collections::BTreeMap<String, String>,
}

#[cfg(feature = "development-resident-bootstrap")]
pub(super) fn bootstrap(
    mut fields: HashMap<String, OwnedVariant>,
    unit: &str,
) -> Result<BootstrapProperties> {
    let mut take = |key: &str| {
        fields
            .remove(key)
            .context("missing bootstrap service property")
    };
    ensure!(
        property("Id", take("Id")?)? == unit,
        "bootstrap service identity mismatch"
    );
    let runtime_max_us = decode(take("RuntimeMaxUSec")?)?;
    // The Service ExecStart tuple includes process status after the command
    // identity. Status is not part of the configured command.
    type ExecStart = (String, Vec<String>, bool, u64, u64, u64, u64, u32, i32, i32);
    let commands: Vec<ExecStart> = decode(take("ExecStart")?)?;
    let [(exec_path, exec_argv, ignore_errors, ..)]: [ExecStart; 1] = commands
        .try_into()
        .ok()
        .context("expected one bootstrap service command")?;
    ensure!(!ignore_errors, "bootstrap service command ignores errors");

    let mut policy = std::collections::BTreeMap::new();
    for key in ["Before", "OnSuccessJobMode", "OnFailureJobMode"] {
        policy.insert(key.to_owned(), property(key, take(key)?)?);
    }
    let mut bytes = "RuntimeMaxUSec=\nExecStart=\n".len() + 20;
    for value in std::iter::once(&exec_path)
        .chain(&exec_argv)
        .chain(policy.values())
    {
        ensure!(
            !value.bytes().any(|byte| byte.is_ascii_control()),
            "control byte in bootstrap service property"
        );
        bytes += value.len() + 1;
    }
    bytes += policy.keys().map(|key| key.len() + 2).sum::<usize>();
    ensure!(
        bytes <= super::LIMIT,
        "bootstrap service properties exceed bound"
    );
    Ok(BootstrapProperties {
        runtime_max_us,
        exec_path,
        exec_argv,
        policy,
    })
}

fn property(key: &str, value: OwnedVariant) -> Result<String> {
    match key {
        "Id" => {
            let unit: String = decode(value)?;
            super::validate_unit(&unit)?;
            Ok(unit)
        }
        "LoadState" | "ActiveState" | "SubState" | "ControlGroup" | "Type" | "KillMode"
        | "Restart" | "RestartMode" | "FragmentPath" | "OnSuccessJobMode" | "OnFailureJobMode"
        | "NotifyAccess" | "BusName" | "WorkingDirectory" | "User" | "Group" => decode(value),
        #[cfg(feature = "development-rm1-observation")]
        "FailureAction" | "SuccessAction" | "StartLimitAction" | "JobTimeoutAction" => {
            decode(value)
        }
        "NeedDaemonReload" | "Delegate" | "DefaultDependencies" | "SendSIGKILL" => {
            Ok(if decode::<bool>(value)? { "yes" } else { "no" }.into())
        }
        #[cfg(feature = "development-rm1-observation")]
        "NRestarts" => Ok(decode::<u32>(value)?.to_string()),
        "MainPID" | "ControlPID" | "ExecMainPID" => Ok(decode::<u32>(value)?.to_string()),
        "ExecMainStartTimestampMonotonic" => Ok(decode::<u64>(value)?.to_string()),
        "Nice" | "KillSignal" | "FinalKillSignal" => Ok(decode::<i32>(value)?.to_string()),
        "UMask" => {
            let mask = decode::<u32>(value)?;
            ensure!(mask <= 0o777, "invalid D-Bus service umask");
            Ok(format!("{mask:04o}"))
        }
        "WatchdogUSec" | "TimeoutStopUSec" | "TimeoutStartUSec" => Ok(timespan(decode(value)?)),
        "DropInPaths" | "OnSuccess" | "OnFailure" | "Conflicts" | "After" | "Requires"
        | "Wants" | "BindsTo" | "PartOf" | "Before" => {
            let values: Vec<String> = decode(value)?;
            // Admitted paths and unit names are unquoted systemctl tokens.
            // Reject entries that cannot be represented faithfully by a space join.
            ensure!(
                values.iter().all(|item| {
                    !item.is_empty()
                        && item
                            .bytes()
                            .all(|byte| byte.is_ascii_alphanumeric() || b"/_:.@-".contains(&byte))
                }),
                "unsupported D-Bus service property token"
            );
            Ok(values.join(" "))
        }
        "InvocationID" => {
            let bytes: Vec<u8> = decode(value)?;
            ensure!(
                bytes.is_empty() || (bytes.len() == 16 && bytes.iter().any(|byte| *byte != 0)),
                "invalid D-Bus service invocation identity"
            );
            let mut id = String::new();
            for byte in bytes {
                write!(id, "{byte:02x}")?;
            }
            Ok(id)
        }
        "Job" => {
            let (id, path): (u32, OwnedObjectPath) = decode(value)?;
            if id == 0 {
                ensure!(path.as_str() == "/", "invalid cleared D-Bus service job");
                Ok(String::new())
            } else {
                ensure!(
                    path.as_str() == format!("/org/freedesktop/systemd1/job/{id}"),
                    "invalid D-Bus service job path"
                );
                Ok(id.to_string())
            }
        }
        "RestartForceExitStatus" => restart_status(value),
        _ => bail!("unsupported D-Bus service property"),
    }
}

fn decode<T: Type + TryFrom<OwnedVariant>>(value: OwnedVariant) -> Result<T> {
    // Exact signatures also reject empty arrays of a different element type
    // and malformed structs before their tuple conversion.
    ensure!(
        value.value_signature() == T::SIGNATURE,
        "invalid D-Bus service property signature"
    );
    T::try_from(value).map_err(|_| anyhow::anyhow!("invalid D-Bus service property value"))
}

fn restart_status(value: OwnedVariant) -> Result<String> {
    use nix::libc::{SIGHUP, SIGINT, SIGPIPE, SIGTERM};

    let (statuses, signals): (Vec<i32>, Vec<i32>) = decode(value)?;
    ensure!(
        statuses.iter().all(|status| (0..=255).contains(status)),
        "invalid D-Bus restart exit status"
    );
    let mut values: Vec<_> = statuses
        .into_iter()
        .map(|status| status.to_string())
        .collect();
    for signal in signals {
        let name = match signal {
            SIGHUP => "HUP",
            SIGINT => "INT",
            SIGPIPE => "PIPE",
            SIGTERM => "TERM",
            _ => bail!("unsupported D-Bus restart signal"),
        };
        values.push(name.into());
    }
    Ok(values.join(" "))
}

fn timespan(mut micros: u64) -> String {
    if micros == u64::MAX {
        return "infinity".into();
    }
    if micros == 0 {
        return "0".into();
    }

    // Match systemctl's microsecond timespan display without rounding.
    const SECOND: u64 = 1_000_000;
    const MINUTE: u64 = 60 * SECOND;
    let mut parts = Vec::new();
    for (unit, suffix, precision) in [
        (31_557_600 * SECOND, "y", 0),
        (2_629_800 * SECOND, "month", 0),
        (604_800 * SECOND, "w", 0),
        (86_400 * SECOND, "d", 0),
        (3_600 * SECOND, "h", 0),
        (MINUTE, "min", 0),
        (SECOND, "s", 6),
        (1_000, "ms", 3),
        (1, "us", 0),
    ] {
        if micros < unit {
            continue;
        }
        let remainder = micros % unit;
        let whole = micros / unit;
        if micros < MINUTE && remainder != 0 {
            parts.push(format!("{whole}.{remainder:0precision$}{suffix}"));
            break;
        }
        parts.push(format!("{whole}{suffix}"));
        micros = remainder;
    }
    parts.join(" ")
}

#[cfg(test)]
mod tests {
    use super::*;
    use zbus::{Array, ObjectPath, Structure, Variant};

    #[test]
    fn selected_properties_match_existing_snapshot_values() -> Result<()> {
        let job_path = ObjectPath::try_from("/org/freedesktop/systemd1/job/9")?;
        let empty_path = ObjectPath::try_from("/")?;
        let restart_status =
            Structure::from((vec![75_i32], vec![nix::libc::SIGHUP, nix::libc::SIGTERM]));
        for (key, value, expected) in [
            (
                "Job",
                Variant::Structure(Structure::from((0_u32, empty_path))),
                "",
            ),
            (
                "Job",
                Variant::Structure(Structure::from((9_u32, job_path))),
                "9",
            ),
            (
                "InvocationID",
                Variant::Array(Array::from(Vec::<u8>::new())),
                "",
            ),
            (
                "InvocationID",
                Variant::Array(Array::from(vec![0xab_u8; 16])),
                "abababababababababababababababab",
            ),
            ("WatchdogUSec", Variant::U64(u64::MAX), "infinity"),
            ("TimeoutStopUSec", Variant::U64(90_000_000), "1min 30s"),
            ("TimeoutStartUSec", Variant::U64(1_250_000), "1.250000s"),
            ("UMask", Variant::U32(0o22), "0022"),
            #[cfg(feature = "development-rm1-observation")]
            ("FailureAction", Variant::from("none"), "none"),
            #[cfg(feature = "development-rm1-observation")]
            ("NRestarts", Variant::U32(0), "0"),
            #[cfg(feature = "development-rm1-observation")]
            ("NRestarts", Variant::U32(1), "1"),
            (
                "RestartForceExitStatus",
                Variant::Structure(restart_status),
                "75 HUP TERM",
            ),
        ] {
            let fields = HashMap::from([(key, value), ("Description", Variant::from("unused"))]);
            let reply =
                zbus::Message::method_call("/org/freedesktop/systemd1", "GetAll").build(&fields)?;
            assert_eq!(
                selected(reply.body().deserialize()?, &[key], &mut 0)?,
                vec![(key, expected.to_owned())]
            );
        }
        Ok(())
    }

    #[test]
    fn malformed_selected_properties_are_refused() -> Result<()> {
        for (key, value) in [
            ("Job", Variant::Structure(Structure::from((0_u32,)))),
            (
                "InvocationID",
                Variant::Array(Array::from(Vec::<u32>::new())),
            ),
            ("User", Variant::from("root\nJob=")),
            ("User", Variant::from("root\r")),
            #[cfg(feature = "development-rm1-observation")]
            ("FailureAction", Variant::U32(0)),
            #[cfg(feature = "development-rm1-observation")]
            ("NRestarts", Variant::U64(0)),
            #[cfg(feature = "development-rm1-observation")]
            ("NRestarts", Variant::from("0")),
        ] {
            let fields = HashMap::from([(key, value)]);
            assert!(selected(fields, &[key], &mut 0).is_err());
        }
        let user = || HashMap::from([("User", Variant::from("root"))]);
        let mut size = 0;
        selected(user(), &["User"], &mut size)?;
        assert_eq!(size, "User=root\n".len());
        size = super::super::LIMIT - "\nUser=root\n".len();
        selected(user(), &["User"], &mut size)?;
        assert_eq!(size, super::super::LIMIT);
        assert!(selected(user(), &["User"], &mut size).is_err());
        Ok(())
    }
}
