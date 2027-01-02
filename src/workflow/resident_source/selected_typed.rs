//! Installed proof for writes on the selected typed Reader conversation page.
use super::SelectedFirstOutputTarget;
use crate::{
    conversation::{
        installed_editor_session, SelectedBindingCandidate, SourceObservation,
        INSTALLED_REOPENED_PREWRITE, INSTALLED_REUSED_PREWRITE,
    },
    device::stock_reader::Selection,
    storage::{digest, valid_digest},
};
use anyhow::{ensure, Result};

impl SelectedFirstOutputTarget {
    #[cfg(test)]
    pub(crate) fn for_reused_native_fixture(
        binding: &SelectedBindingCandidate,
        opened: &Selection,
        revision: &str,
        native: &SourceObservation,
    ) -> Result<Self> {
        Self::for_reused_native(binding, opened, revision, native)
    }

    pub(in crate::workflow) fn for_reused_native(
        binding: &SelectedBindingCandidate,
        opened: &Selection,
        revision: &str,
        native: &SourceObservation,
    ) -> Result<Self> {
        Self::for_typed_editor(
            binding,
            opened,
            revision,
            native,
            &binding.receipt().source.session,
        )
    }

    // New input owns this visit. A binding from an earlier session still
    // identifies the page, but cannot stand in for the current Submit.
    pub(crate) fn for_editor_submit<const SAVE: bool>(
        binding: &SelectedBindingCandidate,
        opened: &Selection,
        revision: &str,
        native: &SourceObservation,
        submitted: &crate::conversation::selected_reviewed_save::SelectedSubmission<SAVE>,
    ) -> Result<Self> {
        let visit = submitted.visit();
        ensure!(
            submitted.binding().revision_id == binding.binding_revision()
                && submitted.user().conversation == binding.receipt().conversation
                && visit.document == native.document
                && visit.page == native.page
                && visit.visit == native.visit,
            "Selected editor differs from the submitted visit"
        );
        Self::for_typed_editor(binding, opened, revision, native, &visit.session)
    }

    pub(in crate::workflow) fn for_typed_editor(
        binding: &SelectedBindingCandidate,
        opened: &Selection,
        revision: &str,
        native: &SourceObservation,
        submitted_session: &str,
    ) -> Result<Self> {
        let receipt = binding.receipt();
        let reopened = submitted_session != receipt.source.session;
        let order = opened.order();
        // The installed witness includes the boot UUID. The native selection
        // witness supplies the same editor's PID and start ticks.
        let same_editor = native
            .session
            .split_once(':')
            .is_some_and(|(_, editor)| editor == opened.session);
        ensure!(
            receipt.acquisition.is_inserted()
                && receipt.evidence_origin == "installed-native-guarded-v1"
                && receipt.observed_document == opened.document()
                && receipt.observed_page == opened.page()
                && order
                    .windows(2)
                    .any(|pair| pair == [receipt.source.page, opened.page()])
                && native.evidence_procedure == "installed-saved-draft-v1"
                && native.document == opened.document()
                && native.page == opened.page()
                && same_editor
                && native.session == submitted_session
                && (!reopened || installed_editor_session(submitted_session))
                && !native.visit.is_empty()
                && native.visit == opened.visit
                && valid_digest(&native.capability_revision)
                && native.capability_revision == receipt.source.capability_revision
                && valid_digest(revision)
                && native.content_revision.as_deref() == Some(revision),
            "selected installed output differs from the verified reused page"
        );
        let mut source = native.clone();
        source.order_revision = Some(digest(&serde_json::to_vec(&order)?));
        source.evidence_procedure = if reopened {
            INSTALLED_REOPENED_PREWRITE
        } else {
            INSTALLED_REUSED_PREWRITE
        }
        .into();
        Ok(Self {
            conversation: receipt.conversation,
            source,
        })
    }
}
