//! Read the system bus directly on the request thread. Every sample is fresh.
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

    async fn fields(&self, unit: &str) -> zbus::Result<Message> {
        // A stopped recovery unit need not be loaded. LoadUnit obtains its
        // object without starting a job. GetAll with an empty interface is
        // systemd's combined view of Unit and Service properties.
        let path: OwnedObjectPath = self
            .connection
            .call_method(
                Some(SYSTEMD),
                MANAGER_PATH,
                Some(MANAGER),
                "LoadUnit",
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

pub(super) fn observe(
    units: &[&str],
    keys: &[&str],
    deadline: Instant,
    progress: &mut dyn FnMut() -> Result<()>,
) -> Result<Vec<u8>> {
    let limit = Instant::now() + Duration::from_secs(3);
    for unit in units {
        validate_unit(unit)?;
    }
    progress()?;
    let replies = with_bus(deadline, progress, |bus, progress| {
        // Units within one sample are independent. Finish this whole batch
        // before checking the group or starting the other side of the bracket.
        wait(
            &bus.runtime,
            deadline,
            limit,
            progress,
            futures_util::future::try_join_all(units.iter().map(|unit| bus.fields(unit))),
        )
    })?;
    let mut output = Vec::new();
    for reply in replies {
        if !output.is_empty() {
            output.push(b'\n');
        }
        // GetAll includes unrelated Unit and Service properties. Bound that
        // raw dictionary before decoding, then enforce the tighter snapshot
        // limit across all the selected fields in the entire batch.
        let body = reply.body();
        ensure!(body.len() <= 256 * 1024, "oversized service property reply");
        output.extend(properties::selected(body.deserialize()?, keys)?);
        ensure!(
            output.len() <= super::LIMIT,
            "service observation exceeds bound"
        );
    }
    progress()?;
    crate::workflow::resident_request::before(deadline, "service observation deadline expired")?;
    ensure!(
        Instant::now() < limit,
        "service observation internal timeout"
    );
    Ok(output)
}
