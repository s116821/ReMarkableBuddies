//! A restart hint for the top edit. The notebook remains the only draft store.
use super::*;
use crate::{
    storage::files,
    workflow::resident_output::development::saved_reader::{
        project_reply_baseline, scene_characters,
    },
};
use sha2::{Digest, Sha256};
use std::borrow::Cow;

#[derive(serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct Boundary {
    characters: usize,
    fingerprint: String,
}

fn path(ledger: &Ledger, observation: &SourceObservation) -> PathBuf {
    let id = Ledger::binding_id(observation.document, observation.page);
    ledger
        .store()
        .paths
        .cache
        .join(format!("stock-composer-v1-{id}.json"))
}

fn fingerprint(
    ledger: &Ledger,
    binding: &HistoricalPageAssociation,
    page: &native_text::NativeText,
) -> Result<String> {
    let receipt = binding.receipt();
    let store = ledger.store();
    let (generation, heads) =
        store.conditional_snapshot(Namespace::Conversation, receipt.conversation)?;
    ensure!(
        matches!(heads.as_slice(), [root] if root.revision_id == binding.root_revision()),
        "Conversation changed during draft check"
    );
    let mut hash = Sha256::new();
    serde_json::to_writer(
        &mut hash,
        &(
            "stock-composer-v1",
            store.actor_id,
            generation,
            receipt.conversation,
            binding.root_revision(),
            binding.binding_revision(),
            receipt.observed_document,
            receipt.observed_page,
            &page.paragraphs,
        ),
    )?;
    // Stream opaque ink and layout bytes without building another scene.
    for bytes in std::iter::once(&page.root_layout).chain(&page.scene_records) {
        hash.update((bytes.len() as u64).to_le_bytes());
        hash.update(bytes);
    }
    Ok(format!("{:x}", hash.finalize()))
}

impl StockTypedBaseline {
    pub(in crate::workflow::orchestrator::stock_reader) fn remember(
        mut self,
        ledger: &Ledger,
    ) -> Option<Self> {
        let saved = &self.observation;
        let binding = stock_binding(ledger, saved.document, saved.page).ok()??;
        // An editor can finish saving a notice after a newer turn has taken its place.
        if binding.binding_revision() != self.binding_revision
            || binding.receipt().evidence_origin != PROCEDURE
            || self
                .root_revision
                .is_some_and(|root| root != binding.root_revision())
        {
            return None;
        }
        self.root_revision = Some(binding.root_revision());
        if self.save_boundary(ledger, &binding).is_err() {
            log::warn!("Could not cache the conversation for draft recovery");
        }
        Some(self)
    }

    fn save_boundary(&self, ledger: &Ledger, binding: &HistoricalPageAssociation) -> Result<()> {
        let boundary = Boundary {
            characters: scene_characters(&self.page),
            fingerprint: fingerprint(ledger, binding, &self.page)?,
        };
        files::atomic_json(&path(ledger, &self.observation), &boundary)
    }

    pub(in crate::workflow::orchestrator::stock_reader) fn for_visit<'a>(
        active: Option<&'a Self>,
        ledger: &Ledger,
        binding: &HistoricalPageAssociation,
        current: &SourceObservation,
        scene: &[u8],
    ) -> Result<Option<Cow<'a, Self>>> {
        if let Some(live) = active.filter(|b| {
            b.root_revision == Some(binding.root_revision())
                && b.matches_visit(binding.binding_revision(), current)
        }) {
            return Ok(Some(Cow::Borrowed(live)));
        }
        let Ok(boundary) = files::json::<Boundary>(&path(ledger, current), 256) else {
            return Ok(None);
        };
        let mut page = native_text::read(scene)?;
        if project_reply_baseline(&mut page, boundary.characters).is_err()
            || fingerprint(ledger, binding, &page)? != boundary.fingerprint
        {
            return Ok(None);
        }
        Ok(Some(Cow::Owned(Self {
            observation: current.clone(),
            binding_revision: binding.binding_revision(),
            root_revision: Some(binding.root_revision()),
            page,
        })))
    }
}
