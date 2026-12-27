//! Conservative read-only classification of the two measured units. No job API.
use super::{check_policy, BTreeMap, Snapshot, STOCK};
use anyhow::{ensure, Context, Result};

const ACTIONS: [&str; 4] = [
    "FailureAction",
    "SuccessAction",
    "StartLimitAction",
    "JobTimeoutAction",
];
const HANDLER: &str = "remarkable-fail.service";

// Order by diagnostic priority. Every non-neutral result blocks a rehearsal.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Ord, PartialOrd)]
pub(super) enum Risk {
    Neutral,
    AutomaticRestart,
    DirectAction,
    VendorHandler,
}

impl Risk {
    pub(super) fn report(self, handoff: bool) -> Result<&'static str> {
        // No permissive result for a new policy, even one without a handler.
        ensure!(
            self == Self::VendorHandler,
            "RM1 completion policy unavailable"
        );
        Ok(if handoff {
            r#"{"observation":"original-pair-unchanged","restart":"blocked","reason":"vendor-failure-handler"}"#
        } else {
            r#"{"observation":"original-services","editor":true,"sync":true,"restart":"blocked","reason":"vendor-failure-handler"}"#
        })
    }
}

pub(super) fn extend_policy(unit: &str, fields: &mut BTreeMap<&'static str, &'static str>) {
    fields.extend(ACTIONS.map(|name| (name, "none")));
    fields.extend([
        ("OnSuccess", ""),
        ("OnSuccessJobMode", "fail"),
        ("OnFailure", if unit == STOCK { HANDLER } else { "" }),
        ("OnFailureJobMode", "replace"),
    ]);
}

fn classify(fields: &BTreeMap<&str, &str>) -> Result<Risk> {
    let get = |key| fields.get(key).copied().context("missing completion field");
    let mut risk = if get("Restart")? == "no" {
        Risk::Neutral
    } else {
        Risk::AutomaticRestart
    };
    for key in ACTIONS {
        if get(key)? != "none" {
            risk = Risk::DirectAction;
        }
    }
    let (success, failure) = (get("OnSuccess")?, get("OnFailure")?);
    if !success.is_empty() || !failure.is_empty() {
        risk = Risk::VendorHandler;
    }
    Ok(risk)
}

pub(super) fn checked(
    live: &[u8],
    expected: &BTreeMap<&str, &str>,
    original: &Snapshot,
) -> Result<Risk> {
    // check_policy requires a complete, duplicate-free match for all selected
    // values. The handoff baseline also retained the job modes and handlers.
    check_policy(live, expected)?;
    for key in [
        "Id",
        "OnSuccess",
        "OnFailure",
        "OnSuccessJobMode",
        "OnFailureJobMode",
        "Restart",
        "RestartMode",
    ] {
        let wanted = expected
            .get(key)
            .copied()
            .context("missing original policy")?;
        ensure!(
            original.property(key) == Some(wanted),
            "completion policy changed"
        );
    }
    classify(expected)
}

#[cfg(test)]
mod tests {
    use super::super::{original_policy, UNIT};
    use super::*;

    #[test]
    fn rm1_failure_dependency_is_independent_of_direct_actions() -> Result<()> {
        let mut policy = original_policy(STOCK)?;
        assert_eq!(classify(&policy)?, Risk::VendorHandler);
        assert_eq!(classify(&original_policy(UNIT)?)?, Risk::AutomaticRestart);
        policy.insert("OnFailure", "");
        policy.insert("Restart", "no");
        assert_eq!(classify(&policy)?, Risk::Neutral);
        for field in ACTIONS {
            policy.insert(field, "reboot");
            assert_eq!(classify(&policy)?, Risk::DirectAction);
            policy.remove(field);
            assert!(classify(&policy).is_err());
            policy.insert(field, "none");
        }
        for handoff in [false, true] {
            for risk in [Risk::Neutral, Risk::AutomaticRestart, Risk::DirectAction] {
                assert!(risk.report(handoff).is_err());
            }
            let value: serde_json::Value =
                serde_json::from_str(Risk::VendorHandler.report(handoff)?)?;
            assert_eq!(value["restart"], "blocked");
            assert_eq!(value["reason"], "vendor-failure-handler");
        }
        Ok(())
    }

    #[test]
    fn rm1_completion_policy_is_mandatory_on_both_units() -> Result<()> {
        for unit in [STOCK, UNIT] {
            let fields = original_policy(unit)?;
            let raw = fields
                .iter()
                .map(|(k, v)| format!("{k}={v}\n"))
                .collect::<String>();
            check_policy(raw.as_bytes(), &fields)?;
            assert_eq!(fields["NRestarts"], "0");
            for invalid in ["1", "00", "", "-1", "4294967295"] {
                let changed = raw.replace("NRestarts=0\n", &format!("NRestarts={invalid}\n"));
                assert!(check_policy(changed.as_bytes(), &fields).is_err());
            }
            for key in ACTIONS.into_iter().chain([
                "NRestarts",
                "OnSuccess",
                "OnFailure",
                "OnSuccessJobMode",
                "OnFailureJobMode",
            ]) {
                let line = format!("{key}={}\n", fields[key]);
                for changed in [
                    raw.replace(&line, ""),
                    raw.replace(&line, &format!("{key}=unexpected\n")),
                    format!("{raw}{line}"),
                ] {
                    assert!(check_policy(changed.as_bytes(), &fields).is_err());
                }
            }
        }
        Ok(())
    }
}
