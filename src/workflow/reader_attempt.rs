//! Durable preparation and fact recording; never owns native side effects.
use super::AcquiredEvidence;
use crate::{
    conversation::{resident_capture::ResidentImageProof, *},
    storage::{digest, Media, Namespace, Uuid},
};
use anyhow::{Context, Result};
use std::time::{SystemTime, UNIX_EPOCH};
mod selected;
#[cfg(target_os = "linux")]
use crate::conversation::receiving::memory::research::{ResearchDirective, ResearchPolicy};
#[cfg(target_os = "linux")]
#[allow(unused_imports)]
pub(crate) use selected::ResearchContext;
#[cfg(target_os = "linux")]
#[allow(unused_imports)]
pub(super) use selected::ResearchStage;

#[derive(Clone, Copy, PartialEq, Eq)]
enum EvidenceKind {
    Legacy,
    SdkFixture,
    Development,
    ResidentHistorical { document: Uuid, page: Uuid },
}

pub(super) struct Attempt {
    pub user: Turn,
    pub assistant: Option<Turn>,
    evidence: Uuid,
    kind: EvidenceKind,
    resident_images: Option<Box<ResidentImageProof>>,
    pub(super) resident_answer: Option<HistoricalPageAssociation>,
    #[cfg(test)]
    reader_preparation: Option<ReaderPreparation>,
    selected: Option<selected::Selected>,
    target_frame: Option<crate::conversation::target_source::SourceFrame>,
    #[cfg(all(target_os = "linux", feature = "installed-resident-output"))]
    prepared_pdf_root: Option<Uuid>,
    marked_capture: Option<crate::storage::captured::Captured>,
    pub(super) marked_source: Option<Box<crate::device::backend::MarkedSourceBinding>>,
    pub(super) marked_destination: Option<super::exchange_history::UserPresentationTarget>,
}
fn now() -> Result<u64> {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)?
        .as_millis()
        .try_into()
        .context("timestamp overflow")
}

fn unresolved_target() -> crate::conversation::target::Candidate {
    crate::conversation::target::Candidate {
        subject: "Selected source could not be localized".into(),
        geometry: None,
        understanding: crate::conversation::target::Understanding::Uncertain {
            reason: "missing or invalid explicit target geometry".into(),
        },
    }
}

#[cfg(test)]
pub(crate) fn assert_selected_retry_control(
    ledger: &Ledger,
    workflow: &super::Workflow,
    token: crate::storage::selection::SelectionToken,
    root: IntentRecordRef,
    user: IntentRecordRef,
    capture: Uuid,
    lost_ack: bool,
) {
    use crate::storage::{Fault, MAX_ITEMS};
    let mut attempt =
        Attempt::prepare_selected(ledger, workflow, token.clone(), root, user, capture).unwrap();
    ledger
        .store()
        .set_fault(if lost_ack {
            Fault::AfterCommit
        } else {
            Fault::BeforeCommit
        })
        .unwrap();
    assert!(attempt.interpret(ledger, "frozen request").is_err());
    let operation = attempt.selected.as_ref().unwrap().frozen_operation(false);
    if lost_ack {
        assert!(attempt.interpret(ledger, "frozen request").is_err());
        assert!(attempt.images(ledger).is_err());
        assert_eq!(attempt.user.outcome, Outcome::Prepared);
    } else {
        attempt.interpret(ledger, "frozen request").unwrap();
        assert_eq!(attempt.user.outcome, Outcome::Interpreted);
        let current = ledger
            .store()
            .selected_snapshot(token.scope(), MAX_ITEMS)
            .unwrap()
            .unwrap();
        assert_eq!(current.transaction.operation, operation);
        attempt.interpret(ledger, "frozen request").unwrap();
        assert!(attempt.interpret(ledger, "changed request").is_err());
        assert_eq!(
            ledger
                .store()
                .selected_snapshot(token.scope(), MAX_ITEMS)
                .unwrap()
                .unwrap()
                .token,
            current.token
        );
        ledger.store().set_fault(Fault::BeforeCommit).unwrap();
        assert!(attempt.generated(ledger, "frozen answer".into()).is_err());
        let generated_operation = attempt.selected.as_ref().unwrap().frozen_operation(true);
        attempt.generated(ledger, "frozen answer".into()).unwrap();
        assert_eq!(
            ledger
                .store()
                .selected_snapshot(token.scope(), MAX_ITEMS)
                .unwrap()
                .unwrap()
                .transaction
                .operation,
            generated_operation
        );
        assert!(attempt.assistant.as_ref().unwrap().sources.is_empty());
    }
    assert_eq!(
        attempt.selected.as_ref().unwrap().frozen_operation(false),
        operation
    );
    assert!(attempt
        .outcome(
            ledger,
            false,
            Outcome::Completed,
            AttemptReason::SubmittedUnverified
        )
        .is_err());
}

/// Drives private Attempt methods with a persisted Generated draft supplied by
/// the actual selected-store fixture. This does not model input acquisition.
#[cfg(test)]
pub(crate) fn assert_attachment_behavior(
    preparation: ReaderPreparation,
    assistant: Turn,
    evidence: Uuid,
    ledger: &Ledger,
    workflow: &mut super::Workflow,
    fresh: bool,
) {
    let mut user = assistant.clone();
    user.id = Uuid::new_v4();
    user.role = Role::User;
    let mut attempt = Attempt {
        user,
        assistant: Some(assistant),
        evidence,
        kind: EvidenceKind::SdkFixture,
        resident_images: None,
        resident_answer: None,
        reader_preparation: None,
        selected: None,
        target_frame: None,
        #[cfg(all(target_os = "linux", feature = "installed-resident-output"))]
        prepared_pdf_root: None,
        marked_capture: None,
        marked_source: None,
        marked_destination: None,
    };
    assert!(attempt
        .dispatch_selected(workflow, 0, &ReaderHandoff::NextPage)
        .is_err());
    attempt.install_reader_preparation(preparation).unwrap();
    assert!(attempt.interpret(ledger, "changed input").is_err());
    assert!(attempt.generated(ledger, "changed plan".into()).is_err());
    assert!(attempt
        .outcome(
            ledger,
            true,
            Outcome::Completed,
            AttemptReason::SubmittedUnverified
        )
        .is_err());
    let result = attempt.dispatch_selected(workflow, 0, &ReaderHandoff::NextPage);
    assert_eq!(result.is_ok(), fresh);
    assert!(attempt
        .dispatch_selected(workflow, 0, &ReaderHandoff::NextPage)
        .is_err());
}
impl Attempt {
    pub(super) fn prepare_selected(
        ledger: &Ledger,
        workflow: &super::Workflow,
        token: crate::storage::selection::SelectionToken,
        root: IntentRecordRef,
        user: IntentRecordRef,
        capture: Uuid,
    ) -> Result<Self> {
        let (selected, user) =
            selected::Selected::new(ledger, workflow, token, root, user, capture)?;
        Ok(Self::selected_input(workflow, selected, user, capture))
    }

    fn selected_input(
        workflow: &super::Workflow,
        selected: selected::Selected,
        user: Turn,
        capture: Uuid,
    ) -> Self {
        Self {
            user,
            assistant: None,
            evidence: capture,
            kind: if workflow.development_non_output {
                EvidenceKind::Development
            } else {
                EvidenceKind::SdkFixture
            },
            resident_answer: None,
            resident_images: None,
            #[cfg(test)]
            reader_preparation: None,
            selected: Some(selected),
            target_frame: None,
            #[cfg(all(target_os = "linux", feature = "installed-resident-output"))]
            prepared_pdf_root: None,
            marked_capture: None,
            marked_source: None,
            marked_destination: None,
        }
    }
    pub(super) fn check_selected(&self) -> Result<()> {
        if let Some(frame) = &self.target_frame {
            frame.check_current()?;
        }
        self.selected
            .as_ref()
            .map_or(Ok(()), |selected| selected.check())
    }
    #[cfg(any(target_os = "linux", test))]
    pub(super) fn prepare_resident(
        ledger: &Ledger,
        workflow: &super::Workflow,
        token: crate::storage::selection::SelectionToken,
        acknowledgment: crate::conversation::selected_reader_prepare::ResidentPreparedAcknowledgment,
        policy: crate::storage::sync::selected::ReaderPreferences,
        phase: crate::storage::sync::selected::ReaderPhase,
    ) -> Result<Self> {
        let capture = acknowledgment.capture.record_id;
        let (selected, user) = selected::Selected::new_resident(
            ledger,
            workflow,
            token,
            acknowledgment,
            policy,
            phase,
        )?;
        Ok(Self::selected_input(workflow, selected, user, capture))
    }

    #[cfg(all(target_os = "linux", feature = "installed-resident-output"))]
    pub(super) fn prepare_stock(
        ledger: &Ledger,
        workflow: &super::Workflow,
        token: crate::storage::selection::SelectionToken,
        acknowledgment: crate::conversation::selected_reader_prepare::ResidentPreparedAcknowledgment,
        policy: crate::storage::sync::selected::ReaderPreferences,
        (png_sha256, routed): (&str, bool),
        handwriting: Option<crate::handwriting::ConfirmedContext>,
    ) -> Result<Self> {
        let capture = acknowledgment.capture.record_id;
        let (selected, user) = selected::Selected::new_stock(
            ledger,
            workflow,
            token,
            acknowledgment,
            policy,
            (png_sha256, routed),
            handwriting,
        )?;
        Ok(Self::selected_input(workflow, selected, user, capture))
    }

    #[cfg(target_os = "linux")]
    #[allow(dead_code)]
    pub(super) fn prepare_researched_resident(
        ledger: &Ledger,
        workflow: &super::Workflow,
        token: crate::storage::selection::SelectionToken,
        acknowledgment: crate::conversation::selected_reader_prepare::ResidentPreparedAcknowledgment,
        policy: crate::storage::sync::selected::ReaderPreferences,
        pdf: super::resident_source::original_pdf::CapturedOriginalPdf,
    ) -> Result<Self> {
        let capture = acknowledgment.capture.record_id;
        let (selected, user) = selected::Selected::new_researched_resident(
            ledger,
            workflow,
            token,
            acknowledgment,
            policy,
            pdf,
        )?;
        Ok(Self::selected_input(workflow, selected, user, capture))
    }

    #[cfg(target_os = "linux")]
    #[allow(dead_code)]
    pub(super) fn researched(&self) -> bool {
        self.selected
            .as_ref()
            .is_some_and(selected::Selected::researched)
    }

    #[cfg(target_os = "linux")]
    #[allow(dead_code)]
    pub(super) fn admit_research_intent(
        &self,
        agreement: super::reader_intent::Agreement,
    ) -> Result<()> {
        self.selected
            .as_ref()
            .context("selected Reader attempt absent")?
            .admit_research_intent(agreement)
    }

    #[cfg(target_os = "linux")]
    #[allow(dead_code)]
    pub(super) fn research_decision(&self) -> Result<(ResearchPolicy, ResearchDirective)> {
        self.selected
            .as_ref()
            .context("selected Reader attempt absent")?
            .research_decision()
    }

    #[cfg(target_os = "linux")]
    #[allow(dead_code)]
    pub(super) fn research_index_key(&self) -> Result<crate::retrieval::IndexKey> {
        self.selected
            .as_ref()
            .context("selected Reader attempt absent")?
            .research_index_key()
    }

    #[cfg(target_os = "linux")]
    #[allow(dead_code)]
    pub(super) fn research_context(&self) -> Result<ResearchContext> {
        self.selected
            .as_ref()
            .context("selected Reader attempt absent")?
            .research_context()
    }

    #[cfg(target_os = "linux")]
    #[allow(dead_code)]
    pub(super) fn query_research_source(
        &self,
        expected: &crate::retrieval::IndexKey,
        question: &str,
        max_passages: usize,
        max_bytes: usize,
        neighbors: bool,
        progress: &mut dyn FnMut() -> Result<()>,
    ) -> Result<crate::retrieval::Retrieved> {
        self.selected
            .as_ref()
            .context("selected Reader attempt absent")?
            .query_research_source(
                expected,
                question,
                max_passages,
                max_bytes,
                neighbors,
                progress,
            )
    }

    #[cfg(target_os = "linux")]
    #[allow(dead_code)]
    pub(super) fn run_researched_stage<T>(
        &self,
        stage: ResearchStage,
        memory: Option<(&dyn crate::memory::Provider, &crate::memory::QueryResult)>,
        current: &mut dyn FnMut() -> Result<()>,
        run: impl FnOnce(&mut crate::llm::ModelHandoff<'_>, std::time::Instant) -> Result<T>,
    ) -> Result<T> {
        self.selected
            .as_ref()
            .context("selected Reader attempt absent")?
            .run_researched_stage(stage, memory, current, run)
    }

    pub(super) fn selected_resident(&self) -> bool {
        #[cfg(any(target_os = "linux", test))]
        return self
            .selected
            .as_ref()
            .is_some_and(selected::Selected::is_resident);
        #[cfg(not(any(target_os = "linux", test)))]
        false
    }

    pub(super) fn model_progress(&self) -> Result<()> {
        #[cfg(any(target_os = "linux", test))]
        if let Some(selected) = &self.selected {
            return selected.progress();
        }
        self.check_selected()
    }

    #[cfg(any(target_os = "linux", test))]
    pub(super) fn capture_selected_handwriting(
        &mut self,
        targets: &std::collections::BTreeSet<String>,
    ) -> Result<()> {
        if let Some(selected) = &mut self.selected {
            selected.capture_handwriting(targets)?;
        }
        Ok(())
    }

    #[cfg(any(target_os = "linux", test))]
    pub(super) fn selected_handwriting(&self) -> Option<&crate::handwriting::ConfirmedContext> {
        self.selected
            .as_ref()
            .and_then(selected::Selected::handwriting)
    }

    pub(super) fn query_memory(
        &self,
        memory: &dyn crate::memory::Provider,
        query: &crate::memory::Query,
    ) -> Result<crate::memory::QueryResult> {
        #[cfg(any(target_os = "linux", test))]
        if let Some(selected) = &self.selected {
            return selected.query_memory(memory, query, false);
        }
        memory.query_for_reader(query)
    }

    pub(super) fn execute_model(
        &self,
        engine: &mut dyn crate::LLMEngine,
        progress: &mut dyn FnMut() -> Result<()>,
    ) -> Result<String> {
        #[cfg(any(target_os = "linux", test))]
        if let Some(selected) = &self.selected {
            return selected.execute_model(engine, progress, None);
        }
        engine.execute_with_progress(progress)
    }

    #[cfg(all(target_os = "linux", feature = "installed-resident-output"))]
    pub(super) fn accept_bound_interpretation(
        &mut self,
        analysis: &super::selected_resident_reader::bound::BoundAnalysis,
        context: Option<crate::handwriting::ConfirmedContext>,
    ) -> Result<()> {
        self.selected
            .as_mut()
            .context("selected Reader attempt absent")?
            .accept_bound_interpretation(analysis, context)
    }

    #[cfg(any(target_os = "linux", test))]
    pub(super) fn execute_enrichment(
        &self,
        engine: &mut dyn crate::LLMEngine,
        progress: &mut dyn FnMut() -> Result<()>,
        memory: Option<(&dyn crate::memory::Provider, &crate::memory::QueryResult)>,
        mut after_submit: impl FnMut(std::time::Instant),
    ) -> Result<String> {
        self.selected
            .as_ref()
            .context("selected Reader attempt absent")?
            .run_model_with_guard(
                progress,
                memory,
                &mut || Ok(()),
                |progress, handoff, deadline| {
                    engine.execute_with_deadline(
                        progress,
                        &mut |submit| {
                            handoff(submit)?;
                            after_submit(deadline);
                            Ok(())
                        },
                        deadline,
                    )
                },
            )
    }
    pub(super) fn is_selected(&self) -> bool {
        self.selected.is_some()
    }
    pub(super) fn memory_document(&self, installed_reader: bool) -> Result<Option<Uuid>> {
        match (&self.selected, self.kind) {
            (Some(selected), _) => selected.document(),
            (None, EvidenceKind::ResidentHistorical { document, .. }) if installed_reader => {
                Ok(Some(document))
            }
            _ => Ok(None),
        }
    }
    pub fn prepare(ledger: &Ledger, acquired: AcquiredEvidence) -> Result<Self> {
        Self::prepare_with_resident_association(ledger, acquired, None)
    }

    pub(super) fn prepare_with_resident_association(
        ledger: &Ledger,
        acquired: AcquiredEvidence,
        opened: Option<(HistoricalPageAssociation, Uuid)>,
    ) -> Result<Self> {
        let timestamp = now()?;
        let destination = match &acquired {
            AcquiredEvidence::Sdk { destination, .. } => *destination,
            _ => None,
        };
        let (resident_answer, exchange) = match (&acquired, opened) {
            (AcquiredEvidence::ResidentHistorical(_), Some((page, exchange))) => {
                (Some(page), exchange)
            }
            (AcquiredEvidence::ResidentHistorical(capture), None) => {
                (ledger.resident_answer_association(capture)?, Uuid::new_v4())
            }
            _ => (None, Uuid::new_v4()),
        };
        let modeled_binding = match destination {
            Some(target) => match ledger.inspect_page_association(
                target.conversation,
                target.document,
                target.page,
            )? {
                HistoricalPageAssociationInspection::HistoricalCandidate(binding) => Some(binding),
                HistoricalPageAssociationInspection::Unresolved(_) => None,
            },
            None => None,
        };
        let binding = resident_answer.as_ref().or(modeled_binding.as_deref());
        let conversation = binding
            .map(|association| association.receipt().conversation)
            .unwrap_or_else(Uuid::new_v4);
        let user = Turn {
            id: Uuid::new_v4(),
            conversation,
            exchange,
            sequence: 0,
            role: Role::User,
            mode: Mode::Reader,
            outcome: Outcome::Prepared,
            text: None,
            sources: vec![],
            correction_of: None,
            created_ms: timestamp,
            updated_ms: timestamp,
            completion: None,
        };
        let expected = if let Some(association) = binding {
            ExpectedHeads([association.root_revision()].into_iter().collect())
        } else {
            ledger.create(conversation, Uuid::new_v4(), timestamp)?;
            ledger.expected(Namespace::Conversation, conversation)?
        };
        let mut marked_source = None;
        let mut resident_images = None;
        #[cfg(all(target_os = "linux", feature = "installed-resident-output"))]
        let mut prepared_pdf_root = None;
        let (evidence, kind) = match acquired {
            AcquiredEvidence::Legacy { images } => {
                let images = images
                    .into_iter()
                    .enumerate()
                    .map(|(i, bytes)| -> Result<_> {
                        let format = image::guess_format(&bytes)?;
                        let mime = match format {
                            image::ImageFormat::Png => "image/png",
                            image::ImageFormat::Jpeg => "image/jpeg",
                            _ => anyhow::bail!("unsupported legacy image format"),
                        };
                        let dimensions =
                            image::ImageReader::with_format(std::io::Cursor::new(&bytes), format)
                                .into_dimensions()?;
                        Ok(LegacyImageInput {
                            descriptor: LegacyImage {
                                media: Media {
                                    sha256: digest(&bytes),
                                    bytes: bytes.len() as u64,
                                    media_type: mime.into(),
                                },
                                dimensions: [dimensions.0, dimensions.1],
                                role: if i == 0 {
                                    LegacyImageRole::Overview
                                } else {
                                    LegacyImageRole::Detail
                                },
                                provider_ordinal: Some(i.try_into()?),
                            },
                            bytes,
                        })
                    })
                    .collect::<Result<Vec<_>>>()?;
                let prepared = ledger.prepare_legacy(
                    Uuid::new_v4(),
                    expected,
                    user.clone(),
                    Uuid::new_v4(),
                    None,
                    images,
                )?;
                (prepared.evidence.id, EvidenceKind::Legacy)
            }
            AcquiredEvidence::Development(capture) => {
                let prepared = ledger.prepare_development(
                    Uuid::new_v4(),
                    expected,
                    user.clone(),
                    Uuid::new_v4(),
                    &capture,
                )?;
                (prepared.evidence.id, EvidenceKind::Development)
            }
            AcquiredEvidence::ResidentHistorical(capture) => {
                let evidence_id = Uuid::new_v4();
                let (proof, _receipt) = ledger.prepare_resident_reader_images(
                    Uuid::new_v4(),
                    expected,
                    user.clone(),
                    evidence_id,
                    &capture,
                )?;
                resident_images = Some(Box::new(proof));
                #[cfg(all(target_os = "linux", feature = "installed-resident-output"))]
                {
                    prepared_pdf_root = Some(_receipt.historical.applied_root_revision);
                }
                (
                    evidence_id,
                    EvidenceKind::ResidentHistorical {
                        document: capture.document(),
                        page: capture.page(),
                    },
                )
            }
            AcquiredEvidence::Sdk {
                batch,
                marked_source: source,
                ..
            } => {
                let prepared =
                    ledger.prepare_sdk_fixture(Uuid::new_v4(), expected, user.clone(), &batch)?;
                marked_source = source;
                (prepared.capture, EvidenceKind::SdkFixture)
            }
        };
        let mut attempt = Self {
            user,
            assistant: None,
            evidence,
            kind,
            resident_images,
            resident_answer,
            #[cfg(test)]
            reader_preparation: None,
            selected: None,
            target_frame: None,
            #[cfg(all(target_os = "linux", feature = "installed-resident-output"))]
            prepared_pdf_root,
            marked_capture: None,
            marked_source,
            marked_destination: destination.filter(|_| modeled_binding.is_some()),
        };
        attempt.user = attempt.load_turn(ledger, attempt.user.id)?;
        if ledger.store().source_target_generation()?.is_some() {
            attempt.target_frame = Some(ledger.target_source_frame_for_attempt(
                attempt.user.conversation,
                attempt.evidence,
                attempt.resident_images.as_deref(),
            )?);
        }
        if kind == EvidenceKind::SdkFixture
            && crate::storage::sync::mode::ordinary_local(ledger.store())?
        {
            attempt.marked_capture =
                Some(ledger.capture_marked_question(attempt.user.conversation)?);
        }
        Ok(attempt)
    }
    /// A live context arrives only from the controlled new Pending branch.
    /// SDK fixture preparation supplies none and remains non-output.
    #[cfg(test)]
    pub(super) fn install_reader_preparation(
        &mut self,
        preparation: ReaderPreparation,
    ) -> Result<()> {
        anyhow::ensure!(
            self.reader_preparation.is_none() && self.kind == EvidenceKind::SdkFixture,
            "Reader preparation already attached, legacy or development"
        );
        let assistant = self
            .assistant
            .as_ref()
            .context("Reader generated draft absent")?;
        anyhow::ensure!(
            assistant.outcome == Outcome::Generated,
            "Reader draft is not Generated"
        );
        match &preparation {
            ReaderPreparation::Fresh(context) => anyhow::ensure!(
                context.matches_attempt(self.user.conversation, assistant.id, self.evidence),
                "Reader context foreign to Attempt draft/evidence"
            ),
            ReaderPreparation::Historical(original) => anyhow::ensure!(
                original.receipt.acknowledgment.conversation == self.user.conversation
                    && original
                        .receipt
                        .admitted_intent
                        .as_ref()
                        .is_some_and(|intent| intent.turn == assistant.id),
                "Reader historical preparation foreign to Attempt"
            ),
        }
        self.reader_preparation = Some(preparation);
        Ok(())
    }
    #[cfg(test)]
    pub(super) fn dispatch_selected(
        &self,
        workflow: &mut super::Workflow,
        ordinal: usize,
        handoff: &ReaderHandoff,
    ) -> Result<()> {
        let Some(ReaderPreparation::Fresh(context)) = &self.reader_preparation else {
            anyhow::bail!("Historical or unqualified Attempt cannot dispatch Reader output")
        };
        workflow.dispatch_reader(Some(context), ordinal, handoff)
    }
    fn has_reader_preparation(&self) -> bool {
        #[cfg(test)]
        {
            self.reader_preparation.is_some()
        }
        #[cfg(not(test))]
        {
            // Ordinary runtime has no qualified adapter or context attachment path.
            false
        }
    }
    fn load_turn(&self, ledger: &Ledger, id: Uuid) -> Result<Turn> {
        ledger
            .inspect(self.user.conversation, false)?
            .into_iter()
            .find_map(|r| match r {
                Record::Turn(t) if t.id == id => Some(t),
                _ => None,
            })
            .context("attempt turn absent")
    }
    pub fn images(&self, ledger: &Ledger) -> Result<Vec<Vec<u8>>> {
        if let Some(selected) = &self.selected {
            return selected.images();
        }
        match self.kind {
            EvidenceKind::Development => {
                Ok(ledger.stored_development_images(self.evidence)?.images)
            }
            EvidenceKind::ResidentHistorical { .. } => ledger.reread_resident_reader_images(
                self.resident_images
                    .as_deref()
                    .context("resident image proof absent")?,
            ),
            EvidenceKind::Legacy => Ok(ledger.stored_legacy_images(self.evidence)?.images),
            EvidenceKind::SdkFixture => Ok(ledger
                .stored_sdk_images(self.evidence)?
                .images
                .into_iter()
                .map(|i| i.bytes)
                .collect()),
        }
    }
    pub(super) fn resident_output(&self) -> bool {
        matches!(self.kind, EvidenceKind::ResidentHistorical { .. })
    }

    pub(super) fn legacy_output(&self) -> bool {
        self.kind == EvidenceKind::Legacy
    }
    pub(super) fn source_target_enabled(&self) -> bool {
        self.target_frame.is_some()
            || self
                .selected
                .as_ref()
                .is_some_and(|s| s.source_target_enabled())
    }
    pub(super) fn interpret_source_target(
        &mut self,
        ledger: &Ledger,
        text: &str,
        candidate: Option<&crate::conversation::target::Candidate>,
        installed_selection: Option<&crate::analysis::ReaderSelection>,
    ) -> Result<()> {
        let unresolved = unresolved_target();
        let candidate = candidate.unwrap_or(&unresolved);
        if let Some(selected) = self.selected.as_mut().filter(|s| s.source_target_enabled()) {
            self.user = selected.write_target(text, candidate)?.written;
            return Ok(());
        }
        let Some(frame) = self.target_frame.as_mut() else {
            return self.interpret_with_selection(ledger, text, installed_selection);
        };
        let mut user = self.user.clone();
        user.text = Some(text.into());
        user.outcome = Outcome::Interpreted;
        user.updated_ms = now()?;
        ledger.advance_with_source_target(
            Uuid::new_v4(),
            ledger.expected(Namespace::Conversation, user.id)?,
            user.clone(),
            frame,
            candidate,
            installed_selection.map(|selection| selection.center),
        )?;
        self.user = user;
        Ok(())
    }

    pub(super) fn interpret_marked_question(
        &mut self,
        ledger: &Ledger,
        text: &str,
        region: [i32; 4],
        candidate: Option<&crate::conversation::target::Candidate>,
        installed_selection: Option<&crate::analysis::ReaderSelection>,
    ) -> Result<Option<marked_question::FreshMarkedQuestion>> {
        anyhow::ensure!(!self.is_selected(), "marked question is ordinary only");
        // Only the modeled SDK batch currently supplies the exact capture
        // observation. Other routes can retain the question without an
        // association until the installed capture owner supplies these facts.
        let Some(captured) = self.marked_capture.as_ref() else {
            log::debug!("Marked question has no admitted full-frame source association");
            self.interpret_source_target(ledger, text, candidate, installed_selection)?;
            return Ok(None);
        };
        let (envelope, _) = captured
            .records
            .iter()
            .find(|(envelope, _)| {
                envelope.namespace == Namespace::Source && envelope.record_id == self.evidence
            })
            .context("marked question capture absent")?;
        let Record::Capture(capture) = Ledger::decode(envelope)? else {
            anyhow::bail!("marked question capture differs");
        };
        if capture.facts.images.first().is_none_or(|overview| {
            overview.dimensions != [768, 1024]
                || !overview.full_frame_of(&capture.facts.native_parent)
        }) {
            log::debug!("Marked question overview does not match the full-page coordinate frame");
            self.interpret_source_target(ledger, text, candidate, installed_selection)?;
            return Ok(None);
        }
        let source = crate::conversation::marked_question::modeled_source(&capture.facts);
        let overview = &capture.facts.images[0];
        self.marked_source = self.marked_source.take().filter(|binding| {
            binding.source == source
                && binding.overview_sha256 == overview.sha256
                && binding.dimensions == overview.dimensions
                && binding.viewport_revision == capture.facts.viewport_revision
                && binding.overview_to_source.map(f64::to_bits)
                    == overview.affine_bits.map(|value| value.value())
        });
        let unresolved = unresolved_target();
        let target = self
            .target_frame
            .as_ref()
            .map(|frame| (frame, candidate.unwrap_or(&unresolved)));
        let (root, _) = captured
            .records
            .iter()
            .find(|(envelope, _)| {
                envelope.namespace == Namespace::Conversation
                    && envelope.record_id == self.user.conversation
            })
            .context("marked question prepared root absent")?;
        let root = ExpectedHeads([root.revision_id].into_iter().collect());
        let mut user = self.user.clone();
        user.text = Some(text.into());
        user.outcome = Outcome::Interpreted;
        user.updated_ms = now()?;
        let operation = crate::writer::stage(user.exchange, "reader-interpret-marked-question");
        let (result, fresh) = ledger.interpret_marked_question(
            operation,
            user.clone(),
            root,
            captured,
            self.evidence,
            &source,
            region,
            target,
        )?;
        if let Some(frame) = self.target_frame.as_mut() {
            frame.acknowledge(ledger, &result)?;
        }
        self.user = user;
        Ok(Some(fresh))
    }

    #[cfg(target_os = "linux")]
    #[allow(dead_code)]
    pub(super) fn interpret_researched_source_target(
        &mut self,
        ledger: &Ledger,
        text: &str,
        candidate: Option<&crate::conversation::target::Candidate>,
        current: &mut dyn FnMut() -> Result<()>,
    ) -> Result<()> {
        let selected = self
            .selected
            .as_mut()
            .context("selected Reader attempt absent")?;
        selected.require_store(ledger)?;
        let unresolved = unresolved_target();
        let candidate = selected
            .source_target_enabled()
            .then(|| candidate.unwrap_or(&unresolved));
        self.user = selected
            .write_researched(text, false, None, candidate, current)?
            .written;
        Ok(())
    }
    #[cfg(test)]
    pub fn interpret(&mut self, ledger: &Ledger, text: &str) -> Result<()> {
        self.interpret_with_selection(ledger, text, None)
    }

    #[cfg(all(target_os = "linux", feature = "installed-resident-output"))]
    pub(super) fn interpret_selected_marked(
        &mut self,
        text: &str,
        region: [i32; 4],
        stock_overview: Option<crate::conversation::StockMarkedOverview>,
    ) -> Result<()> {
        let selected = self
            .selected
            .as_mut()
            .context("selected Reader attempt absent")?;
        self.user = selected.write_marked(text, region, stock_overview)?.written;
        Ok(())
    }

    pub(super) fn interpret_with_selection(
        &mut self,
        ledger: &Ledger,
        text: &str,
        target: Option<&crate::analysis::ReaderSelection>,
    ) -> Result<()> {
        if let Some(selected) = &mut self.selected {
            anyhow::ensure!(
                target.is_none(),
                "selected Reader interpretation uses selected storage"
            );
            let acknowledgment = selected.write(text, false, None)?;
            self.user = acknowledgment.written;
            return Ok(());
        }
        anyhow::ensure!(
            !self.has_reader_preparation(),
            "Selected Reader preparation requires selected domain mutation/settlement"
        );
        let mut turn = self.user.clone();
        turn.text = Some(text.into());
        turn.outcome = Outcome::Interpreted;
        turn.updated_ms = now()?;
        let operation = Uuid::new_v4();
        let root = ledger.expected(Namespace::Conversation, turn.conversation)?;
        let expected = ledger.expected(Namespace::Conversation, turn.id)?;
        if let Some(target) = target {
            anyhow::ensure!(self.resident_output(), "installed Reader capture required");
            ledger.interpret_installed_reader(
                operation,
                root,
                expected,
                turn.clone(),
                self.evidence,
                target,
            )?;
        } else {
            ledger.advance(operation, root, expected, turn.clone())?;
        }
        self.user = turn;
        Ok(())
    }
    #[cfg(test)]
    pub fn generated(&mut self, ledger: &Ledger, text: String) -> Result<()> {
        self.generated_with_memory(ledger, text, None)
    }
    pub(super) fn generated_with_memory(
        &mut self,
        ledger: &Ledger,
        text: String,
        memory: Option<(&dyn crate::memory::Provider, &crate::memory::QueryResult)>,
    ) -> Result<()> {
        if let Some(selected) = &mut self.selected {
            let acknowledgment = selected.write(&text, true, memory)?;
            self.assistant = Some(acknowledgment.written);
            return Ok(());
        }
        anyhow::ensure!(
            memory.is_none(),
            "composed memory publication requires selected Attempt"
        );
        anyhow::ensure!(
            !self.has_reader_preparation(),
            "Selected Reader preparation requires selected domain mutation/settlement"
        );
        let turn = self.answer_draft(text)?;
        if let Some(frame) = self.target_frame.as_mut() {
            frame.check(ledger)?;
            let result = ledger.append_target_answer(
                Uuid::new_v4(),
                frame.expected_root(),
                turn.clone(),
                self.user.id,
            )?;
            frame.acknowledge(ledger, &result)?;
        } else {
            ledger.append(
                Uuid::new_v4(),
                ledger.expected(Namespace::Conversation, turn.conversation)?,
                turn.clone(),
                vec![],
            )?;
        }
        self.assistant = Some(self.load_turn(ledger, turn.id)?);
        Ok(())
    }

    #[cfg(all(target_os = "linux", feature = "installed-resident-output"))]
    pub(super) fn defer_selected_stock_answer(&mut self) -> Result<()> {
        self.selected
            .as_mut()
            .context("selected stock Reader admission absent")?
            .defer_stock_answer()
    }

    #[cfg(all(target_os = "linux", feature = "installed-resident-output"))]
    pub(super) fn retained_source(&self) -> Uuid {
        self.evidence
    }

    #[cfg(all(target_os = "linux", feature = "installed-resident-output"))]
    pub(super) fn interpreted_images(
        &self,
        published: &[crate::storage::Envelope],
    ) -> Result<Option<Box<ResidentImageProof>>> {
        match &self.resident_images {
            Some(proof) if self.current_reader_answer_page().is_none() => {
                proof.interpreted(published)
            }
            _ => Ok(None),
        }
    }

    #[cfg(all(target_os = "linux", feature = "installed-resident-output"))]
    pub(super) fn current_reader_answer_page(
        &self,
    ) -> Option<&crate::conversation::BindingReceipt> {
        let EvidenceKind::ResidentHistorical { document, page } = self.kind else {
            return None;
        };
        self.resident_answer
            .as_ref()
            .map(|answer| answer.receipt())
            .filter(|receipt| {
                receipt.observed_document == document && receipt.observed_page == page
            })
    }

    #[cfg(all(target_os = "linux", feature = "installed-resident-output"))]
    pub(super) fn capture_pdf_reading(
        &self,
        ledger: &Ledger,
    ) -> Result<crate::storage::captured::Captured> {
        let root = self
            .prepared_pdf_root
            .context("Ordinary PDF prepared root absent")?;
        ledger.capture_prepared_pdf(&self.user, root)
    }

    #[cfg(all(target_os = "linux", feature = "installed-resident-output"))]
    pub(super) fn interpret_ordinary_pdf(
        &mut self,
        ledger: &Ledger,
        text: &str,
        candidate: Option<&crate::conversation::target::Candidate>,
        selection: Option<&crate::analysis::ReaderSelection>,
        prepared: &crate::storage::captured::Captured,
        marked_region: Option<[i32; 4]>,
    ) -> Result<(
        crate::conversation::evidence::FollowupRequestHead,
        Vec<crate::storage::Envelope>,
    )> {
        let mut user = self.user.clone();
        user.text = Some(text.into());
        user.outcome = Outcome::Interpreted;
        user.updated_ms = now()?;
        let user_revision = prepared
            .records
            .iter()
            .find(|(_, reference)| {
                reference.namespace == Namespace::Conversation && reference.record == user.id
            })
            .context("Prepared PDF turn absent")?
            .1
            .revision;
        let expected_user = ExpectedHeads([user_revision].into_iter().collect());
        let marked = marked_region
            .map(|region| {
                ledger.prepare_installed_marked_question(&user, prepared, self.evidence, region)
            })
            .transpose()?;
        let root = self
            .prepared_pdf_root
            .context("Ordinary PDF prepared root absent")?;
        let expected_root = ExpectedHeads([root].into_iter().collect());
        let (receipt, published) = if let Some(frame) = self.target_frame.as_mut() {
            anyhow::ensure!(
                frame.expected_root() == expected_root,
                "Prepared PDF target root changed"
            );
            let unresolved = unresolved_target();
            ledger.advance_with_captured_source_target(
                Uuid::new_v4(),
                expected_user,
                user.clone(),
                frame,
                candidate.unwrap_or(&unresolved),
                selection.map(|selection| selection.center),
                Some(prepared),
                marked,
            )?
        } else {
            ledger.interpret_captured_pdf(
                expected_root,
                expected_user,
                user.clone(),
                self.evidence,
                selection,
                prepared,
                marked,
            )?
        };
        let head = crate::conversation::evidence::FollowupRequestHead::from_pdf_interpretation(
            &receipt,
            &published,
            user.id,
            prepared.generation,
        )?;
        self.user = user;
        Ok((head, published))
    }

    #[cfg(all(target_os = "linux", feature = "installed-resident-output"))]
    pub(super) fn advance_pdf_evidence(
        &mut self,
        ledger: &Ledger,
        previous: &ExpectedHeads,
        next: ExpectedHeads,
    ) -> Result<()> {
        if let Some(frame) = self.target_frame.as_mut() {
            frame.advance_captured_root(ledger, previous, next)?;
        }
        Ok(())
    }

    #[cfg(all(target_os = "linux", feature = "installed-resident-output"))]
    pub(super) fn generated_from_pdf(
        &mut self,
        ledger: &Ledger,
        evidence: &mut crate::conversation::evidence::FollowupEvidence,
        text: String,
    ) -> Result<()> {
        anyhow::ensure!(
            self.resident_output() && !self.is_selected() && self.assistant.is_none(),
            "PDF answer requires the ordinary resident request"
        );
        let previous = evidence.root();
        let draft = self.answer_draft(text)?;
        let id = draft.id;
        evidence.generated_with_target(
            ledger,
            crate::writer::stage(self.user.exchange, "reader-pdf-generated"),
            draft,
            self.target_frame.as_ref().map(|_| self.user.id),
        )?;
        self.assistant = Some(evidence.draft(id)?);
        self.advance_pdf_evidence(ledger, &previous, evidence.root())
    }

    fn answer_draft(&self, text: String) -> Result<Turn> {
        let timestamp = now()?;
        Ok(Turn {
            id: Uuid::new_v4(),
            conversation: self.user.conversation,
            exchange: self.user.exchange,
            sequence: 0,
            role: Role::Assistant,
            mode: Mode::Reader,
            outcome: Outcome::Generated,
            text: Some(text),
            sources: self.user.sources.clone(),
            correction_of: None,
            created_ms: timestamp,
            updated_ms: timestamp,
            completion: None,
        })
    }

    pub(super) fn prepare_marked_answer(
        &mut self,
        ledger: &Ledger,
        fresh: marked_question::FreshMarkedQuestion,
        text: String,
        target: super::exchange_history::UserPresentationTarget,
        binding_revision: Uuid,
    ) -> Result<marked_question::MarkedAnswer> {
        anyhow::ensure!(
            !self.is_selected() && !self.has_reader_preparation(),
            "marked answer requires ordinary attempt"
        );
        let draft = self.answer_draft(text)?;
        if let Some(frame) = self.target_frame.as_ref() {
            frame.check(ledger)?;
        }
        let (write, prepared) = fresh.publish_answer_draft(
            ledger,
            draft,
            target,
            binding_revision,
            self.target_frame.is_some(),
        )?;
        self.assistant = Some(prepared.draft().clone());
        if let Some(frame) = self.target_frame.as_mut() {
            frame.acknowledge(ledger, &write)?;
        }
        Ok(prepared)
    }

    #[cfg(target_os = "linux")]
    #[allow(dead_code)]
    pub(super) fn generated_researched_with_memory(
        &mut self,
        ledger: &Ledger,
        text: String,
        memory: Option<(&dyn crate::memory::Provider, &crate::memory::QueryResult)>,
        current: &mut dyn FnMut() -> Result<()>,
    ) -> Result<()> {
        let selected = self
            .selected
            .as_mut()
            .context("selected Reader attempt absent")?;
        selected.require_store(ledger)?;
        let acknowledgment = selected.write_researched(&text, true, memory, None, current)?;
        self.assistant = Some(acknowledgment.written);
        Ok(())
    }
    pub fn outcome(
        &mut self,
        ledger: &Ledger,
        assistant: bool,
        outcome: Outcome,
        reason: AttemptReason,
    ) -> Result<()> {
        self.record_outcome(ledger, assistant, outcome, reason)?;
        Ok(())
    }

    #[cfg(target_os = "linux")]
    #[cfg(all(target_os = "linux", feature = "installed-resident-output"))]
    pub(super) fn selected_first_answer(&self) -> Result<&selected::Selected> {
        self.selected
            .as_ref()
            .context("selected Reader output admission absent")
    }

    #[cfg(all(target_os = "linux", feature = "installed-resident-output"))]
    pub(super) fn accept_selected_first_question(
        &mut self,
        token: crate::storage::selection::SelectionToken,
    ) -> Result<()> {
        self.selected
            .as_mut()
            .context("selected Reader output admission absent")?
            .accept_first_question(token)
    }

    #[cfg(target_os = "linux")]
    pub(super) fn start_resident_output(
        &mut self,
        ledger: &Ledger,
    ) -> Result<PendingResidentReaderOutput> {
        anyhow::ensure!(
            self.selected.is_none() && !self.has_reader_preparation(),
            "Resident output requires an ordinary Reader attempt"
        );
        let mut draft = self
            .assistant
            .clone()
            .context("pending Reader draft absent")?;
        draft.outcome = Outcome::ReconcileRequired;
        draft.updated_ms = now()?;
        let pending = ledger.record_resident_output_pending(
            Uuid::new_v4(),
            ledger.expected(Namespace::Conversation, draft.conversation)?,
            ledger.expected(Namespace::Conversation, draft.id)?,
            draft.clone(),
        )?;
        self.assistant = Some(draft);
        Ok(pending)
    }

    #[cfg(all(target_os = "linux", feature = "installed-resident-output"))]
    pub(super) fn retain_answer_for_page(
        &mut self,
        ledger: &Ledger,
        opened: &crate::conversation::HistoricalPageAssociation,
        scene_sha256: Option<&str>,
    ) -> Result<Uuid> {
        let draft = self.assistant.clone().context("Reader answer absent")?;
        let (retained, root) =
            ledger.defer_resident_reader_answer(draft, &self.user, opened, scene_sha256)?;
        match &retained.outcome {
            Outcome::AwaitingPage {
                prewrite: Some(_), ..
            } => {
                log::info!("Reader answer retained for the original page, awaiting display");
            }
            _ if scene_sha256.is_some() => {
                log::warn!("Reader answer retained in history only: page proof refused");
            }
            _ => log::warn!("Reader answer retained in history only: no verified page save"),
        }
        self.assistant = Some(retained);
        Ok(root)
    }

    #[cfg(target_os = "linux")]
    pub(super) fn refuse_after_restored_page(
        &mut self,
        ledger: &Ledger,
        pending_root: ExpectedHeads,
    ) -> Result<()> {
        let mut draft = self
            .assistant
            .clone()
            .context("pending Reader draft absent")?;
        draft.outcome = Outcome::Failed;
        draft.updated_ms = now()?;
        ledger.record_restored_page_output_unavailable(
            Uuid::new_v4(),
            pending_root,
            ledger.expected(Namespace::Conversation, draft.id)?,
            draft.clone(),
        )?;
        self.assistant = Some(draft);
        Ok(())
    }

    fn record_outcome(
        &mut self,
        ledger: &Ledger,
        assistant: bool,
        outcome: Outcome,
        reason: AttemptReason,
    ) -> Result<Option<WriteResult>> {
        if self.selected_resident() && matches!(outcome, Outcome::Failed | Outcome::Canceled) {
            // A refused input-only request leaves its last accepted selected
            // stage intact. The caller owns reporting and finalization.
            return Ok(None);
        }
        anyhow::ensure!(
            self.selected.is_none(),
            "selected terminal publication requires controlled settlement; no ordinary fallback"
        );
        anyhow::ensure!(
            !self.has_reader_preparation(),
            "Selected Reader preparation requires selected domain mutation/settlement"
        );
        let original = if assistant {
            self.assistant.as_ref().context("draft absent")?
        } else {
            &self.user
        };
        let mut turn = original.clone();
        turn.outcome = outcome;
        turn.updated_ms = now()?;
        let written = ledger.record_attempt_outcome(
            Uuid::new_v4(),
            ledger.expected(Namespace::Conversation, turn.conversation)?,
            ledger.expected(Namespace::Conversation, turn.id)?,
            turn.clone(),
            reason,
        )?;
        if assistant {
            self.assistant = Some(turn)
        } else {
            self.user = turn
        };
        Ok(Some(written))
    }
}
