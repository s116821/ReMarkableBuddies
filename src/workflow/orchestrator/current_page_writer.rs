//! The installed Writer action for the observed source page.
use super::{Dispatch, Orchestrator, Workflow};
use crate::{
    conversation::{
        ExpectedHeads, HistoricalPageAssociation, Ledger, Mode, Outcome, PreparedResidentCapture,
        ResidentSourceCapture, Role, TextScope, Turn, WriterSelection,
    },
    llm::LLMEngine,
    retrieval::notebook,
    storage::{Namespace, Uuid},
    writer,
    writer_flow::Phase,
};
use anyhow::{ensure, Context, Result};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

pub(super) enum NoteExport {
    Update,
    Separate,
}

impl NoteExport {
    pub(super) fn from_separate(separate: bool) -> Self {
        if separate {
            Self::Separate
        } else {
            Self::Update
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum NoteScope {
    Page,
    Notebook,
    Region(Uuid),
}

impl NoteScope {
    fn conversation(self, capture: &ResidentSourceCapture) -> Uuid {
        match self {
            Self::Page | Self::Region(_) => source_conversation(capture),
            Self::Notebook => writer::stage(capture.document(), "whole-notebook-conversation"),
        }
    }

    pub(super) fn correlation(self, document: Uuid, page: Uuid) -> Uuid {
        match self {
            Self::Page => page_note(document, page),
            Self::Region(id) => crate::conversation::target::InstalledRegion::correlation(id),
            Self::Notebook => writer::stage(document, "whole-notebook-note"),
        }
    }

    pub(super) fn separate(self, operation: Uuid) -> Uuid {
        writer::stage(
            operation,
            match self {
                Self::Page => "separate-current-page-note",
                Self::Notebook => "separate-whole-notebook-note",
                Self::Region(_) => "separate-installed-region-note",
            },
        )
    }
}

pub(super) struct ResidentSave<'a> {
    pub(super) capture: &'a ResidentSourceCapture,
    pub(super) operation: Uuid,
    pub(super) scope: NoteScope,
    pub(super) export: NoteExport,
}

pub(super) struct DraftSave {
    correlation: Uuid,
    operation: Uuid,
    updating: bool,
    update_source_page: bool,
}

impl DraftSave {
    pub(super) fn new(
        scope: NoteScope,
        document: Uuid,
        page: Uuid,
        operation: Uuid,
        export: NoteExport,
    ) -> Self {
        let updating = matches!(export, NoteExport::Update);
        Self {
            correlation: if updating {
                scope.correlation(document, page)
            } else {
                scope.separate(operation)
            },
            operation,
            updating,
            update_source_page: updating && scope == NoteScope::Page,
        }
    }
}

pub(super) enum WriterCapture<'a> {
    Draft,
    Save(NoteScope),
    Clarification(&'a str),
}

pub(super) const EXPORT_CLARIFICATION: &str =
    "Should I save a note from this page to your configured destination?";

pub(super) fn source_conversation(capture: &ResidentSourceCapture) -> Uuid {
    page_conversation(capture.document(), capture.page())
}

fn page_conversation(document: Uuid, page: Uuid) -> Uuid {
    writer::stage(
        Ledger::binding_id(document, page),
        "source-page-conversation",
    )
}

fn page_note(document: Uuid, page: Uuid) -> Uuid {
    writer::stage(page_conversation(document, page), "current-page-note")
}

pub(super) struct PreparedWriterCapture {
    pub(super) association: Option<HistoricalPageAssociation>,
    pub(super) conversation: Uuid,
    pub(super) expected: ExpectedHeads,
    pub(super) capture: PreparedResidentCapture,
    pub(super) deadline: Instant,
}

impl<M: LLMEngine> Orchestrator<M> {
    pub(super) fn run_resident_current_page_writer(
        &mut self,
        request: String,
        guidance: Option<String>,
        capture: &ResidentSourceCapture,
        dispatch: &Dispatch<'_>,
        export: Option<NoteExport>,
    ) -> Result<()> {
        dispatch.require_ledger(&self.ledger)?;
        writer::validate_request(&request)?;
        let (_, model_profile) = dispatch.regional_writer_settings()?;
        let (capture_operation, page) = capture.writer_page_input()?;
        let operation = writer::stage(capture_operation, "current-page");
        let store = self.ledger.store().clone();
        let owner = writer::Owner::acquire(&store).context("Writer is already active")?;

        let PreparedWriterCapture {
            association,
            conversation,
            expected,
            capture:
                PreparedResidentCapture {
                    original_png,
                    evidence,
                    ..
                },
            deadline,
        } = self.prepare_installed_writer_capture(
            capture,
            operation,
            writer::stage(operation, "source-capture"),
            if export.is_some() {
                WriterCapture::Save(NoteScope::Page)
            } else {
                WriterCapture::Draft
            },
        )?;
        let source_sha256 = evidence.original_png.sha256;

        let recognition_deadline = deadline - Duration::from_secs(150);
        let mut progress = || {
            ensure!(
                Instant::now() < recognition_deadline,
                "Writer recognition expired"
            );
            self.workflow.check_request_progress()?;
            ensure!(
                self.ledger
                    .expected(Namespace::Conversation, conversation)?
                    == expected,
                "Writer conversation changed during recognition"
            );
            Ok(())
        };
        let page_image = notebook::admit_target(page, original_png, &mut |_| progress())?;
        let handwriting = dispatch.handwriting_runtime(&self.ledger)?.map(|runtime| {
            runtime.capture(
                &store,
                &std::collections::BTreeSet::from([source_sha256]),
                &mut || progress().map_err(|_| crate::handwriting::ContextFailure::Canceled),
            )
        });
        ensure!(
            handwriting
                .as_ref()
                .is_none_or(|capture| capture.failure.is_none()),
            "Writer handwriting context unavailable"
        );
        let mut recognition = writer::ModelStage::new(&mut self.llm, recognition_deadline);
        let normalized = page_image.normalize_displayed_writer(
            capture.document(),
            model_profile,
            &request,
            guidance.as_deref(),
            handwriting
                .as_ref()
                .and_then(|capture| capture.context.as_deref()),
            &mut recognition,
            &mut |_| progress(),
        );
        progress()?;
        let document = normalized.context("current-page Writer normalization refused")?;
        ensure!(
            !document.units.is_empty(),
            "current-page Writer source is blank"
        );
        drop(page_image);

        self.require_same_resident_source(deadline)?;
        let request = writer::Request::Generate {
            conversation,
            operation,
            request,
            document,
            selection: TextScope::Page { page },
            guidance,
        };
        let memory = dispatch.local_memory();
        let mut produced = None;
        let mut generation =
            writer::ModelStage::new(&mut self.llm, deadline - Duration::from_secs(60));
        let report = writer::run_owned_with_memory(
            &self.ledger,
            &mut generation,
            &request,
            &self.personalization,
            memory.as_deref().map(|p| p as &dyn crate::memory::Provider),
            &mut || self.workflow.check_request_progress().is_err(),
            writer::OwnedRun {
                owner: &owner,
                expected_root: Some(expected),
                historical_images: false,
                produced: &mut produced,
            },
        );
        ensure!(
            report.status == writer::Status::Generated,
            "current-page Writer did not generate a fresh draft"
        );
        if let Some(export) = export {
            drop(owner);
            let selected = produced.context("fresh Writer selection unavailable")?;
            let (selected, result) = self.export_resident_draft(
                dispatch,
                ResidentSave {
                    capture,
                    operation,
                    scope: NoteScope::Page,
                    export,
                },
                selected,
                deadline,
                |_, _| Ok(()),
            )?;
            self.present_resident_writer_result(
                conversation,
                capture,
                association.as_ref(),
                Some(selected),
                true,
                Some(result),
            )
        } else {
            self.present_resident_writer_draft(
                conversation,
                capture,
                association.as_ref(),
                produced,
                true,
            )
        }
    }

    pub(super) fn clarify_resident_export(
        &mut self,
        request: &str,
        capture: &ResidentSourceCapture,
    ) -> Result<()> {
        use super::super::resident_output::{format_exchange, ResidentOutputText};

        let (capture_operation, _) = capture.writer_page_input()?;
        let operation = writer::stage(capture_operation, "clarify-export");
        let prepared = self.prepare_installed_writer_capture(
            capture,
            operation,
            writer::stage(operation, "source-capture"),
            WriterCapture::Clarification(request),
        )?;
        self.require_same_resident_source(prepared.deadline)?;
        ensure!(
            self.ledger
                .expected(Namespace::Conversation, prepared.conversation)?
                == prepared.expected,
            "Clarification history changed before presentation"
        );
        let text = format_exchange(request, EXPORT_CLARIFICATION);
        self.workflow.place_resident_writer_draft(
            &self.ledger,
            prepared.conversation,
            ResidentOutputText::WriterSourceDraft(&text),
            prepared.association.as_ref(),
        )
    }

    pub(super) fn export_resident_draft(
        &mut self,
        dispatch: &Dispatch<'_>,
        save: ResidentSave<'_>,
        selected: WriterSelection,
        deadline: Instant,
        mut check_saved_source: impl FnMut(&mut Workflow, &Ledger) -> Result<()>,
    ) -> Result<(WriterSelection, &'static str)> {
        let intent = DraftSave::new(
            save.scope,
            save.capture.document(),
            save.capture.page(),
            save.operation,
            save.export,
        );
        self.export_scoped_draft(dispatch, intent, selected, |workflow, ledger, phase| {
            require_same_resident_source(workflow, deadline)?;
            if matches!(phase, Phase::BeforeExportAdmission | Phase::BeforeWritePoll) {
                check_saved_source(workflow, ledger)?;
            }
            Ok(())
        })
    }

    pub(super) fn export_scoped_draft(
        &mut self,
        dispatch: &Dispatch<'_>,
        save: DraftSave,
        selected: WriterSelection,
        mut check_source: impl FnMut(&mut Workflow, &Ledger, Phase) -> Result<()>,
    ) -> Result<(WriterSelection, &'static str)> {
        let ledger = Ledger::new(self.ledger.store().clone());
        export_draft(dispatch, &ledger, save, selected, |phase| {
            check_source(&mut self.workflow, &ledger, phase)
        })
    }

    pub(super) fn prepare_installed_writer_capture(
        &mut self,
        capture: &ResidentSourceCapture,
        operation: Uuid,
        preparation: Uuid,
        purpose: WriterCapture<'_>,
    ) -> Result<PreparedWriterCapture> {
        let association = self
            .workflow
            .installed_source_association(&self.ledger, capture)?;
        let conversation = if let Some(binding) = &association {
            ensure!(
                binding.receipt().source.page == capture.page()
                    && binding.receipt().observed_page != capture.page(),
                "Writer requires the source page"
            );
            binding.receipt().conversation
        } else {
            ensure!(
                self.blocked_unbound_insertion().is_none(),
                "an earlier Buddy page insertion needs reconciliation"
            );
            match purpose {
                WriterCapture::Draft => writer::stage(operation, "conversation"),
                WriterCapture::Save(scope) => self
                    .ledger
                    .correlated_export_owner(scope.correlation(capture.document(), capture.page()))?
                    .unwrap_or_else(|| scope.conversation(capture)),
                WriterCapture::Clarification(_) => self
                    .ledger
                    .correlated_export_owner(page_note(capture.document(), capture.page()))?
                    .unwrap_or_else(|| source_conversation(capture)),
            }
        };
        ensure!(
            self.ledger
                .expected(Namespace::Conversation, preparation)?
                .0
                .is_empty(),
            "Writer already started this submission"
        );
        self.workflow.deliver_reader_acquisition()?;
        let deadline = Instant::now() + Duration::from_secs(300);
        self.require_same_resident_source(deadline)?;

        let timestamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)?
            .as_millis()
            .try_into()?;
        if association.is_none()
            && self
                .ledger
                .expected(Namespace::Conversation, conversation)?
                .0
                .is_empty()
        {
            self.ledger.create(
                conversation,
                writer::stage(operation, "conversation-create"),
                timestamp,
            )?;
        }
        let expected = self
            .ledger
            .expected(Namespace::Conversation, conversation)?;
        let admission = writer::stage(operation, "source-capture-admission");
        let turn = Turn {
            id: preparation,
            conversation,
            exchange: operation,
            sequence: 0,
            role: Role::User,
            mode: Mode::Writer,
            outcome: Outcome::Prepared,
            text: None,
            sources: vec![],
            correction_of: None,
            created_ms: timestamp,
            updated_ms: timestamp,
            completion: None,
        };
        let evidence = writer::stage(operation, "source-evidence");
        let (capture, prepared) = match purpose {
            WriterCapture::Clarification(request) => {
                self.ledger.prepare_resident_writer_clarification(
                    admission,
                    expected,
                    turn,
                    evidence,
                    capture,
                    (request, EXPORT_CLARIFICATION),
                )?
            }
            WriterCapture::Draft | WriterCapture::Save(_) => {
                self.ledger.prepare_resident_historical_with_receipt(
                    admission, expected, turn, evidence, capture,
                )?
            }
        };
        let expected = ExpectedHeads(
            prepared
                .current_root
                .iter()
                .map(|value| value.revision_id)
                .collect(),
        );
        Ok(PreparedWriterCapture {
            association,
            conversation,
            expected,
            capture,
            deadline,
        })
    }

    pub(super) fn require_same_resident_source(&mut self, deadline: Instant) -> Result<()> {
        require_same_resident_source(&mut self.workflow, deadline)
    }
}

/// Save the exact reviewed draft. Its original source survives refinements;
/// this submission identifies the export attempt, independently of the note.
pub(in crate::workflow) fn export_reviewed_draft(
    dispatch: &Dispatch<'_>,
    ledger: &Ledger,
    selected: WriterSelection,
    operation: Uuid,
    mut check: impl FnMut(Phase) -> Result<()>,
) -> Result<(WriterSelection, &'static str)> {
    use crate::conversation::Record;
    let mut reviewed_region = None;
    let (correlation, update_source_page) = match selected.source_record()? {
        Record::ArchivedNormalizedSource(source) => (
            match source.selection {
                TextScope::SuppliedNotebook => {
                    writer::stage(source.document, "whole-notebook-note")
                }
                TextScope::Page { .. } => writer::stage(source.id, "reviewed-draft-note"),
            },
            false,
        ),
        Record::RegionSource(source) => {
            const CLARIFY: &str = "Draft saved. I couldn't match this selection to one earlier save. Check the earlier note or ask for a separate one.";
            let Ok(footprint) = ledger.reviewed_region_footprint(&source) else {
                return Ok((selected, CLARIFY));
            };
            let Ok(prior) = ledger.installed_region_association(&footprint) else {
                return Ok((selected, CLARIFY));
            };
            let bound = source.installed_region.is_some();
            // Historical drafts used the target record as their export scope.
            // An existing remote note's scope is immutable.
            if prior
                .as_ref()
                .is_some_and(|owner| !bound || owner.id != footprint.id)
            {
                return Ok((selected, CLARIFY));
            }
            let correlation =
                crate::conversation::target::InstalledRegion::correlation(footprint.id);
            reviewed_region = Some((footprint, bound, prior.is_some()));
            (correlation, false)
        }
        Record::NormalizedText(source)
            if source
                .document
                .extractor_revision
                .starts_with(crate::retrieval::notebook::WRITER_DISPLAYED_VISUAL_REVISION) =>
        {
            let user = ledger.writer_turn(source.turn, source.conversation)?;
            ensure!(
                user.role == Role::User
                    && user.sources.contains(&source.id)
                    && user.id == writer::stage(user.exchange, "user"),
                "Displayed Writer draft has no matching original request"
            );
            let capture_turn = writer::stage(user.exchange, "source-capture");
            let captured = ledger
                .store()
                .value(
                    Namespace::Source,
                    writer::stage(user.exchange, "source-evidence"),
                )?
                .context("Displayed Writer draft has no saved page capture")?;
            let document = source.document.document;
            let page = match Ledger::decode(&captured)? {
                Record::Source(image)
                    if image.conversation == user.conversation
                        && image.turn == capture_turn
                        && image.purpose == "writer-saved-source"
                        && image.observation.evidence_procedure
                            == crate::conversation::STOCK_READER_ORIGIN
                        && image.observation.capability_revision
                            == crate::conversation::STOCK_READER_ORIGIN
                        && image.observation.document == document =>
                {
                    image.observation.page
                }
                Record::ResidentCapture(image)
                    if image.conversation == user.conversation
                        && image.turn == capture_turn
                        && image.before.document == document =>
                {
                    image.before.page
                }
                _ => anyhow::bail!("Displayed Writer draft belongs to another source capture"),
            };
            (page_note(document, page), true)
        }
        Record::NormalizedText(source) => (writer::stage(source.id, "reviewed-draft-note"), false),
        _ => anyhow::bail!("Reviewed Writer draft has no exportable source"),
    };
    export_draft(
        dispatch,
        ledger,
        DraftSave {
            correlation,
            operation,
            updating: true,
            update_source_page,
        },
        selected,
        |phase| {
            check(phase)?;
            if let Some((region, bound, had_prior)) = &reviewed_region {
                // A new legacy-scope attempt already appears as historical after its admission.
                if matches!(phase, Phase::BeforeAdmission | Phase::BeforeExportAdmission)
                    || (*bound && phase == Phase::BeforeWritePoll)
                {
                    let current = ledger.installed_region_association(region)?;
                    ensure!(
                        current
                            .as_ref()
                            .map_or(!*had_prior, |old| *bound && old.id == region.id),
                        "Reviewed region export association changed"
                    );
                }
            }
            Ok(())
        },
    )
}

fn export_draft(
    dispatch: &Dispatch<'_>,
    ledger: &Ledger,
    save: DraftSave,
    selected: WriterSelection,
    check_source: impl FnMut(Phase) -> Result<()>,
) -> Result<(WriterSelection, &'static str)> {
    use crate::note_export::dispatch::ConfiguredDestination;
    dispatch.require_ledger(ledger)?;
    let config = dispatch.config;
    if !dispatch.admits(Mode::Writer, true) {
        return Ok((selected, "Draft saved. Note export is disabled."));
    }
    let saved = config.saved_revision();
    #[cfg(test)]
    if let Some(destination) = &dispatch.test_note_destination {
        return export_to_destination(
            ledger,
            save,
            selected,
            config,
            saved.as_ref(),
            &crate::note_export::dispatch::LegacyDestination(destination.as_ref()),
            check_source,
        );
    }
    let destination =
        match ConfiguredDestination::selected(config, saved.as_ref(), Some(ledger.store())) {
            Ok(destination) => destination,
            Err(_) => {
                return Ok((
                    selected,
                    "Draft saved. The configured note destination is unavailable.",
                ))
            }
        };
    export_to_destination(
        ledger,
        save,
        selected,
        config,
        saved.as_ref(),
        &destination,
        check_source,
    )
}

fn export_to_destination(
    ledger: &Ledger,
    save: DraftSave,
    selected: WriterSelection,
    config: &crate::config::Config,
    saved: Option<&crate::config::SavedRevision>,
    destination: &impl crate::note_export::dispatch::OwnedDestination,
    mut check_source: impl FnMut(Phase) -> Result<()>,
) -> Result<(WriterSelection, &'static str)> {
    use crate::{
        note_export::{ExportStatus, Failure},
        writer_flow::{Request, Status},
    };

    let draft = selected.draft_value()?;
    let conversation = draft.conversation;
    let current = save.correlation;
    let updating = save.updating;
    let correlation = if updating {
        if ledger
            .correlated_export_owner(current)?
            .is_some_and(|owner| owner != conversation)
        {
            return Ok((selected, "Draft saved. An earlier save is linked to another conversation. Check that export before retrying."));
        }
        let correlation = if save.update_source_page {
            legacy_page_correlation(ledger, &selected, conversation, current)?
        } else {
            current
        };
        let association = destination.association_id(conversation, correlation);
        if ledger
            .original_exports(conversation, correlation)?
            .iter()
            .any(|old| old.id != association || old.backend != destination.backend())
        {
            return Ok((selected, "Draft saved. An earlier save used a different destination. Check that export before retrying."));
        }
        correlation
    } else {
        current
    };
    let request = Request::ExportDraft {
        conversation,
        draft: draft.id,
        correlation,
        outer_operation: writer::stage(save.operation, "save-note"),
        effect_operation: writer::stage(save.operation, "save-note-effect"),
    };
    let preference = config.personalization_snapshot()?;
    let check = |phase| -> Result<()> {
        check_source(phase)?;
        if phase == Phase::BeforeAdmission {
            ensure!(
                ledger.expected(Namespace::Conversation, conversation)? == selected.root,
                "Writer draft changed before export"
            );
            if updating {
                ensure!(
                    ledger
                        .correlated_export_owner(current)?
                        .is_none_or(|owner| owner == conversation),
                    "Note export owner changed"
                );
            }
        }
        ensure!(
            saved.is_none_or(|revision| revision.current()),
            "Note destination configuration changed"
        );
        Ok(())
    };
    let report = crate::writer_flow::run_guarded_draft_export(
        ledger,
        destination,
        &request,
        &preference,
        check,
    );
    check_source(Phase::Complete)?;
    let visible = ledger.select_writer_for_flow(
        conversation,
        draft.id,
        ledger.expected(Namespace::Conversation, conversation)?,
    )?;
    ensure!(
        selected.same_draft_and_source(&visible),
        "Writer draft changed during export"
    );
    let limit_refused = report.export.is_some_and(|export| {
        export.status == ExportStatus::Refused && export.failure == Some(Failure::RateLimited)
    });
    let result = match report.status {
        Status::Exported | Status::HistoricalExport => "Saved to your configured note destination.",
        Status::ReconcileRequired => {
            "The destination may have received the note. Check the destination before retrying."
        }
        Status::Refused if limit_refused => {
            "Your note destination reached a limit. Try exporting again later."
        }
        _ => "Draft saved. Export could not be verified.",
    };
    Ok((visible, result))
}

fn legacy_page_correlation(
    ledger: &Ledger,
    selected: &WriterSelection,
    conversation: Uuid,
    current: Uuid,
) -> Result<Uuid> {
    let original = writer::stage(conversation, "current-page-note");
    if original == current {
        return Ok(current);
    }
    let prior = ledger.original_exports(conversation, original)?;
    if prior.is_empty() {
        return Ok(current);
    }
    let (_, source) = selected.values()?;
    ensure!(
        prior.len() == 1
            && prior[0].source_scope == source.scope()
            && ledger.original_exports(conversation, current)?.is_empty(),
        "Conflicting prior source-page exports"
    );
    Ok(original)
}

pub(super) fn require_same_resident_source(
    workflow: &mut Workflow,
    deadline: Instant,
) -> Result<()> {
    let resident = workflow
        .resident_source
        .as_mut()
        .context("installed Writer page owner unavailable")?;
    let health = workflow
        .service_health
        .as_mut()
        .context("installed Writer service health unavailable")?;
    ensure!(
        resident.captured_page_matches(health, deadline)?,
        "Source page or page order changed"
    );
    Ok(())
}
