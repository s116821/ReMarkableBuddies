use super::*;
use crate::workflow::resident_supervisor::tests::Fixture;

fn retained(record: &LeaseRecord) -> Snapshot {
    let mut fields: BTreeMap<String, String> = STATE
        .iter()
        .chain(POLICY)
        .map(|key| ((*key).to_owned(), String::new()))
        .collect();
    for (key, value) in [
        ("Id", "fixture.service"),
        ("LoadState", "loaded"),
        ("ActiveState", "inactive"),
        ("SubState", "dead"),
        ("MainPID", "0"),
        ("ControlPID", "0"),
        ("ControlGroup", "/system.slice/fixture.service"),
        ("KillMode", "control-group"),
        ("Delegate", "no"),
        ("Restart", "no"),
        ("RestartMode", "normal"),
        ("SendSIGKILL", "yes"),
        ("DefaultDependencies", "yes"),
        ("FragmentPath", "/run/systemd/system/fixture.service"),
        ("OnSuccess", "fixture-recovery.service"),
        ("OnFailure", "fixture-recovery.service"),
        ("WatchdogUSec", "3s"),
        ("TimeoutStopUSec", "2s"),
    ] {
        fields.insert(key.to_owned(), value.to_owned());
    }
    fields.insert("ExecMainPID".into(), record.group.parent.pid.to_string());
    fields.insert(
        "ExecMainStartTimestampMonotonic".into(),
        record.buddy_start_micros.to_string(),
    );
    fields.insert("InvocationID".into(), record.buddy_invocation.clone());
    Snapshot::parse(&encode(&fields), "fixture.service").unwrap()
}
fn encode(fields: &BTreeMap<String, String>) -> Vec<u8> {
    fields
        .iter()
        .map(|(key, value)| format!("{key}={value}\n"))
        .collect::<String>()
        .into_bytes()
}

#[test]
fn service_snapshot_requires_unique_recovery_trigger_modes() {
    let f = Fixture::new();
    let original = retained(&f.record());
    for key in ["OnSuccessJobMode", "OnFailureJobMode"] {
        let mut missing = original.fields.clone();
        missing.remove(key);
        assert!(Snapshot::parse(&encode(&missing), "fixture.service").is_err());
        let mut duplicate = encode(&original.fields);
        duplicate.extend_from_slice(format!("{key}=fail\n").as_bytes());
        assert!(Snapshot::parse(&duplicate, "fixture.service").is_err());
    }
}

#[test]
fn dependency_policy_matching_preserves_raw_values_and_rejects_changed_sets() {
    let f = Fixture::new();
    for key in ["After", "Conflicts"] {
        let mut original = retained(&f.record());
        original
            .fields
            .insert(key.into(), "a.target b.service".into());
        let before = encode(&original.fields);
        let mut reordered = original.clone();
        reordered
            .fields
            .insert(key.into(), "b.service a.target".into());
        assert_ne!(reordered, original);
        assert_ne!(reordered.policy(), original.policy());
        assert!(reordered.policy().matches(&original.policy()));
        assert!(original.policy().matches(&reordered.policy()));
        assert_eq!(reordered.policy().property(key), Some("b.service a.target"));
        assert_eq!(encode(&original.fields), before);
        for bad in [
            "",
            "a.target",
            "a.target b.service c.target",
            "a.target a.target b.service",
        ] {
            let mut altered = original.clone();
            altered.fields.insert(key.into(), bad.into());
            assert!(!altered.policy().matches(&original.policy()));
            assert!(!original.policy().matches(&altered.policy()));
        }
        let mut duplicate = original.policy();
        duplicate.0.insert(key.into(), "a.target a.target".into());
        assert_eq!(duplicate, duplicate.clone()); // Raw equality remains reflexive.
        assert!(!duplicate.matches(&duplicate)); // Malformed policy is never admitted.
        for other in POLICY
            .iter()
            .filter(|k| !matches!(**k, "After" | "Conflicts"))
        {
            let mut altered = reordered.clone();
            altered.fields.insert((*other).into(), "changed".into());
            assert!(!altered.policy().matches(&original.policy()), "{other}");
        }
    }
}

#[test]
fn stable_observation_only_ignores_dependency_order_and_preserves_raw_evidence() {
    let f = Fixture::new();
    let mut first = cleared(retained(&f.record()));
    first
        .fields
        .insert("After".into(), "a.target b.service".into());
    first
        .fields
        .insert("Conflicts".into(), "c.target d.service".into());
    let bytes = encode(&first.fields);
    let mut last = first.clone();
    last.fields
        .insert("After".into(), "b.service a.target".into());
    last.fields
        .insert("Conflicts".into(), "d.service c.target".into());
    assert_ne!(first, last);
    assert!(first.same_observation(&last));
    assert!(last.same_observation(&first));
    assert_eq!(encode(&first.fields), bytes);
    assert_eq!(
        bracket(&f.record(), &first, GroupObservation::OriginalAbsent, &last).unwrap(),
        TerminalIdentity::Cleared
    );
    assert!(bracket(&f.record(), &first, GroupObservation::EmptyOriginal, &last).is_err());
    for key in STATE.iter().chain(POLICY) {
        let mut altered = last.clone();
        altered.fields.get_mut(*key).unwrap().push('x');
        assert!(!first.same_observation(&altered), "changed {key}");
        let mut missing = last.clone();
        missing.fields.remove(*key);
        assert!(!first.same_observation(&missing), "missing {key}");
        assert!(!missing.same_observation(&first), "extra {key}");
    }
    for key in ["After", "Conflicts"] {
        let mut duplicate = first.clone();
        duplicate
            .fields
            .insert(key.into(), "a.target a.target".into());
        assert_eq!(duplicate, duplicate.clone());
        assert!(!duplicate.same_observation(&duplicate));
        assert!(bracket(
            &f.record(),
            &duplicate,
            GroupObservation::OriginalAbsent,
            &duplicate
        )
        .is_err());
    }
}

fn cleared(mut snapshot: Snapshot) -> Snapshot {
    for (key, value) in [
        ("InvocationID", ""),
        ("ExecMainPID", "0"),
        ("ExecMainStartTimestampMonotonic", "0"),
        ("ControlGroup", ""),
    ] {
        snapshot.fields.insert(key.into(), value.into());
    }
    snapshot
}

#[test]
fn exact_properties_are_required_and_canonical() {
    let f = Fixture::new();
    let expected = retained(&f.record());
    let bytes = encode(&expected.fields);
    assert_eq!(
        Snapshot::parse(&bytes, "fixture.service").unwrap(),
        expected
    );
    for key in STATE.iter().chain(POLICY) {
        let mut missing = expected.fields.clone();
        missing.remove(*key);
        assert!(
            Snapshot::parse(&encode(&missing), "fixture.service").is_err(),
            "{key}"
        );
        let mut duplicate = bytes.clone();
        duplicate.extend_from_slice(format!("{key}=\n").as_bytes());
        assert!(
            Snapshot::parse(&duplicate, "fixture.service").is_err(),
            "{key}"
        );
    }
    for (key, value) in [
        ("MainPID", "+0"),
        ("ControlPID", "00"),
        ("ExecMainPID", "4294967296"),
        ("ExecMainStartTimestampMonotonic", "-1"),
        ("InvocationID", "00000000000000000000000000000000"),
        ("Id", "other.service"),
        ("Unknown", "x"),
    ] {
        let mut changed = expected.fields.clone();
        changed.insert(key.into(), value.into());
        assert!(
            Snapshot::parse(&encode(&changed), "fixture.service").is_err(),
            "{key}"
        );
    }
    for invalid in [
        vec![b'x'; LIMIT + 1],
        vec![255],
        b"Id=fixture.service\0\n".to_vec(),
    ] {
        assert!(Snapshot::parse(&invalid, "fixture.service").is_err());
    }
}

#[test]
fn retained_terminal_identity_requires_original_incarnation_and_safe_state() {
    let f = Fixture::new();
    let record = f.record();
    let s = retained(&record);
    for group in [
        GroupObservation::EmptyOriginal,
        GroupObservation::OriginalAbsent,
    ] {
        assert_eq!(
            bracket(&record, &s, group, &s).unwrap(),
            TerminalIdentity::Retained
        );
    }
    assert!(bracket(&record, &s, GroupObservation::Populated, &s).is_err());
    for (key, value) in [
        ("LoadState", "not-found"),
        ("LoadState", "masked"),
        ("MainPID", "1234"),
        ("ControlPID", "1234"),
        ("Job", "123 start"),
        ("ActiveState", "activating"),
        ("SubState", "exited"),
        ("InvocationID", "abababababababababababababababab"),
        ("ExecMainPID", "42"),
        ("ExecMainStartTimestampMonotonic", "999"),
        ("ControlGroup", "/wrong"),
        ("KillMode", "process"),
        ("Delegate", "yes"),
        ("Restart", "on-failure"),
        ("RestartForceExitStatus", "1"),
        ("SendSIGKILL", "no"),
        ("DefaultDependencies", "no"),
    ] {
        let mut bad = s.clone();
        bad.fields.insert(key.into(), value.into());
        assert!(
            bracket(&record, &bad, GroupObservation::OriginalAbsent, &bad).is_err(),
            "{key}"
        );
    }
    let mut failed = s.clone();
    failed.fields.insert("ActiveState".into(), "failed".into());
    failed.fields.insert("SubState".into(), "failed".into());
    assert_eq!(
        bracket(&record, &failed, GroupObservation::OriginalAbsent, &failed).unwrap(),
        TerminalIdentity::Retained
    );
}

#[test]
fn cleared_retry_needs_deleted_original_and_no_terminal_marker() {
    let f = Fixture::new();
    let record = f.record();
    let s = cleared(retained(&record));
    // A helper can fail before publishing any marker. The immutable original
    // lease and qualified deletion branch remain usable without such a marker.
    assert_eq!(
        bracket(&record, &s, GroupObservation::OriginalAbsent, &s).unwrap(),
        TerminalIdentity::Cleared
    );
    assert!(bracket(&record, &s, GroupObservation::EmptyOriginal, &s).is_err());
    for (key, value) in [
        ("InvocationID", record.buddy_invocation.as_str()),
        ("ExecMainPID", "1234"),
        ("ExecMainStartTimestampMonotonic", "1234"),
        ("ActiveState", "failed"),
        ("SubState", "failed"),
    ] {
        let mut partial = s.clone();
        partial.fields.insert(key.into(), value.into());
        assert!(
            bracket(
                &record,
                &partial,
                GroupObservation::OriginalAbsent,
                &partial
            )
            .is_err(),
            "{key}"
        );
    }
}

#[test]
fn policy_or_identity_transition_inside_bracket_refuses() {
    let f = Fixture::new();
    let record = f.record();
    let s = retained(&record);
    assert!(bracket(
        &record,
        &s,
        GroupObservation::OriginalAbsent,
        &cleared(s.clone())
    )
    .is_err());
    for key in POLICY {
        let mut after = s.clone();
        after.fields.get_mut(*key).unwrap().push('x');
        assert!(
            bracket(&record, &s, GroupObservation::OriginalAbsent, &after).is_err(),
            "{key}"
        );
    }
    assert_eq!(s.policy().property("KillMode"), Some("control-group"));
}

#[test]
fn internal_service_budget_is_not_a_caller_deadline() {
    use crate::workflow::resident_request::DeadlineExpired;
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let now = Instant::now();
    let future = now + Duration::from_secs(5);
    for (caller, internal, caller_expired) in [(future, now, false), (now, future, true)] {
        let error = native_bus::wait(
            &runtime,
            caller,
            internal,
            &mut || Ok(()),
            std::future::pending::<zbus::Result<()>>(),
        )
        .unwrap_err();
        assert_eq!(error.is::<DeadlineExpired>(), caller_expired);
    }
}
