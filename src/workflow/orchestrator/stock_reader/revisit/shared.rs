//! A shared Reader request can leave a verified question behind when its page closes.
use super::*;
use crate::{
    conversation::{
        selected_reader_output::feedback::FailureReply, SelectedAdmission,
        SelectedBindingCandidate, SelectedReaderAcknowledgment,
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
    session: String,
    visit: String,
    revision: String,
    content: Content,
}

enum Content {
    Answer {
        reply: Box<SelectedReaderAcknowledgment>,
        // The original About line is already on the page.
        handwritten: Option<String>,
    },
    Notice {
        question: String,
        handwritten: bool,
        message: &'static str,
        root: Uuid,
        revision: Uuid,
    },
}

#[derive(Debug)]
struct RefusedQuestion {
    root: Uuid,
    revision: Uuid,
}

impl std::fmt::Display for RefusedQuestion {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Shared Reader edit refused before mutation")
    }
}

impl std::error::Error for RefusedQuestion {}

impl SharedReturn {
    pub(in crate::workflow) fn new(
        policy: &ReaderPreferences,
        binding: &SelectedBindingCandidate,
        token: &SelectionToken,
        generated: &SelectedReaderAcknowledgment,
        submitted: &SourceObservation,
        revision: &str,
        handwritten_answer: Option<&str>,
    ) -> Self {
        Self {
            config: policy.config_path().to_owned(),
            mode: policy.mode_token().clone(),
            binding: binding.clone(),
            token: token.clone(),
            session: if handwritten_answer.is_some() {
                binding.receipt().source.session.clone()
            } else {
                submitted.session.clone()
            },
            visit: submitted.visit.clone(),
            revision: revision.to_owned(),
            content: Content::Answer {
                reply: Box::new(generated.clone()),
                handwritten: handwritten_answer.map(str::to_owned),
            },
        }
    }

    pub(in crate::workflow) fn failure_notice(
        policy: &ReaderPreferences,
        binding: SelectedBindingCandidate,
        saved: SourceObservation,
        failed: FailureReply,
        typed_revision: Option<Uuid>,
    ) -> Option<Self> {
        if !failed.locally_owned_binding
            || !matches!(
                (&failed.reason, typed_revision),
                (AttemptReason::ProviderFailure, _) | (AttemptReason::RequestFailed, Some(_))
            )
        {
            return None;
        }
        let (root, revision, handwritten) = match (failed.recognition_notice, typed_revision) {
            (Some((root, revision)), None) => (root, revision, true),
            (None, Some(revision)) if binding.selection() == &failed.selection => {
                (binding.root_revision(), revision, false)
            }
            _ => return None,
        };
        Some(Self {
            config: policy.config_path().to_owned(),
            mode: policy.mode_token().clone(),
            session: if handwritten {
                binding.receipt().source.session.clone()
            } else {
                saved.session
            },
            binding,
            token: failed.selection,
            visit: saved.visit,
            revision: saved.content_revision?,
            content: Content::Notice {
                question: failed.question?,
                handwritten,
                message: failed.message,
                root,
                revision,
            },
        })
    }

    fn edit(
        &self,
        page: remarkable_open_sdk::PageKey,
        previous: &native_text::NativeText,
    ) -> Result<(TextInsertion, usize)> {
        match &self.content {
            Content::Answer { reply, handwritten } => return_edit(
                page,
                previous,
                reply
                    .user
                    .text
                    .as_deref()
                    .context("Missing saved question")?,
                handwritten
                    .as_deref()
                    .or(reply.written.text.as_deref())
                    .context("Missing saved answer")?,
                handwritten.is_some(),
                None,
            ),
            Content::Notice {
                question,
                message,
                handwritten,
                ..
            } => question_edit(page, previous, question, message, *handwritten),
        }
    }

    #[cfg(test)]
    pub(in crate::workflow) fn check_tail(&self, saved: &str, expected: &str) -> Result<()> {
        use remarkable_open_sdk::{PageKey, Uuid as PageUuid};
        let receipt = self.binding.receipt();
        let page = PageKey {
            document: PageUuid::parse(&receipt.observed_document.to_string()).unwrap(),
            page: PageUuid::parse(&receipt.observed_page.to_string()).unwrap(),
        };
        let (edit, _) = self.edit(page, &native_text::read(&staged_question_scene(saved))?)?;
        assert_eq!(edit.before, saved);
        assert!(edit.after.is_empty());
        assert_eq!(edit.text, format_answer_after_question(expected));
        Ok(())
    }

    #[cfg(test)]
    pub(in crate::workflow) fn check_notice_return(
        deferred: &mut Option<Box<Self>>,
        reader: &SelectedAdmission,
        runtime: &RuntimeIdentity,
        saved: &str,
        policy: (ReaderPreferences, SelectionToken),
    ) -> Result<(SourceObservation, Uuid)> {
        use std::{fs, os::unix::fs::MetadataExt};
        let notice = deferred
            .as_ref()
            .context("Missing deferred shared notice")?;
        let receipt = notice.binding.receipt().clone();
        let root = reader
            .writer_store()
            .paths
            .cache
            .join("shared-notice-return");
        let (opened, path) = returned_question(
            &root,
            format!("{}:{}", runtime.pid, runtime.start_ticks),
            (
                receipt.observed_document,
                receipt.source.page,
                receipt.observed_page,
            ),
            saved,
        )?;
        let scene = fs::read(&path)?;
        let mut live = SourceObservation {
            document: opened.document(),
            page: opened.page(),
            session: runtime_session(runtime),
            visit: opened.visit.clone(),
            capability_revision: receipt.source.capability_revision.clone(),
            evidence_procedure: "installed-saved-draft-v1".into(),
            order_revision: None,
            content_revision: Some(digest(&scene)),
        };
        let order = opened.order();
        let mut completed = Vec::new();
        let result = shared_page(
            reader,
            (Notebook::fixture(root).for_typed_reply(), opened),
            (live.clone(), scene),
            deferred,
            |_| Ok(policy),
            |_, _, current| {
                assert_eq!(*current, live);
                Ok(())
            },
            |conversation, edit, start| {
                assert_eq!(conversation, receipt.conversation);
                assert_eq!(edit.before, saved);
                assert!(edit.after.is_empty());
                assert_eq!(
                    edit.text,
                    "\nA: The response service could not complete this request.\n"
                );
                start()?;
                completed = staged_question_scene(&format!("{saved}{}", edit.text));
                Ok(Reply::TextInserted)
            },
        )?;
        assert!(deferred.is_none());
        let Some(Visit::Saving(mut pending)) = result else {
            anyhow::bail!("Shared notice did not start its save")
        };
        let metadata = fs::metadata(&path)?;
        pending.saved.scene.scene_owner = (metadata.uid(), metadata.gid());
        let ledger = Ledger::new(reader.writer_store().clone());
        assert!(!pending.confirm(&ledger, runtime)?);
        fs::rename(&path, path.with_extension("old"))?;
        assert!(!pending.confirm(&ledger, runtime)?);
        let replacement = path.with_extension("tmp");
        fs::write(&replacement, &completed)?;
        assert!(!pending.confirm(&ledger, runtime)?);
        fs::rename(replacement, &path)?;
        assert!(pending.confirm(&ledger, runtime)?);
        live.content_revision = Some(digest(&completed));
        live.visit = Uuid::new_v4().to_string();
        let (conversation, armed) =
            StockTypedBaseline::reopen_shared(reader, &live, &order, &completed)?
                .context("Shared input missing after the returned notice saved")?;
        assert_eq!(conversation, receipt.conversation);
        Ok((
            live,
            armed
                .saved_notice_revision()
                .context("Missing returned notice revision")?,
        ))
    }

    fn handwritten_answer(&self) -> bool {
        matches!(
            self.content,
            Content::Answer {
                handwritten: Some(_),
                ..
            }
        )
    }

    fn matches(&self, opened: &Selection) -> bool {
        let receipt = self.binding.receipt();
        receipt.observed_document == opened.document()
            && receipt.observed_page == opened.page()
            && (self.visit != opened.visit || self.handwritten_answer())
    }

    fn target(
        &self,
        opened: &Selection,
        live: &SourceObservation,
    ) -> Result<SelectedFirstOutputTarget> {
        ensure!(
            self.matches(opened),
            "Expected an eligible visit to the same question"
        );
        SelectedFirstOutputTarget::for_typed_editor(
            &self.binding,
            opened,
            &self.revision,
            live,
            &self.session,
        )
    }

    fn send(
        &self,
        reader: &SelectedAdmission,
        policy: &ReaderPreferences,
        target: &SelectedFirstOutputTarget,
        insert: impl FnOnce(&mut dyn FnMut() -> Result<()>) -> Result<Reply>,
    ) -> Result<Completion> {
        ensure!(
            policy.config().reader_enabled() && policy.mode_token() == &self.mode,
            "Shared Reader settings changed"
        );
        policy.require_unfenced_document()?;
        let mut claim = None;
        // Hold the selected effect pin through the editor reply in both cases.
        // Only a generated answer needs a new intent. A failure is already final.
        let result = insert(&mut || {
            ensure!(claim.is_none(), "Shared reply already claimed");
            let operation = Uuid::new_v4();
            claim = Some(selected::pin_output(
                reader,
                policy,
                &self.token,
                operation,
                |store, reads| match &self.content {
                    Content::Answer { reply, .. } => {
                        let pending = std::sync::Arc::new(reader.clone())
                            .start_installed_reader_output(
                                store,
                                &self.token,
                                reply,
                                &self.binding,
                                operation,
                                target,
                                reads,
                            )?;
                        Ok(Completion::Shared(Box::new(pending)))
                    }
                    Content::Notice { root, revision, .. } => Ok(Completion::SharedNotice {
                        reader: Box::new(reader.clone()),
                        root: *root,
                        revision: *revision,
                    }),
                },
            )?);
            Ok(())
        })?;
        let (pin, pending) = claim.context("Missing shared reply claim")?;
        drop(pin);
        if self.handwritten_answer()
            && matches!(
                result,
                Reply::Rejected(
                    remarkable_open_sdk::native_adapter::Rejection::ExecutorBeforeMutation
                )
            )
        {
            let Completion::Shared(write) = pending else {
                anyhow::bail!("Missing shared Reader answer claim");
            };
            let (root, revision) = write.refused_before_edit()?;
            anyhow::bail!(RefusedQuestion { root, revision });
        }
        ensure!(
            matches!(result, Reply::TextInserted),
            "Shared reply edit unconfirmed"
        );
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
    let scene = draft_scene(runtime, &opened.facts)?;
    shared_page(
        reader,
        (notebook, opened),
        scene,
        deferred,
        |config| {
            ReaderPreferences::open(
                reader.writer_store().clone(),
                config,
                reader,
                Instant::now(),
            )
        },
        |notebook, opened, live| {
            ensure!(
                notebook.select_in(&opened.session)? == *opened,
                "Shared page placement changed before dispatch"
            );
            let (now, _) = draft_scene(runtime, &opened.facts)?;
            ensure!(now == *live, ChangedBeforeInsert);
            Ok(())
        },
        insert,
    )
}

fn shared_page(
    reader: &SelectedAdmission,
    (notebook, opened): (Notebook, Selection),
    (live, scene): (SourceObservation, Vec<u8>),
    deferred: &mut Option<Box<SharedReturn>>,
    open_policy: impl FnOnce(PathBuf) -> Result<(ReaderPreferences, SelectionToken)>,
    mut recheck: impl FnMut(&Notebook, &Selection, &SourceObservation) -> Result<()>,
    insert: impl FnOnce(Uuid, TextInsertion, &mut dyn FnMut() -> Result<()>) -> Result<Reply>,
) -> Result<Option<Visit>> {
    ensure!(live.visit == opened.visit, "Shared Reader visit changed");
    // A draft saved while away invalidates a deferred write. Still allow
    // the authenticated composer below to verify its unchanged transcript.
    if let Some(answer) = deferred
        .take_if(|answer| answer.matches(&opened))
        .filter(|answer| live.content_revision.as_deref() == Some(answer.revision.as_str()))
    {
        let target = answer.target(&opened, &live)?;
        let previous = native_text::read(&scene)?;
        let edit = answer.edit(opened.facts.page(), &previous)?;
        let (policy, token) = open_policy(answer.config.clone())?;
        ensure!(token == answer.token, "Shared answer superseded");
        let result = write_return(
            notebook,
            opened,
            target.source().clone(),
            (previous, &scene),
            edit,
            answer.binding.binding_revision(),
            |request, notebook, opened| {
                answer.send(reader, &policy, &target, |start| {
                    insert(answer.binding.receipt().conversation, request, &mut || {
                        recheck(notebook, opened, &live)?;
                        start()
                    })
                })
            },
        );
        // The file may still show the unchanged question when the editor
        // already has a draft. Only a definite refusal can restore Return.
        let Some(refused) = result
            .as_ref()
            .err()
            .and_then(|e| e.downcast_ref::<RefusedQuestion>())
        else {
            return result;
        };
        let armed = StockTypedBaseline::remember_shared_question(
            reader,
            live,
            &answer.binding,
            native_text::read(&scene)?,
            refused.root,
            refused.revision,
        )?;
        return Ok(Some(Visit::Listen(
            answer.binding.receipt().conversation,
            Box::new(armed),
        )));
    }

    Ok(
        StockTypedBaseline::reopen_shared(reader, &live, &opened.order(), &scene)?
            .map(|(conversation, armed)| Visit::Listen(conversation, Box::new(armed))),
    )
}

#[cfg(test)]
impl SharedStockReader {
    pub(crate) fn check_shared_handwritten_draft(
        reader: &SelectedAdmission,
        policy: &ReaderPreferences,
        binding: &SelectedBindingCandidate,
        generated: &SelectedReaderAcknowledgment,
        saved: &SourceObservation,
        mut opened: Selection,
        (text, draft, saved_draft): (&str, &str, bool),
    ) -> Result<(SourceObservation, String, Uuid)> {
        let original = staged_question_scene(text);
        let mut live = saved.clone();
        let revision = digest(&original);
        live.content_revision = Some(revision.clone());
        let mut deferred = Some(Box::new(SharedReturn::new(
            policy,
            binding,
            binding.selection(),
            generated,
            &live,
            &revision,
            Some("4"),
        )));
        let notice = generated.turn.revision_id;
        let armed = StockTypedBaseline::remember_shared_question(
            reader,
            live.clone(),
            binding,
            native_text::read(&original)?,
            generated.root.revision_id,
            notice,
        )?;
        assert_eq!(armed.saved_notice_revision(), Some(notice));
        let scene = staged_question_scene(&text.replacen("\n\n", &format!("\n{draft}\n"), 1));
        let root = reader
            .writer_store()
            .paths
            .cache
            .join("shared-draft-return");
        let notebook = || Notebook::fixture(root.clone()).for_typed_reply();
        let result = if saved_draft {
            opened.visit = Uuid::new_v4().to_string();
            live.visit.clone_from(&opened.visit);
            live.content_revision = Some(digest(&scene));
            shared_page(
                reader,
                (notebook(), opened),
                (live, scene.clone()),
                &mut deferred,
                |_| panic!("A saved draft must not start output"),
                |_, _, _| panic!("Unexpected dispatch"),
                |_, _, _| panic!("Deferred answer overwrote a draft"),
            )?
        } else {
            // The saved file still contains just the question. The live editor
            // sees the draft and refuses the same-visit insertion before editing.
            let (_, path) = returned_question(
                &root,
                opened.session.clone(),
                (
                    opened.document(),
                    binding.receipt().source.page,
                    opened.page(),
                ),
                text,
            )?;
            let attempt = shared_page(
                reader,
                (notebook(), opened),
                (live.clone(), original.clone()),
                &mut deferred,
                |_| policy.fixture_reopener()(reader),
                |_, _, current| {
                    assert_eq!(current, &live);
                    Ok(())
                },
                |conversation, edit, start| {
                    assert_eq!(conversation, binding.receipt().conversation);
                    assert_eq!(edit.before, text);
                    assert_eq!(edit.text, format_answer_after_question("4"));
                    start()?;
                    Ok(Reply::Rejected(
                        remarkable_open_sdk::native_adapter::Rejection::ExecutorBeforeMutation,
                    ))
                },
            )?;
            assert_eq!(std::fs::read(path)?, original);
            attempt
        };
        assert!(deferred.is_none());
        let Some(Visit::Listen(conversation, armed)) = result else {
            anyhow::bail!("Expected a listener for the handwritten follow-up")
        };
        assert_eq!(conversation, binding.receipt().conversation);
        let current = armed
            .saved_notice_revision()
            .context("Missing answer revision")?;
        assert_eq!(current == notice, saved_draft);
        let (visit, recovered) = armed.saved_draft(&scene)?.context("Missing unsent reply")?;
        assert_eq!(recovered, draft);
        assert_eq!(visit.content_revision, Some(revision));
        Ok((visit, recovered, current))
    }

    pub(crate) fn check_shared_writer_return(
        reader: &SelectedAdmission,
        binding: &SelectedBindingCandidate,
        draft_revision: Uuid,
        saved: &str,
        revision: &str,
    ) -> Result<SourceObservation> {
        let receipt = binding.receipt();
        let scene = staged_question_scene(saved);
        let mut live = SourceObservation {
            document: receipt.observed_document,
            page: receipt.observed_page,
            session: receipt.source.session.clone(),
            visit: "fixture-return-to-writer".into(),
            content_revision: Some(digest(&scene)),
            order_revision: None,
            capability_revision: receipt.source.capability_revision.clone(),
            evidence_procedure: "installed-saved-draft-v1".into(),
        };
        let reopen = |current: &SourceObservation, bytes: &[u8]| {
            StockTypedBaseline::reopen_shared(reader, current, &receipt.observed_order, bytes)
        };
        assert!(reopen(&live, &scene)?.is_some());
        live.session = format!("{}:7213:9876", Uuid::new_v4());
        live.visit = Uuid::new_v4().to_string();
        let mut other = live.clone();
        other.capability_revision = digest(b"different profile");
        assert!(reopen(&other, &scene)?.is_none());
        let changed = staged_question_scene(&format!("{saved}edited"));
        let mut edited = live.clone();
        edited.content_revision = Some(digest(&changed));
        assert!(reopen(&edited, &changed)?.is_none());
        assert!(StockTypedBaseline::shared_handwritten_boundary(
            reader,
            binding,
            &live,
            &receipt.observed_order,
            &scene,
        )?
        .is_none());
        let (conversation, armed) = reopen(&live, &scene)?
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
        assert_eq!(visit.session, live.session);
        assert_eq!(recovered, revision);
        Ok(visit)
    }

    pub(crate) fn check_shared_writer_feedback(
        reader: &SelectedAdmission,
        binding: &SelectedBindingCandidate,
        draft_revision: Uuid,
        mut live: SourceObservation,
        feedback: &str,
    ) -> Result<SourceObservation> {
        let scene = staged_question_scene(feedback);
        live.content_revision = Some(digest(&scene));
        let armed = StockTypedBaseline::remember_shared_writer(
            reader,
            live.clone(),
            binding,
            binding.root_revision(),
            native_text::read(&scene)?,
            draft_revision,
        )?;
        assert_eq!(
            armed.observation().evidence_procedure,
            crate::conversation::selected_reviewed_save::REOPENED_WRITER_DRAFT
        );
        live.session = format!("{}:7214:9879", Uuid::new_v4());
        live.visit = Uuid::new_v4().to_string();
        let (conversation, reopened) = StockTypedBaseline::reopen_shared(
            reader,
            &live,
            &binding.receipt().observed_order,
            &scene,
        )?
        .context("Save feedback lost the reviewed note on return")?;
        assert_eq!(conversation, binding.receipt().conversation);
        assert_eq!(
            reopened.writer_display.and_then(|display| display.draft()),
            Some(draft_revision)
        );
        Ok(reopened.observation().clone())
    }

    pub(crate) fn check_shared_blank_return(
        reader: &SelectedAdmission,
        policy: &ReaderPreferences,
        binding: &SelectedBindingCandidate,
        live: &SourceObservation,
        heading: &str,
        opened: &Selection,
    ) -> Result<(
        crate::conversation::selected_reviewed_save::SelectedSubmittedReader,
        SelectedFirstOutputTarget,
    )> {
        use crate::conversation::selected_reviewed_save::{
            submit_native_after_writer, WriterDisplay,
        };

        let order = &binding.receipt().observed_order;
        let scene = staged_question_scene(heading);
        let mut different = live.clone();
        different.capability_revision = digest(b"another profile");
        assert!(StockTypedBaseline::reopen_shared(reader, &different, order, &scene)?.is_none());
        let wrong = staged_question_scene("Other heading\n\n");
        let mut changed = live.clone();
        changed.content_revision = Some(digest(&wrong));
        assert!(StockTypedBaseline::reopen_shared(reader, &changed, order, &wrong)?.is_none());
        let mut moved = live.clone();
        moved.page = Uuid::new_v4();
        assert!(StockTypedBaseline::reopen_shared(reader, &moved, order, &scene)?.is_none());

        // Neither matching term occurs until the end of the typed input.
        let suffix = " What is two plus two?";
        let message = format!(
            "{}{suffix}",
            "x".repeat(crate::conversation::MAX_REQUEST_BYTES - suffix.len())
        );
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
        let revision = live
            .content_revision
            .as_deref()
            .context("Missing cleared scene")?;
        assert!(
            SelectedFirstOutputTarget::for_reused_native(binding, opened, revision, live).is_err()
        );
        let proof = SelectedFirstOutputTarget::for_typed_editor(
            binding,
            opened,
            revision,
            live,
            &submitted.visit().session,
        )?;
        Ok((submitted, proof))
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
        saved.session = format!("{}:8765:4321", Uuid::new_v4());
        assert!(StockTypedBaseline::shared_handwritten_boundary(
            reader, binding, &saved, order, &unchanged,
        )?
        .is_none());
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
        saved.evidence_procedure =
            crate::conversation::selected_reviewed_save::REOPENED_READER_DRAFT.into();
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
            displayed,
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
        let mut restarted = live.clone();
        restarted.session = format!("{}:{}", Uuid::new_v4(), opened.session);
        assert!(answer.target(&opened, &restarted).is_err());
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
        let Completion::Shared(pending) = answer.send(reader, policy, &target, &mut insert)? else {
            anyhow::bail!("Expected pending shared answer")
        };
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
