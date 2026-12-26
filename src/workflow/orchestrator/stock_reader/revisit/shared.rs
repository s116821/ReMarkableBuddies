//! A shared Reader request can leave a verified question behind when its page closes.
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
    // The handwritten turn retains its About line in history. It is already
    // on the page above the question, so only insert the model's answer.
    handwritten_answer: Option<String>,
}

impl SharedReturn {
    pub(in crate::workflow) fn new(
        policy: &ReaderPreferences,
        binding: &SelectedBindingCandidate,
        token: &SelectionToken,
        generated: &SelectedReaderAcknowledgment,
        visit: &str,
        revision: &str,
        handwritten_answer: Option<&str>,
    ) -> Self {
        Self {
            config: policy.config_path().to_owned(),
            mode: policy.mode_token().clone(),
            binding: binding.clone(),
            token: token.clone(),
            reply: generated.clone(),
            visit: visit.to_owned(),
            revision: revision.to_owned(),
            handwritten_answer: handwritten_answer.map(str::to_owned),
        }
    }

    fn edit(
        &self,
        page: remarkable_open_sdk::PageKey,
        previous: &native_text::NativeText,
    ) -> Result<(TextInsertion, usize)> {
        return_edit(
            page,
            previous,
            self.reply
                .user
                .text
                .as_deref()
                .context("Missing saved question")?,
            self.handwritten_answer
                .as_deref()
                .or(self.reply.written.text.as_deref())
                .context("Missing saved answer")?,
            self.handwritten_answer.is_some(),
            None,
        )
    }

    #[cfg(test)]
    pub(in crate::workflow) fn check_handwritten_tail(&self, saved: &str) -> Result<()> {
        use remarkable_open_sdk::{PageKey, Uuid as PageUuid};
        let receipt = self.binding.receipt();
        let page = PageKey {
            document: PageUuid::parse(&receipt.observed_document.to_string()).unwrap(),
            page: PageUuid::parse(&receipt.observed_page.to_string()).unwrap(),
        };
        let (edit, _) = self.edit(page, &native_text::read(&staged_question_scene(saved))?)?;
        assert_eq!(edit.before, saved);
        assert!(edit.after.is_empty());
        assert_eq!(edit.text, format_answer_after_question("4"));
        Ok(())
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
        let edit = answer.edit(opened.facts.page(), &previous)?;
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

    Ok(
        StockTypedBaseline::reopen_shared(reader, &live, &opened.order(), &scene)?
            .map(|(conversation, armed)| Visit::Listen(conversation, Box::new(armed))),
    )
}

#[cfg(test)]
impl SharedStockReader {
    pub(crate) fn check_shared_writer_return(
        reader: &SelectedAdmission,
        binding: &SelectedBindingCandidate,
        draft_revision: Uuid,
        saved: &str,
        revision: &str,
    ) -> Result<()> {
        let receipt = binding.receipt();
        let scene = staged_question_scene(saved);
        let live = SourceObservation {
            document: receipt.observed_document,
            page: receipt.observed_page,
            session: receipt.source.session.clone(),
            visit: "fixture-return-to-writer".into(),
            content_revision: Some(digest(&scene)),
            order_revision: None,
            capability_revision: receipt.source.capability_revision.clone(),
            evidence_procedure: "installed-saved-draft-v1".into(),
        };
        let (conversation, armed) =
            StockTypedBaseline::reopen_shared(reader, &live, &receipt.observed_order, &scene)?
                .context("Writer draft did not restore its composer on return")?;
        assert_eq!(conversation, receipt.conversation);
        assert_eq!(armed.observation().content_revision, live.content_revision);
        assert_eq!(
            armed.writer_display.and_then(|display| display.draft()),
            Some(draft_revision)
        );
        let (visit, recovered) = armed
            .saved_draft(&scene)?
            .context("Missing unsent Writer revision")?;
        assert_eq!(visit.visit, live.visit);
        assert_eq!(recovered, revision);
        Ok(())
    }

    pub(crate) fn check_shared_blank_return(
        reader: &SelectedAdmission,
        policy: &ReaderPreferences,
        binding: &SelectedBindingCandidate,
        live: &SourceObservation,
        heading: &str,
    ) -> Result<crate::conversation::selected_reviewed_save::SelectedSubmittedReader> {
        use crate::conversation::selected_reviewed_save::{
            submit_native_after_writer, WriterDisplay,
        };

        let order = &binding.receipt().observed_order;
        let scene = staged_question_scene(heading);
        let wrong = staged_question_scene("Other heading\n\n");
        let mut changed = live.clone();
        changed.content_revision = Some(digest(&wrong));
        assert!(StockTypedBaseline::reopen_shared(reader, &changed, order, &wrong)?.is_none());
        let mut moved = live.clone();
        moved.page = Uuid::new_v4();
        assert!(StockTypedBaseline::reopen_shared(reader, &moved, order, &scene)?.is_none());

        let message = "What is two plus two?";
        let (before, after) = StockTypedBaseline::composer_boundary(heading)
            .context("Blank heading has no input line")?;
        let drafted = staged_question_scene(&format!("{before}{message}{after}"));
        let mut draft_visit = live.clone();
        draft_visit.content_revision = Some(digest(&drafted));
        let (conversation, armed) =
            StockTypedBaseline::reopen_shared(reader, &draft_visit, order, &drafted)?
                .context("Verified blank heading did not restore its draft boundary")?;
        assert_eq!(conversation, binding.receipt().conversation);
        assert!(matches!(armed.writer_display, Some(WriterDisplay::Blank)));
        let (visit, draft) = armed
            .saved_draft(&drafted)?
            .context("Unsent first draft was not recovered")?;
        assert_eq!(draft, message);
        let exchange = Uuid::new_v4();
        let mut user = turn(
            conversation,
            exchange,
            Role::User,
            Outcome::Interpreted,
            Some(draft.clone()),
        )?;
        user.id = crate::writer::stage(exchange, "composer-user");
        let submit = || {
            submit_native_after_writer(
                reader,
                policy,
                binding,
                &visit,
                user.clone(),
                &draft,
                WriterDisplay::Blank,
            )
        };
        let submitted = submit()?;
        assert_eq!(submitted.user().sequence, 0);
        assert!(submit().is_err());
        assert!(StockTypedBaseline::reopen_shared(reader, live, order, &scene)?.is_none());
        Ok(submitted)
    }

    pub(crate) fn check_shared_notice_return(
        reader: &SelectedAdmission,
        binding: &SelectedBindingCandidate,
        mut saved: SourceObservation,
        saved_reply: &str,
        question: &str,
    ) -> Result<(SourceObservation, Uuid)> {
        let order = &binding.receipt().observed_order;
        let title = crate::conversation_layout::CONVERSATION_TITLE;
        saved.visit = Uuid::new_v4().to_string();
        let unchanged = staged_question_scene(&format!("{title}\n\n{saved_reply}"));
        assert_eq!(saved.content_revision, Some(digest(&unchanged)));
        assert!(StockTypedBaseline::shared_handwritten_boundary(
            reader, binding, &saved, order, &unchanged,
        )?
        .is_some());
        let scene = staged_question_scene(&format!("{title}\n{question}\n{saved_reply}"));
        let mut current = saved.clone();
        current.content_revision = Some(digest(&scene));
        assert!(reader.reopened_native_answer(&current, order)?.is_none());
        let changed = staged_question_scene(&format!("{title}\n{question}\nA: Other\n"));
        let mut edited = current.clone();
        edited.content_revision = Some(digest(&changed));
        assert!(StockTypedBaseline::reopen_shared(reader, &edited, order, &changed)?.is_none());
        let (conversation, armed) =
            StockTypedBaseline::reopen_shared(reader, &current, order, &scene)?
                .context("Handwritten notice did not reopen on a fresh visit")?;
        assert_eq!(conversation, binding.receipt().conversation);
        let revision = armed
            .saved_notice_revision()
            .context("Expected the original notice")?;
        let (visit, draft) = armed
            .saved_draft(&scene)?
            .context("Missing clarification")?;
        assert_eq!(visit, saved);
        assert_eq!(draft, question);
        Ok((visit, revision))
    }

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
            policy,
            binding,
            accepted,
            generated,
            &original.visit,
            &digest(&bytes),
            None,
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
        let (edit, _) = answer.edit(opened.facts.page(), &native_text::read(&bytes)?)?;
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
        // The first save includes a partial draft. The output observer
        // returns the actual file revision and the verified clean transcript.
        let transcript = format!("{before}{}{prior}", edit.text);
        let saved = staged_question_scene(&transcript.replacen("\n\n", "\nadd\n", 1));
        let mut observation = target.source().clone();
        observation.content_revision = Some(digest(&saved));
        observation.evidence_procedure = crate::conversation::INSTALLED_REUSED_READBACK.into();
        let completed = native_text::read(&staged_question_scene(&transcript))?;
        pending.complete_editor_answer(&observation, Some(&completed))?;
        assert!(answer.send(reader, policy, &target, &mut insert).is_err());
        assert_eq!(sent, 1);
        live.visit = Uuid::new_v4().to_string();
        live.content_revision = Some(digest(&saved));
        let order = opened.order();
        let reopen = |current: &SourceObservation, bytes: &[u8]| {
            StockTypedBaseline::reopen_shared(reader, current, &order, bytes)
        };
        let (_, partial) = reopen(&live, &saved)?.context("Missing draft saved with answer")?;
        assert_eq!(
            partial.saved_draft(&saved)?,
            Some((live.clone(), "add".into()))
        );

        let input = "  add one\nthen double it";
        let edited = completed
            .text()
            .replacen("\n\n", &format!("\n{input}\n"), 1);
        let scene = staged_question_scene(&edited);
        let mut current = live.clone();
        current.content_revision = Some(digest(&scene));
        assert!(reader.reopened_native_answer(&current, &order)?.is_none());
        let (conversation, armed) = reopen(&current, &scene)?.context("Missing shared input")?;
        assert_eq!(conversation, binding.receipt().conversation);
        assert_eq!(armed.observation(), &live);
        assert_eq!(armed.saved_draft(&scene)?, Some((live, input.to_owned())));

        let changed = staged_question_scene(&edited.replace("A: 8", "A: 9"));
        let mut other = current.clone();
        other.content_revision = Some(digest(&changed));
        assert!(reopen(&other, &changed)?.is_none());
        assert!(StockTypedBaseline::reopen_shared(reader, &current, &[], &scene)?.is_none());
        current.session.push_str("-changed");
        assert!(reopen(&current, &scene)?.is_none());
        Ok(())
    }
}
