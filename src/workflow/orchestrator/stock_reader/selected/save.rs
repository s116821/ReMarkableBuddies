//! Explicit stock saves share the selected draft and existing destination stages.
use super::*;
use crate::{
    conversation::{
        selected_note_export::{SelectedNoteExport, SelectedNoteScope},
        selected_reviewed_save::SelectedReviewedSave,
        SelectedWriterAcknowledgment,
    },
    note_export::{
        dispatch::{ConfiguredDestination, OwnedDestination},
        ExportControl, ExportObservation, ExportOwner, ExportPhase, ExportReport, ExportStatus,
    },
    workflow::orchestrator::current_page_writer::{NoteExport, NoteScope},
};

const UNVERIFIED: &str = "Draft saved. Export could not be verified.";
const DISABLED: &str = "Draft saved. Note export is disabled.";

pub(super) struct Save<'a> {
    pub(super) choice: NoteExport,
    pub(super) regional: bool,
    pub(super) capture: &'a crate::device::stock_reader::CapturedSource,
}

pub(super) fn stock_note(
    ledger: &Ledger,
    (reader, policy): (&SelectedAdmission, &ReaderPreferences),
    binding: &SelectedBindingCandidate,
    token: SelectionToken,
    draft: &SelectedWriterAcknowledgment,
    notebook: &Notebook,
    save: Save<'_>,
) -> (SelectionToken, &'static str) {
    if save.capture.pdf.is_some() {
        return (
            token,
            if policy.config().admits_writer(true) {
                UNVERIFIED
            } else {
                DISABLED
            },
        );
    }
    let operation = draft.written.exchange;
    let source = &binding.receipt().source;
    let scope = match (save.regional, save.choice) {
        (true, choice) => SelectedNoteScope::Region {
            separate: matches!(choice, NoteExport::Separate),
        },
        (false, NoteExport::Update) => {
            SelectedNoteScope::Page(NoteScope::Page.correlation(source.document, source.page))
        }
        (false, NoteExport::Separate) => {
            SelectedNoteScope::Page(NoteScope::Page.separate(operation))
        }
    };
    let check_source = || {
        ensure!(
            notebook.scene(&save.capture.selection)?.as_deref()
                == Some(save.capture.scene.as_slice()),
            "saved notebook source changed before export"
        );
        Ok(())
    };
    configured(
        ledger,
        policy,
        token.clone(),
        || {
            SelectedNoteExport::new(
                reader,
                policy,
                binding,
                token.clone(),
                draft,
                (scope, crate::writer::stage(operation, "save-note-effect")),
            )
        },
        &check_source,
    )
}

pub(super) fn reviewed(
    ledger: &Ledger,
    (reader, policy): (&SelectedAdmission, &ReaderPreferences),
    binding: &SelectedBindingCandidate,
    submitted: &SelectedReviewedSave,
) -> (SelectionToken, &'static str) {
    configured(
        ledger,
        policy,
        submitted.token().clone(),
        || SelectedNoteExport::from_reviewed(reader, policy, binding, submitted),
        &|| Ok(()),
    )
}

fn configured<'a>(
    ledger: &Ledger,
    policy: &ReaderPreferences,
    token: SelectionToken,
    prepare: impl FnOnce() -> Result<SelectedNoteExport<'a>>,
    check_source: &(dyn Fn() -> Result<()> + Sync),
) -> (SelectionToken, &'static str) {
    if !policy.config().admits_writer(true) {
        return (token, DISABLED);
    }
    let saved = policy.saved_config_revision();
    let destination = match ConfiguredDestination::selected(
        policy.config(),
        Some(&saved),
        Some(ledger.store()),
    ) {
        Ok(destination) => destination,
        Err(_) => {
            return (
                token,
                "Draft saved. The configured note destination is unavailable.",
            )
        }
    };
    let journal = match prepare() {
        Ok(journal) => journal,
        Err(error) => {
            log::debug!("Selected note draft retained without export admission: {error:#}");
            return (
                token,
                if error.is::<crate::conversation::selected_note_export::ReviewedRegionUnclear>() {
                    crate::writer::UNCLEAR_REVIEWED_REGION
                } else {
                    UNVERIFIED
                },
            );
        }
    };
    let message = match send(ledger, &destination, &journal, check_source) {
        Ok(report) if report.status == ExportStatus::VerifiedCurrent => {
            "Saved to your configured note destination."
        }
        Ok(report) if report.status == ExportStatus::HistoricalCompleted => {
            "This note was already saved."
        }
        Ok(report) if report.status == ExportStatus::ReconcileRequired => {
            "The destination may have received the note. Check the destination before retrying."
        }
        _ => UNVERIFIED,
    };
    (journal.token().unwrap_or(token), message)
}

fn send(
    ledger: &Ledger,
    destination: &impl OwnedDestination,
    journal: &SelectedNoteExport<'_>,
    check_source: &(dyn Fn() -> Result<()> + Sync),
) -> Result<ExportReport> {
    let _writer = crate::writer::Owner::acquire(ledger.store()).context("Writer is busy")?;
    let owner = ExportOwner::acquire(ledger).context("note export is busy")?;
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?;
    let (cancel, canceled) = tokio::sync::watch::channel(false);
    let mut observed = ExportObservation::default();
    let mut progress = |phase, _: &Ledger| {
        if matches!(
            phase,
            ExportPhase::BeforeAdmission | ExportPhase::BeforeWritePoll
        ) && check_source().is_err()
        {
            cancel.send_replace(true);
        }
    };
    let mut control = ExportControl {
        input: None,
        guard: None,
        selected: Some(journal),
        observation: &mut observed,
        event: &mut progress,
        deadline: Some(journal.deadline()),
    };
    Ok(runtime.block_on(destination.export_owned(
        ledger,
        journal.note(),
        canceled,
        &owner,
        Some(&mut control),
    )))
}
