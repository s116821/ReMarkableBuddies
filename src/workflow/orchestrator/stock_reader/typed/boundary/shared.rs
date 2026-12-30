//! A local hint for the input line after verified shared editor output.
//! The selected conversation still has to confirm the corresponding history.
use super::*;
use crate::conversation::{
    selected_reader_output::Pending,
    selected_reviewed_save::{
        native_answer_visit, WriterDisplay, INSTALLED_SAVED_DRAFT, REOPENED_WRITER_DRAFT,
    },
    SelectedAdmission, SelectedBindingCandidate,
};

#[derive(serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct SharedBoundary {
    completion: String,
    characters: usize,
    fingerprint: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    notice: Option<Uuid>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    blank: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    draft: Option<Uuid>,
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
    display: Option<WriterDisplay>,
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
    match display {
        Some(WriterDisplay::Notice(revision)) => hash.update(revision.as_bytes()),
        Some(WriterDisplay::Blank) => hash.update(b"shared-blank-heading"),
        Some(WriterDisplay::Draft(revision)) => {
            hash.update(b"shared-writer-draft");
            hash.update(revision.as_bytes());
        }
        None => {}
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
        display: Option<WriterDisplay>,
    ) {
        let cache = || -> Result<()> {
            let boundary = SharedBoundary {
                completion: saved
                    .content_revision
                    .clone()
                    .context("Missing saved scene digest")?,
                characters: scene_characters(page),
                fingerprint: fingerprint(self, saved, binding, root, page, display)?,
                notice: match display {
                    Some(WriterDisplay::Notice(revision)) => Some(revision),
                    _ => None,
                },
                blank: matches!(display, Some(WriterDisplay::Blank)),
                draft: display.and_then(WriterDisplay::draft),
            };
            files::atomic_json(&cache_path(self, saved), &boundary)
        };
        if cache().is_err() {
            log::warn!("Could not cache the shared conversation input boundary");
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
    pub(in crate::workflow) fn remember_shared_question(
        reader: &SelectedAdmission,
        saved: SourceObservation,
        binding: &SelectedBindingCandidate,
        page: native_text::NativeText,
        generated: &crate::conversation::SelectedReaderAcknowledgment,
    ) -> Result<Self> {
        // The opening predates generation. Only the acknowledged answer's
        // root can authorize a subsequent Submit.
        let binding = binding.binding_revision();
        let root = generated.root.revision_id;
        let armed =
            Self::saved_selected_notice(saved, binding, root, page, generated.turn.revision_id)?;
        reader.remember_shared_input(
            armed.observation(),
            binding,
            root,
            &armed.page,
            armed.writer_display,
        );
        Ok(armed)
    }

    pub(in crate::workflow) fn remember_shared_writer(
        reader: &SelectedAdmission,
        mut saved: SourceObservation,
        binding: &SelectedBindingCandidate,
        root: Uuid,
        page: native_text::NativeText,
        draft: Uuid,
    ) -> Result<Self> {
        // A revision or Save receipt can be the next confirmed edit in
        // the new session. Keep its input attached to the full Writer note.
        if saved.session != binding.receipt().source.session {
            saved.evidence_procedure = REOPENED_WRITER_DRAFT.into();
        }
        let binding = binding.binding_revision();
        let armed = Self::saved_selected_writer(saved, binding, root, page, draft)?;
        reader.remember_shared_input(
            armed.observation(),
            binding,
            root,
            &armed.page,
            armed.writer_display,
        );
        Ok(armed)
    }

    /// Called only after native readback verifies the full title and projects
    /// away any unsent text from the designated draft line.
    pub(in crate::workflow) fn remember_shared_blank(
        reader: &SelectedAdmission,
        binding: &SelectedBindingCandidate,
        mut saved: SourceObservation,
        page: native_text::NativeText,
    ) -> Result<Self> {
        let receipt = binding.receipt();
        ensure!(
            saved.evidence_procedure == crate::conversation::INSTALLED_SUBMITTED_READBACK
                && saved.document == receipt.observed_document
                && saved.page == receipt.observed_page
                && binding.binding_actor() == reader.writer_store().actor_id
                && binding.selection().scope() == reader.scope(),
            "Shared blank heading readback differs from its binding"
        );
        saved.evidence_procedure = INSTALLED_SAVED_DRAFT.into();
        saved.order_revision = None;
        ensure!(
            native_answer_visit(receipt, &saved),
            "Shared blank editor changed"
        );
        let revision = binding.binding_revision();
        let root = binding.root_revision();
        let current = reader
            .reopened_native_display(&saved, &receipt.observed_order, Some(WriterDisplay::Blank))?
            .context("Shared blank heading no longer has an empty local conversation")?;
        ensure!(
            current.binding_revision() == revision && current.root_revision() == root,
            "Shared blank heading binding changed during save"
        );
        let boundary = SharedBoundary {
            completion: saved
                .content_revision
                .clone()
                .filter(|digest| crate::storage::valid_digest(digest))
                .context("Missing saved heading digest")?,
            characters: scene_characters(&page),
            fingerprint: fingerprint(
                reader,
                &saved,
                revision,
                root,
                &page,
                Some(WriterDisplay::Blank),
            )?,
            notice: None,
            draft: None,
            blank: true,
        };
        let armed = Self::saved_shared_blank(saved, revision, root, page)?;
        files::atomic_json(&cache_path(reader, armed.observation()), &boundary)?;
        Ok(armed)
    }

    fn saved_shared_blank(
        saved: SourceObservation,
        binding: Uuid,
        root: Uuid,
        page: native_text::NativeText,
    ) -> Result<Self> {
        ensure!(
            Self::composer_boundary(&page.text()).is_some_and(|(_, after)| after == "\n"),
            "Shared blank heading contains conversation content"
        );
        let mut armed = Self::saved_selected_reply(saved, binding, root, page)?;
        armed.writer_display = Some(WriterDisplay::Blank);
        Ok(armed)
    }

    /// Compare to the previous confirmed exchange while it is still the tip.
    /// An empty first line alone cannot exclude a multiline unsent draft.
    pub(in crate::workflow) fn shared_handwritten_boundary(
        reader: &SelectedAdmission,
        binding: &SelectedBindingCandidate,
        live: &SourceObservation,
        order: &[Uuid],
        scene: &[u8],
    ) -> Result<Option<(String, String)>> {
        let Some((conversation, saved)) =
            Self::reopen_shared_input(reader, live, order, scene, true)?
        else {
            return Ok(None);
        };
        if conversation != binding.receipt().conversation
            || saved.binding_revision != binding.binding_revision()
            || saved.root_revision != Some(binding.root_revision())
            || saved.observation.content_revision != live.content_revision
            || saved.page.text() != native_text::read(scene)?.text()
        {
            return Ok(None);
        }
        saved.history_boundary().map(Some)
    }

    pub(in crate::workflow::orchestrator::stock_reader) fn reopen_shared(
        reader: &SelectedAdmission,
        live: &SourceObservation,
        order: &[Uuid],
        scene: &[u8],
    ) -> Result<Option<(Uuid, Self)>> {
        Self::reopen_shared_input(reader, live, order, scene, false)
    }

    fn reopen_shared_input(
        reader: &SelectedAdmission,
        live: &SourceObservation,
        order: &[Uuid],
        scene: &[u8],
        require_boundary: bool,
    ) -> Result<Option<(Uuid, Self)>> {
        // Keep the fresh editor visit. Only the scene digest belongs to
        // the earlier save. checked_edit will verify the actual edit again.
        if let Ok(hint) = files::json::<SharedBoundary>(&cache_path(reader, live), 256) {
            let display = match (hint.draft, hint.notice, hint.blank) {
                (Some(id), None, false) => Some(WriterDisplay::Draft(id)),
                (None, Some(id), false) => Some(WriterDisplay::Notice(id)),
                (None, None, true) => Some(WriterDisplay::Blank),
                (None, None, false) => None,
                _ => return Ok(None),
            };
            let mut saved = live.clone();
            saved.content_revision = Some(hint.completion);
            // Only a typed visit with a local boundary can cross a restart.
            // Never promote the raw observation or file-only fallback.
            if !require_boundary && live.evidence_procedure == INSTALLED_SAVED_DRAFT {
                saved.evidence_procedure = WriterDisplay::reopened_procedure(display).into();
            }
            if let Some(binding) = reader.reopened_native_display(&saved, order, display)? {
                let mut page = native_text::read(scene)?;
                let revision = binding.binding_revision();
                let root = binding.root_revision();
                if TopInsertion::Draft
                    .project(&mut page, hint.characters)
                    .is_ok()
                    && fingerprint(reader, &saved, revision, root, &page, display)?
                        == hint.fingerprint
                {
                    if saved.session == binding.receipt().source.session {
                        saved.evidence_procedure = INSTALLED_SAVED_DRAFT.into();
                    }
                    let armed = match display {
                        Some(WriterDisplay::Draft(id)) => {
                            Self::saved_selected_writer(saved, revision, root, page, id)?
                        }
                        Some(WriterDisplay::Notice(id)) => {
                            Self::saved_selected_notice(saved, revision, root, page, id)?
                        }
                        Some(WriterDisplay::Blank) => {
                            Self::saved_shared_blank(saved, revision, root, page)?
                        }
                        None => Self::saved_selected_reply(saved, revision, root, page)?,
                    };
                    return Ok(Some((binding.receipt().conversation, armed)));
                }
                if display.is_some() || saved.content_revision != live.content_revision {
                    return Ok(None);
                }
            }
        }
        // An unchanged file can still include a draft saved with its last reply.
        // Never insert a new handwritten exchange ahead of that text.
        if require_boundary {
            return Ok(None);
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
