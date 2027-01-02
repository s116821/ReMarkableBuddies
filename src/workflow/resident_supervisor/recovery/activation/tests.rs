use super::*;

#[cfg(feature = "installed-resident-output")]
#[test]
fn installed_output_admission_uses_the_packaged_platform() -> Result<()> {
    use crate::device::DeviceModel::{Remarkable2, RemarkablePaperPro};
    use serde_json::{json, Value};

    let mut installed: Value = serde_json::from_slice(include_bytes!(
        "../../../../../cicd/deploy/rm2-resident/policy.json"
    ))?;
    let fields = installed.as_object_mut().context("package policy object")?;
    fields.remove("sdk_bundle_sha256");
    // Use the same format and approved output artifact digests as the package.
    for key in [
        "stock_executable_sha256",
        "stock_unit_sha256",
        "stock_dropin_sha256",
    ] {
        let digest = hex_digest(fields[key].as_str().context("stock digest")?);
        fields.insert(key.into(), json!(digest));
    }
    installed["version"] = json!(6);
    installed["native_profile_sha256"] = json!(hex_digest(PACKAGED_OUTPUT.native_profile_sha256));
    installed["adapter_sha256"] = json!(hex_digest(PACKAGED_OUTPUT.adapter_sha256));
    let fixture_digest = [1_u8; 32];
    for key in ["app_sha256", "buddy_unit_sha256", "helper_unit_sha256"] {
        installed[key] = json!(fixture_digest);
    }
    let mut definition = parse_profile(&serde_json::to_vec(&installed)?)?;
    let firmware = installed["firmware"].as_str().context("package firmware")?;
    let approved = InstalledOutput::approved_policy(&definition)?;
    assert_eq!(approved.firmware, firmware);
    assert!(!approved.stock_navigation);
    assert!(approved.supports_insert_after);
    assert_eq!(
        definition.vendor().mount(),
        Path::new("/sys/fs/cgroup/unified")
    );
    let release = format!("IMG_VERSION=\"{firmware}\"\n");
    let (series, build) = firmware
        .rsplit_once('.')
        .context("package firmware build number")?;
    let other_firmware = format!("{series}.{}", if build == "0" { "1" } else { "0" });
    let other_release = format!("IMG_VERSION=\"{other_firmware}\"\n");
    assert_eq!(firmware_version(&other_release)?, other_firmware);
    let matches = |model, observed: &str| {
        InstalledOutput::platform_matches(approved.firmware, model, observed)
    };
    assert!(matches(Remarkable2, &release));
    assert!(!matches(RemarkablePaperPro, &release));
    assert!(!matches(Remarkable2, &other_release));
    assert!(!matches(Remarkable2, &format!("{release}{release}")));
    assert!(!matches(
        Remarkable2,
        &format!("IMG_VERSION=\"{firmware}\n")
    ));

    let approved_adapter = definition.adapter_sha256;
    definition.adapter_sha256 = [2; 32];
    assert!(InstalledOutput::approved_policy(&definition).is_err());
    definition.adapter_sha256 = approved_adapter;
    definition.firmware = other_firmware;
    // Evaluate the output policy itself, even if recovery later accepts this OS.
    assert!(InstalledOutput::approved_policy(&definition).is_err());
    // Only the complete V6 Qt package may select the 3.29 editor and companion.
    definition.firmware = RM2_QT_PLATFORM.0.into();
    definition.kernel = RM2_QT_PLATFORM.1.into();
    definition.companion = Some(service::vendor::QT_EDITOR_PROFILE_ID.into());
    definition.stock_executable_sha256 = hex_digest(QT_EDITOR_EXECUTABLE);
    definition.native_profile_sha256 = hex_digest(QT_EDITOR_OUTPUT.native_profile_sha256);
    assert!(definition.validate_definition().is_err());
    definition.adapter_sha256 = hex_digest(QT_EDITOR_OUTPUT.adapter_sha256);
    definition.validate_definition()?;
    let qt = InstalledOutput::approved_policy(&definition)?;
    assert_eq!(qt.firmware, RM2_QT_PLATFORM.0);
    assert!(qt.stock_navigation);
    assert!(qt.supports_insert_after);
    assert_eq!(definition.layout().adapter, QT_PACKAGE.adapter);
    assert_eq!(definition.vendor().mount(), Path::new("/sys/fs/cgroup"));
    definition.companion = Some(service::vendor::PROFILE_ID.into());
    assert!(definition.validate_definition().is_err());
    definition.companion = Some(service::vendor::QT_EDITOR_PROFILE_ID.into());
    definition.stock_executable_sha256 = fixture_digest;
    assert!(definition.validate_definition().is_err());

    let fixture = crate::workflow::resident_supervisor::tests::Fixture::new();
    let recovery_only = super::super::tests::profile(&fixture.record());
    recovery_only.validate_definition()?;
    assert!(InstalledOutput::approved_policy(&recovery_only).is_err());
    Ok(())
}

#[cfg(all(
    feature = "development-resident-bootstrap",
    feature = "development-input-diagnostics"
))]
mod ordinary_startup {
    use super::*;
    use crate::device::interaction::Interaction;
    use std::os::unix::net::UnixDatagram;

    #[test]
    fn ordinary_startup_waits_then_repeats_read_only_preparation_once() -> Result<()> {
        let (socket, _receiver) = UnixDatagram::pair()?;
        let mut health = ServiceHealth::fixture(socket);
        health.ready()?;
        let mut opens = 0;
        let mut attempts = 0;
        let mut protected = 0;
        ordinary_startup_with(
            &mut health,
            Instant::now() + Duration::from_secs(2),
            || {
                opens += 1;
                Ok(RequestInput::scripted(if opens == 1 {
                    vec![
                        Ok(vec![]),
                        Ok(vec![Interaction::Invalidated]),
                        Ok(vec![Interaction::Invalidated]),
                        Ok(vec![]),
                    ]
                } else {
                    vec![Ok(vec![]), Ok(vec![]), Ok(vec![])]
                }))
            },
            |_, input| {
                attempts += 1;
                activation_input_progress(input, ActivationPhase::Preparation, true)?;
                activation_input_progress(input, ActivationPhase::Preparation, true)?;
                protected += 1;
                activation_input_progress(input, ActivationPhase::Protected, true)
            },
        )?;
        assert_eq!((opens, attempts, protected), (2, 2, 1));
        Ok(())
    }

    #[test]
    fn ordinary_startup_stops_on_protected_input_loss_or_occupied_slot() -> Result<()> {
        for fault in ["protected input", "lost observer", "occupied slot"] {
            let (socket, _receiver) = UnixDatagram::pair()?;
            let mut health = ServiceHealth::fixture(socket);
            health.ready()?;
            let mut attempts = 0;
            let err = ordinary_startup_with(
                &mut health,
                Instant::now() + Duration::from_secs(2),
                || {
                    Ok(RequestInput::scripted(match fault {
                        "protected input" => vec![Ok(vec![]), Ok(vec![Interaction::Invalidated])],
                        "lost observer" => vec![
                            Ok(vec![Interaction::Invalidated]),
                            Err(anyhow::anyhow!("lost observer")),
                        ],
                        _ => vec![Ok(vec![])],
                    }))
                },
                |_, input| {
                    attempts += 1;
                    activation_input_progress(input, ActivationPhase::Preparation, true)?;
                    ensure!(fault != "occupied slot", "occupied slot");
                    activation_input_progress(input, ActivationPhase::Protected, true)
                },
            )
            .unwrap_err();
            assert_eq!(attempts, 1);
            assert_eq!(
                err.to_string(),
                if fault == "protected input" {
                    "Input canceled resident activation"
                } else {
                    fault
                }
            );
        }
        Ok(())
    }

    #[test]
    fn ordinary_startup_deadline_does_not_renew_and_request_cancellation_is_sticky() -> Result<()> {
        let (socket, _receiver) = UnixDatagram::pair()?;
        let mut health = ServiceHealth::fixture(socket);
        health.ready()?;
        let mut attempts = 0;
        let deadline = Instant::now() + Duration::from_millis(100);
        let expired = ordinary_startup_with(
            &mut health,
            deadline,
            || {
                Ok(RequestInput::scripted(
                    (0..8).map(|_| Ok(vec![Interaction::Invalidated])).collect(),
                ))
            },
            |_, input| {
                attempts += 1;
                activation_input_progress(input, ActivationPhase::Preparation, true)
            },
        );
        assert!(expired.is_err());
        assert_eq!(attempts, 1);

        let mut request = RequestInput::scripted(vec![Ok(vec![Interaction::Reader]), Ok(vec![])]);
        let err = activation_input_progress(&mut request, ActivationPhase::Preparation, false)
            .unwrap_err();
        assert_eq!(err.to_string(), "Input canceled resident activation");
        assert_eq!(request.poll()?, InputProgress::Canceled);
        Ok(())
    }
}

#[test]
fn final_handoff_refusal_or_expiry_never_calls_stop() {
    for expired in [false, true] {
        let mut calls = 0;
        let deadline = Instant::now() + Duration::from_millis(20);
        let result = checked_handoff(
            deadline,
            || {
                if !expired {
                    anyhow::bail!("canceled at stop boundary");
                }
                thread::sleep(
                    deadline.saturating_duration_since(Instant::now()) + Duration::from_millis(1),
                );
                Ok(())
            },
            || {
                calls += 1;
                Ok(())
            },
        );
        assert!(result.is_err());
        assert_eq!(calls, 0);
    }
    let mut steps = Vec::new();
    let steps = std::cell::RefCell::new(&mut steps);
    checked_handoff(
        Instant::now() + Duration::from_secs(1),
        || {
            steps.borrow_mut().push("admission");
            Ok(())
        },
        || {
            steps.borrow_mut().push("stop");
            Ok(())
        },
    )
    .unwrap();
    assert_eq!(**steps.borrow(), ["admission", "stop"]);
}

fn snapshot(
    unit: &str,
    policy: &BTreeMap<String, String>,
    active: &str,
    sub: &str,
    pid: u32,
) -> service::Snapshot {
    let mut fields: BTreeMap<String, String> = service::STATE
        .iter()
        .map(|key| ((*key).into(), String::new()))
        .collect();
    fields.extend(policy.clone());
    for (key, value) in [
        ("Id", unit),
        ("LoadState", "loaded"),
        ("ActiveState", active),
        ("SubState", sub),
        ("ControlPID", "0"),
        ("Job", ""),
        ("InvocationID", "12121212121212121212121212121212"),
        ("ExecMainStartTimestampMonotonic", "1234"),
    ] {
        fields.insert(key.into(), value.into());
    }
    fields.insert("MainPID".into(), pid.to_string());
    fields.insert("ExecMainPID".into(), pid.to_string());
    fields.insert("ControlGroup".into(), format!("/system.slice/{unit}"));
    parse(fields, unit)
}
fn parse(fields: BTreeMap<String, String>, unit: &str) -> service::Snapshot {
    let bytes = fields
        .into_iter()
        .map(|(k, v)| format!("{k}={v}\n"))
        .collect::<String>();
    service::Snapshot::parse(bytes.as_bytes(), unit).unwrap()
}
fn changed(s: &service::Snapshot, changes: &[(&str, &str)]) -> service::Snapshot {
    let mut fields: BTreeMap<String, String> = service::STATE
        .iter()
        .chain(service::POLICY)
        .map(|key| ((*key).into(), s.property(key).unwrap().into()))
        .collect();
    for (key, value) in changes {
        fields.insert((*key).into(), (*value).into());
    }
    let unit = fields["Id"].clone();
    parse(fields, &unit)
}

#[test]
fn loaded_trigger_mode_mismatch_refuses_the_final_handoff_before_stock_stop() {
    let f = crate::workflow::resident_supervisor::tests::Fixture::new();
    let record = f.record();
    let mut group = record.group().clone();
    group.unit = BUDDY.into();
    group.mount_path = CompanionIdentity::Rm2_3_28_0_172.mount().to_owned();
    let profile = super::super::tests::profile(&record);
    let buddy = snapshot(
        BUDDY,
        &profile.buddy_policy,
        "active",
        "running",
        std::process::id(),
    );
    for key in ["OnSuccessJobMode", "OnFailureJobMode"] {
        for value in [
            "",
            "replace",
            "replace-irreversibly",
            "ignore-dependencies",
            "fail replace",
        ] {
            let altered = changed(&buddy, &[(key, value)]);
            let mut stops = 0;
            let result = checked_handoff(
                Instant::now() + Duration::from_secs(1),
                || buddy_state(&altered, &group, &profile),
                || {
                    stops += 1;
                    Ok(())
                },
            );
            assert!(result.is_err(), "{key}={value}");
            assert_eq!(stops, 0);
        }
    }
    let mut stops = 0;
    checked_handoff(
        Instant::now() + Duration::from_secs(1),
        || buddy_state(&buddy, &group, &profile),
        || {
            stops += 1;
            Ok(())
        },
    )
    .unwrap();
    assert_eq!(stops, 1);
}

#[test]
fn installed_admission_requires_current_buddy_and_idle_helper() {
    let f = crate::workflow::resident_supervisor::tests::Fixture::new();
    let record = f.record();
    // Pure service predicate fixture; this does not model kernel membership.
    let mut group = record.group().clone();
    group.unit = BUDDY.into();
    group.mount_path = CompanionIdentity::Rm2_3_28_0_172.mount().to_owned();
    let profile = super::super::tests::profile(&record);
    let buddy = snapshot(
        BUDDY,
        &profile.buddy_policy,
        "active",
        "running",
        std::process::id(),
    );
    buddy_state(&buddy, &group, &profile).unwrap();
    for (key, value) in [
        ("ActiveState", "activating"),
        ("ControlPID", "42"),
        ("Job", "42"),
        ("InvocationID", ""),
        ("MainPID", "42"),
        ("ExecMainPID", "42"),
        ("ExecMainStartTimestampMonotonic", "0"),
        ("ControlGroup", "/wrong"),
        ("Restart", "always"),
        ("WatchdogUSec", "0"),
        ("NeedDaemonReload", "yes"),
    ] {
        assert!(
            buddy_state(&changed(&buddy, &[(key, value)]), &group, &profile).is_err(),
            "{key}"
        );
    }
    let helper = snapshot(HELPER, &profile.helper_policy, "inactive", "dead", 0);
    idle_helper(&helper, &profile).unwrap();
    for (key, value) in [
        ("ActiveState", "failed"),
        ("Job", "42"),
        ("MainPID", "42"),
        ("ControlPID", "42"),
        ("Type", "simple"),
        ("TimeoutStartUSec", "1min"),
    ] {
        assert!(
            idle_helper(&changed(&helper, &[(key, value)]), &profile).is_err(),
            "{key}"
        );
    }
}

#[test]
fn first_activation_accepts_only_the_unstarted_helper_watchdog_sentinel() {
    let f = crate::workflow::resident_supervisor::tests::Fixture::new();
    let profile = super::super::tests::profile(&f.record());
    let used = snapshot(HELPER, &profile.helper_policy, "inactive", "dead", 0);
    idle_helper(&used, &profile).unwrap();
    let fresh = changed(
        &used,
        &[
            ("WatchdogUSec", "infinity"),
            ("InvocationID", ""),
            ("ExecMainStartTimestampMonotonic", "0"),
            ("ControlGroup", ""),
        ],
    );
    idle_helper(&fresh, &profile).unwrap();
    for (key, value) in [
        ("WatchdogUSec", "1s"),
        ("ActiveState", "activating"),
        ("SubState", "start"),
        ("MainPID", "42"),
        ("ControlPID", "42"),
        ("ExecMainPID", "42"),
        ("ExecMainStartTimestampMonotonic", "1234"),
        ("InvocationID", "12121212121212121212121212121212"),
        (
            "ControlGroup",
            "/system.slice/reader-buddy-stock-recovery.service",
        ),
        ("Job", "42"),
        ("Type", "simple"),
        ("DropInPaths", "/tmp/override.conf"),
        ("NeedDaemonReload", "yes"),
        ("Restart", "always"),
    ] {
        assert!(
            idle_helper(&changed(&fresh, &[(key, value)]), &profile).is_err(),
            "{key}"
        );
    }
    // The special case must not normalize ordinary or active recovery policy.
    assert!(match_policy(&fresh.policy(), &profile.helper_policy).is_err());
    assert!(idle_helper(&changed(&used, &[("WatchdogUSec", "infinity")]), &profile).is_err());
    assert_eq!(profile.helper_policy["WatchdogUSec"], "0");
}

#[test]
fn installed_cleared_watchdog_policy_requires_actual_group_absence() {
    let f = crate::workflow::resident_supervisor::tests::Fixture::new();
    let profile = super::super::tests::profile(&f.record());
    for (unit, policy) in [
        (BUDDY, &profile.buddy_policy),
        (STOCK, &profile.stock_policy),
    ] {
        let mut expected = policy.clone();
        // Both a disabled interval and the Buddy's finite watchdog are covered.
        if unit == STOCK {
            expected.insert("WatchdogUSec".into(), "0".into());
        }
        let original = snapshot(unit, &expected, "active", "running", 42);
        let cleared = changed(
            &original,
            &[
                ("ActiveState", "inactive"),
                ("SubState", "dead"),
                ("MainPID", "0"),
                ("ExecMainPID", "0"),
                ("ExecMainStartTimestampMonotonic", "0"),
                ("InvocationID", ""),
                ("ControlGroup", ""),
                ("WatchdogUSec", "infinity"),
            ],
        );
        assert!(match_policy(&cleared.policy(), &expected).is_err());
        match_observed_policy(
            &cleared.policy(),
            &expected,
            cleared.watchdog_observation(GroupObservation::OriginalAbsent),
        )
        .unwrap();
        for group in [GroupObservation::Populated, GroupObservation::EmptyOriginal] {
            assert!(match_observed_policy(
                &cleared.policy(),
                &expected,
                cleared.watchdog_observation(group)
            )
            .is_err());
        }
        let wrong = changed(&cleared, &[("KillMode", "process")]);
        assert!(match_observed_policy(
            &wrong.policy(),
            &expected,
            wrong.watchdog_observation(GroupObservation::OriginalAbsent)
        )
        .is_err());
        // Neither normal policy matching nor the expected profile is normalized.
        assert_ne!(expected["WatchdogUSec"], "infinity");
        assert_eq!(cleared.property("WatchdogUSec"), Some("infinity"));
    }
}

#[test]
fn stopped_original_requires_stable_identity_terminal_state_and_empty_group() {
    let f = crate::workflow::resident_supervisor::tests::Fixture::new();
    let profile = super::super::tests::profile(&f.record());
    let original = snapshot(STOCK, &profile.stock_policy, "active", "running", 42);
    assert!(!stopped_stock(&original, &original, GroupObservation::Populated).unwrap());
    let stopping = changed(
        &original,
        &[
            ("ActiveState", "deactivating"),
            ("SubState", "stop-sigterm"),
            ("Job", "42"),
            ("ControlPID", "43"),
        ],
    );
    assert!(!stopped_stock(&stopping, &original, GroupObservation::Populated).unwrap());
    let stopped = changed(
        &original,
        &[
            ("ActiveState", "inactive"),
            ("SubState", "dead"),
            ("MainPID", "0"),
        ],
    );
    assert!(!stopped_stock(&stopped, &original, GroupObservation::Populated).unwrap());
    for group in [
        GroupObservation::EmptyOriginal,
        GroupObservation::OriginalAbsent,
    ] {
        assert!(stopped_stock(&stopped, &original, group).unwrap());
    }
    for (key, value) in [
        ("InvocationID", ""),
        ("ExecMainPID", "0"),
        ("ExecMainStartTimestampMonotonic", "0"),
        ("Job", "42"),
        ("ControlPID", "43"),
        ("MainPID", "44"),
        ("ControlGroup", "/wrong"),
        ("ActiveState", "activating"),
    ] {
        assert!(
            stopped_stock(
                &changed(&stopped, &[(key, value)]),
                &original,
                GroupObservation::OriginalAbsent
            )
            .is_err(),
            "{key}"
        );
    }
    let cleared = changed(
        &stopped,
        &[
            ("InvocationID", ""),
            ("ExecMainPID", "0"),
            ("ExecMainStartTimestampMonotonic", "0"),
            ("ControlGroup", ""),
        ],
    );
    assert!(stopped_stock(&cleared, &original, GroupObservation::OriginalAbsent).unwrap());
    for group in [GroupObservation::EmptyOriginal, GroupObservation::Populated] {
        assert!(!stopped_stock(&cleared, &original, group).unwrap());
    }
    let failed = changed(
        &cleared,
        &[("ActiveState", "failed"), ("SubState", "failed")],
    );
    assert!(stopped_stock(&failed, &original, GroupObservation::OriginalAbsent).is_err());
}
