//! Non-secret tablet custody for reconnecting a deliberately removed isolated grant.
use super::*;

const NAME: &str = "drive-reconnect.json";

#[derive(Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(super) struct Reconnect {
    version: u32,
    actor: Uuid,
    device: Uuid,
    epoch: Uuid,
    backup: Uuid,
    binding_sha256: String,
    client_id_sha256: String,
    pub(super) collection: Uuid,
}

impl Reconnect {
    fn matches(&self, original: &Original) -> bool {
        self.version == 1
            && self.actor == original.mode_token.actor
            && self.device == original.device
            && self.epoch == original.epoch
            && !self.collection.is_nil()
            && valid_digest(&self.client_id_sha256)
            && matches!(
                &original.mode,
                SyncMode::IsolatedBackup { backup, binding_sha256 }
                    if *backup == self.backup && binding_sha256 == &self.binding_sha256
            )
    }

    pub(super) fn matches_client(&self, client_id: &str) -> bool {
        self.client_id_sha256 == digest(client_id.as_bytes())
    }

    pub(super) fn verify_current(&self, config: &Path, current: &Observed) -> Checked<()> {
        if self.matches(&current.original) && load(config, current)?.as_ref() == Some(self) {
            Ok(())
        } else {
            Err(Status::Conflict)
        }
    }
}

pub(super) fn needs_retained_binding(original: &Original) -> bool {
    matches!(original.mode, SyncMode::IsolatedBackup { .. })
        && matches!(original.slot, Slot::Absent {})
}

pub(super) fn load(config: &Path, current: &Observed) -> Checked<Option<Reconnect>> {
    let target = current.target.with_file_name(NAME);
    let Some(file) = read_control_leaf(config, &target)? else {
        return Ok(None);
    };
    let record = strict_json(&file.bytes)
        .ok()
        .and_then(|value| serde_json::from_value::<Reconnect>(value).ok())
        .filter(|record| record.matches(&current.original));
    Ok(record)
}

pub(super) fn retain_for_removal(
    config: &Path,
    current: &Observed,
    observe_current: &dyn Fn() -> Checked<Observed>,
) -> Checked<Option<Reconnect>> {
    let original = &current.original;
    let SyncMode::IsolatedBackup {
        backup,
        binding_sha256,
    } = &original.mode
    else {
        return Ok(None);
    };
    let Slot::Present { collection, .. } = original.slot else {
        return Err(Status::Conflict);
    };
    let record = Reconnect {
        version: 1,
        actor: original.mode_token.actor,
        device: original.device,
        epoch: original.epoch,
        backup: *backup,
        binding_sha256: binding_sha256.clone(),
        client_id_sha256: current.client_id_sha256.clone().ok_or(Status::Conflict)?,
        collection,
    };
    let target = current.target.with_file_name(NAME);
    let before = read_control_leaf(config, &target)?;
    let after = serde_json::to_vec(&record).map_err(|_| Status::Unavailable)?;
    // Publish first. Until this is durable, nothing may remove the grant.
    write_control_leaf(config, &target, before.as_ref(), Some(&after), || {
        (observe_current()?.original == *original)
            .then_some(())
            .ok_or(Status::Conflict)
    })?;
    Ok(Some(record))
}
