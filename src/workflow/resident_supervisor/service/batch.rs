//! Bounded coherent sets; two samples still bracket group/pin checks.
use super::*;
const EXTRA: &[&str] = &[
    "NotifyAccess",
    "BusName",
    "Nice",
    "Requires",
    "Wants",
    "BindsTo",
    "PartOf",
    "Before",
    "UMask",
    "KillSignal",
    "FinalKillSignal",
    "WorkingDirectory",
    "User",
    "Group",
];

struct UnitSample {
    snapshot: Snapshot,
    extra: BTreeMap<&'static str, String>,
}

pub struct ServiceBatch {
    samples: BTreeMap<String, UnitSample>,
}

impl ServiceBatch {
    pub fn get(&self, unit: &str) -> Result<&Snapshot> {
        self.samples
            .get(unit)
            .map(|sample| &sample.snapshot)
            .context("missing batch unit")
    }

    pub(super) fn check_vendor_policy(&self, unit: &str) -> Result<()> {
        let sample = self
            .samples
            .get(unit)
            .context("missing batch policy unit")?;
        for (key, wanted) in vendor::policy(unit) {
            let value = sample
                .snapshot
                .property(key)
                .or_else(|| sample.extra.get(key).map(String::as_str))
                .context("missing batch property")?;
            vendor::check_value(key, value, wanted)?;
        }
        Ok(())
    }

    fn from_records(units: &[&str], records: Vec<properties::Selected>) -> Result<Self> {
        let mut samples = BTreeMap::new();
        for record in records {
            // Only STATE and POLICY belong to a persisted v1 snapshot.
            let mut fields = BTreeMap::new();
            let mut extra = BTreeMap::new();
            for (key, value) in record {
                let previous = if EXTRA.contains(&key) {
                    extra.insert(key, value)
                } else {
                    fields.insert(key.to_owned(), value)
                };
                ensure!(previous.is_none(), "duplicate batch field");
            }
            ensure!(extra.len() == EXTRA.len(), "incomplete batch fields");
            let unit = fields.get("Id").context("missing batch Id")?.clone();
            ensure!(
                units.contains(&unit.as_str()) && !samples.contains_key(&unit),
                "unknown or duplicate batch unit"
            );
            let snapshot = Snapshot::from_fields(fields, &unit)?;
            samples.insert(unit, UnitSample { snapshot, extra });
        }
        ensure!(samples.len() == units.len(), "missing batch unit");
        Ok(Self { samples })
    }
}
fn validate_units(units: &[&str]) -> Result<()> {
    ensure!(
        !units.is_empty() && units.len() <= 5,
        "service batch unit bound"
    );
    let mut seen = std::collections::BTreeSet::new();
    for unit in units {
        validate_unit(unit)?;
        ensure!(seen.insert(*unit), "duplicate requested unit");
    }
    Ok(())
}
pub fn observe_many(
    units: &[&str],
    deadline: Instant,
    pulse: &mut dyn FnMut() -> Result<()>,
) -> Result<ServiceBatch> {
    observe_phased(units, deadline, &mut |_| pulse())
}

pub(in crate::workflow::resident_supervisor) fn observe_phased(
    units: &[&str],
    deadline: Instant,
    pulse: &mut dyn FnMut(SamplePoint) -> Result<()>,
) -> Result<ServiceBatch> {
    observe_many_with(units, deadline, pulse, |units, deadline, pulse| {
        let keys = STATE
            .iter()
            .chain(POLICY)
            .chain(EXTRA)
            .copied()
            .collect::<Vec<_>>();
        native_bus::observe_many(units, &keys, deadline, pulse)
    })
}
fn observe_many_with(
    units: &[&str],
    deadline: Instant,
    pulse: &mut dyn FnMut(SamplePoint) -> Result<()>,
    run: impl FnOnce(
        &[&str],
        Instant,
        &mut dyn FnMut(SamplePoint) -> Result<()>,
    ) -> Result<Vec<properties::Selected>>,
) -> Result<ServiceBatch> {
    validate_units(units)?;
    ServiceBatch::from_records(units, run(units, deadline, pulse)?)
}

#[cfg(test)]
pub(crate) mod tests;
