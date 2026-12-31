//! A local hint for the input line after verified shared editor output.
//! The selected conversation still has to confirm the corresponding history.
use super::*;
use crate::conversation::{
    selected_reader_output::Pending,
    selected_reviewed_save::{native_answer_visit, WriterDisplay, INSTALLED_SAVED_DRAFT},
    SelectedAdmission, SelectedBindingCandidate,
};
use crate::storage::selection::SelectionToken;

#[derive(serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct SharedBoundary {
    completion: String,
    // A history gesture changes the visible file without changing the
    // selected answer's completion. Handwriting requires this exact save.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    history_scene: Option<String>,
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
    history_scene: Option<&str>,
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
    if let Some(seal) = history_scene {
        hash.update(b"shared-history-scene-v1");
        hash.update(seal.as_bytes());
    }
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
    ) -> bool {
        if self
            .save_shared_input(saved, binding, root, page, display, None)
            .is_err()
        {
            log::warn!("Could not cache the shared conversation input boundary");
            return false;
        }
        true
    }

    fn save_shared_input(
        &self,
        saved: &SourceObservation,
        binding: Uuid,
        root: Uuid,
        page: &native_text::NativeText,
        display: Option<WriterDisplay>,
        history_scene: Option<&str>,
    ) -> Result<()> {
        let boundary = SharedBoundary {
            completion: saved
                .content_revision
                .clone()
                .context("Missing saved scene digest")?,
            characters: scene_characters(page),
            fingerprint: fingerprint(self, saved, binding, root, page, display, history_scene)?,
            history_scene: history_scene.map(str::to_owned),
            notice: match display {
                Some(WriterDisplay::Notice(revision)) => Some(revision),
                _ => None,
            },
            blank: matches!(display, Some(WriterDisplay::Blank)),
            draft: display.and_then(WriterDisplay::draft),
        };
        files::atomic_json(&cache_path(self, saved), &boundary)
    }
}

impl Pending {
    pub(in crate::workflow) fn complete_editor_answer(
        &self,
        saved: &SourceObservation,
        page: Option<&native_text::NativeText>,
    ) -> Result<(Uuid, Option<Box<SelectionToken>>)> {
        let (root, token) = self.complete_with_root(saved.clone())?;
        // Recovery of an interrupted Undo starts from the saved input boundary.
        // A failed cache write must not undo delivery or prevent a live Submit.
        let recoverable = page.is_some_and(|page| {
            self.admission()
                .remember_shared_input(saved, self.binding_revision(), root, page, None)
        });
        Ok((root, recoverable.then(|| Box::new(token))))
    }
}

// The selected answer still refers to its first saved scene after an Undo.
// Only the page compared by the journal and the input transcript change.
struct SharedHistory<'a> {
    reader: &'a SelectedAdmission,
    original: &'a SourceObservation,
    selection: &'a SelectionToken,
    binding: Uuid,
    root: Uuid,
}

impl SharedHistory<'_> {
    fn fingerprint(&self, page: &native_text::NativeText) -> Result<String> {
        // A different selected answer can have the very same root. Bind
        // the journal comparison to the exact winner as well as the scene.
        let scene = fingerprint(
            self.reader,
            self.original,
            self.binding,
            self.root,
            page,
            None,
            None,
        )?;
        Ok(digest(
            format!(
                "shared-history-v1:{}:{scene}",
                self.selection.selection_sha256()
            )
            .as_bytes(),
        ))
    }

    fn settle(
        &self,
        conversation: Uuid,
        current: &SourceObservation,
        expected: Option<remarkable_open_sdk::OperationId>,
        read: impl FnOnce() -> Result<native_text::NativeText>,
    ) -> Result<Option<native_text::NativeText>> {
        StockTypedBaseline::settle_history(
            self.reader.writer_store(),
            conversation,
            current,
            expected,
            read,
            |page| self.fingerprint(page),
            |page| {
                self.reader.save_shared_input(
                    self.original,
                    self.binding,
                    self.root,
                    page,
                    None,
                    current.content_revision.as_deref(),
                )
            },
        )
    }

    fn settle_on_return(
        &self,
        conversation: Uuid,
        live: &SourceObservation,
        scene: &[u8],
    ) -> Result<Option<native_text::NativeText>> {
        use crate::storage::{selection::SelectedReadBudget, MAX_ITEMS, MAX_METADATA};

        // Only take a publication pin when the journal actually has an
        // unresolved edit. Hold it through the boundary and journal writes.
        let mut pin = None;
        let settled = self.settle(conversation, live, None, || {
            ensure!(
                live.content_revision.as_deref() == Some(digest(scene).as_str()),
                "Shared history scene changed"
            );
            pin = Some(self.reader.with_current(self.selection, |_| {
                self.reader.writer_store().pin_selected_effect(
                    self.selection,
                    Uuid::new_v4(),
                    &[],
                    &mut SelectedReadBudget::new(64, MAX_ITEMS as u64, MAX_METADATA as u64, 0),
                )
            })?);
            native_text::read(scene)
        })?;
        drop(pin);
        Ok(settled)
    }
}

impl StockTypedBaseline {
    // Live callers hold the publication pin for this confirmed answer.
    fn shared_history_proof<'a>(
        &'a self,
        reader: &'a SelectedAdmission,
        original: &'a SourceObservation,
    ) -> Result<SharedHistory<'a>> {
        let selection = self
            .shared_history
            .as_deref()
            .context("Missing Shared presentation")?;
        ensure!(
            selection.scope() == reader.scope()
                && self.matches_visit(self.binding_revision, original)
                && self.observation.capability_revision == original.capability_revision
                && original
                    .content_revision
                    .as_deref()
                    .is_some_and(crate::storage::valid_digest)
                && self.writer_display.is_none(),
            "Shared answer presentation changed"
        );
        Ok(SharedHistory {
            reader,
            original,
            selection,
            binding: self.binding_revision,
            root: self.root_revision.context("Missing Shared answer root")?,
        })
    }

    pub(in crate::workflow::orchestrator::stock_reader) fn shared_history_baseline(
        &self,
        reader: &SelectedAdmission,
        original: &SourceObservation,
        page: &native_text::NativeText,
        span: &remarkable_open_sdk::native_adapter::TextSpan,
        remove: bool,
    ) -> Result<String> {
        let proof = self.shared_history_proof(reader, original)?;
        let (shorter, _) = project_history(page, span, remove, false)?;
        proof.fingerprint(&shorter)
    }

    pub(in crate::workflow::orchestrator::stock_reader) fn confirm_shared_history(
        &self,
        reader: &SelectedAdmission,
        conversation: Uuid,
        original: &SourceObservation,
        current: &SourceObservation,
        operation: remarkable_open_sdk::OperationId,
        page: native_text::NativeText,
    ) -> Result<native_text::NativeText> {
        ensure!(
            self.matches_visit(self.binding_revision, current)
                && current.capability_revision == original.capability_revision,
            "Shared history visit changed"
        );
        self.shared_history_proof(reader, original)?
            .settle(conversation, current, Some(operation), || Ok(page))?
            .context("Missing Shared history save")
    }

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
        saved: SourceObservation,
        binding: &SelectedBindingCandidate,
        root: Uuid,
        page: native_text::NativeText,
        draft: Uuid,
    ) -> Result<Self> {
        Self::remember_shared_writer_result(
            reader,
            saved,
            binding,
            root,
            page,
            WriterDisplay::Draft(draft),
        )
    }

    pub(in crate::workflow) fn remember_shared_writer_result(
        reader: &SelectedAdmission,
        mut saved: SourceObservation,
        binding: &SelectedBindingCandidate,
        root: Uuid,
        page: native_text::NativeText,
        display: WriterDisplay,
    ) -> Result<Self> {
        // A notice permits a new message but never identifies a draft for Save.
        if matches!(display, WriterDisplay::Notice(_)) {
            saved.evidence_procedure = INSTALLED_SAVED_DRAFT.into();
            saved.order_revision = None;
        }
        if saved.session != binding.receipt().source.session {
            saved.evidence_procedure = WriterDisplay::reopened_procedure(Some(display)).into();
        }
        let binding = binding.binding_revision();
        let armed = match display {
            WriterDisplay::Draft(id) => {
                Self::saved_selected_writer(saved, binding, root, page, id)?
            }
            WriterDisplay::Notice(id) => {
                Self::saved_selected_notice(saved, binding, root, page, id)?
            }
            WriterDisplay::Blank => anyhow::bail!("Missing Shared Writer result"),
        };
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
                None,
            )?,
            history_scene: None,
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
        if let Ok(hint) = files::json::<SharedBoundary>(&cache_path(reader, live), 384) {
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
                let revision = binding.binding_revision();
                let root = binding.root_revision();
                if saved.session == binding.receipt().source.session {
                    saved.evidence_procedure = INSTALLED_SAVED_DRAFT.into();
                }
                // Only a local completed Reader turn can have a pending history
                // edit. Verify its save before trusting the old input boundary.
                if display.is_none() {
                    let proof = SharedHistory {
                        reader,
                        original: &saved,
                        selection: binding.selection(),
                        binding: revision,
                        root,
                    };
                    let conversation = binding.receipt().conversation;
                    if let Some(page) = proof.settle_on_return(conversation, live, scene)? {
                        let input = Self::saved_selected_reply(saved, revision, root, page)?;
                        return Ok(Some((conversation, input)));
                    }
                }
                if require_boundary
                    && hint
                        .history_scene
                        .as_ref()
                        .or(saved.content_revision.as_ref())
                        != live.content_revision.as_ref()
                {
                    return Ok(None);
                }
                let mut page = native_text::read(scene)?;
                if TopInsertion::Draft
                    .project(&mut page, hint.characters)
                    .is_ok()
                    && fingerprint(
                        reader,
                        &saved,
                        revision,
                        root,
                        &page,
                        display,
                        hint.history_scene.as_deref(),
                    )? == hint.fingerprint
                {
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
