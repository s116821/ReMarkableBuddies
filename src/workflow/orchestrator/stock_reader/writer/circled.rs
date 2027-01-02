use super::*;
use crate::conversation::{
    target::{Candidate, RecordRef, TargetUse, Understanding},
    Record,
};
use crate::workflow::orchestrator::current_page_writer::{NoteExport, NoteScope};

pub(in crate::workflow::orchestrator::stock_reader) enum AfterDraft {
    Review,
    Notebook(Option<&'static str>),
    Save {
        scope: NoteScope,
        export: NoteExport,
        had_association: bool,
    },
    AmbiguousRegion,
}

pub(in crate::workflow::orchestrator::stock_reader) fn generate_circled<M: LLMEngine>(
    orchestrator: &mut Orchestrator<M>,
    dispatch: &Dispatch<'_>,
    input: DraftInput<'_>,
    (candidate, export): (Candidate, Option<NoteExport>),
    deadline: Instant,
) -> Result<(WriterSelection, AfterDraft)> {
    let ledger = &orchestrator.ledger;
    dispatch.require_ledger(ledger)?;
    let (config, model_profile) = dispatch.regional_writer_settings()?;
    writer::validate_request(&input.request)?;
    let about = candidate.about()?;
    ensure!(
        matches!(candidate.understanding, Understanding::Interpreted),
        "Writer requires a clear circled target"
    );
    ensure!(Instant::now() < deadline, "Stock Writer request expired");
    orchestrator.workflow.check_request_progress()?;
    let store = ledger.store().clone();
    let owner = writer::Owner::acquire(&store).context("Writer is already active")?;
    let user_id = writer::stage(input.operation, "user");
    let mut installed = None;
    let mut after = AfterDraft::Review;
    if export.is_some()
        || candidate
            .geometry
            .as_ref()
            .is_some_and(|g| g.components.len() == 1)
    {
        let dimensions =
            image::ImageReader::with_format(Cursor::new(&input.png), image::ImageFormat::Png)
                .into_dimensions()?;
        let geometry = candidate
            .geometry
            .clone()
            .context("Circled save requires an outline")?;
        let mut captured = crate::conversation::target::InstalledRegionCapture::from_png(
            input.source.document,
            input.source.page,
            [dimensions.0, dimensions.1],
            &input.png,
            geometry,
            &mut || orchestrator.workflow.check_request_progress(),
        )?;
        let previous = match &export {
            Some(NoteExport::Separate) => Ok(None),
            _ => ledger.installed_region_association(&captured.region),
        };
        if let Ok(Some(prior)) = &previous {
            captured.region.retain_association(prior)?;
        }
        after = match (export, previous) {
            (None, _) => AfterDraft::Review,
            (Some(export), Ok(prior)) => AfterDraft::Save {
                scope: NoteScope::Region(captured.region.id),
                export,
                had_association: prior.is_some(),
            },
            (Some(_), Err(_)) => AfterDraft::AmbiguousRegion,
        };
        installed = Some(captured);
    }
    let mut expected = input.retain_source_for(ledger, user_id)?;
    drop(input.png);

    let accepted = (|| -> Result<(Turn, RecordRef)> {
        let evidence = writer::stage(input.operation, "source-evidence");
        let mut frame = ledger.target_source_frame(input.conversation, evidence)?;
        ensure!(
            frame.expected_root() == expected,
            "Stock Writer source changed"
        );
        let mut user = ledger.writer_turn(user_id, input.conversation)?;
        user.outcome = Outcome::Interpreted;
        user.text = Some(input.request.clone());
        user.updated_ms = clock_ms()?;
        ledger.advance_with_source_target(
            writer::stage(input.operation, "target-interpretation"),
            ledger.expected(Namespace::Conversation, user_id)?,
            user.clone(),
            &mut frame,
            &candidate,
            None,
        )?;
        expected = frame.expected_root();
        let applied = ledger
            .store()
            .value(Namespace::Conversation, TargetUse::id(user_id))?
            .context("Stock Writer target use missing")?;
        let Record::TargetUse(used) = Ledger::decode(&applied)? else {
            anyhow::bail!("Stock Writer target use changed")
        };
        ensure!(
            used.conversation == input.conversation
                && used.turn == user_id
                && used.about.as_deref() == Some(about.as_str()),
            "Stock Writer target differs from the captured selection"
        );
        Ok((
            user,
            used.target.context("Stock Writer circled target missing")?,
        ))
    })();
    let settle = |root| {
        ledger.settle_stock_writer_capture(
            input.conversation,
            input.operation,
            root,
            &input.request,
            None,
            clock_ms()?,
        )
    };
    let (user, target) = match accepted {
        Ok(accepted) => accepted,
        Err(error) => {
            settle(expected)
                .with_context(|| format!("Could not record circled-source failure ({error:#})"))?;
            return Err(error);
        }
    };
    let request = writer::target::Request::GenerateTarget {
        conversation: input.conversation,
        operation: input.operation,
        expected_root: expected.clone(),
        target,
        request: input.request.clone(),
        guidance: input.guidance,
    };
    let mut produced = None;
    let report = writer::target::run_owned(
        ledger,
        &mut orchestrator.llm,
        &request,
        &mut || orchestrator.workflow.check_request_progress().is_err(),
        writer::target::TargetRun {
            config,
            model_profile,
            personalization: &orchestrator.personalization,
            owner: &owner,
            limits: writer::target::StageLimits::shared(deadline),
            accepted: Some(&user),
            installed_region: installed.as_ref(),
        },
        &mut produced,
    );
    if report.status == writer::Status::Refused {
        // Normalization may already have published its own admission. Only that
        // operation's revision can replace our interpretation as the failure guard.
        let operation = writer::stage(input.operation, "target-normalization-admission");
        if let Some(envelope) = ledger
            .store()
            .value(Namespace::Conversation, Ledger::receipt_id(operation))?
        {
            let Record::Receipt(receipt) = Ledger::decode(&envelope)? else {
                anyhow::bail!("Stock Writer normalization receipt changed")
            };
            let ack = receipt.acknowledgment;
            ensure!(
                ack.operation == operation && ack.conversation == input.conversation,
                "Foreign Writer normalization receipt"
            );
            expected = ExpectedHeads([ack.applied_root_revision].into());
        }
        settle(expected)?;
    }
    ensure!(
        report.status == writer::Status::Generated,
        "Stock Writer did not generate a fresh circled draft: {:?}",
        report.status
    );
    let selected = produced.context("Stock Writer circled draft missing")?;
    let (draft, document, scope) = selected.presentation()?;
    ensure!(
        draft.conversation == input.conversation
            && draft.exchange == input.operation
            && document == input.source.document
            && scope.as_deref() == Some(about.as_str()),
        "Stock Writer draft differs from the captured selection"
    );
    Ok((selected, after))
}
