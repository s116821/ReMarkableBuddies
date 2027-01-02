//! Read-only system-bus ownership admission for the fixed vendor companion.
//! This never activates a service and is not Reader or native mutation authority.
use super::native_bus;
use anyhow::{ensure, Context, Result};
use std::time::Instant;

const NAME: &str = "no.remarkable.sync";

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BrokerOwner {
    pub broker_id: String,
    pub unique_name: String,
    pub pid: u32,
}

/// Missing ownership is a startup observation, not permission to start the
/// original bound service. Transport failures and changed samples are errors.
pub fn observe_owner(
    deadline: Instant,
    progress: &mut dyn FnMut() -> Result<()>,
) -> Result<Option<BrokerOwner>> {
    native_bus::with_bus(deadline, progress, |bus, progress| {
        // Recovery has no enclosing session checks. Keep both checks inside
        // with_bus so a refusal discards the connection.
        owner_with(
            deadline,
            progress,
            |method, argument, deadline, progress| bus.broker(method, argument, deadline, progress),
        )
    })
}

// The runtime checks the whole session on both sides of this sample. Only
// connection setup and waits need progress callbacks inside that bracket.
pub(in crate::workflow) fn sample_in_session(
    deadline: Instant,
    owner_required: bool,
    progress: &mut dyn FnMut() -> Result<()>,
) -> Result<Option<BrokerOwner>> {
    native_bus::with_bus(deadline, progress, |bus, progress| {
        sample_owner(deadline, owner_required, |method, argument| {
            bus.broker(method, argument, deadline, progress)
        })
    })
}

fn owner_with(
    deadline: Instant,
    progress: &mut dyn FnMut() -> Result<()>,
    mut call: impl FnMut(
        &str,
        Option<&str>,
        Instant,
        &mut dyn FnMut() -> Result<()>,
    ) -> Result<zbus::Message>,
) -> Result<Option<BrokerOwner>> {
    crate::workflow::resident_request::before(deadline, "companion broker deadline expired")?;
    progress()?;
    let owner = sample_owner(deadline, false, |method, argument| {
        call(method, argument, deadline, progress)
    })?;
    progress()?;
    crate::workflow::resident_request::before(deadline, "companion broker deadline expired")?;
    Ok(owner)
}

fn sample_owner(
    deadline: Instant,
    owner_required: bool,
    mut call: impl FnMut(&str, Option<&str>) -> Result<zbus::Message>,
) -> Result<Option<BrokerOwner>> {
    let before =
        || crate::workflow::resident_request::before(deadline, "companion broker deadline expired");
    let mut query = |method: &str, argument: Option<&str>| -> Result<zbus::Message> {
        before()?;
        let reply = call(method, argument)?;
        before()?;
        Ok(reply)
    };
    // Startup and recovery can observe an absent name. After acquiring the
    // owner, GetNameOwner must succeed on both sides of the PID lookup.
    if !owner_required {
        let present = query("NameHasOwner", Some(NAME))?
            .body()
            .deserialize::<bool>()
            .context("Malformed companion ownership presence")?;
        if !present {
            return Ok(None);
        }
    }
    let broker_id = broker_id(query("GetId", None)?.body().deserialize::<String>()?)?;
    let unique_name = unique_name(
        query("GetNameOwner", Some(NAME))?
            .body()
            .deserialize::<String>()?,
    )?;
    let pid = query("GetConnectionUnixProcessID", Some(&unique_name))?
        .body()
        .deserialize::<u32>()
        .context("Malformed companion broker PID")?;
    ensure!(pid > 1, "Invalid companion broker PID");
    ensure!(
        self::unique_name(
            query("GetNameOwner", Some(NAME))?
                .body()
                .deserialize::<String>()?
        )? == unique_name
            && self::broker_id(query("GetId", None)?.body().deserialize::<String>()?)? == broker_id,
        "Companion broker ownership changed during observation"
    );
    Ok(Some(BrokerOwner {
        broker_id,
        unique_name,
        pid,
    }))
}

fn broker_id(value: String) -> Result<String> {
    ensure!(
        value.len() == 32
            && value
                .bytes()
                .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte)),
        "Malformed companion broker ID"
    );
    Ok(value)
}

fn unique_name(value: String) -> Result<String> {
    let components = value.strip_prefix(':').context("Non-unique broker name")?;
    ensure!(
        value.len() <= 255
            && components.contains('.')
            && components.split('.').all(|part| {
                !part.is_empty()
                    && part
                        .bytes()
                        .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-'))
            }),
        "Malformed unique broker name"
    );
    Ok(value)
}

#[cfg(test)]
fn fixture_reply<T: serde::Serialize + zbus::DynamicType>(body: &T) -> Result<zbus::Message> {
    let request = zbus::Message::method_call("/org/freedesktop/DBus", "Fixture").build(&())?;
    Ok(zbus::Message::method_return(&request.header()).build(body)?)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{collections::VecDeque, thread, time::Duration};

    fn samples() -> VecDeque<zbus::Message> {
        [
            fixture_reply(&true),
            fixture_reply(&"0123456789abcdef0123456789abcdef"),
            fixture_reply(&":1.42"),
            fixture_reply(&1234u32),
            fixture_reply(&":1.42"),
            fixture_reply(&"0123456789abcdef0123456789abcdef"),
        ]
        .map(Result::unwrap)
        .into()
    }

    #[test]
    fn owner_is_bracketed_and_pid_query_targets_the_unique_name() {
        let mut samples = samples();
        let mut calls = Vec::new();
        let owner = owner_with(
            Instant::now() + Duration::from_secs(1),
            &mut || Ok(()),
            |method, argument, _, _| {
                calls.push((method.to_owned(), argument.map(str::to_owned)));
                Ok(samples.pop_front().unwrap())
            },
        )
        .unwrap()
        .unwrap();
        assert_eq!(owner.pid, 1234);
        assert_eq!(
            calls,
            [
                ("NameHasOwner", Some(NAME)),
                ("GetId", None),
                ("GetNameOwner", Some(NAME)),
                ("GetConnectionUnixProcessID", Some(":1.42")),
                ("GetNameOwner", Some(NAME)),
                ("GetId", None),
            ]
            .map(|(method, argument)| (method.to_owned(), argument.map(str::to_owned)))
        );
        assert!(samples.is_empty());
    }

    #[test]
    fn missing_owner_is_not_activation_and_replacement_or_bad_output_refuses() {
        let mut calls = 0;
        assert!(owner_with(
            Instant::now() + Duration::from_secs(1),
            &mut || Ok(()),
            |_, _, _, _| {
                calls += 1;
                fixture_reply(&false)
            }
        )
        .unwrap()
        .is_none());
        assert_eq!(calls, 1);
        for (index, bad) in [
            (0, fixture_reply(&"true")),
            (1, fixture_reply(&"not-a-broker-id")),
            (2, fixture_reply(&"no.remarkable.sync")),
            (3, fixture_reply(&"01234")),
            (3, fixture_reply(&1u32)),
            (4, fixture_reply(&":1.43")),
            (5, fixture_reply(&"1123456789abcdef0123456789abcdef")),
        ] {
            let mut values = samples();
            values[index] = bad.unwrap();
            assert!(
                owner_with(
                    Instant::now() + Duration::from_secs(1),
                    &mut || Ok(()),
                    |_, _, _, _| { Ok(values.pop_front().unwrap()) }
                )
                .is_err(),
                "broker reply {index}"
            );
        }
    }

    #[test]
    fn cancellation_and_expiry_stop_further_queries() {
        let mut calls = 0;
        assert!(owner_with(
            Instant::now() + Duration::from_secs(1),
            &mut || anyhow::bail!("canceled"),
            |_, _, _, _| {
                calls += 1;
                fixture_reply(&false)
            }
        )
        .is_err());
        assert_eq!(calls, 0);
        assert!(owner_with(Instant::now(), &mut || Ok(()), |_, _, _, _| {
            calls += 1;
            fixture_reply(&false)
        })
        .is_err());
        assert_eq!(calls, 0);
        let deadline = Instant::now() + Duration::from_millis(5);
        assert!(owner_with(deadline, &mut || Ok(()), |_, _, _, _| {
            calls += 1;
            thread::sleep(Duration::from_millis(10));
            fixture_reply(&true)
        })
        .is_err());
        assert_eq!(calls, 1);
    }

    #[test]
    fn post_query_cancellation_and_transport_errors_withhold_delivery() {
        let mut checks = 0;
        let mut calls = 0;
        let error = owner_with(
            Instant::now() + Duration::from_secs(1),
            &mut || {
                checks += 1;
                ensure!(checks == 1, "canceled after reply");
                Ok(())
            },
            |_, _, _, _| {
                calls += 1;
                fixture_reply(&false)
            },
        )
        .unwrap_err();
        assert_eq!(calls, 1);
        assert_eq!(error.to_string(), "canceled after reply");
        let error = owner_with(
            Instant::now() + Duration::from_secs(1),
            &mut || Ok(()),
            |_, _, _, _| anyhow::bail!("transport failed"),
        )
        .unwrap_err();
        assert_eq!(error.to_string(), "transport failed");
    }
    #[test]
    fn broker_query_count_is_independent_of_internal_polls() {
        for polls in [1, 1000] {
            let mut replies = samples();
            let mut queries = 0;
            let mut pulses = 0;
            let owner = owner_with(
                Instant::now() + Duration::from_secs(2),
                &mut || {
                    pulses += 1;
                    Ok(())
                },
                |_, _, _, pulse| {
                    queries += 1;
                    for _ in 0..polls {
                        pulse()?;
                    }
                    Ok(replies.pop_front().unwrap())
                },
            )
            .unwrap()
            .unwrap();
            assert_eq!(owner.pid, 1234);
            assert_eq!(queries, 6);
            assert_eq!(pulses, 2 + 6 * polls);
        }
    }
}

// Explicit host-only probe using the same typed ownership sample.
#[cfg(test)]
thread_local! { static PROBE: std::cell::Cell<(usize, usize)> = const { std::cell::Cell::new((1, 0)) }; }
#[cfg(test)]
pub(crate) fn fixture_probe(polls: usize) {
    PROBE.with(|v| v.set((polls, 0)));
}
#[cfg(test)]
pub(crate) fn fixture_queries() -> usize {
    PROBE.with(|v| v.get().1)
}
#[cfg(test)]
pub(crate) fn fixture_observe_owner(
    path: &std::path::Path,
    deadline: Instant,
    owner_required: bool,
    progress: &mut dyn FnMut() -> Result<()>,
) -> Result<Option<BrokerOwner>> {
    sample_owner(deadline, owner_required, |method, argument| {
        let polls = PROBE.with(|v| {
            let (polls, count) = v.get();
            v.set((polls, count + 1));
            polls
        });
        for _ in 0..polls {
            progress()?;
        }
        let pid = std::fs::read_to_string(path)?;
        progress()?;
        let reply = match method {
            "NameHasOwner" => fixture_reply(&true),
            "GetId" => fixture_reply(&"00000000000000000000000000000000"),
            "GetNameOwner" => fixture_reply(&":1.42"),
            "GetConnectionUnixProcessID" => {
                ensure!(argument == Some(":1.42"), "PID query must use unique owner");
                fixture_reply(&pid.trim().parse::<u32>()?)
            }
            _ => anyhow::bail!("unexpected broker method"),
        }?;
        progress()?;
        Ok(reply)
    })
}
