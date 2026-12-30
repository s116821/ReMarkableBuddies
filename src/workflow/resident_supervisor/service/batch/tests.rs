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
        vec![
            "reader-buddy.service",
            "reader-buddy-stock-recovery.service",
            "xochitl.service",
            "rm-sync.service",
        ],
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
    for polls in [0, 1, 1000] {
        let units = [
            "reader-buddy.service",
            "reader-buddy-stock-recovery.service",
            "xochitl.service",
            "rm-sync.service",
        ];
        let mut calls = 0;
        let mut live_checks = 0;
        let mut input_checks = 0;
        let result = observe_many_with(
            &units,
            Instant::now() + Duration::from_secs(2),
            &mut |point| {
                assert!(point.needs_owner_check(false));
                live_checks += usize::from(point.needs_owner_check(true));
                input_checks += 1;
                Ok(())
            },
            |requested, _, pulse| {
                calls += 1;
                assert_eq!(requested, units);
                native_bus::with_sample_progress(pulse, |waiting| {
                    for _ in 0..polls {
                        waiting()?;
                    }
                    Ok(records(&units))
                })
            },
        );
        assert!(result.is_ok());
        assert_eq!(calls, 1);
        assert_eq!(live_checks, polls);
        assert_eq!(input_checks, polls + 2);
    }
    for cancel_at in [1, 2] {
        let mut edges = 0;
        let mut attempts = 0;
        let result = observe_many_with(
            &["xochitl.service"],
            Instant::now() + Duration::from_secs(2),
            &mut |point| {
                assert!(!point.needs_owner_check(true));
                edges += 1;
                ensure!(edges != cancel_at, "cancel");
                Ok(())
            },
            |_, _, pulse| {
                native_bus::with_sample_progress(pulse, |_| {
                    attempts += 1;
                    // Cancellation after a read must precede snapshot validation.
                    Ok(Vec::new())
                })
            },
        );
        assert_eq!(result.err().unwrap().to_string(), "cancel");
        assert_eq!(attempts, cancel_at - 1);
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
        observe_many_with(
            units,
            deadline,
            &mut |_| pulse(),
            |requested, deadline, progress| {
                assert_eq!(requested, units);
                *count += 1;
                native_bus::with_sample_progress(progress, |waiting| {
                    for _ in 0..polls {
                        waiting()?;
                    }
                    let runtime = tokio::runtime::Builder::new_current_thread()
                        .enable_all()
                        .build()?;
                    native_bus::wait(&runtime, deadline, deadline, waiting, async {
                        Ok(records(requested))
                    })
                })
            },
        )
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
    let good = ServiceBatch::from_records(&units, records(&units)).unwrap();
    vendor::check_vendor_policies(&[&good, &good]).unwrap();
    for (index, key, change, accepted) in [
        (0, "Restart", "no", false),
        (1, "NotifyAccess", "all", false),
        (1, "Restart", "no", false),
        (1, "Requires", "sysinit.target system.slice", true),
        (
            1,
            "Requires",
            "sysinit.target system.slice system.slice",
            false,
        ),
    ] {
        let mut rows = records(&units);
        rows[index]
            .iter_mut()
            .find(|(name, _)| *name == key)
            .unwrap()
            .1 = change.to_owned();
        let batch = ServiceBatch::from_records(&units, rows).unwrap();
        for samples in [[&batch, &good], [&good, &batch]] {
            assert_eq!(
                vendor::check_vendor_policies(&samples).is_ok(),
                accepted,
                "{} {key}",
                units[index]
            );
        }
    }
}

#[test]
fn pending_bus_read_preserves_cancellation_cause() {
    use crate::workflow::resident_request::{input_checkpoint, InputProgress};

    let deadline = Instant::now() + Duration::from_secs(3);
    let mut waits = 0;
    let mut scans = 0;
    let result = observe_many_with(
        &["xochitl.service"],
        deadline,
        &mut |point| {
            if point.needs_owner_check(true) {
                waits += 1;
            }
            input_checkpoint(deadline, &mut || {
                scans += 1;
                Ok(if waits >= 2 {
                    InputProgress::Canceled
                } else {
                    InputProgress::Quiet
                })
            })
        },
        |_, deadline, pulse| {
            let runtime = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()?;
            native_bus::with_sample_progress(pulse, |waiting| {
                native_bus::wait(
                    &runtime,
                    deadline,
                    deadline,
                    waiting,
                    std::future::pending(),
                )
            })
        },
    );
    let error = result.err().expect("cancel refused batch");
    assert_eq!(waits, 2);
    assert_eq!(scans, 3, "one scan on entry and one per wait");
    assert!(crate::workflow::resident_request::is_request_retirement(
        &error
    ));
}
