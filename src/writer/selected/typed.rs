//! Generate or refine from the selected editor's retained question and source.
use super::*;
use crate::{
    conversation::{receiving::images::Images, SelectedWriterInput},
    llm::ModelHandoff,
};

#[cfg(all(target_os = "linux", feature = "installed-resident-output"))]
use crate::{
    conversation::{
        selected_reviewed_save::{SelectedReaderRequest, SelectedSubmittedReader},
        SelectedBindingCandidate,
    },
    storage::sync::selected::ReaderPreferences,
};

#[cfg(all(target_os = "linux", feature = "installed-resident-output"))]
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum TypedNote {
    Conversation,
    Refine,
    Marked,
}

#[cfg(all(target_os = "linux", feature = "installed-resident-output"))]
impl SelectedReaderRequest {
    pub(crate) fn typed_mark(&self) -> Option<&crate::conversation::target::TargetView> {
        use crate::conversation::{target::Understanding, Record};
        let [view] = self.source.targets.as_slice() else {
            return None;
        };
        let Record::ResidentCapture(image) = &view.source else {
            return None;
        };
        (self.source.resident_captures.first() == Some(image.as_ref())
            && view.target.candidate.geometry.is_some()
            && matches!(
                view.target.candidate.understanding,
                Understanding::Interpreted
            ))
        .then_some(view)
    }
}

#[cfg(all(target_os = "linux", feature = "installed-resident-output"))]
#[allow(clippy::too_many_arguments)]
pub(crate) fn run_typed<E: LLMEngine>(
    writer: &SelectedAdmission,
    policy: &ReaderPreferences,
    binding: &SelectedBindingCandidate,
    claimed: &mut SelectionToken,
    submitted: &SelectedSubmittedReader,
    request: &SelectedReaderRequest,
    note: TypedNote,
    model_profile: &str,
    engine: &mut E,
    memory: Option<&dyn crate::memory::Provider>,
    canceled: &mut dyn FnMut() -> bool,
) -> Result<SelectedReport> {
    let user = submitted.user();
    ensure!(
        request.context.request() == user,
        "typed Writer request changed"
    );
    let text = user
        .text
        .as_deref()
        .context("typed Writer request absent")?;
    let history = request.context.history();
    let editor = Input {
        history,
        handwritten: &request.context.handwritten,
        images: &request.images,
        deadline: policy.deadline(),
        check_progress: &|token| policy.check_progress(writer, token),
        start_model_wait: &|| policy.start_model_wait(),
        finish_model_wait: &|| policy.finish_model_wait(),
        require_result_time: &|| policy.require_result_time(),
    };
    if note == TypedNote::Marked {
        let view = request
            .typed_mark()
            .context("No bound selection for Writer")?;
        return image::run_typed_region(
            writer,
            policy,
            binding,
            claimed,
            submitted,
            editor,
            &WriterTargetRequest {
                operation: user.exchange,
                request: text.to_owned(),
                target: view.reference.clone(),
                guidance: None,
                model_profile: model_profile.to_owned(),
            },
            engine,
            memory,
            canceled,
        );
    }
    let command = if note == TypedNote::Refine {
        let draft = submitted
            .draft()
            .filter(|draft| draft.can_refine)
            .context("typed Writer revision has no draft")?;
        Request::Refine {
            conversation: user.conversation,
            operation: user.exchange,
            request: text.to_owned(),
            draft: draft.written.id,
        }
    } else {
        Request::Generate {
            conversation: user.conversation,
            operation: user.exchange,
            request: text.to_owned(),
            document: conversation_document(binding.receipt().source.document, history)?,
            selection: TextScope::SuppliedNotebook,
            guidance: None,
        }
    };
    if let Err(failure) = command.preflight() {
        return Ok(result(Report::refused(&command, failure)));
    }
    let preferences = policy.writer_preferences();
    if !preferences.config().admits_writer(false)
        || !engine.guarded_timeout().is_some_and(|timeout| {
            !timeout.is_zero() && timeout <= crate::llm::openai::DEFAULT_TIMEOUT
        })
        || preferences.config().memory.enabled != memory.is_some()
        || memory.is_some_and(|provider| provider.require_selected_writer(writer).is_err())
    {
        return Ok(result(Report::refused(&command, Failure::Unsupported)));
    }
    let personalization = preferences.config().personalization_snapshot()?;
    let Some(_owner) = Owner::acquire(writer.writer_store()) else {
        return Ok(result(Report::new(&command, Status::Busy)));
    };
    if canceled() {
        return Ok(result(Report::new(&command, Status::Canceled)));
    }
    policy.require_result_time()?;
    ensure!(
        Instant::now() < policy.deadline(),
        "typed Writer request expired"
    );
    let prepared = submitted.prepare_typed_writer(writer, policy, binding, claimed, &command);
    Ok(finish_prepared(
        writer,
        engine,
        &command,
        Preferences {
            personalization: &personalization,
            shared: Some(preferences),
        },
        memory,
        canceled,
        text,
        prepared,
        None,
        Some(editor),
    ))
}

#[derive(Clone, Copy)]
pub(super) struct Input<'a> {
    pub(super) history: &'a [Turn],
    pub(super) handwritten: &'a std::collections::BTreeSet<Uuid>,
    pub(super) images: &'a Images,
    deadline: Instant,
    pub(super) check_progress: &'a dyn Fn(&SelectionToken) -> Result<()>,
    start_model_wait: &'a dyn Fn() -> Result<()>,
    finish_model_wait: &'a dyn Fn(),
    pub(super) require_result_time: &'a dyn Fn() -> Result<()>,
}

impl Input<'_> {
    pub(super) fn complete_payload(
        &self,
        payload: &mut serde_json::Value,
        input: &SelectedWriterInput,
        prior: Option<&str>,
    ) -> Result<()> {
        if input.source.document.extractor_revision == CONVERSATION_SOURCE {
            payload["source_provenance"]["coverage"] = serde_json::json!(
                "bounded saved conversation transcript; no separate notebook extraction"
            );
            if prior.is_none() {
                payload["source_units"] = serde_json::json!([]);
            }
        }
        if let Some(draft) = prior {
            payload["selected_draft"] =
                serde_json::to_value(draft_for_refinement(draft, input.regional.as_deref())?)?;
        }
        if input.regional.is_none() {
            payload["historical_images"] = serde_json::to_value(&self.images.associations)?;
        }
        Ok(())
    }

    pub(super) fn instructions(&self, refining: bool) -> &'static str {
        if refining {
            "Revise selected_draft using the exact current request. Preserve the draft's original source and useful provenance. The recent transcript and its attached images help interpret the request; do not substitute them for the draft's original source. If Buddy supplied an About label, leave it to Buddy."
        } else {
            "Use the supplied conversation and attached original source images for this note. Distinguish prior assistant interpretations from what the user wrote or the source directly shows. Do not invent page numbers or claim to have read additional pages."
        }
    }

    pub(super) fn execute(
        &self,
        engine: &mut dyn LLMEngine,
        progress: &mut dyn FnMut() -> Result<()>,
        handoff: &mut ModelHandoff<'_>,
    ) -> Result<String> {
        let mut waiting = false;
        let response = engine.execute_with_deadline(
            progress,
            &mut |submit| {
                handoff(&mut || {
                    ensure!(
                        Instant::now() < self.deadline,
                        "typed Writer handoff expired"
                    );
                    (self.start_model_wait)()?;
                    waiting = true;
                    submit()
                })
            },
            self.deadline,
        );
        if waiting {
            (self.finish_model_wait)();
        }
        response
    }
}
