use super::*;
use crate::{
    conversation::Record,
    workflow::orchestrator::current_page_writer::{DraftSave, NoteExport, NoteScope},
    writer_flow::Phase,
};

pub(in crate::workflow::orchestrator::stock_reader) struct PageSave<'a> {
    pub(in crate::workflow::orchestrator::stock_reader) source: &'a SourceObservation,
    pub(in crate::workflow::orchestrator::stock_reader) conversation: Uuid,
    pub(in crate::workflow::orchestrator::stock_reader) answer_page: Uuid,
    pub(in crate::workflow::orchestrator::stock_reader) operation: Uuid,
    pub(in crate::workflow::orchestrator::stock_reader) scope: NoteScope,
    pub(in crate::workflow::orchestrator::stock_reader) export: NoteExport,
    pub(in crate::workflow::orchestrator::stock_reader) had_association: bool,
}

pub(in crate::workflow::orchestrator::stock_reader) fn export_stock_draft<M: LLMEngine>(
    orchestrator: &mut Orchestrator<M>,
    dispatch: &Dispatch<'_>,
    selected: WriterSelection,
    save: PageSave<'_>,
    deadline: Instant,
    mut check_saved_ink: impl FnMut() -> Result<()>,
) -> Result<(WriterSelection, &'static str)> {
    let ledger = &orchestrator.ledger;
    dispatch.require_ledger(ledger)?;
    let (draft, normalized) = selected.values()?;
    ensure!(
        draft.conversation == save.conversation
            && draft.exchange == save.operation
            && draft.id == writer::stage(save.operation, "draft")
            && normalized.turn == writer::stage(save.operation, "user")
            && normalized.document.document == save.source.document
            && matches!(normalized.selection, TextScope::Page { .. }),
        "Stock save does not belong to this page draft"
    );
    let id = writer::stage(save.operation, "source-evidence");
    let evidence = ledger
        .store()
        .value(Namespace::Source, id)?
        .context("Stock Writer capture missing")?;
    let Record::Source(image) = Ledger::decode(&evidence)? else {
        anyhow::bail!("Stock Writer capture changed")
    };
    let (capture_turn, region) = match (save.scope, normalized.region.as_ref()) {
        (NoteScope::Page, None) => (writer::stage(save.operation, "source-capture"), None),
        (NoteScope::Region(id), Some(source)) => {
            let region = source
                .installed_region
                .as_ref()
                .context("Stock Writer draft has no installed region")?;
            ensure!(
                region.id == id
                    && region.document == save.source.document
                    && region.page == save.source.page
                    && source.original == image.image
                    && source.dimensions == [image.width, image.height],
                "Stock save refers to another circled region or original image"
            );
            (normalized.turn, Some(region))
        }
        _ => anyhow::bail!("Stock save scope differs from its draft"),
    };
    ensure!(
        image.observation == *save.source
            && image.conversation == save.conversation
            && image.turn == capture_turn
            && image.purpose == "writer-saved-source",
        "Stock save refers to another source capture"
    );
    let binding = stock_binding(ledger, save.source.document, save.answer_page)?
        .context("Stock Writer page association missing")?;
    let receipt = binding.receipt();
    ensure!(
        receipt.evidence_origin == PROCEDURE
            && receipt.conversation == save.conversation
            && receipt.source.document == save.source.document
            && receipt.source.page == save.source.page
            && selected.root.0.contains(&binding.root_revision()),
        "Stock Writer page association changed"
    );
    let binding_id = Ledger::binding_id(save.source.document, save.answer_page);
    let binding_head = ExpectedHeads([binding.binding_revision()].into());
    let capture_head = ExpectedHeads([evidence.revision_id].into());
    let draft_head = ExpectedHeads([selected.draft_revision()].into());
    let updating = matches!(save.export, NoteExport::Update);
    let intent = DraftSave::new(
        save.scope,
        save.source.document,
        save.source.page,
        save.operation,
        save.export,
    );
    orchestrator.export_scoped_draft(dispatch, intent, selected, |workflow, ledger, phase| {
        // A foreground page change doesn't replace the source of an explicit save.
        if phase != Phase::Complete {
            ensure!(Instant::now() < deadline, "Stock Writer request expired");
            workflow.check_request_progress()?;
            ensure!(
                ledger.expected(Namespace::Conversation, binding_id)? == binding_head
                    && ledger.expected(Namespace::Source, id)? == capture_head,
                "Stock Writer page association or capture changed before export"
            );
            if phase == Phase::BeforeExportAdmission {
                ensure!(
                    ledger.expected(Namespace::Conversation, draft.id)? == draft_head,
                    "Stock Writer draft changed before export admission"
                );
            }
            if matches!(phase, Phase::BeforeExportAdmission | Phase::BeforeWritePoll) {
                check_saved_ink()?;
                if let Some(region) = region.filter(|_| updating) {
                    let prior = ledger.installed_region_association(region)?;
                    ensure!(
                        prior
                            .as_ref()
                            .map_or(!save.had_association, |prior| prior.id == region.id),
                        "Regional export association changed before writing"
                    );
                }
            }
        }
        Ok(())
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        conversation::target_source::tests::fixture,
        storage::Store,
        workflow::{
            resident_source::tests::current_page_save_model, selected_backend::RefusingBackend,
            Workflow,
        },
    };
    use std::{sync::Arc, time::Duration};

    #[test]
    fn explicit_stock_save_exports_the_bound_page_draft_once_across_reopen() -> Result<()> {
        exercise_stock_save(false, true)
    }

    #[test]
    fn writer_only_stock_save_exports_the_bound_page_draft_once_across_reopen() -> Result<()> {
        exercise_stock_save(false, false)
    }

    #[test]
    fn changed_saved_ink_after_discovery_preserves_stock_draft_without_writing() -> Result<()> {
        exercise_stock_save(true, true)
    }

    fn exercise_stock_save(change_ink_after_discovery: bool, reader_enabled: bool) -> Result<()> {
        let (files, ledger, conversation, _) = fixture();
        let (source, answer_page) = super::super::tests::bind(&ledger, conversation)?;
        let operation = Uuid::new_v4();
        let config = crate::config::Config {
            paths: ledger.store().paths.clone(),
            product_settings: Some(Some(serde_json::from_value(serde_json::json!({
                "reader_enabled": reader_enabled,
                "writer_enabled": true
            }))?)),
            ..Default::default()
        };
        let destination = Arc::new(crate::writer_flow::tests::Destination::default());
        let mut dispatch =
            Dispatch::local(&config, &ledger)?.with_regional_writer_model("fixture".into());
        dispatch.test_note_destination = Some(destination.clone());
        let png =
            include_bytes!("../../../../../tests/fixtures/writer-current-page-labeled-diagram.png");
        let (model, request, markdown) = current_page_save_model(png);
        let workflow =
            || Workflow::with_device(Box::new(RefusingBackend::with_owned_fixture()), false);
        let input = DraftInput {
            conversation,
            operation,
            answer_page,
            expected_root: ledger.expected(Namespace::Conversation, conversation)?,
            source: &source,
            page_number: 1,
            png: png.to_vec(),
            request: request.into(),
            guidance: None,
            handwriting: None,
        };
        let mut service = Orchestrator::new(workflow(), model, ledger);
        let deadline = Instant::now() + Duration::from_secs(90);
        let selected = generate(&mut service, &dispatch, input, deadline)?;
        let save = || PageSave {
            source: &source,
            conversation,
            answer_page,
            operation,
            scope: NoteScope::Page,
            export: NoteExport::Update,
            had_association: false,
        };
        let draft = selected.draft_value()?;
        let another =
            service
                .ledger
                .select_writer_for_flow(conversation, draft.id, selected.root.clone())?;
        assert!(export_stock_draft(
            &mut service,
            &dispatch,
            another,
            PageSave {
                answer_page: source.page,
                ..save()
            },
            deadline,
            || Ok(()),
        )
        .is_err());
        assert_eq!(destination.counts(), (0, 0, 0));

        let saved_ink = files.0.join("source.rm");
        let original_ink =
            include_bytes!("../../../../../tests/fixtures/notebook-ink/pens-small.rm");
        std::fs::write(&saved_ink, original_ink)?;
        if change_ink_after_discovery {
            let changed = saved_ink.clone();
            destination.on_next_discovery(move || std::fs::write(changed, []).unwrap());
        }
        let mut checks = 0;
        let (ready, result) =
            export_stock_draft(&mut service, &dispatch, selected, save(), deadline, || {
                checks += 1;
                ensure!(
                    std::fs::read(&saved_ink)?.as_slice() == original_ink,
                    "source ink changed"
                );
                Ok(())
            })?;
        assert_eq!(checks, 2);
        assert_eq!(ready.draft_value()?.id, draft.id);
        drop((ready, dispatch, service));

        let reopened = Ledger::new(Arc::new(Store::open_source_target_startup(&config)?));
        let correlation = writer::stage(
            writer::stage(
                Ledger::binding_id(source.document, source.page),
                "source-page-conversation",
            ),
            "current-page-note",
        );
        let association = reopened
            .export_association(conversation, correlation)?
            .context("source-page export missing")?;
        if change_ink_after_discovery {
            let (_, _, writes) = destination.counts();
            assert_eq!(writes, 0);
            assert_eq!(destination.remote_note_count(), 0);
            assert_ne!(result, "Saved to your configured note destination.");
            assert!(
                association
                    .attempt
                    .as_ref()
                    .context("export attempt missing")?
                    .no_send
            );
            assert_eq!(
                reopened
                    .writer_turn(draft.id, conversation)?
                    .text
                    .as_deref(),
                Some(markdown)
            );
            return Ok(());
        }
        assert_eq!(result, "Saved to your configured note destination.");
        assert_eq!(destination.counts(), (1, 1, 1));
        assert_eq!(association.outcome, Outcome::Completed);
        assert_eq!(
            association
                .attempt
                .as_ref()
                .context("export attempt missing")?
                .id,
            writer::stage(operation, "save-note-effect")
        );
        let expected = markdown.replacen("\n", &format!(" {}\n", association.title_marker()), 1);
        assert_eq!(
            destination.remote_note_content(
                association
                    .native_note
                    .as_deref()
                    .context("missing note id")?
            ),
            Some(expected)
        );
        let replay = reopened.select_writer_for_flow(
            conversation,
            draft.id,
            reopened.expected(Namespace::Conversation, conversation)?,
        )?;
        let mut dispatch =
            Dispatch::local(&config, &reopened)?.with_regional_writer_model("fixture".into());
        dispatch.test_note_destination = Some(destination.clone());
        let mut service = Orchestrator::new(workflow(), crate::writer::command::NoModel, reopened);
        export_stock_draft(&mut service, &dispatch, replay, save(), deadline, || Ok(()))?;
        assert_eq!(destination.counts(), (1, 1, 1));
        Ok(())
    }
}
