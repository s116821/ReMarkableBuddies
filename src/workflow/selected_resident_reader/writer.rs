//! A bound Shared gesture has already interpreted the request and captured its source.
//! Both notebook backends must normalize the same selected pixels and retain one turn.
use super::*;
use crate::{
    conversation::{
        selected_reader_prepare::ResidentPreparedAcknowledgment, target::Candidate,
        SelectedReaderText, SelectedReaderWrite, SelectedWriterImage,
    },
    handwriting::ConfirmedContext,
    llm::LLMEngine,
    writer::selected::{
        run_fresh_capture, run_fresh_stock_target, SelectedReport, Selection as WriterSelection,
        WriterImageRequest, WriterTargetRequest,
    },
};

pub(in crate::workflow) fn with_ink_context<T>(
    reader: &SelectedAdmission,
    policy: &ReaderPreferences,
    token: &SelectionToken,
    handwriting: Option<&ConfirmedContext>,
    reads: &mut crate::storage::selection::SelectedReadBudget,
    run: impl FnOnce(&Store, &mut crate::storage::selection::SelectedReadBudget) -> Result<T>,
) -> Result<T> {
    let owner = handwriting
        .map(ConfirmedContext::selected_owner)
        .transpose()?;
    let [catalog, preferences] = policy.gates();
    let mut gates = vec![reader, catalog, preferences];
    if let Some(owner) = owner {
        owner.join_gates(&mut gates);
    }
    SelectedAdmission::with_gates(&gates, |store| {
        let _checkpoint = owner
            .map(|owner| owner.verify_locked(store, reads))
            .transpose()?;
        policy.verify_locked(store, reader, token, reads)?;
        run(store, reads)
    })
}

pub(in crate::workflow) struct CapturedNote<'a> {
    pub operation: Uuid,
    pub request: &'a str,
    pub guidance: Option<String>,
    pub model: &'a str,
    pub page: u32,
    pub outline: Option<Candidate>,
    pub for_export: bool,
}

impl CapturedNote<'_> {
    #[allow(clippy::too_many_arguments)]
    pub(in crate::workflow) fn generate(
        self,
        reader: &SelectedAdmission,
        policy: &ReaderPreferences,
        (accepted, prepared): (SelectionToken, ResidentPreparedAcknowledgment),
        handwriting: Option<&ConfirmedContext>,
        engine: &mut impl LLMEngine,
        memory: Option<&dyn crate::memory::Provider>,
        canceled: &mut dyn FnMut() -> bool,
        progress: &dyn Fn() -> Result<()>,
    ) -> Result<SelectedReport> {
        let preferences = policy.writer_preferences();
        let Self {
            operation,
            request,
            guidance,
            model,
            page,
            outline,
            for_export,
        } = self;
        if let Some(outline) = outline {
            let interpreted = SelectedReaderWrite {
                operation: crate::writer::stage(operation, "target-interpretation"),
                root: prepared.root.clone(),
                user: prepared.user.clone(),
                updated_ms: SystemTime::now()
                    .duration_since(UNIX_EPOCH)?
                    .as_millis()
                    .try_into()?,
                text: request.to_owned(),
                kind: SelectedReaderText::InterpretTarget { candidate: outline },
            };
            let (accepted, prepared, target) = {
                let mut reads = policy.reads(ReaderPhase::Result)?;
                with_ink_context(
                    reader,
                    policy,
                    &accepted,
                    handwriting,
                    &mut reads,
                    |store, reads| {
                        reader.interpret_fresh_writer_locked(
                            store,
                            &accepted,
                            &prepared,
                            &interpreted,
                            reads,
                            &mut || {
                                policy.require_result_time()?;
                                progress()
                            },
                        )
                    },
                )?
            };
            run_fresh_stock_target(
                reader,
                &WriterSelection {
                    accepted,
                    root: prepared.root,
                    refine: None,
                },
                (
                    &WriterTargetRequest {
                        operation,
                        request: request.to_owned(),
                        target,
                        guidance,
                        model_profile: model.to_owned(),
                    },
                    &prepared.user,
                    for_export,
                ),
                engine,
                preferences,
                memory,
                canceled,
                progress,
            )
        } else {
            run_fresh_capture(
                reader,
                &WriterSelection {
                    accepted,
                    root: prepared.root,
                    refine: None,
                },
                &WriterImageRequest {
                    operation,
                    request: request.to_owned(),
                    guidance,
                    model_profile: model.to_owned(),
                    image: SelectedWriterImage {
                        source: prepared.capture,
                        turn: prepared.user,
                        ordinal: 0,
                        page,
                    },
                },
                engine,
                preferences,
                memory,
                canceled,
                progress,
            )
        }
    }
}
