//! Typed image input for the existing selected Writer.
use super::*;
use crate::{
    conversation::{IntentSelectionEvidence, SelectedWriterImage, WriterNormalizationPrepared},
    handwriting::ConfirmedContext,
    retrieval::notebook::{self, NormalizeFailure, Normalized, TranscriptionPolicy},
    storage::{
        selection::SelectedReadBudget,
        sync::selected::{NotebookPhase, RequestPreferences},
        ObjectRef,
    },
};
use std::{
    cell::{Cell, RefCell},
    time::{Duration, Instant},
};
#[cfg(all(
    target_os = "linux",
    feature = "development-resident-bootstrap",
    feature = "development-input-diagnostics"
))]
pub(crate) mod fresh;
pub(crate) mod regional;
pub(crate) use regional::run_target;
pub use regional::WriterTargetRequest;
use regional::{Input, SourceProof};

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WriterImageRequest {
    pub operation: Uuid,
    pub request: String,
    pub image: SelectedWriterImage,
    pub guidance: Option<String>,
    pub model_profile: String,
}

impl WriterImageRequest {
    pub(crate) fn validate(&self, root: &IntentRecordRef) -> Result<()> {
        self.image.validate()?;
        root.validate()?;
        validate_request(&self.request)?;
        ensure!(
            !self.operation.is_nil()
                && self.operation != root.record_id
                && root.namespace == Namespace::Conversation
                && self
                    .guidance
                    .as_ref()
                    .is_none_or(|text| !text.trim().is_empty()
                        && text.len() <= 4096
                        && !text.contains('\0'))
                && !self.model_profile.trim().is_empty()
                && self.model_profile.len() <= 128
                && !self.model_profile.chars().any(char::is_control),
            "invalid Writer image request"
        );
        Ok(())
    }

    pub(crate) fn preparation(&self) -> Uuid {
        normalization_preparations(self.operation)[0]
    }

    pub(crate) fn preparation_fingerprint(
        &self,
        root: &IntentRecordRef,
        selection: &IntentSelectionEvidence,
    ) -> Result<String> {
        // Exact source-envelope bytes bind the target image descriptor and ordinal.
        Ok(digest(&serde_json::to_vec(&(
            "selected-writer-normalize-v1",
            self,
            root,
            selection,
        ))?))
    }
}

type FreshCapture<'a> = (&'a IntentRecordRef, &'a dyn Fn() -> Result<()>);

enum Origin<'a> {
    Standard(Option<FreshCapture<'a>>),
    #[cfg(all(target_os = "linux", feature = "installed-resident-output"))]
    Editor {
        editor: typed::Input<'a>,
        notice: &'a mut SelectionToken,
        binding: &'a crate::conversation::SelectedBindingCandidate,
        submitted: &'a crate::conversation::selected_reviewed_save::SelectedSubmittedReader,
    },
}

type Memory<'a> = (
    &'a dyn crate::memory::Provider,
    &'a crate::memory::QueryResult,
);

pub(super) struct Continuation<'a> {
    preferences: &'a RequestPreferences,
    original: &'a SelectionToken,
    operation: Uuid,
    source: SourceProof,
    canceled: Option<&'a dyn Fn() -> bool>,
    completed: Cell<u8>,
    document: Uuid,
    handwriting: Option<&'a ConfirmedContext>,
    memory_view: Option<crate::memory::QueryResult>,
    stage: Cell<u8>,
    submitted: Cell<u8>,
    fresh_user: Option<&'a IntentRecordRef>,
    runtime_progress: Option<&'a dyn Fn() -> Result<()>>,
    regional_slots: bool,
    editor: Option<typed::Input<'a>>,
}

impl Continuation<'_> {
    fn check_time(&self) -> Result<()> {
        self.check_phase_time(None)
    }

    fn check_phase_time(&self, phase: Option<NotebookPhase>) -> Result<()> {
        let offset = match (phase, self.completed.get()) {
            (Some(NotebookPhase::Admission), _) => 60,
            (_, 0) => 150,
            (_, 1) => 240,
            _ => 300,
        };
        self.check_cutoff(offset)
    }

    fn check_cutoff(&self, offset: u64) -> Result<()> {
        if let Some(editor) = &self.editor {
            (editor.require_result_time)()?;
        }
        if self.regional_slots {
            ensure!(
                !self.canceled.is_some_and(|c| c()),
                "regional Writer canceled"
            );
            ensure!(
                regional::now() < self.preferences.regional_cutoff(offset)?,
                "regional Writer slot expired"
            );
        }
        Ok(())
    }

    fn check_storage_time(&self, phase: NotebookPhase) -> Result<()> {
        if self.regional_slots {
            self.check_phase_time(Some(phase))
        } else {
            ensure!(!self.canceled.is_some_and(|c| c()), "Writer image canceled");
            if let Some(editor) = &self.editor {
                (editor.require_result_time)()?;
            }
            self.preferences.writer_image_phase_time(phase)
        }
    }

    pub(super) fn memory_view(&mut self) -> Option<crate::memory::QueryResult> {
        self.memory_view.take()
    }
    pub(super) fn progress(
        &self,
        writer: &SelectedAdmission,
        token: &SelectionToken,
    ) -> Result<()> {
        if let Some(progress) = self.runtime_progress {
            progress()?;
        }
        self.check_time()?;
        self.preferences.notebook_progress(writer, token)
    }

    pub(super) fn draft_input(
        &self,
        writer: &SelectedAdmission,
        prepared: &crate::conversation::SelectedWriterPrepared,
    ) -> Result<crate::conversation::SelectedWriterInput> {
        self.phase(
            writer,
            (&prepared.accepted, &prepared.root),
            NotebookPhase::Handoff,
            None,
            |store, reads| writer.writer_input_with_reads_locked(store, prepared, Some(reads)),
        )
    }

    pub(super) fn draft_context(
        &self,
        writer: &SelectedAdmission,
        prepared: &crate::conversation::SelectedWriterPrepared,
        budget: &crate::conversation::ContextBudget,
        count: impl Fn(&[crate::conversation::Turn]) -> Result<usize>,
    ) -> Result<crate::conversation::ContextView> {
        self.phase(
            writer,
            (&prepared.accepted, &prepared.root),
            NotebookPhase::Handoff,
            None,
            |store, reads| {
                writer.writer_context_with_reads_locked(store, prepared, budget, count, reads)
            },
        )
    }

    fn phase<T>(
        &self,
        writer: &SelectedAdmission,
        selection: (&SelectionToken, &IntentRecordRef),
        phase: NotebookPhase,
        memory: Option<Memory<'_>>,
        run: impl FnOnce(&Store, &mut SelectedReadBudget) -> Result<T>,
    ) -> Result<T> {
        let (token, root) = selection;
        self.preferences.with_document_phase(
            writer,
            Some(token),
            phase,
            memory.map(|(provider, view)| (provider, view, self.original)),
            self.handwriting,
            |store, reads| {
                self.check_phase_time(Some(phase))?;
                self.source
                    .check(writer, store, token, root, reads, &mut || {
                        #[cfg(test)]
                        if matches!(phase, NotebookPhase::Admission) {
                            regional::admission_recheck_for_test();
                        }
                        self.check_phase_time(Some(phase))
                    })?;
                self.check_phase_time(Some(phase))?;
                run(store, reads)
            },
        )
    }

    fn execute(
        &self,
        engine: &mut dyn LLMEngine,
        writer: &SelectedAdmission,
        selection: (&SelectionToken, &IntentRecordRef),
        stage: u8,
        memory: Option<Memory<'_>>,
        progress: &mut dyn FnMut() -> Result<()>,
    ) -> Result<String> {
        ensure!(
            self.submitted.get() == stage,
            "selected Writer model stage out of order"
        );
        self.check_time()?;
        let deadline = if self.regional_slots {
            self.preferences
                .regional_cutoff(if stage == 0 { 150 } else { 240 })?
                .min(regional::now() + Duration::from_secs(90))
        } else {
            self.preferences.writer_image_deadline()
        };
        let mut handoff = |submit: &mut dyn FnMut() -> Result<()>| {
            ensure!(
                self.stage.get() == stage,
                "selected Writer handoff already attempted"
            );
            self.stage.set(stage + 1);
            self.phase(
                writer,
                selection,
                NotebookPhase::Handoff,
                memory,
                |store, reads| {
                    let check = || {
                        if let Some(progress) = self.runtime_progress {
                            progress()?;
                        }
                        self.check_storage_time(NotebookPhase::Handoff)?;
                        ensure!(regional::now() < deadline, "Writer image model deadline");
                        Ok(())
                    };
                    if stage == 0 {
                        store.with_selected_operation_absent(
                            selection.0,
                            self.operation,
                            reads,
                            check,
                            submit,
                        )?;
                    } else {
                        check()?;
                        submit()?;
                    }
                    self.submitted.set(stage + 1);
                    Ok(())
                },
            )
        };
        let response = if let Some(editor) = &self.editor {
            editor.execute(engine, progress, &mut handoff)
        } else {
            engine.execute_with_deadline(progress, &mut handoff, deadline)
        }?;
        ensure!(
            self.submitted.get() == stage + 1,
            "selected Writer result has no guarded handoff"
        );
        if self.regional_slots {
            ensure!(
                regional::now() < deadline,
                "regional Writer model slot expired"
            );
        }
        self.completed.set(stage + 1);
        Ok(response)
    }

    pub(super) fn execute_draft(
        &self,
        engine: &mut dyn LLMEngine,
        writer: &SelectedAdmission,
        prepared: &crate::conversation::SelectedWriterPrepared,
        memory: Option<Memory<'_>>,
        progress: &mut dyn FnMut() -> Result<()>,
    ) -> Result<String> {
        self.execute(
            engine,
            writer,
            (&prepared.accepted, &prepared.root),
            1,
            memory,
            progress,
        )
    }

    pub(super) fn finish_draft(
        &self,
        writer: &SelectedAdmission,
        finish: SelectedWriterFinish,
        memory: Option<Memory<'_>>,
    ) -> Result<SelectedWriterPublication> {
        ensure!(
            finish.outcome != Outcome::Generated || self.submitted.get() == 2,
            "selected Writer draft has no guarded submission"
        );
        ensure!(
            finish.outcome != Outcome::Generated
                || !self.preferences.config().memory.enabled
                || memory.is_some(),
            "selected Writer draft memory evidence absent"
        );
        let token = finish.prepared.accepted.clone();
        let root = finish.prepared.root.clone();
        self.phase(
            writer,
            (&token, &root),
            NotebookPhase::Publication,
            memory,
            |store, reads| {
                writer.finish_writer_guarded_locked(
                    store,
                    finish,
                    Some(reads),
                    |_| Ok(()),
                    || self.check_storage_time(NotebookPhase::Publication),
                )
            },
        )
    }
}

pub(crate) fn run_image<E: LLMEngine>(
    writer: &SelectedAdmission,
    selection: &Selection,
    input: &WriterImageRequest,
    engine: &mut E,
    preferences: RequestPreferences,
    memory: Option<&dyn crate::memory::Provider>,
    canceled: &mut dyn FnMut() -> bool,
) -> Result<SelectedReport> {
    run_input(
        writer,
        selection,
        Input::Capture(input),
        engine,
        &preferences,
        memory,
        canceled,
        Origin::Standard(None),
    )
}

#[cfg(all(target_os = "linux", feature = "installed-resident-output"))]
#[allow(clippy::too_many_arguments)]
pub(crate) fn run_fresh_capture<E: LLMEngine>(
    writer: &SelectedAdmission,
    selection: &Selection,
    input: &WriterImageRequest,
    engine: &mut E,
    preferences: &RequestPreferences,
    memory: Option<&dyn crate::memory::Provider>,
    canceled: &mut dyn FnMut() -> bool,
    progress: &dyn Fn() -> Result<()>,
) -> Result<SelectedReport> {
    run_input(
        writer,
        selection,
        Input::Capture(input),
        engine,
        preferences,
        memory,
        canceled,
        Origin::Standard(Some((&input.image.turn, progress))),
    )
}

#[cfg(all(target_os = "linux", feature = "installed-resident-output"))]
#[allow(clippy::too_many_arguments)]
pub(crate) fn run_fresh_stock_target<E: LLMEngine>(
    writer: &SelectedAdmission,
    selection: &Selection,
    (input, user, for_export): (&WriterTargetRequest, &IntentRecordRef, bool),
    engine: &mut E,
    preferences: &RequestPreferences,
    memory: Option<&dyn crate::memory::Provider>,
    canceled: &mut dyn FnMut() -> bool,
    progress: &dyn Fn() -> Result<()>,
) -> Result<SelectedReport> {
    run_input(
        writer,
        selection,
        Input::Regional(input, for_export),
        engine,
        preferences,
        memory,
        canceled,
        Origin::Standard(Some((user, progress))),
    )
}

#[cfg(all(target_os = "linux", feature = "installed-resident-output"))]
#[allow(clippy::too_many_arguments)]
pub(super) fn run_typed_region<E: LLMEngine>(
    writer: &SelectedAdmission,
    policy: &crate::storage::sync::selected::ReaderPreferences,
    binding: &crate::conversation::SelectedBindingCandidate,
    claimed: &mut SelectionToken,
    submitted: &crate::conversation::selected_reviewed_save::SelectedSubmittedReader,
    editor: typed::Input<'_>,
    input: &WriterTargetRequest,
    engine: &mut E,
    memory: Option<&dyn crate::memory::Provider>,
    canceled: &mut dyn FnMut() -> bool,
) -> Result<SelectedReport> {
    policy.require_result_time()?;
    run_input(
        writer,
        &Selection {
            accepted: claimed.clone(),
            root: submitted.root().clone(),
            refine: None,
        },
        Input::Regional(input, false),
        engine,
        policy.writer_preferences(),
        memory,
        canceled,
        Origin::Editor {
            editor,
            notice: claimed,
            binding,
            submitted,
        },
    )
}

#[allow(clippy::too_many_arguments)]
fn run_input<E: LLMEngine>(
    writer: &SelectedAdmission,
    selection: &Selection,
    input: Input<'_>,
    engine: &mut E,
    preferences: &RequestPreferences,
    memory: Option<&dyn crate::memory::Provider>,
    canceled: &mut dyn FnMut() -> bool,
    origin: Origin<'_>,
) -> Result<SelectedReport> {
    let cancellation = RefCell::new(canceled);
    let is_canceled = || (cancellation.borrow_mut())();
    let mut canceled = || is_canceled();
    let fields = input.fields();
    input.validate(&selection.root)?;
    // A typed question already owns the exchange receipt. Only its Writer
    // preparation and normalization children must still be absent.
    let (operation, fresh_capture) = match &origin {
        Origin::Standard(fresh) => (fields.operation, *fresh),
        #[cfg(all(target_os = "linux", feature = "installed-resident-output"))]
        Origin::Editor { .. } => (
            stage(fields.operation, "selected-typed-writer-prepare"),
            None,
        ),
    };
    let standalone = matches!(origin, Origin::Standard(None));
    let prepare_phase = if standalone {
        NotebookPhase::Admission
    } else {
        NotebookPhase::Publication
    };
    let regional_slots = input.regional() && standalone;
    if regional_slots {
        ensure!(
            regional::now() < preferences.regional_cutoff(60)?,
            "regional admission expired"
        );
    }
    preferences.require_writer(writer)?;
    ensure!(
        selection.refine.is_none()
            && preferences.config().admits_writer(false)
            && preferences.config().memory.enabled == memory.is_some()
            && engine.guarded_timeout().is_some_and(
                |timeout| !timeout.is_zero() && timeout <= crate::llm::openai::DEFAULT_TIMEOUT
            ),
        "unsupported selected Writer image request"
    );
    if let Some(memory) = memory {
        memory.require_selected_writer(writer)?;
        let limit = crate::memory::query_limit(!matches!(origin, Origin::Standard(_)));
        ensure!(fields.request.len() <= limit, "Writer memory query bound");
    }
    let _owner = Owner::acquire(writer.writer_store()).context("selected Writer busy")?;
    let check = || preferences.notebook_progress(writer, &selection.accepted);
    let frozen = preferences.with_document_phase(
        writer,
        Some(&selection.accepted),
        prepare_phase,
        None,
        None,
        |store, reads| {
            for operation in normalization_prerequisites(operation) {
                ensure!(
                    store
                        .selected_receipt_with_budget(writer.scope(), operation, reads)?
                        .is_none(),
                    "selected Writer image operation already has original evidence"
                );
            }
            input.resolve(
                writer,
                store,
                &selection.accepted,
                &selection.root,
                reads,
                &mut || {
                    ensure!(!canceled(), "regional Writer canceled");
                    if regional_slots {
                        ensure!(
                            regional::now() < preferences.regional_cutoff(60)?,
                            "regional admission expired"
                        );
                    }
                    Ok(())
                },
            )
        },
    )?;
    if let (SourceProof::Regional(region), Some((user, _))) = (&frozen, fresh_capture) {
        ensure!(
            region.target().introduced_by == user.record_id
                && user.record_id == stage(fields.operation, "user"),
            "stock region does not belong to the submitted turn"
        );
    }
    let document_id = frozen.document();
    let page_number = frozen.page();
    let target = notebook::admit_target(page_number, frozen.png().to_vec(), &mut |_| {
        ensure!(!canceled(), "selected Writer image canceled");
        check()
    })?;
    #[cfg(all(target_os = "linux", feature = "installed-resident-output"))]
    let target = if fresh_capture.is_some() {
        target.with_marked_writer_guidance(fields.guidance.as_deref())
    } else {
        target
    };
    ensure!(
        target.sha256() == frozen.image_sha(),
        "Writer normalization target differs"
    );
    let handwriting = preferences.capture_writer_targets(
        writer,
        &selection.accepted,
        &frozen.exclusions(),
        prepare_phase,
    )?;
    let memory_view = memory
        .map(|provider| {
            let mut query = crate::memory::Query::new(fields.request.clone(), now());
            query.document = Some(document_id);
            let view = match &origin {
                #[cfg(all(target_os = "linux", feature = "installed-resident-output"))]
                Origin::Editor { .. } => provider.query_selected_composer(
                    &query,
                    crate::memory::selected::notebook_budget(2)?,
                )?,
                Origin::Standard(_) => provider.query_selected_notebook(&query, 2)?,
            };
            ensure!(
                view.selected(),
                "selected Writer image requires sealed memory"
            );
            Ok::<_, anyhow::Error>(view)
        })
        .transpose()?;
    let receiving = Continuation {
        preferences,
        original: &selection.accepted,
        operation,
        editor: match &origin {
            #[cfg(all(target_os = "linux", feature = "installed-resident-output"))]
            Origin::Editor { editor, .. } => Some(*editor),
            Origin::Standard(_) => None,
        },
        source: frozen,
        canceled: Some(&is_canceled as &dyn Fn() -> bool),
        completed: Cell::new(0),
        document: document_id,
        handwriting: handwriting.as_ref(),
        memory_view,
        stage: Cell::new(0),
        submitted: Cell::new(0),
        fresh_user: fresh_capture.map(|(turn, _)| turn),
        runtime_progress: fresh_capture.map(|(_, progress)| progress),
        regional_slots,
    };
    let memory_pin = memory.zip(receiving.memory_view.as_ref());
    #[cfg(all(target_os = "linux", feature = "installed-resident-output"))]
    let mut typed = None;
    ensure!(!canceled(), "selected Writer image canceled");
    let WriterNormalizationPrepared { token, root } = receiving.phase(
        writer,
        (&selection.accepted, &selection.root),
        prepare_phase,
        memory_pin,
        |store, reads| {
            #[cfg(all(target_os = "linux", feature = "installed-resident-output"))]
            if let Origin::Editor {
                submitted,
                binding,
                notice,
                ..
            } = origin
            {
                let SourceProof::Regional(image) = &receiving.source else {
                    anyhow::bail!("typed Writer has no selected region")
                };
                let proof = submitted.prepare_typed_region_locked(
                    writer,
                    store,
                    &selection.accepted,
                    binding,
                    image,
                    reads,
                    &mut || receiving.check_storage_time(prepare_phase),
                )?;
                ensure!(
                    proof.operation() == operation,
                    "typed Writer operation differs"
                );
                let token = proof.token().clone();
                *notice = token.clone();
                typed = Some(proof);
                return Ok(WriterNormalizationPrepared {
                    token,
                    root: selection.root.clone(),
                });
            }
            let fingerprint = input.preparation_fingerprint(
                &selection.root,
                &IntentSelectionEvidence::from_token(&selection.accepted),
            )?;
            writer.prepare_writer_normalization_locked(
                store,
                (&selection.accepted, &selection.root),
                (input.preparation(), &fingerprint, now()),
                reads,
                &normalization_prerequisites(operation),
                &mut || receiving.check_storage_time(prepare_phase),
            )
        },
    )?;
    continue_prepared(
        writer,
        engine,
        fields,
        receiving,
        token,
        root,
        &target,
        memory,
        &mut canceled,
        #[cfg(all(target_os = "linux", feature = "installed-resident-output"))]
        typed,
    )
}

#[allow(clippy::too_many_arguments)]
fn continue_prepared<E: LLMEngine>(
    writer: &SelectedAdmission,
    engine: &mut E,
    fields: regional::Fields,
    mut receiving: Continuation<'_>,
    token: SelectionToken,
    root: IntentRecordRef,
    target: &notebook::AdmittedTarget,
    memory: Option<&dyn crate::memory::Provider>,
    canceled: &mut dyn FnMut() -> bool,
    #[cfg(all(target_os = "linux", feature = "installed-resident-output"))] typed: Option<
        crate::conversation::TypedRegionPreparation,
    >,
) -> Result<SelectedReport> {
    let preferences = receiving.preferences;
    let page_number = receiving.source.page();
    let context = receiving.handwriting;
    let memory_pin = memory.zip(receiving.memory_view.as_ref());
    let (normalized, _) = notebook::normalize_admitted_with(
        receiving.document,
        target,
        &fields.model_profile,
        context.filter(|context| !context.identity().examples.is_empty()),
        TranscriptionPolicy::WholePage,
        engine,
        &mut |_| {
            ensure!(!canceled(), "selected Writer image canceled");
            receiving.progress(writer, &token)
        },
        &mut |engine, progress| {
            receiving.execute(engine, writer, (&token, &root), 0, memory_pin, progress)
        },
    );
    let Normalized::Page(page) = normalized.map_err(|failure| match failure {
        NormalizeFailure::Canceled => {
            anyhow::anyhow!("selected Writer normalization canceled or stale")
        }
        _ => anyhow::anyhow!("selected Writer image normalization failed"),
    })?
    else {
        anyhow::bail!("selected Writer image did not normalize to a complete page");
    };
    let mut page = page;
    let extractor = page.document.extractor_revision.clone();
    if let SourceProof::Regional(proof) = &receiving.source {
        page.document.extractor_revision = format!(
            "region-v1:{}",
            digest(&serde_json::to_vec(&(proof.reference(), &extractor))?)
        );
    }
    let text_scope = TextScope::Page { page: page_number };
    let user = stage(fields.operation, "user");
    #[cfg(all(target_os = "linux", feature = "installed-resident-output"))]
    let user = if typed.is_some() {
        stage(fields.operation, "composer-user")
    } else {
        user
    };
    let normalized = NormalizedTextSource::new(
        root.record_id,
        user,
        page.document.clone(),
        text_scope.clone(),
        fields.guidance.clone(),
    )?;
    let request = Request::Generate {
        conversation: root.record_id,
        operation: fields.operation,
        request: fields.request.clone(),
        document: page.document.clone(),
        selection: text_scope,
        guidance: fields.guidance.clone(),
    };
    request
        .preflight()
        .map_err(|_| anyhow::anyhow!("normalized Writer source refused"))?;
    let source =
        receiving
            .source
            .writer_source(normalized, &page, &extractor, &fields.model_profile)?;
    let source = match (&receiving.source, receiving.fresh_user, source) {
        (SourceProof::Regional(proof), Some(user), source) => {
            proof.admit_fresh(source, user.clone())?
        }
        (
            SourceProof::Capture { image, .. },
            Some(user),
            SelectedWriterSource::Generate { normalized },
        ) => {
            ensure!(&image.turn == user, "fresh Writer image user differs");
            SelectedWriterSource::GenerateCaptured {
                normalized,
                image: image.as_ref().clone(),
            }
        }
        (_, _, source) => source,
    };
    let prepare = SelectedWriterPrepare {
        operation: fields.operation,
        root: root.clone(),
        request: fields.request.clone(),
        source,
    };
    ensure!(!canceled(), "selected Writer image canceled");
    let prepared = receiving.phase(
        writer,
        (&token, &root),
        NotebookPhase::Publication,
        memory_pin,
        |store, reads| {
            if let SourceProof::Regional(proof) = &receiving.source {
                receiving.check_storage_time(NotebookPhase::Publication)?;
                receiving.check_cutoff(150)?;
                #[cfg(all(target_os = "linux", feature = "installed-resident-output"))]
                if let Some(prior) = typed {
                    return prior.finish_locked(
                        writer,
                        store,
                        &prepare,
                        proof.png(),
                        reads,
                        &mut || receiving.check_storage_time(NotebookPhase::Publication),
                    );
                }
                writer.prepare_regional_writer_locked(
                    store,
                    &token,
                    &prepare,
                    (proof.png(), now()),
                    reads,
                    &mut || {
                        receiving.check_storage_time(NotebookPhase::Publication)?;
                        receiving.check_cutoff(150)
                    },
                )
            } else {
                writer.prepare_normalized_writer_locked(
                    store,
                    &token,
                    &prepare,
                    now(),
                    reads,
                    &mut || receiving.check_storage_time(NotebookPhase::Publication),
                )
            }
        },
    );
    if receiving.fresh_user.is_some() {
        if let (
            SourceProof::Capture { image, .. },
            Ok(SelectedWriterPreparation::Fresh { prepared, .. }),
        ) = (&mut receiving.source, &prepared)
        {
            image.turn = prepared.user.clone();
        }
    }
    let personalization = preferences.config().personalization_snapshot()?;
    let editor = receiving.editor;
    Ok(finish_prepared(
        writer,
        engine,
        &request,
        Preferences {
            personalization: &personalization,
            shared: Some(preferences),
        },
        memory,
        canceled,
        &fields.request,
        prepared,
        Some(receiving),
        editor,
    ))
}
