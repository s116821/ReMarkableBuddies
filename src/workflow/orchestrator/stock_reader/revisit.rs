//! A selected-page notification can finish an existing reply, never submit a draft.
use super::*;
use crate::workflow::resident_output::{development::saved_reader::draft_scene, runtime_session};
use remarkable_open_sdk::native_adapter::{Reply, RuntimeIdentity, TextInsertion};

/// A returned shared answer supplies history only. The fresh editor
/// observation supplies the visit for a subsequent explicit Submit.
pub(in crate::workflow) fn shared(
    reader: &crate::conversation::SelectedAdmission,
    runtime: &RuntimeIdentity,
) -> Result<Option<(Uuid, StockTypedBaseline)>> {
    let notebook = Notebook::installed()?.for_typed_reply();
    let opened = notebook.select_in(&format!("{}:{}", runtime.pid, runtime.start_ticks))?;
    if crate::memory::catalog::document_key(opened.document())? != reader.scope().key_sha256 {
        return Ok(None);
    }
    let (live, scene) = draft_scene(runtime, &opened.facts)?;
    ensure!(live.visit == opened.visit, "Shared Reader visit changed");
    let Some(binding) = reader.reopened_native_answer(&live, &opened.order())? else {
        return Ok(None);
    };
    let armed = StockTypedBaseline::saved_selected_reply(
        live,
        binding.binding_revision(),
        binding.root_revision(),
        native_text::read(&scene)?,
    )?;
    Ok(Some((binding.receipt().conversation, armed)))
}

pub(in crate::workflow) enum Visit {
    Listen(Box<StockTypedBaseline>),
    Saving(Box<ReturnedAnswer>),
}

pub(in crate::workflow) struct ReturnedAnswer {
    notebook: Notebook,
    saved: StockReplySave,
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
    insert: impl FnOnce(Uuid, TextInsertion, &mut dyn FnMut() -> Result<()>) -> Result<Reply>,
) -> Result<Option<Visit>> {
    let notebook = Notebook::installed()?.for_typed_reply();
    let opened = notebook.select_in(&format!("{}:{}", runtime.pid, runtime.start_ticks))?;
    let Some((binding, current, bytes)) =
        StockTypedBaseline::bound_native_scene(ledger, opened.document(), opened.page(), || {
            draft_scene(runtime, &opened.facts)
        })?
    else {
        return Ok(None);
    };
    ensure!(current.visit == opened.visit, "Native visit changed");
    let seal = digest(&bytes);
    let reply = if reader {
        ledger.unwritten_reader_reply(&binding, &seal)?
    } else {
        None
    };
    let Some(reply) = reply else {
        return if listen {
            Ok(
                StockTypedBaseline::for_visit(None, ledger, &binding, &current, &bytes)?
                    .map(|armed| Visit::Listen(Box::new(armed.into_owned()))),
            )
        } else {
            Ok(None)
        };
    };

    let previous = native_text::read(&bytes)?;
    let (request, before_paragraphs) = return_edit(
        opened.facts.page(),
        &previous,
        &reply.question,
        &reply.answer,
        reply.handwritten,
        reply.installed_about.as_deref(),
    )?;
    let expected = request.text.clone();
    let path = notebook.scene_path(&opened)?;
    let mut watch = SceneEvents::new(path.clone())?;
    // Watch before the last read, so even a synchronous save is observable.
    ensure!(
        notebook.scene(&opened)?.is_some_and(|seen| seen == bytes) && watch.stable()?,
        "Saved conversation changed before insertion"
    );
    let completion = ledger.try_write_reader_return(reply, |start| {
        match insert(binding.receipt().conversation, request, start)? {
            Reply::TextInserted => Ok(true),
            Reply::Rejected(_) => Ok(false),
            _ => anyhow::bail!("Editor insertion unconfirmed"),
        }
    })?;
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
            binding_revision: binding.binding_revision(),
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
        let ReaderReadback::Answer(pending, answer) = &self.saved.completion else {
            anyhow::bail!("Expected a returned answer");
        };
        let mut observation = self.rendered.clone();
        observation.content_revision = Some(revision);
        observation.evidence_procedure = crate::conversation::INSTALLED_SUBMITTED_READBACK.into();
        let binding = self.saved.binding_revision;
        let root = ledger.complete_saved_reader_output(
            pending,
            binding,
            &session,
            &self.rendered.capability_revision,
            observation.clone(),
            answer,
        )?;
        if !StockTypedBaseline::remember_native_reply(ledger, observation, binding, root, page) {
            log::warn!("Could not cache the returned answer for draft recovery");
        }
        Ok(true)
    }
}
