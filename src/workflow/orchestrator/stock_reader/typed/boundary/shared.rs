//! A local hint for the empty input line of a completed shared answer.
//! The selected conversation still has to confirm the original completion.
use super::*;
use crate::conversation::{selected_reader_output::Pending, SelectedAdmission};

#[derive(serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct SharedBoundary {
    completion: String,
    characters: usize,
    fingerprint: String,
}

fn cache_path(reader: &SelectedAdmission, source: &SourceObservation) -> PathBuf {
    let id = Ledger::binding_id(source.document, source.page);
    reader
        .writer_store()
        .paths
        .cache
        .join(format!("shared-composer-v1-{id}.json"))
}

fn fingerprint(
    reader: &SelectedAdmission,
    source: &SourceObservation,
    binding: Uuid,
    root: Uuid,
    page: &native_text::NativeText,
) -> Result<String> {
    let mut hash = Sha256::new();
    serde_json::to_writer(
        &mut hash,
        &(
            "shared-composer-v1",
            reader.writer_store().actor_id,
            reader.scope(),
            source.document,
            source.page,
            &source.content_revision,
            binding,
            root,
            &page.paragraphs,
        ),
    )?;
    hash_layout_and_ink(&mut hash, page);
    Ok(format!("{:x}", hash.finalize()))
}

impl Pending {
    pub(in crate::workflow) fn complete_editor_answer(
        &self,
        saved: &SourceObservation,
        page: Option<&native_text::NativeText>,
    ) -> Result<Uuid> {
        let root = self.complete_with_root(saved.clone())?;
        if let Some(page) = page {
            let reader = self.admission();
            let cache = || -> Result<()> {
                let boundary = SharedBoundary {
                    completion: saved
                        .content_revision
                        .clone()
                        .context("Missing saved answer digest")?,
                    characters: scene_characters(page),
                    fingerprint: fingerprint(reader, saved, self.binding_revision(), root, page)?,
                };
                files::atomic_json(&cache_path(reader, saved), &boundary)
            };
            if cache().is_err() {
                log::warn!("Could not cache the shared Reader input boundary");
            }
        }
        Ok(root)
    }
}

impl StockTypedBaseline {
    pub(in crate::workflow::orchestrator::stock_reader) fn reopen_shared(
        reader: &SelectedAdmission,
        live: &SourceObservation,
        order: &[Uuid],
        scene: &[u8],
    ) -> Result<Option<(Uuid, Self)>> {
        // Keep the fresh editor visit. Only the completion digest belongs to
        // the earlier save. checked_edit will verify the actual edit again.
        if let Ok(hint) = files::json::<SharedBoundary>(&cache_path(reader, live), 256) {
            let mut saved = live.clone();
            saved.content_revision = Some(hint.completion);
            if let Some(binding) = reader.reopened_native_answer(&saved, order)? {
                let mut page = native_text::read(scene)?;
                let revision = binding.binding_revision();
                let root = binding.root_revision();
                if TopInsertion::Draft
                    .project(&mut page, hint.characters)
                    .is_ok()
                    && fingerprint(reader, &saved, revision, root, &page)? == hint.fingerprint
                {
                    let armed = Self::saved_selected_reply(saved, revision, root, page)?;
                    return Ok(Some((binding.receipt().conversation, armed)));
                }
                if saved.content_revision != live.content_revision {
                    return Ok(None);
                }
            }
        }
        // No usable hint. An unchanged file still carries its own evidence.
        let Some(binding) = reader.reopened_native_answer(live, order)? else {
            return Ok(None);
        };
        let armed = Self::saved_selected_reply(
            live.clone(),
            binding.binding_revision(),
            binding.root_revision(),
            native_text::read(scene)?,
        )?;
        Ok(Some((binding.receipt().conversation, armed)))
    }
}
