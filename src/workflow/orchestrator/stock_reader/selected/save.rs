//! Explicit Shared saves use the same draft, destination and recovery stages.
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
    (notebook, save): (&Notebook, Save<'_>),
    open_destination: impl FnOnce() -> crate::note_export::Result<ConfiguredDestination>,
) -> (SelectionToken, &'static str) {
    generated(
        (ledger, reader, policy),
        binding,
        token,
        draft,
        (save.regional, save.choice),
        &|| notebook.check_writer_source(save.capture),
        open_destination,
    )
}

#[cfg(all(target_os = "linux", feature = "installed-resident-output"))]
pub(in crate::workflow) fn resident_notebook(
    reader: &SelectedAdmission,
    policy: &ReaderPreferences,
    binding: &SelectedBindingCandidate,
    draft: &crate::writer::notebook::selected::AcquiredDraft,
    choice: NoteExport,
    check_source: &(dyn Fn() -> Result<()> + Sync),
) -> (SelectionToken, &'static str) {
    let ledger = Ledger::new(reader.writer_store().clone());
    let source = &binding.receipt().source;
    let correlation = match choice {
        NoteExport::Update => NoteScope::Notebook.correlation(source.document, source.page),
        NoteExport::Separate => NoteScope::Notebook.separate(draft.written.exchange),
    };
    configured(
        &ledger,
        policy,
        draft.token.clone(),
        || SelectedNoteExport::from_notebook(reader, policy, binding, draft, correlation),
        check_source,
        || destination(&ledger, policy),
    )
}

pub(in crate::workflow) fn resident_note(
    reader: &SelectedAdmission,
    policy: &ReaderPreferences,
    binding: &SelectedBindingCandidate,
    token: SelectionToken,
    draft: &SelectedWriterAcknowledgment,
    regional: bool,
    choice: NoteExport,
) -> (SelectionToken, &'static str) {
    let ledger = Ledger::new(reader.writer_store().clone());
    // Native Writer retains the exact capture in the selected document. The
    // journal pins that revision, so there is no stock source file to reread.
    generated(
        (&ledger, reader, policy),
        binding,
        token,
        draft,
        (regional, choice),
        &|| Ok(()),
        || destination(&ledger, policy),
    )
}

fn generated(
    (ledger, reader, policy): (&Ledger, &SelectedAdmission, &ReaderPreferences),
    binding: &SelectedBindingCandidate,
    token: SelectionToken,
    draft: &SelectedWriterAcknowledgment,
    (regional, choice): (bool, NoteExport),
    check_source: &(dyn Fn() -> Result<()> + Sync),
    open_destination: impl FnOnce() -> crate::note_export::Result<ConfiguredDestination>,
) -> (SelectionToken, &'static str) {
    let operation = draft.written.exchange;
    let source = &binding.receipt().source;
    let scope = match (regional, choice) {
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
        check_source,
        open_destination,
    )
}

pub(in crate::workflow) fn draft_display(
    markdown: &str,
    about: Option<&str>,
    message: Option<&str>,
) -> Result<(String, String)> {
    let mut body = crate::conversation_layout::writer_draft_text(markdown, about)?;
    let mut fallback = format!("{}\n", crate::conversation_feedback::SAVED_DRAFT_NOTICE);
    if let Some(message) = message {
        body.push_str("\n\n");
        body.push_str(message);
        fallback.push_str(message);
        fallback.push('\n');
    }
    Ok((body, fallback))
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
        || destination(ledger, policy),
    )
}

pub(super) fn destination(
    ledger: &Ledger,
    policy: &ReaderPreferences,
) -> crate::note_export::Result<ConfiguredDestination> {
    ConfiguredDestination::selected(
        policy.config(),
        Some(&policy.saved_config_revision()),
        Some(ledger.store()),
    )
}

fn configured<'a>(
    ledger: &Ledger,
    policy: &ReaderPreferences,
    token: SelectionToken,
    prepare: impl FnOnce() -> Result<SelectedNoteExport<'a>>,
    check_source: &(dyn Fn() -> Result<()> + Sync),
    open_destination: impl FnOnce() -> crate::note_export::Result<ConfiguredDestination>,
) -> (SelectionToken, &'static str) {
    if !policy.config().admits_writer(true) {
        return (token, DISABLED);
    }
    // Establish the exact draft and its note association before opening credentials.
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
    let destination = match open_destination() {
        Ok(destination) => destination,
        Err(_) => {
            return (
                token,
                "Draft saved. The configured note destination is unavailable.",
            )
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
    let report = runtime.block_on(destination.export_owned(
        ledger,
        journal.note(),
        canceled,
        &owner,
        Some(&mut control),
    ));
    #[cfg(test)]
    if report.status != ExportStatus::VerifiedCurrent {
        eprintln!(
            "Stock save: status={:?}, failure={:?}, destination_polled={}, write_polled={}, no_send_recorded={:?}",
            report.status, report.failure, observed.destination_polled, observed.write_polled, observed.no_send_recorded
        );
    }
    Ok(report)
}
