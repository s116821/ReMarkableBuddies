//! Fixed read-only observation of the Buddy service.
use super::Status;
#[cfg(target_os = "linux")]
use std::time::{Duration, Instant};

pub(super) trait Observer: Send + Sync {
    fn inactive(&self) -> Result<(), Status>;
}

pub(super) struct System;

impl Observer for System {
    fn inactive(&self) -> Result<(), Status> {
        #[cfg(target_os = "linux")]
        {
            let deadline = Instant::now() + Duration::from_secs(3);
            let state =
                crate::workflow::resident_supervisor::service::observe_buddy_state(deadline)
                    .map_err(|_| Status::Unavailable)?;
            decode(&state)
        }
        #[cfg(not(target_os = "linux"))]
        {
            Err(Status::Unavailable)
        }
    }
}

fn decode(b: &[u8]) -> Result<(), Status> {
    let text = std::str::from_utf8(b).map_err(|_| Status::Unavailable)?;
    let mut props = std::collections::BTreeMap::new();
    for line in text.lines() {
        let (k, v) = line.split_once('=').ok_or(Status::Unavailable)?;
        if !["LoadState", "ActiveState", "SubState", "MainPID"].contains(&k)
            || props.insert(k, v).is_some()
        {
            return Err(Status::Unavailable);
        }
    }
    if props.len() != 4 {
        return Err(Status::Unavailable);
    }
    let pid = props["MainPID"]
        .parse::<u32>()
        .map_err(|_| Status::Unavailable)?;
    if pid.to_string() != props["MainPID"] {
        return Err(Status::Unavailable);
    }
    if ![
        "dead",
        "running",
        "exited",
        "failed",
        "start",
        "start-pre",
        "start-post",
        "stop",
        "stop-post",
        "stop-sigterm",
        "stop-sigkill",
        "auto-restart",
        "reload",
        "condition",
        "cleaning",
        "final-sigterm",
        "final-sigkill",
    ]
    .contains(&props["SubState"])
    {
        return Err(Status::Unavailable);
    }
    if props["LoadState"] == "loaded"
        && props["ActiveState"] == "inactive"
        && props["SubState"] == "dead"
        && pid == 0
    {
        Ok(())
    } else if [
        "active",
        "inactive",
        "activating",
        "deactivating",
        "failed",
        "reloading",
        "maintenance",
        "refreshing",
    ]
    .contains(&props["ActiveState"])
        && ["loaded", "not-found", "error", "bad-setting", "masked"].contains(&props["LoadState"])
    {
        Err(Status::Busy)
    } else {
        Err(Status::Unavailable)
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn closed_properties_and_states() {
        let good = b"LoadState=loaded\nActiveState=inactive\nSubState=dead\nMainPID=0\n";
        assert_eq!(decode(good), Ok(()));
        for bad in [
            b"".as_slice(),
            b"MainPID=0\n",
            b"LoadState=loaded\nActiveState=inactive\nSubState=dead\nMainPID=0\nMainPID=0\n",
            b"LoadState=loaded\nActiveState=unexpected\nSubState=dead\nMainPID=0\n",
        ] {
            assert_eq!(decode(bad), Err(Status::Unavailable))
        }
        assert_eq!(
            decode(b"LoadState=loaded\nActiveState=active\nSubState=running\nMainPID=1\n"),
            Err(Status::Busy)
        );
        for active in [
            "activating",
            "deactivating",
            "failed",
            "reloading",
            "maintenance",
        ] {
            let body =
                format!("LoadState=loaded\nActiveState={active}\nSubState=dead\nMainPID=0\n");
            assert_eq!(decode(body.as_bytes()), Err(Status::Busy));
        }
        for load in ["not-found", "error", "bad-setting", "masked"] {
            let body =
                format!("LoadState={load}\nActiveState=inactive\nSubState=dead\nMainPID=0\n");
            assert_eq!(decode(body.as_bytes()), Err(Status::Busy));
        }
        for bad in [
            "LoadState=loaded\nActiveState=inactive\nSubState=dead\nMainPID=00\n",
            "LoadState=loaded\nActiveState=inactive\nSubState=dead\nMainPID=-1\n",
            "LoadState=loaded\nActiveState=inactive\nSubState=dead\nMainPID=4294967296\n",
            "LoadState=loaded\nActiveState=inactive\nSubState=dead\nMainPID=0\nExtra=1\n",
            "LoadState=unknown\nActiveState=inactive\nSubState=dead\nMainPID=0\n",
            "LoadState=loaded\nActiveState=inactive\nSubState=unknown-synthetic\nMainPID=0\n",
        ] {
            assert_eq!(decode(bad.as_bytes()), Err(Status::Unavailable));
        }
        assert_eq!(decode(&[0xff]), Err(Status::Unavailable));
    }
}
