//! A local hint for the input line after a verified shared answer or notice.
//! The selected conversation still has to confirm the corresponding turn.
use super::*;
use crate::conversation::{selected_reader_output::Pending, SelectedAdmission};

#[derive(serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct SharedBoundary {
    completion: String,
    characters: usize,
    fingerprint: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    notice: Option<Uuid>,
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
    notice: Option<Uuid>,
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
    if let Some(revision) = notice {
        hash.update(revision.as_bytes());
    }
    Ok(format!("{:x}", hash.finalize()))
}

impl SelectedAdmission {
    pub(in crate::workflow) fn remember_shared_input(
        &self,
        saved: &SourceObservation,
        binding: Uuid,
        root: Uuid,
        page: &native_text::NativeText,
        notice: Option<Uuid>,
    ) {
        let cache = || -> Result<()> {
            let boundary = SharedBoundary {
                completion: saved
                    .content_revision
                    .clone()
                    .context("Missing saved scene digest")?,
                characters: scene_characters(page),
                fingerprint: fingerprint(self, saved, binding, root, page, notice)?,
                notice,
            };
            files::atomic_json(&cache_path(self, saved), &boundary)
        };
        if cache().is_err() {
            log::warn!("Could not cache the shared Reader input boundary");
        }
    }
}

impl Pending {
    pub(in crate::workflow) fn complete_editor_answer(
        &self,
        saved: &SourceObservation,
        page: Option<&native_text::NativeText>,
    ) -> Result<Uuid> {
        let root = self.complete_with_root(saved.clone())?;
        if let Some(page) = page {
            self.admission().remember_shared_input(
                saved,
                self.binding_revision(),
                root,
                page,
                None,
            );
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
        // Keep the fresh editor visit. Only the scene digest belongs to
        // the earlier save. checked_edit will verify the actual edit again.
        if let Ok(hint) = files::json::<SharedBoundary>(&cache_path(reader, live), 256) {
            let mut saved = live.clone();
            saved.content_revision = Some(hint.completion);
            if let Some(binding) = reader.reopened_native_reader(&saved, order, hint.notice)? {
                let mut page = native_text::read(scene)?;
                let revision = binding.binding_revision();
                let root = binding.root_revision();
                if TopInsertion::Draft
                    .project(&mut page, hint.characters)
                    .is_ok()
                    && fingerprint(reader, &saved, revision, root, &page, hint.notice)?
                        == hint.fingerprint
                {
                    let armed = match hint.notice {
                        Some(id) => Self::saved_selected_notice(saved, revision, root, page, id)?,
                        None => Self::saved_selected_reply(saved, revision, root, page)?,
                    };
                    return Ok(Some((binding.receipt().conversation, armed)));
                }
                if hint.notice.is_some() || saved.content_revision != live.content_revision {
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
