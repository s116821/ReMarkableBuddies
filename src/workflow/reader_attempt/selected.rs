//! Current acknowledged data only. This state never supplies native permission.
use super::*;
use crate::storage::selection::SelectionToken;
use crate::storage::sync::mode::SyncModeLease;
#[cfg(any(target_os = "linux", test))]
use crate::storage::sync::selected::{ReaderPhase, ReaderPreferences};
#[cfg(any(target_os = "linux", test))]
use crate::storage::Store;
use std::sync::Arc;
#[cfg(target_os = "linux")]
use {
    crate::{
        conversation::receiving::memory::research::{ResearchDirective, ResearchPolicy},
        retrieval::{pdf_worker::PendingIndex, IndexKey, Retrieved},
        workflow::{
            reader_intent::{Agreement, Intent},
            resident_source::original_pdf::{CapturedOriginalPdf, OriginalPdfPin},
        },
    },
    std::{
        cell::{Cell, RefCell},
        time::{Duration, Instant},
    },
};

type ReaderMemory<'a> = Option<(
    &'a dyn crate::memory::Provider,
    &'a crate::memory::QueryResult,
)>;

#[cfg(target_os = "linux")]
#[allow(dead_code)]
#[derive(Clone, Copy, PartialEq, Eq)]
pub(in crate::workflow) enum ResearchStage {
    Analysis,
    Verification,
    Research,
    Answer,
}

#[cfg(target_os = "linux")]
#[derive(Clone, Copy, PartialEq, Eq)]
enum ResearchProgress {
    Prepared,
    Analyzed,
    Verified,
    Interpreted,
    ContextReady,
    Retrieved,
    Researched,
    Answered,
    Generated,
    Failed,
}

/// Exact selected source and request records admitted by a live Attempt.
#[cfg(target_os = "linux")]
#[allow(dead_code)]
pub(crate) struct ResearchContext {
    conversation: Uuid,
    user: Uuid,
    capture: Uuid,
    key: IndexKey,
    records: Vec<Record>,
    media: Vec<crate::storage::ObjectRef>,
}

#[cfg(target_os = "linux")]
#[allow(dead_code)]
impl ResearchContext {
    pub(crate) fn conversation(&self) -> Uuid {
        self.conversation
    }
    pub(crate) fn request_turn(&self) -> Uuid {
        self.user
    }
    pub(crate) fn capture(&self) -> Uuid {
        self.capture
    }
    pub(crate) fn index_key(&self) -> &IndexKey {
        &self.key
    }
    pub(crate) fn media_available(&self, media: &Media) -> bool {
        self.media
            .iter()
            .any(|object| object.sha256 == media.sha256 && object.bytes == media.bytes)
    }
    pub(crate) fn into_records(self) -> Vec<Record> {
        self.records
    }
    pub(crate) fn records(&self) -> &[Record] {
        &self.records
    }
}

#[cfg(target_os = "linux")]
struct RequestBinding {
    token: SelectionToken,
    root: IntentRecordRef,
    user: IntentRecordRef,
}

#[cfg(target_os = "linux")]
impl RequestBinding {
    fn capture(selected: &Selected) -> Self {
        Self {
            token: selected.token.clone(),
            root: selected.root.clone(),
            user: selected.user.clone(),
        }
    }

    fn matches(&self, selected: &Selected) -> bool {
        self.token == selected.token && self.root == selected.root && self.user == selected.user
    }
}

#[cfg(target_os = "linux")]
struct AdmittedIntent {
    agreement: Agreement,
    directive: ResearchDirective,
    prepared: RequestBinding,
    interpreted: Option<RequestBinding>,
    fingerprint: String,
}

#[cfg(target_os = "linux")]
struct ResearchAttempt {
    pin: RefCell<OriginalPdfPin>,
    index: RefCell<Option<PendingIndex>>,
    key: IndexKey,
    capture: IntentRecordRef,
    image_digests: Vec<String>,
    original_image_digest: String,
    policy: ResearchPolicy,
    memory_required: bool,
    pending: Cell<ResearchProgress>,
    images_checked: Cell<bool>,
    intent: RefCell<Option<AdmittedIntent>>,
    memory: RefCell<Option<crate::memory::QueryResult>>,
}

#[cfg(target_os = "linux")]
impl ResearchAttempt {
    fn check_pin(&self, deadline: Instant) -> Result<()> {
        self.pin
            .try_borrow_mut()
            .context("Selected Reader PDF pin reentered")?
            .check(deadline)
    }

    fn check_memory(&self, memory: ReaderMemory<'_>) -> Result<()> {
        let admitted = self.memory.borrow();
        match (self.memory_required, admitted.as_ref(), memory) {
            (false, None, None) => Ok(()),
            (true, Some(admitted), Some((_, supplied))) => {
                anyhow::ensure!(
                    supplied.selected()
                        && supplied.status == admitted.status
                        && supplied.diagnostics == admitted.diagnostics
                        && supplied.context == admitted.context,
                    "Selected Reader research memory changed"
                );
                Ok(())
            }
            _ => anyhow::bail!("Selected Reader research memory admission is absent or unexpected"),
        }
    }
}

struct Frozen {
    accepted: SelectionToken,
    request: SelectedReaderWrite,
    acknowledged: Option<SelectedReaderAcknowledgment>,
    #[cfg(target_os = "linux")]
    research_intent: Option<String>,
}
#[cfg(all(target_os = "linux", feature = "installed-resident-output"))]
struct BoundQuestion {
    // Remember the exact interpretation only when this request claims the display.
    interpreted: Option<SelectionToken>,
    text: String,
    marked_region: Option<[i32; 4]>,
}

pub(in crate::workflow) struct Selected {
    admission: Arc<SelectedAdmission>,
    token: SelectionToken,
    root: IntentRecordRef,
    user: IntentRecordRef,
    capture: Uuid,
    targets: bool,
    mode: Option<SyncModeLease>,
    interpretation: Option<Frozen>,
    generation: Option<Frozen>,
    #[cfg(any(target_os = "linux", test))]
    resident: Option<ReaderPreferences>,
    #[cfg(any(target_os = "linux", test))]
    model_stage: std::cell::Cell<u8>,
    #[cfg(all(target_os = "linux", feature = "installed-resident-output"))]
    bound_question: Option<BoundQuestion>,
    #[cfg(all(target_os = "linux", feature = "installed-resident-output"))]
    stock: bool,
    #[cfg(all(target_os = "linux", feature = "installed-resident-output"))]
    stock_awaiting_page: bool,
    #[cfg(any(target_os = "linux", test))]
    handwriting: Option<crate::handwriting::ConfirmedContext>,
    #[cfg(target_os = "linux")]
    research: Option<ResearchAttempt>,
}
impl Selected {
    #[cfg(test)]
    pub(super) fn frozen_operation(&self, generated: bool) -> Uuid {
        let frozen = if generated {
            &self.generation
        } else {
            &self.interpretation
        };
        frozen.as_ref().unwrap().request.operation
    }
    pub(super) fn new(
        ledger: &Ledger,
        workflow: &super::super::Workflow,
        token: SelectionToken,
        root: IntentRecordRef,
        user: IntentRecordRef,
        capture: Uuid,
    ) -> Result<(Self, Turn)> {
        let mut selected = Self::input(ledger, workflow, token, root, user, capture)?;
        selected.mode = selected.admission.reader_mode_lease()?;
        let turn = selected.current_user()?;
        Self::require_prepared(&turn, capture)?;
        selected.images()?;
        Ok((selected, turn))
    }

    fn input(
        ledger: &Ledger,
        workflow: &super::super::Workflow,
        token: SelectionToken,
        root: IntentRecordRef,
        user: IntentRecordRef,
        capture: Uuid,
    ) -> Result<Self> {
        let admission = workflow.selected_admission()?;
        anyhow::ensure!(
            ledger.store().unavailable_commits()? == 0,
            "selected input Store incomplete"
        );
        anyhow::ensure!(
            admission.uses_store(ledger.store()),
            "selected Attempt has foreign Store"
        );
        Ok(Self {
            admission,
            token,
            root,
            user,
            capture,
            targets: ledger.store().source_target_generation()?.is_some(),
            mode: None,
            interpretation: None,
            generation: None,
            #[cfg(any(target_os = "linux", test))]
            resident: None,
            #[cfg(any(target_os = "linux", test))]
            model_stage: std::cell::Cell::new(0),
            #[cfg(all(target_os = "linux", feature = "installed-resident-output"))]
            bound_question: None,
            #[cfg(all(target_os = "linux", feature = "installed-resident-output"))]
            stock: false,
            #[cfg(all(target_os = "linux", feature = "installed-resident-output"))]
            stock_awaiting_page: false,
            #[cfg(any(target_os = "linux", test))]
            handwriting: None,
            #[cfg(target_os = "linux")]
            research: None,
        })
    }

    fn require_prepared(turn: &Turn, capture: Uuid) -> Result<()> {
        anyhow::ensure!(
            turn.role == Role::User
                && turn.mode == Mode::Reader
                && turn.outcome == Outcome::Prepared
                && turn.text.is_none()
                && turn.sources == [capture],
            "selected input is not acknowledged Prepared capture"
        );
        Ok(())
    }
    fn mode(&self) -> Result<()> {
        if let Some(mode) = &self.mode {
            mode.require_shared_scope(self.token.scope())?;
        } else {
            anyhow::ensure!(
                self.admission.reader_mode_lease()?.is_none(),
                "unconfigured selected mode changed"
            );
        }
        Ok(())
    }
    fn current_user(&self) -> Result<Turn> {
        self.mode()?;
        self.admission.with_current(&self.token, |snapshot| {
            self.project_user(&SelectedDomainProjection::from_snapshot(snapshot)?)
        })
    }

    fn project_user(&self, projection: &SelectedDomainProjection) -> Result<Turn> {
        projection.inspect(self.root.record_id)?;
        let Record::Root(root) = projection.exact_reference(&self.root)? else {
            anyhow::bail!("selected input root variant")
        };
        let Record::Turn(user) = projection.exact_reference(&self.user)? else {
            anyhow::bail!("selected input user variant")
        };
        for reference in [&self.root, &self.user] {
            let (head, Some(_)) = projection
                .head(reference.namespace, reference.record_id)
                .context("selected input head absent")?
            else {
                anyhow::bail!("selected input head deleted")
            };
            anyhow::ensure!(
                head.revision_id == reference.revision_id,
                "selected input head replaced"
            );
        }
        anyhow::ensure!(
            user.conversation == root.id && user.sources == [self.capture],
            "selected input capture link differs"
        );
        Ok(user.clone())
    }
    #[cfg(all(target_os = "linux", feature = "installed-resident-output"))]
    pub(in crate::workflow) fn output_deadline(&self) -> Result<Instant> {
        Ok(self
            .resident
            .as_ref()
            .context("selected Reader policy absent")?
            .deadline())
    }

    #[cfg(all(target_os = "linux", feature = "installed-resident-output"))]
    pub(in crate::workflow) fn saved_question_region(&self) -> Option<[i32; 4]> {
        let interpretation = self.interpretation.as_ref()?;
        interpretation.acknowledged.as_ref()?;
        match &interpretation.request.kind {
            SelectedReaderText::InterpretMarked { region, .. } => Some(*region),
            _ => None,
        }
    }

    #[cfg(all(target_os = "linux", feature = "installed-resident-output"))]
    pub(in crate::workflow) fn handwritten_return(
        &self,
        binding: &crate::conversation::SelectedBindingCandidate,
        saved: &crate::conversation::SourceObservation,
        question: &str,
        answer: &str,
    ) -> Result<crate::workflow::orchestrator::stock_reader::revisit::SharedReturn> {
        let (policy, _) = self.first_output_admission()?;
        let generated = self
            .generation
            .as_ref()
            .and_then(|generation| generation.acknowledged.as_ref())
            .context("selected Reader generation absent")?;
        anyhow::ensure!(
            generated.user.text.as_deref() == Some(question),
            "Saved question differs from the generated Reader exchange"
        );
        Ok(
            crate::workflow::orchestrator::stock_reader::revisit::SharedReturn::new(
                policy,
                binding,
                &self.token,
                generated,
                saved,
                saved
                    .content_revision
                    .as_deref()
                    .context("Missing saved Reader question revision")?,
                Some(answer),
            ),
        )
    }

    #[cfg(all(target_os = "linux", feature = "installed-resident-output"))]
    pub(in crate::workflow) fn start_first_output<'a>(
        &'a self,
        binding: &crate::conversation::SelectedBindingCandidate,
        target: &crate::workflow::resident_source::SelectedFirstOutputTarget,
    ) -> Result<(
        crate::storage::selection::SelectedEffectPin<'a>,
        crate::conversation::selected_reader_output::Pending,
    )> {
        let policy = self
            .resident
            .as_ref()
            .context("selected Reader policy absent")?;
        let generated = self
            .generation
            .as_ref()
            .and_then(|generation| generation.acknowledged.as_ref())
            .context("selected Reader generation absent")?;
        let operation = Uuid::new_v4();
        self.with_resident(policy, ReaderPhase::Result, |store, reads| {
            let [catalog, preference] = policy.gates();
            let pin = self.admission.writer_store().pin_selected_effect(
                &self.token,
                operation,
                &[catalog.scope(), preference.scope()],
                reads,
            )?;
            let pending = self.admission.start_installed_reader_output(
                store,
                &self.token,
                generated,
                binding,
                operation,
                target,
                reads,
            )?;
            Ok((pin, pending))
        })
    }

    #[cfg(all(target_os = "linux", feature = "installed-resident-output"))]
    pub(in crate::workflow) fn pin_saved_answer_notice(
        &self,
        binding: &crate::conversation::SelectedBindingCandidate,
        target: &crate::workflow::resident_source::SelectedFirstOutputTarget,
    ) -> Result<(
        crate::storage::selection::SelectedEffectPin<'_>,
        crate::workflow::resident_source::SelectedSave,
    )> {
        let (policy, admission) = self.first_output_admission()?;
        let generated = self
            .generation
            .as_ref()
            .and_then(|generation| generation.acknowledged.as_ref())
            .context("Missing saved Reader answer")?;
        anyhow::ensure!(
            binding.binding_actor() == admission.writer_store().actor_id,
            "The saved-answer notice needs a local page binding"
        );
        self.with_resident_snapshot(policy, ReaderPhase::Result, |store, reads, snapshot| {
            admission.check_installed_reader_output(
                store, &snapshot, generated, binding, target, reads,
            )?;
            let [catalog, preference] = policy.gates();
            let pin = admission.writer_store().pin_selected_effect(
                &self.token,
                Uuid::new_v4(),
                &[catalog.scope(), preference.scope()],
                reads,
            )?;
            let receipt = binding.receipt();
            Ok((
                pin,
                crate::workflow::resident_source::SelectedSave::Notice {
                    reader: admission.clone(),
                    conversation: receipt.conversation,
                    document: receipt.observed_document,
                    page: receipt.observed_page,
                    root: generated.root.revision_id,
                    revision: generated.turn.revision_id,
                },
            ))
        })
    }

    #[cfg(all(target_os = "linux", feature = "installed-resident-output"))]
    pub(in crate::workflow) fn pin_stock_answer_notice(
        &self,
    ) -> Result<crate::storage::selection::SelectedEffectPin<'_>> {
        anyhow::ensure!(
            self.stock_awaiting_page
                && self
                    .generation
                    .as_ref()
                    .and_then(|generation| generation.acknowledged.as_ref())
                    .is_some(),
            "selected stock notice requires a saved, undisplayed answer"
        );
        let (policy, admission) = self.first_output_admission()?;
        self.with_resident(policy, ReaderPhase::Result, |_, reads| {
            let [catalog, preference] = policy.gates();
            admission.writer_store().pin_selected_effect(
                &self.token,
                Uuid::new_v4(),
                &[catalog.scope(), preference.scope()],
                reads,
            )
        })
    }

    #[cfg(all(target_os = "linux", feature = "installed-resident-output"))]
    pub(in crate::workflow) fn start_first_question<'a>(
        &'a self,
        opening: &crate::conversation::SelectedBindingCandidate,
        target: &crate::workflow::resident_source::SelectedFirstOutputTarget,
    ) -> Result<(
        crate::storage::selection::SelectedEffectPin<'a>,
        SelectionToken,
    )> {
        let policy = self
            .resident
            .as_ref()
            .context("selected Reader policy absent")?;
        let operation = crate::conversation::selected_reader_output::reader_scene_operation(
            opening, &self.user, target,
        );
        self.with_resident(policy, ReaderPhase::Result, |store, reads| {
            let [catalog, preference] = policy.gates();
            let pin = self.admission.writer_store().pin_selected_effect(
                &self.token,
                operation,
                &[catalog.scope(), preference.scope()],
                reads,
            )?;
            let token = self.admission.claim_first_reader_scene(
                store,
                opening,
                &self.token,
                (&self.root, &self.user),
                target,
                reads,
            )?;
            Ok((pin, token))
        })
    }

    #[cfg(all(target_os = "linux", feature = "installed-resident-output"))]
    pub(super) fn accept_first_question(&mut self, token: SelectionToken) -> Result<()> {
        let policy = self
            .resident
            .as_ref()
            .context("selected Reader policy absent")?;
        let mut reads = policy.reads(ReaderPhase::Result)?;
        let [catalog, preference] = policy.gates();
        SelectedAdmission::with_gates(&[self.admission.as_ref(), catalog, preference], |store| {
            policy.verify_locked(store, &self.admission, &token, &mut reads)
        })?;
        let interpreted = std::mem::replace(&mut self.token, token);
        if let Some(question) = &mut self.bound_question {
            question.interpreted = Some(interpreted);
        }
        Ok(())
    }

    #[cfg(all(target_os = "linux", feature = "installed-resident-output"))]
    pub(in crate::workflow) fn live_question<'a>(
        &'a self,
        opening: &'a crate::conversation::SelectedBindingCandidate,
        reused: bool,
        saved: &'a crate::conversation::SourceObservation,
    ) -> Option<crate::conversation::selected_reviewed_save::LiveHandwrittenQuestion<'a>> {
        // Keep the exact root and scene claim that armed the editor, even
        // after generation has advanced the selected document.
        let (root, claim, answer) = match &self.generation {
            Some(generated) => (
                &generated.request.root,
                &generated.accepted,
                Some((&self.token, generated.acknowledged.as_ref()?)),
            ),
            None => (&self.root, &self.token, None),
        };
        Some(
            crate::conversation::selected_reviewed_save::LiveHandwrittenQuestion {
                root,
                user: &self.user,
                deadline: self.resident.as_ref()?.deadline(),
                interpreted: self.bound_question.as_ref()?.interpreted.as_ref()?,
                claim,
                answer,
                opening,
                reused,
                saved,
            },
        )
    }

    #[cfg(all(target_os = "linux", feature = "installed-resident-output"))]
    pub(in crate::workflow) fn first_output_admission(
        &self,
    ) -> Result<(&ReaderPreferences, &SelectedAdmission)> {
        Ok((
            self.resident
                .as_ref()
                .context("selected Reader policy absent")?,
            &self.admission,
        ))
    }

    #[cfg(all(target_os = "linux", feature = "installed-resident-output"))]
    pub(in crate::workflow) fn retain_first_request_failure(
        &self,
        binding: &crate::conversation::SelectedBindingCandidate,
        reason: crate::conversation::AttemptReason,
    ) -> Result<crate::conversation::selected_reader_output::feedback::FailureReply> {
        let (policy, admission) = self.first_output_admission()?;
        self.with_resident(policy, ReaderPhase::Result, |store, reads| {
            admission
                .retain_installed_reader_failure(
                    store,
                    &self.token,
                    &self.root,
                    &self.user,
                    binding,
                    reason,
                    reads,
                )
                .map(|(reply, _)| reply)
        })
    }

    pub(super) fn check(&self) -> Result<()> {
        #[cfg(any(target_os = "linux", test))]
        if let Some(policy) = &self.resident {
            return self.with_resident(policy, ReaderPhase::Result, |_, _| Ok(()));
        }
        self.current_user().map(|_| ())
    }
    pub(super) fn document(&self) -> Result<Option<Uuid>> {
        let document = |snapshot: &crate::storage::selection::SelectedSnapshot| {
            let owners = SelectedDomainProjection::from_snapshot(snapshot)?.document_ownership()?;
            Ok(match owners.get(&self.root.record_id) {
                Some(DocumentOwnership::Document(document)) => Some(*document),
                _ => None,
            })
        };
        #[cfg(any(target_os = "linux", test))]
        if let Some(policy) = &self.resident {
            return self.with_resident_snapshot(policy, ReaderPhase::Result, |_, _, snapshot| {
                document(&snapshot)
            });
        }
        self.check()?;
        self.admission.with_current(&self.token, document)
    }

    #[cfg(any(target_os = "linux", test))]
    pub(in crate::workflow) fn query_memory(
        &self,
        memory: &dyn crate::memory::Provider,
        query: &crate::memory::Query,
        web_lookup: bool,
    ) -> Result<crate::memory::QueryResult> {
        let Some(policy) = &self.resident else {
            return memory.query(query);
        };
        let reserved = {
            let mut reads = policy.reads(ReaderPhase::Result)?;
            crate::memory::selected::reserve_reader_query(&mut reads, web_lookup)?
        };
        #[cfg(target_os = "linux")]
        if let Some(research) = &self.research {
            let (question, _, _) = self.research_intent(true)?;
            anyhow::ensure!(
                research.pending.get() == ResearchProgress::Retrieved
                    && research.memory_required
                    && research.memory.borrow().is_none()
                    && query.document == Some(research.key.document)
                    && query.text == question,
                "Selected Reader research memory does not match the request"
            );
            research.pending.set(ResearchProgress::Failed);
            let value = memory.query_selected_reader(query, reserved)?;
            anyhow::ensure!(
                value.selected(),
                "Selected Reader research memory is unguarded"
            );
            research.memory.replace(Some(value.clone()));
            research.pending.set(ResearchProgress::Retrieved);
            return Ok(value);
        }
        memory.query_selected_reader(query, reserved)
    }
    pub(super) fn images(&self) -> Result<Vec<Vec<u8>>> {
        let images = self.capture_images()?;
        let bytes: Vec<Vec<u8>> = match images {
            SelectedCaptureImages::Sdk(images) => {
                images.images.into_iter().map(|image| image.bytes).collect()
            }
            SelectedCaptureImages::Development(images) => images.images,
            SelectedCaptureImages::Legacy(images) => images.images,
            SelectedCaptureImages::Resident(images) => images.images,
        };
        #[cfg(target_os = "linux")]
        if let Some(research) = &self.research {
            anyhow::ensure!(
                bytes
                    .iter()
                    .map(|image| digest(image))
                    .eq(research.image_digests.iter().cloned()),
                "Selected Reader PDF image batch changed"
            );
            research.images_checked.set(true);
        }
        Ok(bytes)
    }

    fn capture_images(&self) -> Result<SelectedCaptureImages> {
        #[cfg(any(target_os = "linux", test))]
        if let Some(policy) = &self.resident {
            return self.with_resident_snapshot(
                policy,
                ReaderPhase::Result,
                |_, reads, snapshot| {
                    SelectedAdmission::capture_images_from_snapshot(
                        &snapshot,
                        self.capture,
                        Some(reads),
                    )
                },
            );
        }
        self.check()?;
        let images = self.admission.capture_images(&self.token, self.capture)?;
        self.check()?;
        Ok(images)
    }

    #[cfg(any(target_os = "linux", test))]
    pub(super) fn new_resident(
        ledger: &Ledger,
        workflow: &super::super::Workflow,
        token: SelectionToken,
        acknowledgment: crate::conversation::selected_reader_prepare::ResidentPreparedAcknowledgment,
        policy: ReaderPreferences,
        phase: ReaderPhase,
    ) -> Result<(Self, Turn)> {
        Self::new_resident_with_source(
            ledger,
            workflow,
            token,
            acknowledgment,
            policy,
            phase,
            |_, source| {
                anyhow::ensure!(
                    matches!(source, Record::ResidentCapture(_)),
                    "selected Reader Prepared resident source differs"
                );
                Ok(())
            },
        )
    }

    #[cfg(all(target_os = "linux", feature = "installed-resident-output"))]
    pub(super) fn new_stock(
        ledger: &Ledger,
        workflow: &super::super::Workflow,
        token: SelectionToken,
        acknowledgment: crate::conversation::selected_reader_prepare::ResidentPreparedAcknowledgment,
        policy: ReaderPreferences,
        (png_sha256, routed): (&str, bool),
        handwriting: Option<crate::handwriting::ConfirmedContext>,
    ) -> Result<(Self, Turn)> {
        let (mut selected, turn) = Self::new_resident_with_source(
            ledger,
            workflow,
            token,
            acknowledgment,
            policy,
            if routed {
                ReaderPhase::Result
            } else {
                ReaderPhase::Acquisition
            },
            |_, source| {
                anyhow::ensure!(
                    matches!(source, Record::Source(image)
                        if image.observation.evidence_procedure == crate::device::stock_reader::PROCEDURE
                            && image.image.sha256 == png_sha256),
                    "selected Reader Prepared stock source differs"
                );
                Ok(())
            },
        )?;
        selected.stock = true;
        selected.handwriting = handwriting;
        if routed {
            selected.model_stage.set(1);
        }
        Ok((selected, turn))
    }

    #[cfg(any(target_os = "linux", test))]
    fn new_resident_with_source(
        ledger: &Ledger,
        workflow: &super::super::Workflow,
        token: SelectionToken,
        acknowledgment: crate::conversation::selected_reader_prepare::ResidentPreparedAcknowledgment,
        policy: ReaderPreferences,
        phase: ReaderPhase,
        capture_selected: impl FnOnce(&IntentRecordRef, &Record) -> Result<()>,
    ) -> Result<(Self, Turn)> {
        let mut selected = Self::input(
            ledger,
            workflow,
            token,
            acknowledgment.root,
            acknowledgment.user,
            acknowledgment.capture.record_id,
        )?;
        let turn = selected.with_resident_snapshot(&policy, phase, |_, _, snapshot| {
            let projection = SelectedDomainProjection::from_snapshot(&snapshot)?;
            anyhow::ensure!(
                projection.current_reference(acknowledgment.capture.namespace, selected.capture)?
                    == acknowledgment.capture,
                "selected Reader Prepared source differs"
            );
            capture_selected(
                &acknowledgment.capture,
                projection.exact_reference(&acknowledgment.capture)?,
            )?;
            let turn = selected.project_user(&projection)?;
            Self::require_prepared(&turn, selected.capture)?;
            Ok(turn)
        })?;
        selected.resident = Some(policy);
        Ok((selected, turn))
    }

    #[cfg(target_os = "linux")]
    pub(super) fn new_researched_resident(
        ledger: &Ledger,
        workflow: &super::super::Workflow,
        token: SelectionToken,
        acknowledgment: crate::conversation::selected_reader_prepare::ResidentPreparedAcknowledgment,
        policy: ReaderPreferences,
        pdf: CapturedOriginalPdf,
    ) -> Result<(Self, Turn)> {
        let research_policy = policy.config().research_policy_snapshot()?.policy();
        let memory_required = policy.config().memory.enabled;
        let CapturedOriginalPdf { pin, index } = pdf;
        let key = index.key().clone();
        anyhow::ensure!(
            policy.admitted_document()? == key.document,
            "Selected Reader PDF belongs to a different admitted document"
        );
        let mut source = None;
        let (mut selected, user) = Self::new_resident_with_source(
            ledger,
            workflow,
            token,
            acknowledgment,
            policy,
            ReaderPhase::Acquisition,
            |reference, capture| {
                let Record::ResidentCapture(capture) = capture else {
                    anyhow::bail!("selected Reader Prepared resident source differs");
                };
                anyhow::ensure!(
                    capture.before.document == key.document
                        && capture.after.document == key.document
                        && capture.images.len() == 4,
                    "Selected Reader PDF and Prepared capture differ"
                );
                source = Some((
                    reference.clone(),
                    capture.original_png.sha256.clone(),
                    capture
                        .images
                        .iter()
                        .map(|image| image.media.sha256.clone())
                        .collect(),
                ));
                Ok(())
            },
        )?;
        let (capture, original_image_digest, image_digests) =
            source.context("Selected Reader PDF source absent")?;
        selected.research = Some(ResearchAttempt {
            pin: RefCell::new(pin),
            index: RefCell::new(Some(index)),
            key,
            capture,
            image_digests,
            original_image_digest,
            policy: research_policy,
            memory_required,
            pending: Cell::new(ResearchProgress::Prepared),
            images_checked: Cell::new(false),
            intent: RefCell::new(None),
            memory: RefCell::new(None),
        });
        Ok((selected, user))
    }

    #[cfg(any(target_os = "linux", test))]
    pub(super) fn is_resident(&self) -> bool {
        self.resident.is_some()
    }

    #[cfg(all(target_os = "linux", feature = "installed-resident-output"))]
    pub(super) fn accept_bound_interpretation(
        &mut self,
        analysis: &crate::workflow::selected_resident_reader::bound::BoundAnalysis,
        context: Option<crate::handwriting::ConfirmedContext>,
    ) -> Result<()> {
        anyhow::ensure!(
            self.resident.is_some()
                && !self.researched()
                && self.model_stage.get() == 0
                && self.bound_question.is_none()
                && self.handwriting.is_none(),
            "selected Reader bound interpretation already consumed"
        );
        self.check()?;
        self.bound_question = Some(BoundQuestion {
            interpreted: None,
            text: analysis.question().to_owned(),
            marked_region: analysis.marked_region(),
        });
        self.handwriting = context;
        Ok(())
    }

    #[cfg(any(target_os = "linux", test))]
    pub(super) fn capture_handwriting(
        &mut self,
        targets: &std::collections::BTreeSet<String>,
    ) -> Result<()> {
        if let Some(policy) = &self.resident {
            anyhow::ensure!(
                self.handwriting.is_none(),
                "selected handwriting already captured"
            );
            if let Some(captured) =
                policy.capture_handwriting(&self.admission, &self.token, targets)?
            {
                log::debug!(
                    "Selected handwriting selection {}",
                    serde_json::json!({
                        "policy": crate::handwriting::runtime::POLICY,
                        "selection": captured.selection,
                        "selection_status": captured.selection.status(),
                        "context": captured.context.identity(),
                    })
                );
                anyhow::ensure!(
                    captured.selection.status() != "partial-empty",
                    "selected handwriting context incomplete"
                );
                self.handwriting = Some(captured.context);
            }
        }
        Ok(())
    }

    #[cfg(any(target_os = "linux", test))]
    pub(super) fn handwriting(&self) -> Option<&crate::handwriting::ConfirmedContext> {
        self.handwriting
            .as_ref()
            .filter(|context| !context.identity().examples.is_empty())
    }

    #[cfg(any(target_os = "linux", test))]
    fn handwriting_owner(
        &self,
    ) -> Result<Option<&crate::storage::sync::selected::SelectedContextOwner>> {
        self.handwriting
            .as_ref()
            .map(crate::handwriting::ConfirmedContext::selected_owner)
            .transpose()
    }

    #[cfg(any(target_os = "linux", test))]
    fn with_resident<T>(
        &self,
        policy: &ReaderPreferences,
        phase: ReaderPhase,
        consume: impl FnOnce(&Store, &mut crate::storage::selection::SelectedReadBudget) -> Result<T>,
    ) -> Result<T> {
        self.with_resident_snapshot(policy, phase, |store, reads, snapshot| {
            // Release media handles before a mutation opens its own view.
            drop(snapshot);
            consume(store, reads)
        })
    }

    #[cfg(any(target_os = "linux", test))]
    fn with_resident_snapshot<T>(
        &self,
        policy: &ReaderPreferences,
        phase: ReaderPhase,
        consume: impl FnOnce(
            &Store,
            &mut crate::storage::selection::SelectedReadBudget,
            crate::storage::selection::SelectedSnapshot,
        ) -> Result<T>,
    ) -> Result<T> {
        let mut reads = policy.reads(phase)?;
        let [catalog, preference] = policy.gates();
        SelectedAdmission::with_gates(&[self.admission.as_ref(), catalog, preference], |store| {
            // Use this exact verified document while all three gates are held.
            // The next boundary still acquires and verifies its own snapshot.
            let snapshot =
                policy.verify_snapshot_locked(store, &self.admission, &self.token, &mut reads)?;
            policy.require_phase_time(phase)?;
            consume(store, &mut reads, snapshot)
        })
    }

    #[cfg(any(target_os = "linux", test))]
    pub(super) fn progress(&self) -> Result<()> {
        if let Some(policy) = &self.resident {
            return policy.check_progress(&self.admission, &self.token);
        }
        self.check()
    }

    #[cfg(target_os = "linux")]
    pub(super) fn researched(&self) -> bool {
        self.research.is_some()
    }

    #[cfg(target_os = "linux")]
    fn research(&self) -> Result<&ResearchAttempt> {
        self.research
            .as_ref()
            .context("Selected Reader research is absent")
    }

    #[cfg(target_os = "linux")]
    fn research_policy(&self) -> Result<&ReaderPreferences> {
        self.resident
            .as_ref()
            .context("Selected Reader research is not resident")
    }

    #[cfg(target_os = "linux")]
    pub(super) fn admit_research_intent(&self, agreement: Agreement) -> Result<()> {
        let research = self.research()?;
        anyhow::ensure!(
            research.pending.get() == ResearchProgress::Verified
                && research.intent.borrow().is_none(),
            "Selected Reader intent admission is not fresh"
        );
        research.pending.set(ResearchProgress::Failed);
        let directive = match agreement.intent() {
            Intent::NoRestriction => ResearchDirective::UsePolicy,
            Intent::NoInternet => ResearchDirective::NoInternet,
            Intent::Unclear => anyhow::bail!("Selected Reader intent is unclear"),
        };
        self.check()?;
        let fingerprint = digest(&serde_json::to_vec(&(
            self.token.scope(),
            self.token.store_generation(),
            self.token.aggregate_generation(),
            self.token.accepted_base_sha256(),
            self.token.selection_sha256(),
            &self.root,
            &self.user,
            &research.capture,
            &research.image_digests,
            &research.original_image_digest,
            &research.key,
            research.policy,
            directive,
            agreement.question_sha256(),
            agreement.readings_sha256(),
        ))?);
        research.intent.replace(Some(AdmittedIntent {
            agreement,
            directive,
            prepared: RequestBinding::capture(self),
            interpreted: None,
            fingerprint,
        }));
        research.pending.set(ResearchProgress::Verified);
        Ok(())
    }

    #[cfg(target_os = "linux")]
    fn research_intent(&self, interpreted: bool) -> Result<(String, ResearchDirective, String)> {
        let entry = self.research()?.intent.borrow();
        let intent = entry
            .as_ref()
            .context("Selected Reader intent not admitted")?;
        let binding = if interpreted {
            intent
                .interpreted
                .as_ref()
                .context("Selected Reader intent not freshly interpreted")?
        } else {
            anyhow::ensure!(
                intent.interpreted.is_none(),
                "Selected Reader intent already interpreted"
            );
            &intent.prepared
        };
        anyhow::ensure!(
            binding.matches(self),
            "Selected Reader intent custody changed"
        );
        Ok((
            intent.agreement.question().to_owned(),
            intent.directive,
            intent.fingerprint.clone(),
        ))
    }

    #[cfg(target_os = "linux")]
    pub(super) fn research_decision(&self) -> Result<(ResearchPolicy, ResearchDirective)> {
        let (_, directive, _) = self.research_intent(true)?;
        let research = self.research()?;
        anyhow::ensure!(
            research.pending.get() != ResearchProgress::Failed,
            "Selected Reader research refused"
        );
        Ok((research.policy, directive))
    }

    #[cfg(target_os = "linux")]
    pub(super) fn research_index_key(&self) -> Result<IndexKey> {
        self.research_intent(true)?;
        let research = self.research()?;
        anyhow::ensure!(
            matches!(
                research.pending.get(),
                ResearchProgress::Interpreted | ResearchProgress::ContextReady
            ),
            "Selected Reader retrieval is single-use"
        );
        Ok(research.key.clone())
    }

    #[cfg(target_os = "linux")]
    pub(super) fn research_context(&self) -> Result<ResearchContext> {
        let (question, _, _) = self.research_intent(true)?;
        let research = self.research()?;
        let policy = self.research_policy()?;
        anyhow::ensure!(
            research.pending.get() == ResearchProgress::Interpreted,
            "Selected Reader source context requires fresh Interpret"
        );
        research.pending.set(ResearchProgress::Failed);
        let context =
            self.with_resident_snapshot(policy, ReaderPhase::Result, |_, _, snapshot| {
                let projection = SelectedDomainProjection::from_snapshot(&snapshot)?;
                let user = self.project_user(&projection)?;
                anyhow::ensure!(
                    user.outcome == Outcome::Interpreted
                        && user.text.as_deref() == Some(question.as_str())
                        && projection
                            .current_reference(research.capture.namespace, self.capture)?
                            == research.capture,
                    "Selected Reader research context changed"
                );
                Ok(ResearchContext {
                    conversation: self.root.record_id,
                    user: user.id,
                    capture: self.capture,
                    key: research.key.clone(),
                    records: projection.inspect(user.conversation)?,
                    media: snapshot.transaction.selected.media.clone(),
                })
            })?;
        research.pending.set(ResearchProgress::ContextReady);
        Ok(context)
    }

    #[cfg(target_os = "linux")]
    pub(super) fn query_research_source(
        &self,
        expected: &IndexKey,
        question: &str,
        max_passages: usize,
        max_bytes: usize,
        neighbors: bool,
        progress: &mut dyn FnMut() -> Result<()>,
    ) -> Result<Retrieved> {
        let (admitted_question, _, _) = self.research_intent(true)?;
        let research = self.research()?;
        anyhow::ensure!(
            research.pending.get() == ResearchProgress::ContextReady
                && expected == &research.key
                && question == admitted_question,
            "Selected Reader retrieval input changed or was already consumed"
        );
        research.pending.set(ResearchProgress::Failed);
        let policy = self.research_policy()?;
        let deadline = policy.deadline();
        self.check()?;
        let index = research
            .index
            .borrow_mut()
            .take()
            .context("Selected Reader PDF index already consumed")?;
        let result = index.query(
            expected,
            question,
            max_passages,
            max_bytes,
            neighbors,
            deadline,
            &mut || {
                policy.require_result_time()?;
                progress()
            },
        )?;
        self.check()?;
        research.pending.set(ResearchProgress::Retrieved);
        Ok(result)
    }

    #[cfg(all(target_os = "linux", feature = "installed-resident-output"))]
    pub(in crate::workflow) fn notebook_research_context(
        &self,
        opening: &crate::conversation::SelectedBindingCandidate,
        question: &str,
    ) -> Result<crate::conversation::receiving::FrozenRequestContext> {
        // The bound editor recognizes the question before creating this
        // attempt. The stock reader uses the attempt's first model dispatch.
        let bound = self.bound_question.as_ref().is_some_and(|accepted| {
            accepted.text == question
                && self.interpretation.is_some()
                && self.model_stage.get() == 0
        });
        anyhow::ensure!(
            (self.stock && self.model_stage.get() == 1) || bound,
            "notebook research requires a fresh interpretation"
        );
        let (policy, admission) = self.first_output_admission()?;
        let mut reads = policy.reads(ReaderPhase::Result)?;
        let [catalog, preference] = policy.gates();
        let (request, records, media) =
            SelectedAdmission::with_gates(&[admission, catalog, preference], |store| {
                let snapshot =
                    policy.verify_snapshot_locked(store, admission, &self.token, &mut reads)?;
                let projection = SelectedDomainProjection::from_snapshot(&snapshot)?;
                let receipt = opening.receipt();
                let binding = Ledger::binding_id(receipt.observed_document, receipt.observed_page);
                let request = self.project_user(&projection)?;
                anyhow::ensure!(
                    request.conversation == receipt.conversation
                        && request.text.as_deref() == Some(question)
                        && request.outcome == Outcome::Interpreted
                        && request.sources == [self.capture]
                        && projection
                            .current_reference(Namespace::Conversation, binding)?
                            .revision_id
                            == opening.binding_revision(),
                    "notebook research request or binding changed"
                );
                Ok((
                    request,
                    projection.inspect(receipt.conversation)?,
                    snapshot.transaction.selected.media,
                ))
            })?;
        Ledger::selected_stock_research_context(
            &request,
            self.capture,
            opening.receipt(),
            records,
            &media,
        )
    }

    #[cfg(any(target_os = "linux", test))]
    pub(super) fn execute_model(
        &self,
        engine: &mut dyn crate::LLMEngine,
        progress: &mut dyn FnMut() -> Result<()>,
        memory: Option<(&dyn crate::memory::Provider, &crate::memory::QueryResult)>,
    ) -> Result<String> {
        self.execute_model_with_guard(engine, progress, memory, &mut || Ok(()))
    }

    #[cfg(any(target_os = "linux", test))]
    pub(in crate::workflow) fn execute_model_with_guard(
        &self,
        engine: &mut dyn crate::LLMEngine,
        progress: &mut dyn FnMut() -> Result<()>,
        memory: Option<(&dyn crate::memory::Provider, &crate::memory::QueryResult)>,
        check_handoff: &mut dyn FnMut() -> Result<()>,
    ) -> Result<String> {
        if self.resident.is_none() {
            return engine.execute_with_progress(progress);
        }
        self.run_model_with_guard(
            progress,
            memory,
            check_handoff,
            |progress, handoff, deadline| engine.execute_with_deadline(progress, handoff, deadline),
        )
    }

    #[cfg(any(target_os = "linux", test))]
    pub(in crate::workflow) fn run_model_with_guard<T>(
        &self,
        progress: &mut dyn FnMut() -> Result<()>,
        memory: ReaderMemory<'_>,
        check_handoff: &mut dyn FnMut() -> Result<()>,
        run: impl FnOnce(
            &mut dyn FnMut() -> Result<()>,
            &mut crate::llm::ModelHandoff<'_>,
            std::time::Instant,
        ) -> Result<T>,
    ) -> Result<T> {
        #[cfg(target_os = "linux")]
        anyhow::ensure!(
            self.research.is_none(),
            "Selected Reader research requires named model stages"
        );
        let policy = self
            .resident
            .as_ref()
            .context("selected Reader policy absent")?;
        let stage = self.model_stage.get();
        anyhow::ensure!(stage < 3, "selected Reader model allowance consumed");
        let starts_recognition = stage == 0;
        #[cfg(all(target_os = "linux", feature = "installed-resident-output"))]
        let starts_recognition = starts_recognition && self.bound_question.is_none();
        let mut submitted = false;
        let mut guard_error = None;
        let guarded_progress = &mut || match progress() {
            Ok(()) => Ok(()),
            Err(error) => {
                guard_error.get_or_insert(error);
                anyhow::bail!("selected Reader progress refused")
            }
        };
        let mut handoff_error = None;
        let result = run(
            guarded_progress,
            &mut |submit| {
                let admitted = (|| {
                    anyhow::ensure!(
                        self.model_stage.get() == stage,
                        "selected Reader handoff already consumed"
                    );
                    self.model_stage.set(stage + 1);
                    let mut submit_once = || {
                        anyhow::ensure!(!submitted, "selected Reader model already submitted");
                        if starts_recognition {
                            policy.require_acquisition_time()?;
                        }
                        anyhow::ensure!(
                            std::time::Instant::now() < policy.deadline(),
                            "Reader request expired"
                        );
                        check_handoff()?;
                        policy.start_model_wait()?;
                        submit()?;
                        submitted = true;
                        Ok(())
                    };
                    self.with_model_handoff(policy, memory, &mut submit_once)
                })();
                if let Err(error) = admitted {
                    handoff_error.get_or_insert(error);
                    anyhow::bail!("selected Reader handoff refused");
                }
                Ok(())
            },
            policy.deadline(),
        );
        // Research and answer composition sanitize transport errors. Keep
        // the actual cancellation or custody refusal from the joined guard.
        if let Some(error) = guard_error.or(handoff_error) {
            if submitted {
                policy.finish_model_wait();
            }
            return Err(error);
        }
        #[cfg(all(target_os = "linux", feature = "installed-resident-output"))]
        let result = result.map_err(|error| {
            if (self.bound_question.is_some() || self.stock) && submitted {
                policy.finish_model_wait();
                crate::workflow::selected_resident_reader::feedback::RequestFailure::after_handoff(
                    &error,
                )
                .into()
            } else {
                error
            }
        });
        let value = result?;
        anyhow::ensure!(
            submitted,
            "selected Reader result has no guarded submission"
        );
        policy.finish_model_wait();
        Ok(value)
    }

    #[cfg(any(target_os = "linux", test))]
    fn with_model_handoff(
        &self,
        policy: &ReaderPreferences,
        memory: ReaderMemory<'_>,
        submit: &mut dyn FnMut() -> Result<()>,
    ) -> Result<()> {
        let mut reads = policy.reads(ReaderPhase::Submission)?;
        let mut gates = policy.gates().to_vec();
        let handwriting = self.handwriting_owner()?;
        if let Some(owner) = handwriting {
            owner.join_gates(&mut gates);
        }
        let mut checkpoint = None;
        let mut verify = |store: &Store| {
            anyhow::ensure!(
                checkpoint.is_none(),
                "selected Reader proof already verified"
            );
            checkpoint = handwriting
                .map(|owner| owner.verify_locked(store, &mut reads))
                .transpose()?;
            policy.verify_locked(store, &self.admission, &self.token, &mut reads)
        };
        if let Some((provider, view)) = memory {
            provider.with_selected_reader_handoff(
                view,
                &self.admission,
                &gates,
                &mut verify,
                submit,
            )
        } else {
            gates.push(&self.admission);
            SelectedAdmission::with_gates(&gates, |store| {
                verify(store)?;
                submit()
            })
        }
    }

    #[cfg(target_os = "linux")]
    pub(super) fn run_researched_stage<T>(
        &self,
        stage: ResearchStage,
        memory: ReaderMemory<'_>,
        current: &mut dyn FnMut() -> Result<()>,
        run: impl FnOnce(&mut crate::llm::ModelHandoff<'_>, Instant) -> Result<T>,
    ) -> Result<T> {
        let research = self.research()?;
        let policy = self.research_policy()?;
        let intent_fingerprint = match stage {
            ResearchStage::Analysis | ResearchStage::Verification => None,
            ResearchStage::Research | ResearchStage::Answer => Some(self.research_intent(true)?.2),
        };
        let after = match stage {
            ResearchStage::Analysis | ResearchStage::Verification => {
                let (before, after) = if stage == ResearchStage::Analysis {
                    (ResearchProgress::Prepared, ResearchProgress::Analyzed)
                } else {
                    (ResearchProgress::Analyzed, ResearchProgress::Verified)
                };
                anyhow::ensure!(
                    research.pending.get() == before
                        && research.images_checked.replace(false)
                        && memory.is_none(),
                    "Selected Reader recognition stage is out of order"
                );
                after
            }
            ResearchStage::Research | ResearchStage::Answer => {
                let (saved, directive) = self.research_decision()?;
                let required =
                    saved == ResearchPolicy::Required && directive == ResearchDirective::UsePolicy;
                let (before, after) = match (stage, required) {
                    (ResearchStage::Research, true) => {
                        (ResearchProgress::Retrieved, ResearchProgress::Researched)
                    }
                    (ResearchStage::Answer, true) => {
                        (ResearchProgress::Researched, ResearchProgress::Answered)
                    }
                    (ResearchStage::Answer, false) => {
                        (ResearchProgress::Retrieved, ResearchProgress::Answered)
                    }
                    _ => anyhow::bail!("Selected Reader external research is disabled"),
                };
                anyhow::ensure!(
                    research.pending.get() == before,
                    "Selected Reader provider stage is out of order"
                );
                research.check_memory(memory)?;
                after
            }
        };
        research.pending.set(ResearchProgress::Failed);
        let deadline = policy
            .deadline()
            .min(Instant::now() + Duration::from_secs(67));
        research.check_pin(deadline)?;
        let pinned = research.memory.borrow();
        let memory = memory
            .zip(pinned.as_ref())
            .map(|((provider, _), view)| (provider, view));
        let mut attempted = false;
        let mut submitted = false;
        let mut submit_attempted = false;
        let mut handoff_refused = false;
        let result = run(
            &mut |submit| {
                if attempted {
                    handoff_refused = true;
                    anyhow::bail!("Selected Reader provider handoff already consumed");
                }
                attempted = true;
                let outcome = self.with_model_handoff(policy, memory, &mut || {
                    if submit_attempted {
                        handoff_refused = true;
                        anyhow::bail!("Selected Reader provider submission already consumed");
                    }
                    submit_attempted = true;
                    anyhow::ensure!(
                        Instant::now() < deadline,
                        "Selected Reader provider stage expired"
                    );
                    if let Some(fingerprint) = &intent_fingerprint {
                        anyhow::ensure!(
                            &self.research_intent(true)?.2 == fingerprint,
                            "Selected Reader guarded intent changed"
                        );
                    }
                    if stage == ResearchStage::Analysis {
                        policy.require_acquisition_time()?;
                    }
                    research.check_pin(deadline)?;
                    current()?;
                    anyhow::ensure!(
                        Instant::now() < deadline,
                        "Selected Reader provider stage expired"
                    );
                    if stage == ResearchStage::Analysis {
                        policy.require_acquisition_time()?;
                    }
                    policy.start_model_wait()?;
                    submit()?;
                    submitted = true;
                    Ok(())
                });
                handoff_refused |= outcome.is_err();
                outcome
            },
            deadline,
        )?;
        anyhow::ensure!(
            submitted && !handoff_refused && Instant::now() < deadline,
            "Selected Reader provider result is unadmitted or late"
        );
        policy.finish_model_wait();
        self.check()?;
        research.pending.set(after);
        Ok(result)
    }
    pub(super) fn source_target_enabled(&self) -> bool {
        self.targets
    }

    #[cfg(target_os = "linux")]
    pub(super) fn require_store(&self, ledger: &Ledger) -> Result<()> {
        anyhow::ensure!(
            self.admission.uses_store(ledger.store()),
            "selected Attempt has foreign Store"
        );
        Ok(())
    }
    pub(super) fn write_target(
        &mut self,
        text: &str,
        candidate: &crate::conversation::target::Candidate,
    ) -> Result<SelectedReaderAcknowledgment> {
        anyhow::ensure!(self.targets, "selected target family absent");
        self.write_candidate(text, false, None, Some(candidate), None, None)
    }
    #[cfg(all(target_os = "linux", feature = "installed-resident-output"))]
    pub(super) fn write_marked(
        &mut self,
        text: &str,
        region: [i32; 4],
        stock_overview: Option<crate::conversation::StockMarkedOverview>,
    ) -> Result<SelectedReaderAcknowledgment> {
        self.write_candidate(
            text,
            false,
            None,
            None,
            Some((region, stock_overview)),
            None,
        )
    }

    pub(super) fn write(
        &mut self,
        text: &str,
        generated: bool,
        memory: Option<(&dyn crate::memory::Provider, &crate::memory::QueryResult)>,
    ) -> Result<SelectedReaderAcknowledgment> {
        self.write_candidate(text, generated, memory, None, None, None)
    }

    #[cfg(all(target_os = "linux", feature = "installed-resident-output"))]
    pub(super) fn defer_stock_answer(&mut self) -> Result<()> {
        anyhow::ensure!(
            self.stock && self.generation.is_none(),
            "stock answer already prepared"
        );
        self.stock_awaiting_page = true;
        Ok(())
    }

    #[cfg(target_os = "linux")]
    pub(super) fn write_researched(
        &mut self,
        text: &str,
        generated: bool,
        memory: ReaderMemory<'_>,
        candidate: Option<&crate::conversation::target::Candidate>,
        current: &mut dyn FnMut() -> Result<()>,
    ) -> Result<SelectedReaderAcknowledgment> {
        anyhow::ensure!(self.researched(), "Selected Reader research is absent");
        anyhow::ensure!(
            candidate.is_none() || (!generated && self.targets),
            "selected target family absent"
        );
        self.write_candidate(text, generated, memory, candidate, None, Some(current))
    }
    fn write_candidate(
        &mut self,
        text: &str,
        generated: bool,
        memory: Option<(&dyn crate::memory::Provider, &crate::memory::QueryResult)>,
        candidate: Option<&crate::conversation::target::Candidate>,
        mark: Option<([i32; 4], Option<crate::conversation::StockMarkedOverview>)>,
        #[cfg_attr(not(target_os = "linux"), allow(unused_variables))] current: Option<
            &mut dyn FnMut() -> Result<()>,
        >,
    ) -> Result<SelectedReaderAcknowledgment> {
        #[cfg(target_os = "linux")]
        let mut current = current;
        #[cfg(target_os = "linux")]
        anyhow::ensure!(
            self.research.is_some() == current.is_some(),
            "Selected Reader research publication requires its currentness check"
        );
        #[cfg(target_os = "linux")]
        let research_intent = if let Some(research) = &self.research {
            let (question, _, fingerprint) = self.research_intent(generated)?;
            anyhow::ensure!(
                if generated {
                    research.pending.get() == ResearchProgress::Answered
                } else {
                    research.pending.get() == ResearchProgress::Verified && text == question
                },
                "Selected Reader research publication is out of order"
            );
            research.pending.set(ResearchProgress::Failed);
            if generated {
                research.check_memory(memory)?;
            }
            research.check_pin(self.research_policy()?.deadline())?;
            Some(fingerprint)
        } else {
            None
        };
        // The question box and the outlined subject describe different ink.
        // Publish both with the same User turn, never with its answer.
        #[cfg(all(target_os = "linux", feature = "installed-resident-output"))]
        let mark = match &self.bound_question {
            Some(question) if !generated => question.marked_region.map(|region| (region, None)),
            _ => mark,
        };
        let slot = if generated {
            &mut self.generation
        } else {
            &mut self.interpretation
        };
        if let Some(frozen) = slot.as_ref() {
            #[cfg(target_os = "linux")]
            anyhow::ensure!(
                frozen.research_intent == research_intent,
                "Selected Reader original intent changed"
            );
            anyhow::ensure!(
                frozen.request.text == text
                    && match (&frozen.request.kind, candidate, &mark) {
                        (
                            SelectedReaderText::InterpretTarget { candidate: prior },
                            Some(now),
                            None,
                        ) => prior == now,
                        (
                            SelectedReaderText::InterpretMarked {
                                region: prior,
                                stock_overview: prior_overview,
                                candidate: prior_candidate,
                            },
                            now,
                            Some((region, stock_overview)),
                        ) =>
                            prior == region
                                && prior_overview == stock_overview
                                && prior_candidate.as_ref() == now,
                        (
                            SelectedReaderText::Interpret
                            | SelectedReaderText::Generate { .. }
                            | SelectedReaderText::GenerateAwaitingStockPage { .. },
                            None,
                            None,
                        ) => true,
                        _ => false,
                    },
                "selected Attempt mutation changed"
            );
            if let Some(acknowledgment) = frozen.acknowledged.clone() {
                self.check()?;
                return Ok(acknowledgment);
            }
        } else {
            *slot = Some(Frozen {
                accepted: self.token.clone(),
                request: SelectedReaderWrite {
                    operation: Uuid::new_v4(),
                    root: self.root.clone(),
                    user: self.user.clone(),
                    updated_ms: now()?,
                    text: text.into(),
                    kind: if generated {
                        let assistant = Uuid::new_v4();
                        #[cfg(all(target_os = "linux", feature = "installed-resident-output"))]
                        let stock_deferred = self.stock_awaiting_page;
                        #[cfg(not(all(
                            target_os = "linux",
                            feature = "installed-resident-output"
                        )))]
                        let stock_deferred = false;
                        if stock_deferred {
                            SelectedReaderText::GenerateAwaitingStockPage { assistant }
                        } else {
                            SelectedReaderText::Generate { assistant }
                        }
                    } else if let Some((region, stock_overview)) = mark {
                        SelectedReaderText::InterpretMarked {
                            region,
                            stock_overview,
                            candidate: candidate.cloned(),
                        }
                    } else if let Some(candidate) = candidate {
                        SelectedReaderText::InterpretTarget {
                            candidate: candidate.clone(),
                        }
                    } else {
                        SelectedReaderText::Interpret
                    },
                },
                acknowledged: None,
                #[cfg(target_os = "linux")]
                research_intent: research_intent.clone(),
            });
        }
        let frozen = if generated {
            self.generation.as_ref()
        } else {
            self.interpretation.as_ref()
        }
        .unwrap();
        #[cfg(all(test, target_os = "linux", feature = "development-resident-bootstrap"))]
        if generated && self.researched() {
            crate::workflow::orchestrator::researched_fixture::record_generation(
                &frozen.accepted,
                &frozen.request,
            )?;
        }
        #[cfg(any(target_os = "linux", test))]
        let guarded = if let Some(policy) = &self.resident {
            let mut reads = policy.reads(ReaderPhase::Result)?;
            anyhow::ensure!(
                !self.admission.recover_reader_text(
                    &frozen.accepted,
                    &frozen.request,
                    &mut reads
                )?,
                "selected Reader text is already historical"
            );
            let verified = self.model_stage.get() >= 2;
            #[cfg(target_os = "linux")]
            let verified = verified || research_intent.is_some();
            #[cfg(all(target_os = "linux", feature = "installed-resident-output"))]
            let verified = verified
                || (!generated && self.stock && self.model_stage.get() == 1)
                || self.bound_question.as_ref().is_some_and(|question| {
                    if generated {
                        self.interpretation.is_some() && self.model_stage.get() == 1
                    } else {
                        text == question.text && self.model_stage.get() == 0
                    }
                });
            anyhow::ensure!(verified, "selected Reader verification not submitted");
            let handwriting = self.handwriting_owner()?;
            let mut checkpoint = None;
            let mut verify =
                |store: &Store, reads: &mut crate::storage::selection::SelectedReadBudget| {
                    anyhow::ensure!(
                        checkpoint.is_none(),
                        "selected Reader proof already verified"
                    );
                    checkpoint = handwriting
                        .map(|owner| owner.verify_locked(store, reads))
                        .transpose()?;
                    policy.verify_locked(store, &self.admission, &frozen.accepted, reads)?;
                    #[cfg(target_os = "linux")]
                    if let Some(research) = &self.research {
                        let (_, _, fingerprint) = self.research_intent(generated)?;
                        anyhow::ensure!(
                            frozen.research_intent.as_ref() == Some(&fingerprint),
                            "Selected Reader original intent changed"
                        );
                        research.check_pin(policy.deadline())?;
                        let current = current
                            .as_deref_mut()
                            .context("Selected Reader research currentness check absent")?;
                        current()?;
                        anyhow::ensure!(
                            Instant::now() < policy.deadline(),
                            "Selected Reader research publication expired"
                        );
                    }
                    policy.require_result_time()
                };
            let mut gates = policy.gates().to_vec();
            if let Some(owner) = handwriting {
                owner.join_gates(&mut gates);
            }
            #[cfg(target_os = "linux")]
            let pinned = self
                .research
                .as_ref()
                .map(|research| research.memory.borrow());
            #[cfg(target_os = "linux")]
            let memory = if let Some(pinned) = &pinned {
                memory
                    .zip(pinned.as_ref())
                    .map(|((provider, _), view)| (provider, view))
            } else {
                memory
            };
            Some(match memory {
                Some((provider, view)) => provider.publish_selected_reader_text_joined(
                    view,
                    &self.admission,
                    &frozen.accepted,
                    frozen.request.clone(),
                    (&gates, &mut reads),
                    &mut verify,
                )?,
                None => self.admission.publish_resident_reader_text_joined(
                    &frozen.accepted,
                    frozen.request.clone(),
                    &gates,
                    &mut reads,
                    verify,
                )?,
            })
        } else {
            None
        };
        #[cfg(not(any(target_os = "linux", test)))]
        let guarded = None;
        let result = if let Some(result) = guarded {
            result
        } else {
            self.mode()?;
            match memory {
                Some((provider, view)) => provider.publish_selected_reader_text(
                    view,
                    &self.admission,
                    &frozen.accepted,
                    frozen.request.clone(),
                )?,
                None => self
                    .admission
                    .publish_reader_text(&frozen.accepted, frozen.request.clone())?,
            }
        };
        let SelectedReaderPublication::Published {
            publication,
            acknowledgment,
        } = result
        else {
            anyhow::bail!(
                "historical selected acknowledgment cannot install current Attempt state"
            );
        };
        #[cfg(all(test, target_os = "linux", feature = "development-resident-bootstrap"))]
        if generated && self.researched() {
            crate::workflow::orchestrator::researched_fixture::after_generated_ack()?;
        }
        self.token = publication.token;
        self.root = acknowledgment.root.clone();
        if !generated {
            self.user = acknowledgment.turn.clone();
        }
        let slot = if generated {
            &mut self.generation
        } else {
            &mut self.interpretation
        };
        slot.as_mut().unwrap().acknowledged = Some((*acknowledgment).clone());
        self.check()?;
        #[cfg(target_os = "linux")]
        if let Some(research) = &self.research {
            if generated {
                research.pending.set(ResearchProgress::Generated);
            } else {
                let mut intent = research.intent.borrow_mut();
                let intent = intent
                    .as_mut()
                    .context("Selected Reader intent absent at Interpret")?;
                anyhow::ensure!(
                    acknowledgment.written.outcome == Outcome::Interpreted
                        && acknowledgment.written.id == intent.prepared.user.record_id
                        && acknowledgment.root.record_id == intent.prepared.root.record_id
                        && acknowledgment.written.sources == [research.capture.record_id]
                        && acknowledgment.written.text.as_deref()
                            == Some(intent.agreement.question()),
                    "Selected Reader Interpret acknowledgment changed the request"
                );
                intent.interpreted = Some(RequestBinding::capture(self));
                research.pending.set(ResearchProgress::Interpreted);
            }
        }
        Ok(*acknowledgment)
    }
}
