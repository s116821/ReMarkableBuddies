//! A selected-page notification can finish an existing reply, never submit a draft.
use super::*;
use crate::workflow::resident_output::{development::saved_reader::draft_scene, runtime_session};
use remarkable_open_sdk::native_adapter::{Reply, RuntimeIdentity, TextInsertion};

mod shared;
pub(in crate::workflow) use shared::{shared, SharedReturn};

// The failed turn is already durable. Only the live service that observed the
// exact question save can offer its notice. Never rebuild it from history.
pub(in crate::workflow) type Notices = std::collections::HashMap<Uuid, Notice>;

pub(in crate::workflow) struct Notice {
    pub generation: Uuid,
    pub root: Uuid,
    pub binding: Uuid,
    pub scene: String,
    pub question: String,
    pub handwritten: bool,
    pub message: &'static str,
}

impl Notice {
    fn take(
        notices: &mut Notices,
        binding: &HistoricalPageAssociation,
        scene: &str,
    ) -> Option<Self> {
        notices
            .remove(&binding.receipt().conversation)
            .filter(|notice| {
                notice.root == binding.root_revision()
                    && notice.binding == binding.binding_revision()
                    && notice.scene == scene
            })
    }

    fn insert(
        self,
        ledger: &Ledger,
        binding: &HistoricalPageAssociation,
        insert: impl FnOnce(&mut dyn FnMut() -> Result<()>) -> Result<Reply>,
    ) -> Result<ReaderReadback> {
        let receipt = binding.receipt();
        let id = Ledger::binding_id(receipt.observed_document, receipt.observed_page);
        let result = insert(&mut || {
            ledger.store().with_current_heads(
                self.generation,
                Namespace::Conversation,
                [(receipt.conversation, self.root), (id, self.binding)],
                || (),
            )
        })?;
        ensure!(
            matches!(result, Reply::TextInserted),
            "Reader notice edit unconfirmed"
        );
        Ok(ReaderReadback::Baseline(self.root))
    }
}

enum Completion {
    Local(ReaderReadback),
    Shared(Box<crate::conversation::selected_reader_output::Pending>),
    SharedNotice {
        reader: Box<crate::conversation::SelectedAdmission>,
        root: Uuid,
        revision: Uuid,
    },
}

pub(in crate::workflow) enum Visit {
    Listen(Uuid, Box<StockTypedBaseline>),
    Saving(Box<ReturnedAnswer>),
}

pub(in crate::workflow) struct ReturnedAnswer {
    notebook: Notebook,
    saved: StockReplySave<Completion>,
    rendered: SourceObservation,
}

/// Locate the question's optional source label on the saved page. Never
/// infer a label by parsing an answer that happens to start with "About: ".
pub(super) fn question_boundary(
    saved: &native_text::NativeText,
    question: &str,
    handwritten: bool,
) -> Result<(String, String, usize)> {
    history_heading_steps(saved)?;
    let text = saved.text();
    let (_, body) = text.split_once("\n\n").context("Saved heading absent")?;
    let body = if handwritten && body.starts_with("About: ") {
        body.split_once('\n').context("Saved question absent")?.1
    } else {
        body
    };
    let question = crate::workflow::resident_output::format_question(question);
    let after = body
        .strip_prefix(&question)
        .context("Saved question no longer first")?;
    let before = &text[..text.len() - after.len()];
    Ok((
        before.to_owned(),
        after.to_owned(),
        before.bytes().filter(|c| *c == b'\n').count(),
    ))
}

/// The caller already matched the saved scene digest and the original
/// question revision. A first heading has no question to append an answer to.
pub(super) fn return_edit(
    page: remarkable_open_sdk::PageKey,
    saved: &native_text::NativeText,
    question: &str,
    answer: &str,
    handwritten: bool,
    about: Option<&str>,
) -> Result<(TextInsertion, usize)> {
    if handwritten
        && matches!(saved.paragraphs.as_slice(), [_, _, body] if body.characters.is_empty())
    {
        history_heading_steps(saved)?;
        let exchange = format_exchange(
            question,
            crate::conversation_layout::normalize_line_endings(answer),
        );
        return Ok((
            TextInsertion {
                page,
                before: saved.text(),
                after: String::new(),
                text: Workflow::with_source_description(exchange, about),
            },
            2,
        ));
    }
    question_edit(page, saved, question, answer, handwritten)
}

/// A deferred reply can arrive after a heading alone or a complete question.
/// Plan any notice before claiming the original reply, never after a send.
pub(super) fn local_return_edit(
    page: remarkable_open_sdk::PageKey,
    saved: &native_text::NativeText,
    question: &str,
    answer: &str,
    handwritten: bool,
    about: Option<&str>,
) -> Result<Option<(TextInsertion, usize, bool)>> {
    for (body, notice) in [
        (answer, false),
        (
            crate::conversation_feedback::SAVED_ANSWER_UNDISPLAYABLE,
            true,
        ),
    ] {
        let (edit, paragraphs) = return_edit(page, saved, question, body, handwritten, about)?;
        if crate::workflow::resident_source::reader_edit_fits(&edit.before, &edit.text, &edit.after)
        {
            return Ok(Some((edit, paragraphs, notice)));
        }
    }
    Ok(None)
}

fn question_edit(
    page: remarkable_open_sdk::PageKey,
    saved: &native_text::NativeText,
    question: &str,
    answer: &str,
    handwritten: bool,
) -> Result<(TextInsertion, usize)> {
    let (before, after, paragraphs) = question_boundary(saved, question, handwritten)?;
    Ok((
        TextInsertion {
            page,
            before,
            after,
            text: format_answer_after_question(answer),
        },
        paragraphs,
    ))
}

/// A saved selection only identifies a candidate. The plugin checks both the
/// live selection and every character of the live editor before changing it.
pub(in crate::workflow) fn selected(
    ledger: &Ledger,
    runtime: &RuntimeIdentity,
    reader: bool,
    listen: bool,
    notices: &mut Notices,
    insert: impl FnOnce(Uuid, TextInsertion, &mut dyn FnMut() -> Result<()>) -> Result<Reply>,
) -> Result<Option<Visit>> {
    let notebook = Notebook::installed()?.for_typed_reply();
    let opened = notebook.select_in(&format!("{}:{}", runtime.pid, runtime.start_ticks))?;
    selected_page(
        ledger,
        (notebook, opened),
        reader,
        listen,
        notices,
        |opened| draft_scene(runtime, &opened.facts),
        insert,
    )
}

fn selected_page(
    ledger: &Ledger,
    (notebook, opened): (Notebook, Selection),
    reader: bool,
    listen: bool,
    notices: &mut Notices,
    read: impl FnOnce(&Selection) -> Result<(SourceObservation, Vec<u8>)>,
    insert: impl FnOnce(Uuid, TextInsertion, &mut dyn FnMut() -> Result<()>) -> Result<Reply>,
) -> Result<Option<Visit>> {
    let Some((binding, current, bytes)) =
        StockTypedBaseline::bound_native_scene(ledger, opened.document(), opened.page(), || {
            read(&opened)
        })?
    else {
        return Ok(None);
    };
    ensure!(current.visit == opened.visit, "Native visit changed");
    let seal = digest(&bytes);
    if let Some(notice) = reader
        .then(|| Notice::take(notices, &binding, &seal))
        .flatten()
    {
        let previous = native_text::read(&bytes)?;
        let edit = question_edit(
            opened.facts.page(),
            &previous,
            &notice.question,
            notice.message,
            notice.handwritten,
        )?;
        return write_return(
            notebook,
            opened,
            current,
            (previous, &bytes),
            edit,
            binding.binding_revision(),
            |request, _, _| {
                notice
                    .insert(ledger, &binding, |start| {
                        insert(binding.receipt().conversation, request, start)
                    })
                    .map(Completion::Local)
            },
        );
    }
    let reply = if reader {
        ledger.unwritten_reader_reply(&binding, &seal)?
    } else {
        None
    };
    let Some(reply) = reply else {
        return if listen {
            Ok(
                StockTypedBaseline::for_visit(None, ledger, &binding, &current, &bytes)?.map(
                    |armed| {
                        Visit::Listen(binding.receipt().conversation, Box::new(armed.into_owned()))
                    },
                ),
            )
        } else {
            Ok(None)
        };
    };

    let previous = native_text::read(&bytes)?;
    let Some((request, before_paragraphs, notice)) = local_return_edit(
        opened.facts.page(),
        &previous,
        &reply.question,
        &reply.answer,
        reply.handwritten,
        reply.installed_about.as_deref(),
    )?
    else {
        return Ok(None);
    };
    let can_resume = listen && reply.handwritten && before_paragraphs > 2;
    let result = write_return(
        notebook,
        opened,
        current.clone(),
        (previous, &bytes),
        (request, before_paragraphs),
        binding.binding_revision(),
        |request, _, _| {
            let completion =
                ledger.try_write_reader_return(reply, notice, |start| {
                    match insert(binding.receipt().conversation, request, start)? {
                        Reply::TextInserted => Ok(true),
                        Reply::Rejected(_) => Ok(false),
                        _ => anyhow::bail!("Editor insertion unconfirmed"),
                    }
                })?;
            Ok(Completion::Local(completion))
        },
    );
    // A live draft may not have reached disk. Only a confirmed refusal
    // releases this claim. A lost acknowledgment must stay unresolved.
    let Some(refused) = result
        .as_ref()
        .err()
        .and_then(|error| error.downcast_ref::<crate::conversation::ReaderReturnRefused>())
        .filter(|_| can_resume)
    else {
        return result;
    };
    let armed = StockTypedBaseline::arm_saved_question(
        ledger,
        current,
        binding.binding_revision(),
        refused.0,
        native_text::read(&bytes)?,
    )?;
    Ok(Some(Visit::Listen(
        binding.receipt().conversation,
        Box::new(armed),
    )))
}

#[derive(Debug)]
pub(in crate::workflow) struct ChangedBeforeInsert;

impl std::fmt::Display for ChangedBeforeInsert {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Saved conversation changed before insertion")
    }
}

impl std::error::Error for ChangedBeforeInsert {}

fn write_return(
    notebook: Notebook,
    opened: Selection,
    current: SourceObservation,
    (previous, bytes): (native_text::NativeText, &[u8]),
    (request, before_paragraphs): (TextInsertion, usize),
    binding_revision: Uuid,
    send: impl FnOnce(TextInsertion, &Notebook, &Selection) -> Result<Completion>,
) -> Result<Option<Visit>> {
    let seal = digest(bytes);
    let expected = request.text.clone();
    let path = notebook.scene_path(&opened)?;
    let mut watch = SceneEvents::new(path.clone())?;
    // Watch before the last read, so even a synchronous save is observable.
    ensure!(
        notebook.scene(&opened)?.is_some_and(|seen| seen == bytes) && watch.stable()?,
        ChangedBeforeInsert
    );
    let completion = send(request, &notebook, &opened)?;
    Ok(Some(Visit::Saving(Box::new(ReturnedAnswer {
        notebook,
        saved: StockReplySave {
            scene: StockScene {
                path,
                watch,
                scene_owner: (0, 0),
                before_paragraphs,
            },
            opened,
            baseline: Some(seal),
            previous: Some(previous),
            expected,
            binding_revision,
            completion,
        },
        rendered: current,
    }))))
}

impl ReturnedAnswer {
    /// A subsequent page turn does not redirect or cancel the original save.
    pub(in crate::workflow) fn confirm(
        &mut self,
        ledger: &Ledger,
        runtime: &RuntimeIdentity,
    ) -> Result<bool> {
        let session = runtime_session(runtime);
        let read = self.saved.read_saved(&self.notebook, |_| {
            ensure!(session == self.rendered.session, "Answer editor restarted");
            Ok(())
        });
        let (revision, page) = match read {
            Ok(Some(saved)) => saved,
            Ok(None) => return Ok(false),
            Err(err) if err.is::<InexactSave>() => return Ok(false),
            Err(err) => return Err(err),
        };
        let mut observation = self.rendered.clone();
        observation.content_revision = Some(revision);
        let binding = self.saved.binding_revision;
        observation.evidence_procedure = crate::conversation::INSTALLED_SUBMITTED_READBACK.into();
        let root = match &self.saved.completion {
            Completion::Shared(pending) => {
                observation.evidence_procedure =
                    crate::conversation::INSTALLED_REUSED_READBACK.into();
                pending.complete_editor_answer(&observation, Some(&page))?;
                return Ok(true);
            }
            Completion::SharedNotice {
                reader,
                root,
                revision,
            } => {
                use crate::conversation::selected_reviewed_save::{
                    WriterDisplay, REOPENED_READER_DRAFT,
                };
                observation.evidence_procedure = REOPENED_READER_DRAFT.into();
                observation.order_revision = None;
                let display = Some(WriterDisplay::Notice(*revision));
                // A later submission may already have established a newer boundary.
                if reader
                    .reopened_native_display(&observation, &self.saved.opened.order(), display)?
                    .is_some_and(|current| {
                        current.binding_revision() == binding && current.root_revision() == *root
                    })
                {
                    reader.remember_shared_input(&observation, binding, *root, &page, display);
                }
                return Ok(true);
            }
            Completion::Local(ReaderReadback::Answer(pending, answer)) => ledger
                .complete_saved_reader_output(
                    pending,
                    binding,
                    &session,
                    &self.rendered.capability_revision,
                    observation.clone(),
                    answer,
                )?,
            // A notice save only arms input. It never confirms an answer.
            Completion::Local(ReaderReadback::Baseline(root)) => *root,
        };
        if !StockTypedBaseline::remember_native_reply(ledger, observation, binding, root, page) {
            log::warn!("Could not cache the returned answer for draft recovery");
        }
        Ok(true)
    }
}

#[cfg(test)]
fn returned_question(
    root: &std::path::Path,
    session: String,
    (document, source, page): (Uuid, Uuid, Uuid),
    saved: &str,
) -> Result<(Selection, std::path::PathBuf)> {
    use remarkable_open_sdk::{native_adapter::ReaderFacts, PageKey, Uuid as Id};
    use serde_json::json;
    use std::{fs, io::Write, os::unix::fs::OpenOptionsExt};

    let key = PageKey {
        document: Id::parse(&document.to_string()).unwrap(),
        page: Id::parse(&page.to_string()).unwrap(),
    };
    let opened = Selection {
        facts: ReaderFacts::new(key, vec![Id::parse(&source.to_string()).unwrap(), key.page])
            .unwrap(),
        session,
        visit: "return-after-failure".into(),
        template: "Blank".into(),
        pdf: None,
    };
    let notebook = || Notebook::fixture(root.to_owned()).for_typed_reply();
    fs::create_dir_all(root.join(document.to_string()))?;
    fs::write(
        root.join(format!("{document}.metadata")),
        br#"{"type":"DocumentType"}"#,
    )?;
    fs::write(
        root.join(format!("{document}.content")),
        serde_json::to_vec(&json!({
            "fileType":"notebook", "orientation":"portrait", "zoomMode":"bestFit",
            "cPages":{"pages":[
               {"id":source,"idx":{"value":"0"},"template":{"value":"Blank"}},
               {"id":page,"idx":{"value":"1"},"template":{"value":"Blank"}}
            ]}
        }))?,
    )?;
    let path = notebook().scene_path(&opened)?;
    fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&path)?
        .write_all(&staged_question_scene(saved))?;
    Ok((opened, path))
}

#[cfg(test)]
pub(in crate::workflow) fn check_returned_question(
    ledger: &Ledger,
    runtime: &RuntimeIdentity,
    notices: &mut Notices,
    root: &std::path::Path,
    (document, source, page): (Uuid, Uuid, Uuid),
    saved: &str,
    provider_error: bool,
) -> Result<Box<StockTypedBaseline>> {
    use std::{fs, os::unix::fs::MetadataExt};

    let (mut opened, path) = returned_question(
        root,
        runtime_session(runtime),
        (document, source, page),
        saved,
    )?;
    let key = opened.facts.page();
    let notebook = || Notebook::fixture(root.to_owned()).for_typed_reply();
    let read = |selected: &Selection| {
        let bytes = fs::read(&path)?;
        Ok((
            SourceObservation {
                document,
                page,
                session: selected.session.clone(),
                visit: selected.visit.clone(),
                content_revision: Some(digest(&bytes)),
                order_revision: None,
                capability_revision: digest(b"profile"),
                evidence_procedure: "installed-saved-draft-v1".into(),
            },
            bytes,
        ))
    };
    if !provider_error {
        // The draft is live in the editor but absent from the saved question.
        // A definite refusal changes the root without changing the transcript.
        let refused = selected_page(
            ledger,
            (notebook(), opened.clone()),
            true,
            true,
            notices,
            read,
            |_, edit, start| {
                assert_eq!(edit.before, saved);
                assert_eq!(edit.text, "\nA: Four.\n");
                start()?;
                Ok(Reply::Rejected(
                    remarkable_open_sdk::native_adapter::Rejection::ExecutorBeforeMutation,
                ))
            },
        )?;
        let Some(Visit::Listen(_, armed)) = refused else {
            anyhow::bail!("an unsaved draft lost Return after refusal");
        };
        armed.current_native_binding(ledger)?;
        let (before, after) = armed.draft_boundary()?;
        assert_eq!(format!("{before}{after}"), saved);
        assert_eq!(fs::read(&path)?, staged_question_scene(saved));
        // The user discarded the unsent draft and opened the question again.
        opened.visit = "fresh-visit-after-refusal".into();
    }
    let visit = selected_page(
        ledger,
        (notebook(), opened.clone()),
        true,
        !provider_error,
        notices,
        read,
        |_, edit, start| {
            assert_eq!(edit.page, key);
            assert_eq!(edit.before, saved);
            assert!(edit.after.is_empty());
            assert_eq!(
                edit.text,
                if provider_error {
                    "\nA: The response service could not complete this request.\n"
                } else {
                    "\nA: Four.\n"
                }
            );
            start()?;
            // The editor can replace the question before acknowledging input.
            fs::rename(&path, path.with_extension("old"))?;
            fs::write(
                &path,
                staged_question_scene(&format!("{saved}{}", edit.text)),
            )?;
            Ok(Reply::TextInserted)
        },
    )?;
    let Some(Visit::Saving(mut pending)) = visit else {
        anyhow::bail!("returning to the question did not place the reply");
    };
    // The development notebook belongs to the CI runner, not tablet root.
    let metadata = fs::metadata(&path)?;
    pending.saved.scene.scene_owner = (metadata.uid(), metadata.gid());
    assert!(pending.confirm(ledger, runtime)?);
    let next = selected_page(
        ledger,
        (notebook(), opened),
        true,
        true,
        notices,
        read,
        |_, _, _| anyhow::bail!("second visit repeated the reply"),
    )?;
    let Some(Visit::Listen(_, armed)) = next else {
        anyhow::bail!("confirmed reply did not restore the input boundary");
    };
    Ok(armed)
}
