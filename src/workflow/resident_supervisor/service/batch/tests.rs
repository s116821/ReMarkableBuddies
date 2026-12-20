use super::*;
fn records(units: &[&str]) -> Vec<properties::Selected> {
    units
        .iter()
        .map(|&unit| {
            let vendor = if matches!(unit, "xochitl.service" | "rm-sync.service") {
                vendor::policy(unit)
            } else {
                BTreeMap::new()
            };
            STATE
                .iter()
                .chain(POLICY)
                .chain(EXTRA)
                .map(|&key| {
                    let value = match key {
                        "Id" => unit,
                        "MainPID"
                        | "ControlPID"
                        | "ExecMainPID"
                        | "ExecMainStartTimestampMonotonic" => "0",
                        "LoadState" => "loaded",
                        "ActiveState" => "inactive",
                        "SubState" => "dead",
                        _ => vendor.get(key).copied().unwrap_or(""),
                    };
                    (key, value.to_owned())
                })
                .collect()
        })
        .collect()
}

#[test]
fn coherent_batches_keep_complete_vendor_policy_and_refuse_bad_shapes() {
    for units in [
        vec!["reader-buddy.service", "xochitl.service"],
        vec!["reader-buddy.service", "xochitl.service", "rm-sync.service"],
    ] {
        let mut rows = records(&units);
        rows.reverse();
        let batch = ServiceBatch::from_records(&units, rows.clone()).unwrap();
        for &unit in &units {
            let snapshot = batch.get(unit).unwrap();
            assert_eq!(snapshot.property("Id"), Some(unit));
            assert!(snapshot.property("Nice").is_none());
            if matches!(unit, "xochitl.service" | "rm-sync.service") {
                batch.check_vendor_policy(unit).unwrap();
            }
        }
        assert!(ServiceBatch::from_records(&units, vec![]).is_err());
        assert!(ServiceBatch::from_records(&units, rows[1..].to_vec()).is_err());
        for key in ["NotifyAccess", "ControlPID", "Type"] {
            let mut missing = rows.clone();
            missing[0].retain(|(name, _)| *name != key);
            assert!(ServiceBatch::from_records(&units, missing).is_err());
        }
        assert!(validate_units(&["xochitl.service", "xochitl.service"]).is_err());
    }
}

#[test]
fn batch_read_count_does_not_multiply_with_internal_poll_count() {
    for polls in [1, 1000] {
        let units = ["xochitl.service", "rm-sync.service"];
        let mut calls = 0;
        let mut pulses = 0;
        let result = observe_many_with(
            &units,
            Instant::now() + Duration::from_secs(2),
            &mut || {
                pulses += 1;
                Ok(())
            },
            |requested, _, pulse| {
                calls += 1;
                assert_eq!(requested, units);
                for _ in 0..polls {
                    pulse()?;
                }
                Ok(records(&units))
            },
        );
        assert!(result.is_ok());
        assert_eq!(calls, 1);
        assert_eq!(pulses, polls);
        let mut attempts = 0;
        assert!(observe_many_with(
            &units,
            Instant::now() + Duration::from_secs(2),
            &mut || anyhow::bail!("cancel"),
            |_, _, pulse| {
                attempts += 1;
                pulse()?;
                Ok(records(&units))
            }
        )
        .is_err());
        assert_eq!(attempts, 1);
    }
}

impl ServiceBatch {
    pub(crate) fn fixture_observe(
        units: &[&str],
        deadline: Instant,
        polls: usize,
        count: &mut usize,
        pulse: &mut dyn FnMut() -> Result<()>,
    ) -> Result<Self> {
        observe_many_with(units, deadline, pulse, |requested, deadline, pulse| {
            assert_eq!(requested, units);
            *count += 1;
            for _ in 0..polls {
                pulse()?;
            }
            let runtime = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()?;
            native_bus::wait(&runtime, deadline, deadline, pulse, async {
                Ok(records(requested))
            })
        })
    }
}

#[test]
fn production_shaped_batch_refuses_duplicate_units_fields_unknowns_and_policy_skew() {
    let units = ["xochitl.service", "rm-sync.service"];
    let mut duplicate = records(&units);
    duplicate[1] = duplicate[0].clone();
    assert!(ServiceBatch::from_records(&units, duplicate).is_err());
    assert!(ServiceBatch::from_records(&units, records(&[units[0], "foreign.service"])).is_err());
    for key in ["Nice", "Id", "Unknown"] {
        let mut bad = records(&units);
        bad[1].push((key, "19".to_owned()));
        assert!(ServiceBatch::from_records(&units, bad).is_err());
    }
    for (key, change, accepted) in [
        ("NotifyAccess", "all", false),
        ("Restart", "no", false),
        ("Requires", "sysinit.target system.slice", true),
        (
            "Requires",
            "sysinit.target system.slice system.slice",
            false,
        ),
    ] {
        let mut rows = records(&units);
        rows[1].iter_mut().find(|(name, _)| *name == key).unwrap().1 = change.to_owned();
        let batch = ServiceBatch::from_records(&units, rows).unwrap();
        assert_eq!(
            batch.check_vendor_policy("rm-sync.service").is_ok(),
            accepted,
            "{key}"
        );
    }
}

#[test]
fn pending_bus_read_preserves_cancellation_cause() {
    let mut polls = 0;
    let result = observe_many_with(
        &["xochitl.service"],
        Instant::now() + Duration::from_secs(3),
        &mut || {
            polls += 1;
            if polls >= 2 {
                return crate::workflow::resident_request::admission(
                    Instant::now() + Duration::from_secs(1),
                    &mut || Ok(crate::device::request_input::InputProgress::Canceled),
                    &mut || Ok(()),
                );
            }
            Ok(())
        },
        |_, deadline, pulse| {
            let runtime = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()?;
            native_bus::wait(&runtime, deadline, deadline, pulse, std::future::pending())
        },
    );
    let error = result.err().expect("cancel refused batch");
    assert_eq!(polls, 2);
    assert!(crate::workflow::resident_request::is_request_retirement(
        &error
    ));
}
