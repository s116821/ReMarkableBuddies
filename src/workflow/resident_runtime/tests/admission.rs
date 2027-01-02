use super::*;
use crate::workflow::resident_runtime::{ReadOnlyAdmission, ReadOnlyRequest};
use crate::workflow::resident_supervisor::service::{companion as broker, ServiceBatch};
#[test]
fn editor_broker_polls_do_not_repeat_full_session_checks() {
    use crate::workflow::resident_runtime::companion::checked_owner;

    let fixture = Fixture::new();
    let path = fixture.0.join("broker");
    fs::write(&path, "1234").unwrap();
    for polls in [1, 1000] {
        broker::fixture_probe(polls);
        let mut sessions = 0;
        let mut progress = 0;
        let result = checked_owner(
            &mut |step| {
                match step {
                    ConnectionCheck::Session => {
                        sessions += 1;
                        if sessions == 2 && polls == 1000 {
                            anyhow::bail!("session changed before delivery");
                        }
                    }
                    ConnectionCheck::Poll => {
                        assert_eq!(sessions, 1);
                        progress += 1;
                    }
                }
                Ok(())
            },
            |poll| {
                broker::fixture_observe_owner(
                    &path,
                    Instant::now() + Duration::from_secs(5),
                    true,
                    poll,
                )
            },
        );
        assert_eq!(sessions, 2);
        // Both broker IDs and owner names still bracket the unique-name PID.
        assert_eq!(broker::fixture_queries(), 5);
        assert_eq!(progress, 5 * (polls + 2));
        if polls == 1 {
            assert_eq!(result.unwrap().unwrap().pid, 1234);
        } else {
            assert_eq!(
                result.unwrap_err().to_string(),
                "session changed before delivery"
            );
        }
    }
}

struct Admission {
    polls: usize,
    commands: usize,
    pulses: usize,
    boundaries: usize,
}
impl ReadOnlyAdmission for Admission {
    fn pulse(&mut self, deadline: Instant) -> Result<()> {
        request::before(deadline, "test original deadline")?;
        self.pulses += 1;
        Ok(())
    }
    fn boundary(&mut self, deadline: Instant) -> Result<()> {
        self.boundaries += 1;
        for _ in 0..2 {
            let mut local = 0;
            let batch = ServiceBatch::fixture_observe(
                &[
                    "reader-buddy.service",
                    "reader-buddy-stock-recovery.service",
                    "xochitl.service",
                    "rm-sync.service",
                ],
                deadline,
                self.polls,
                &mut local,
                &mut || self.pulse(deadline),
            )?;
            self.commands += local;
            ensure!(
                batch.get("rm-sync.service")?.property("Id") == Some("rm-sync.service"),
                "wrong sampled unit"
            );
        }
        Ok(())
    }
}

#[test]
fn editor_exchange_refuses_changed_session_without_replaying_the_action() {
    let fixture = Fixture::new();
    let mut runtime = fixture.start("ready", Duration::from_secs(5)).unwrap();
    // A refused reconnect must leave the original socket for the next edit.
    // That edit has three checks here: before, one progress call, and after.
    for (reconnect, fail_at, expected_actions) in
        [(true, 1, 0), (false, 1, 0), (false, 2, 1), (false, 3, 1)]
    {
        let deadline = Instant::now() + Duration::from_secs(5);
        let mut admission = Admission {
            polls: 1,
            commands: 0,
            pulses: 0,
            boundaries: 0,
        };
        let mut actions = 0;
        let result = runtime.with_connection_checks(
            deadline,
            reconnect,
            &mut |step| {
                ensure!(
                    matches!(step, ConnectionCheck::Session),
                    "expected full edit check"
                );
                admission.boundary(deadline)?;
                ensure!(admission.boundaries != fail_at, "editor session changed");
                Ok(())
            },
            ConnectionCheck::Session,
            |_, progress| {
                actions += 1;
                progress()
            },
        );
        assert_eq!(result.unwrap_err().to_string(), "editor session changed");
        assert_eq!(admission.commands, 2 * fail_at);
        assert_eq!(actions, expected_actions);
    }
    let report = runtime.shutdown(Instant::now() + Duration::from_secs(1));
    assert!(report.reaped && report.error.is_none(), "{report:?}");
}

#[test]
#[ignore = "requires root for the fixed vendor process contract"]
fn actual_owned_pair_broker_and_pid1_command_counts_are_independent_of_poll_count() {
    let mut results = Vec::new();
    for polls in [1, 1000] {
        let fixture = Fixture::new();
        let mut runtime = fixture
            .start_count_companion_with_store(fixture.store(), Duration::from_secs(10))
            .unwrap();
        let companion = runtime.fixture_companion_pid().unwrap();
        runtime.fixture_broker_commands();
        broker::fixture_probe(polls);
        let mut admission = Admission {
            polls,
            commands: 0,
            pulses: 0,
            boundaries: 0,
        };
        let deadline = Instant::now() + Duration::from_secs(90);
        let result = runtime.request_read_only(
            OperationId(nonce()),
            ReadOnlyRequest::Observe,
            deadline,
            &mut admission,
        );
        let stderr = fs::read(runtime.evidence_directory().join("stderr.log"))
            .map(|bytes| String::from_utf8_lossy(&bytes).into_owned());
        assert!(
            matches!(result, Ok(Reply::Observed(_))),
            "polls={polls}; result={result:?}; retained reader stderr={stderr:?}"
        );
        assert_eq!(runtime.fixture_companion_pid(), Some(companion));
        assert_eq!(broker::fixture_queries(), 10);
        assert_eq!(admission.commands, 4);
        assert_eq!(admission.boundaries, 2);
        results.push((
            admission.commands,
            broker::fixture_queries(),
            admission.pulses,
        ));
        let report = runtime.shutdown(Instant::now() + Duration::from_secs(3));
        assert!(
            report.reaped
                && report.reader_reaped
                && report.companion.as_ref().is_some_and(|c| c.reaped),
            "{report:?}"
        );
    }
    assert_eq!(results[0].0, results[1].0);
    assert_eq!(results[0].1, results[1].1);
    assert!(results[1].2 > results[0].2 + 1000);
}
