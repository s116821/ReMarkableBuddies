//! A live shared Submit can leave a verified question behind when its page closes.
use super::*;
use crate::{
    conversation::{
        selected_reader_output::Pending, SelectedAdmission, SelectedBindingCandidate,
        SelectedReaderAcknowledgment,
    },
    storage::{
        selection::SelectionToken,
        sync::{mode::SyncModeToken, selected::ReaderPreferences},
    },
    workflow::resident_source::SelectedFirstOutputTarget,
};
use std::path::Path;

// Keep one candidate for the running service's selected document. Neither a
// restored history nor a page visit can manufacture a new delivery request.
pub(in crate::workflow) struct SharedReturn {
    config: PathBuf,
    mode: SyncModeToken,
    binding: SelectedBindingCandidate,
    token: SelectionToken,
    reply: SelectedReaderAcknowledgment,
    visit: String,
    revision: String,
}

impl SharedReturn {
    pub(in crate::workflow) fn new(
        path: &Path,
        policy: &ReaderPreferences,
        binding: &SelectedBindingCandidate,
        token: &SelectionToken,
        generated: &SelectedReaderAcknowledgment,
        opened: &Selection,
        revision: &str,
    ) -> Self {
        Self {
            config: path.to_owned(),
            mode: policy.mode_token().clone(),
            binding: binding.clone(),
            token: token.clone(),
            reply: generated.clone(),
            visit: opened.visit.clone(),
            revision: revision.to_owned(),
        }
    }

    fn matches(&self, opened: &Selection) -> bool {
        let receipt = self.binding.receipt();
        receipt.observed_document == opened.document()
            && receipt.observed_page == opened.page()
            && self.visit != opened.visit
    }

    fn target(
        &self,
        opened: &Selection,
        live: &SourceObservation,
    ) -> Result<SelectedFirstOutputTarget> {
        ensure!(
            self.matches(opened),
            "Expected a fresh visit to the same question"
        );
        SelectedFirstOutputTarget::for_reused_native(&self.binding, opened, &self.revision, live)
    }

    fn send(
        &self,
        reader: &SelectedAdmission,
        policy: &ReaderPreferences,
        target: &SelectedFirstOutputTarget,
        insert: impl FnOnce(&mut dyn FnMut() -> Result<()>) -> Result<Reply>,
    ) -> Result<Pending> {
        ensure!(
            policy.config().reader_enabled() && policy.mode_token() == &self.mode,
            "Shared Reader settings changed"
        );
        policy.require_unfenced_document()?;
        let mut claim = None;
        // The editor has reserved its exact command. Publish the selected
        // intent just before dispatch and hold the effect pin through its reply.
        let result = insert(&mut || {
            ensure!(claim.is_none(), "Shared reply already claimed");
            let operation = Uuid::new_v4();
            claim = Some(selected::pin_output(
                reader,
                policy,
                &self.token,
                operation,
                |store, reads| {
                    std::sync::Arc::new(reader.clone()).start_installed_reader_output(
                        store,
                        &self.token,
                        &self.reply,
                        &self.binding,
                        operation,
                        target,
                        reads,
                    )
                },
            )?);
            Ok(())
        })?;
        ensure!(
            matches!(result, Reply::TextInserted),
            "Shared reply edit unconfirmed"
        );
        let (_, pending) = claim.context("Missing shared reply claim")?;
        Ok(pending)
    }
}

pub(in crate::workflow) fn shared(
    reader: &SelectedAdmission,
    runtime: &RuntimeIdentity,
    deferred: &mut Option<Box<SharedReturn>>,
    insert: impl FnOnce(Uuid, TextInsertion, &mut dyn FnMut() -> Result<()>) -> Result<Reply>,
) -> Result<Option<Visit>> {
    let notebook = Notebook::installed()?.for_typed_reply();
    let opened = notebook.select_in(&format!("{}:{}", runtime.pid, runtime.start_ticks))?;
    if crate::memory::catalog::document_key(opened.document())? != reader.scope().key_sha256 {
        return Ok(None);
    }
    let (live, scene) = draft_scene(runtime, &opened.facts)?;
    ensure!(live.visit == opened.visit, "Shared Reader visit changed");
    if let Some(answer) = deferred.take_if(|answer| answer.matches(&opened)) {
        let target = answer.target(&opened, &live)?;
        let previous = native_text::read(&scene)?;
        let edit = return_edit(
            opened.facts.page(),
            &previous,
            answer
                .reply
                .user
                .text
                .as_deref()
                .context("Missing typed question")?,
            answer
                .reply
                .written
                .text
                .as_deref()
                .context("Missing typed answer")?,
            false,
            None,
        )?;
        let (policy, token) = ReaderPreferences::open(
            reader.writer_store().clone(),
            answer.config.clone(),
            reader,
            Instant::now(),
        )?;
        ensure!(token == answer.token, "Shared answer superseded");
        return write_return(
            notebook,
            opened,
            target.source().clone(),
            (previous, &scene),
            edit,
            answer.binding.binding_revision(),
            |request, notebook, opened| {
                let pending = answer.send(reader, &policy, &target, |start| {
                    insert(answer.binding.receipt().conversation, request, &mut || {
                        ensure!(
                            notebook.select_in(&opened.session)? == *opened,
                            "Shared page placement changed before dispatch"
                        );
                        let (now, _) = draft_scene(runtime, &opened.facts)?;
                        ensure!(now == live, "Shared question changed before dispatch");
                        start()
                    })
                })?;
                Ok(Completion::Shared(Box::new(pending)))
            },
        );
    }

    let Some(binding) = reader.reopened_native_answer(&live, &opened.order())? else {
        return Ok(None);
    };
    let armed = StockTypedBaseline::saved_selected_reply(
        live,
        binding.binding_revision(),
        binding.root_revision(),
        native_text::read(&scene)?,
    )?;
    Ok(Some(Visit::Listen(
        binding.receipt().conversation,
        Box::new(armed),
    )))
}

#[cfg(test)]
impl SharedStockReader {
    // The existing native Submit fixture supplies the real selected history.
    // Only page selection, editor acknowledgement and saved bytes are modeled.
    pub(crate) fn check_shared_return(
        reader: &SelectedAdmission,
        policy: &ReaderPreferences,
        binding: &SelectedBindingCandidate,
        accepted: &SelectionToken,
        generated: &SelectedReaderAcknowledgment,
        original: &Selection,
        displayed: &SourceObservation,
    ) -> Result<()> {
        let prior = "\nQ: 24 / 6\n\nA: 4\n";
        let before = format!(
            "{}\n\nQ: double that\n",
            crate::conversation_layout::CONVERSATION_TITLE
        );
        let bytes = staged_question_scene(&format!("{before}{prior}"));
        let answer = SharedReturn::new(
            Path::new("unused"),
            policy,
            binding,
            accepted,
            generated,
            original,
            &digest(&bytes),
        );
        let mut live = displayed.clone();
        live.content_revision = Some(digest(&bytes));
        assert!(answer.target(original, &live).is_err());
        let mut opened = original.clone();
        opened.visit = Uuid::new_v4().to_string();
        live.visit = opened.visit.clone();
        let mut edited = live.clone();
        edited.content_revision = Some(digest(b"changed question"));
        assert!(answer.target(&opened, &edited).is_err());
        let target = answer.target(&opened, &live)?;
        let (edit, _) = return_edit(
            opened.facts.page(),
            &native_text::read(&bytes)?,
            generated.user.text.as_deref().unwrap(),
            generated.written.text.as_deref().unwrap(),
            false,
            None,
        )?;
        assert_eq!(edit.before, before);
        assert_eq!(edit.after, prior);
        assert_eq!(edit.text, format_answer_after_question("8"));
        let mut sent = 0;
        let mut insert = |start: &mut dyn FnMut() -> Result<()>| {
            start()?;
            sent += 1;
            Ok(Reply::TextInserted)
        };
        let pending = answer.send(reader, policy, &target, &mut insert)?;
        assert!(answer.send(reader, policy, &target, &mut insert).is_err());
        let saved = staged_question_scene(&format!("{before}{}{prior}", edit.text));
        let mut observation = target.source().clone();
        observation.content_revision = Some(digest(&saved));
        observation.evidence_procedure = crate::conversation::INSTALLED_REUSED_READBACK.into();
        pending.complete(observation)?;
        assert!(answer.send(reader, policy, &target, &mut insert).is_err());
        assert_eq!(sent, 1);
        live.content_revision = Some(digest(&saved));
        assert!(reader
            .reopened_native_answer(&live, &opened.order())?
            .is_some());
        Ok(())
    }
}
