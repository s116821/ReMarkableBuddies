//! Direct system bus access on the owner thread. Every sample is fresh.
//! Never use a session bus, an environment override or a shell fallback.
use super::{properties, validate_unit, POLL};
use anyhow::{ensure, Result};
use std::{
    future::Future,
    time::{Duration, Instant},
};
use tokio::runtime::Runtime;
use zbus::{Connection, Message, OwnedObjectPath};

const BROKER: &str = "org.freedesktop.DBus";
const BROKER_PATH: &str = "/org/freedesktop/DBus";
const SYSTEMD: &str = "org.freedesktop.systemd1";
const MANAGER: &str = "org.freedesktop.systemd1.Manager";
const MANAGER_PATH: &str = "/org/freedesktop/systemd1";

#[derive(Clone, Copy)]
enum UnitLookup {
    Load,
    #[cfg(feature = "development-rm1-observation")]
    AlreadyLoaded,
}

impl UnitLookup {
    fn method(self) -> &'static str {
        match self {
            // An inactive recovery unit may need loading before we can read it.
            Self::Load => "LoadUnit",
            #[cfg(feature = "development-rm1-observation")]
            Self::AlreadyLoaded => "GetUnit",
        }
    }

    #[cfg(feature = "development-rm1-observation")]
    fn stock_pair(unit: &str) -> Result<Self> {
        ensure!(
            matches!(unit, "xochitl.service" | "rm-sync.service"),
            "unexpected RM1 observation unit"
        );
        Ok(Self::AlreadyLoaded)
    }
}

pub(super) struct Bus {
    connection: Connection,
    runtime: Runtime,
}

// Keep the existing cancellation cadence during slow reads. A ready reply
// wakes the caller directly, without waiting for a timer tick.
pub(super) fn wait<T>(
    runtime: &Runtime,
    caller_deadline: Instant,
    limit: Instant,
    progress: &mut dyn FnMut() -> Result<()>,
    request: impl Future<Output = zbus::Result<T>>,
) -> Result<T> {
    let deadline = caller_deadline.min(limit);
    let check = || -> Result<()> {
        crate::workflow::resident_request::before(caller_deadline, "system bus deadline expired")?;
        ensure!(Instant::now() < deadline, "system bus internal timeout");
        Ok(())
    };
    let mut request = std::pin::pin!(request);
    loop {
        check()?;
        let result = runtime.block_on(async {
            tokio::select! {
                biased;
                reply = &mut request => Some(reply),
                _ = tokio::time::sleep(POLL.min(deadline.saturating_duration_since(Instant::now()))) => None,
            }
        });
        check()?;
        if let Some(reply) = result {
            return Ok(reply?);
        }
        // Run the caller outside Tokio so that even a synchronous recovery
        // callback cannot try to start a second runtime inside block_on.
        progress()?;
    }
}

// Reuse just the authenticated transport on this synchronous owner thread.
// No unit values, broker owners or admission results survive a sample. Take
// the handle out while in use, and discard it on failure without retrying.
thread_local! {
    static BUS: std::cell::Cell<Option<Bus>> = const { std::cell::Cell::new(None) };
}

pub(super) fn with_bus<T>(
    deadline: Instant,
    progress: &mut dyn FnMut() -> Result<()>,
    sample: impl FnOnce(&Bus, &mut dyn FnMut() -> Result<()>) -> Result<T>,
) -> Result<T> {
    ensure!(
        tokio::runtime::Handle::try_current().is_err(),
        "system bus read requires the synchronous owner"
    );
    let bus = match BUS.take() {
        Some(bus) => bus,
        None => {
            progress()?;
            connect(deadline, progress)?
        }
    };
    let value = sample(&bus, progress)?;
    BUS.set(Some(bus));
    Ok(value)
}

fn connect(deadline: Instant, progress: &mut dyn FnMut() -> Result<()>) -> Result<Bus> {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?;
    let connection = wait(
        &runtime,
        deadline,
        Instant::now() + Duration::from_secs(2),
        progress,
        async {
            zbus::connection::Builder::address("unix:path=/run/dbus/system_bus_socket")
                .method_timeout(Duration::from_secs(2))
                .build()
                .await
        },
    )?;
    Ok(Bus {
        connection,
        runtime,
    })
}

impl Bus {
    pub(super) fn broker(
        &self,
        method: &str,
        argument: Option<&str>,
        deadline: Instant,
        progress: &mut dyn FnMut() -> Result<()>,
    ) -> Result<Message> {
        wait(
            &self.runtime,
            deadline,
            Instant::now() + Duration::from_secs(2),
            progress,
            async {
                match argument {
                    Some(name) => {
                        self.connection
                            .call_method(Some(BROKER), BROKER_PATH, Some(BROKER), method, &name)
                            .await
                    }
                    None => {
                        self.connection
                            .call_method(Some(BROKER), BROKER_PATH, Some(BROKER), method, &())
                            .await
                    }
                }
            },
        )
    }

    async fn fields(&self, unit: &str, lookup: UnitLookup) -> zbus::Result<Message> {
        // A missing GetUnit result must end the sample without a LoadUnit retry.
        // GetAll with an empty interface combines Unit and Service properties.
        let path: OwnedObjectPath = self
            .connection
            .call_method(
                Some(SYSTEMD),
                MANAGER_PATH,
                Some(MANAGER),
                lookup.method(),
                &unit,
            )
            .await?
            .body()
            .deserialize()?;
        self.connection
            .call_method(
                Some(SYSTEMD),
                path.as_str(),
                Some("org.freedesktop.DBus.Properties"),
                "GetAll",
                &"",
            )
            .await
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(in crate::workflow::resident_supervisor) enum SamplePoint {
    Edge,
    Wait,
}

impl SamplePoint {
    pub(in crate::workflow::resident_supervisor) fn needs_owner_check(
        self,
        live_session: bool,
    ) -> bool {
        !live_session || self == Self::Wait
    }
}

pub(super) fn with_sample_progress<T>(
    progress: &mut dyn FnMut(SamplePoint) -> Result<()>,
    read: impl FnOnce(&mut dyn FnMut() -> Result<()>) -> Result<T>,
) -> Result<T> {
    progress(SamplePoint::Edge)?;
    let result = read(&mut || progress(SamplePoint::Wait))?;
    progress(SamplePoint::Edge)?;
    Ok(result)
}

fn sample(
    lookup: UnitLookup,
    units: &[&str],
    deadline: Instant,
    progress: &mut dyn FnMut(SamplePoint) -> Result<()>,
    mut consume: impl FnMut(&zbus::message::Body) -> Result<()>,
) -> Result<()> {
    let limit = Instant::now() + Duration::from_secs(3);
    for unit in units {
        validate_unit(unit)?;
    }
    with_sample_progress(progress, |waiting| {
        let replies = with_bus(deadline, waiting, |bus, progress| {
            // Units within one sample are independent. Finish this whole batch
            // before checking the group or starting the other side of the bracket.
            wait(
                &bus.runtime,
                deadline,
                limit,
                progress,
                futures_util::future::try_join_all(
                    units.iter().map(|unit| bus.fields(unit, lookup)),
                ),
            )
        })?;
        for reply in replies {
            // Bound the whole dictionary before either consumer decodes it.
            let body = reply.body();
            ensure!(body.len() <= 256 * 1024, "oversized service property reply");
            consume(&body)?;
        }
        Ok(())
    })?;
    crate::workflow::resident_request::before(deadline, "service observation deadline expired")?;
    ensure!(
        Instant::now() < limit,
        "service observation internal timeout"
    );
    Ok(())
}

pub(super) fn observe_many(
    units: &[&str],
    keys: &[&'static str],
    deadline: Instant,
    progress: &mut dyn FnMut(SamplePoint) -> Result<()>,
) -> Result<Vec<properties::Selected>> {
    let mut records = Vec::with_capacity(units.len());
    let mut size = 0;
    sample(UnitLookup::Load, units, deadline, progress, |body| {
        records.push(properties::selected(body.deserialize()?, keys, &mut size)?);
        Ok(())
    })?;
    Ok(records)
}

// The single-unit maintenance and startup consumers still use text records.
pub(super) fn observe(unit: &str, keys: &[&'static str], deadline: Instant) -> Result<Vec<u8>> {
    observe_text(UnitLookup::Load, unit, keys, deadline)
}

#[cfg(feature = "development-rm1-observation")]
pub(super) fn observe_loaded(
    unit: &str,
    keys: &[&'static str],
    deadline: Instant,
) -> Result<Vec<u8>> {
    observe_text(UnitLookup::stock_pair(unit)?, unit, keys, deadline)
}

fn observe_text(
    lookup: UnitLookup,
    unit: &str,
    keys: &[&'static str],
    deadline: Instant,
) -> Result<Vec<u8>> {
    use std::fmt::Write;
    let mut output = String::new();
    sample(lookup, &[unit], deadline, &mut |_| Ok(()), |body| {
        for (key, value) in properties::selected(body.deserialize()?, keys, &mut 0)? {
            writeln!(output, "{key}={value}")?;
        }
        Ok(())
    })?;
    Ok(output.into_bytes())
}

#[cfg(feature = "development-resident-bootstrap")]
pub(super) fn observe_fields(
    unit: &str,
    deadline: Instant,
) -> Result<std::collections::HashMap<String, zbus::OwnedVariant>> {
    let mut result = None;
    sample(
        UnitLookup::Load,
        &[unit],
        deadline,
        &mut |_| Ok(()),
        |body| {
            result = Some(body.deserialize()?);
            Ok(())
        },
    )?;
    result.ok_or_else(|| anyhow::anyhow!("missing service properties"))
}

pub(super) enum Job {
    Start,
    Stop,
}

impl Job {
    fn request(self, unit: &str) -> (&'static str, (&str, &'static str)) {
        let method = match self {
            Self::Start => "StartUnit",
            Self::Stop => "StopUnit",
        };
        (method, (unit, "fail"))
    }

    // An acknowledgment only means PID1 accepted the job. The caller owns
    // terminal-state verification, including after a lost or delayed reply.
    pub(super) fn submit(self, unit: &str, deadline: Instant) -> Result<()> {
        validate_unit(unit)?;
        let limit = Instant::now() + Duration::from_secs(3);
        with_bus(deadline, &mut || Ok(()), |bus, progress| {
            let (method, request) = self.request(unit);
            let reply = wait(
                &bus.runtime,
                deadline,
                limit,
                progress,
                bus.connection.call_method(
                    Some(SYSTEMD),
                    MANAGER_PATH,
                    Some(MANAGER),
                    method,
                    &request,
                ),
            )?;
            let path: OwnedObjectPath = reply.body().deserialize()?;
            verify_job(path.as_str())
        })
    }
}

fn verify_job(path: &str) -> Result<()> {
    let id = path
        .strip_prefix("/org/freedesktop/systemd1/job/")
        .and_then(|suffix| suffix.parse::<u32>().ok())
        .filter(|id| *id != 0)
        .ok_or_else(|| anyhow::anyhow!("invalid service job reply"))?;
    ensure!(
        path == format!("/org/freedesktop/systemd1/job/{id}"),
        "invalid service job path"
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(feature = "development-rm1-observation")]
    #[test]
    fn already_loaded_lookup_is_limited_to_the_stock_pair() {
        assert_eq!(UnitLookup::Load.method(), "LoadUnit");
        for unit in ["xochitl.service", "rm-sync.service"] {
            assert_eq!(UnitLookup::stock_pair(unit).unwrap().method(), "GetUnit");
        }
        for unit in ["reader-buddy.service", "xochitl.service ", "other.service"] {
            assert!(UnitLookup::stock_pair(unit).is_err());
        }
    }

    #[test]
    fn stock_jobs_require_an_actual_pid1_job_reply() {
        let stock = "xochitl.service";
        assert_eq!(Job::Start.request(stock), ("StartUnit", (stock, "fail")));
        assert_eq!(Job::Stop.request(stock), ("StopUnit", (stock, "fail")));
        assert!(verify_job("/org/freedesktop/systemd1/job/12").is_ok());
        for path in [
            "/",
            "/other/12",
            "/org/freedesktop/systemd1/job/0",
            "/org/freedesktop/systemd1/job/012",
        ] {
            assert!(verify_job(path).is_err(), "{path}");
        }
    }
}
