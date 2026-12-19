//! One owned cooperative map/reduce invocation over actual Ledger publications.
use super::*;
use crate::{
    conversation::{
        notebook::{
            notebook_input_digest, NotebookAdmission, NotebookFailure, NotebookFinalized,
            NotebookResult, NotebookRunCursor, NotebookStageKind, NotebookStageOutcome,
            NotebookStagePublication, MAP_PROMPT, MAX_MAP_REPLY, REDUCE_PROMPT,
        },
        Ledger,
    },
    LLMEngine,
};
use std::time::{Duration, Instant};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum Status {
    Generated,
    Historical,
    Refused,
    Failed,
    Canceled,
    Stale,
    Uncertain,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum Failure {
    InvalidInput,
    InvalidOwner,
    MissingCredentials,
    Unsupported,
    Busy,
    Storage,
    Provider,
    Output,
    Deadline,
    Canceled,
    Stale,
}
#[derive(Serialize)]
pub struct Report {
    pub status: Status,
    pub conversation: Uuid,
    pub operation: Uuid,
    pub draft: Option<Uuid>,
    pub failure: Option<Failure>,
    /// Observed engine-interface entries, not provider billing assurance.
    pub local_invocations: usize,
    pub confirmed_stage_results: usize,
    pub admitted: bool,
    pub unobserved_publication: bool,
    pub remote_cost_unknown: bool,
}
#[derive(Clone)]
pub struct Input {
    pub admission: NotebookAdmission,
    pub payloads: FrozenNotebookPayloads,
}
pub struct Completed {
    pub report: Report,
    pub finalized: Option<NotebookFinalized>,
}

#[derive(Clone, Copy)]
pub(crate) enum Check {
    Boundary,
    Progress,
}

pub fn run<E: LLMEngine>(
    ledger: &Ledger,
    engine: &mut E,
    input: Input,
    canceled: &mut dyn FnMut() -> bool,
) -> Completed {
    run_checked(ledger, engine, input, &mut |_| canceled())
}

pub(crate) fn run_checked<E: LLMEngine>(
    ledger: &Ledger,
    engine: &mut E,
    input: Input,
    stopped: &mut dyn FnMut(Check) -> bool,
) -> Completed {
    let Some(owner) = super::super::Owner::acquire(ledger.store()) else {
        let mut report = Report::new(&input);
        report.status = Status::Refused;
        report.failure = Some(Failure::Busy);
        return Completed {
            report,
            finalized: None,
        };
    };
    run_owned_checked(ledger, engine, input, stopped, &owner, Instant::now(), None)
}

pub(crate) fn run_submitted<E: LLMEngine>(
    ledger: &Ledger,
    engine: &mut E,
    input: Input,
    (owner, submitted): (
        &super::super::Owner<'_>,
        &crate::conversation::SubmittedUser,
    ),
    canceled: &mut dyn FnMut() -> bool,
) -> (
    Completed,
    Option<crate::conversation::notebook::NotebookStopped>,
) {
    let mut failure = None;
    let result = run_owned_checked(
        ledger,
        engine,
        input,
        &mut |_| canceled(),
        owner,
        Instant::now(),
        Some((submitted, &mut failure)),
    );
    (result, failure)
}
impl Report {
    fn new(input: &Input) -> Self {
        Self {
            status: Status::Refused,
            conversation: input.admission.plan.conversation,
            operation: input.admission.plan.operation,
            draft: None,
            failure: None,
            local_invocations: 0,
            confirmed_stage_results: 0,
            admitted: false,
            unobserved_publication: false,
            remote_cost_unknown: false,
        }
    }
}
pub(super) fn final_stop(canceled: bool, elapsed: Duration) -> Option<Failure> {
    if canceled {
        Some(Failure::Canceled)
    } else if elapsed >= Duration::from_secs(600) {
        Some(Failure::Deadline)
    } else {
        None
    }
}
pub(crate) fn run_owned<E: LLMEngine>(
    ledger: &Ledger,
    engine: &mut E,
    input: Input,
    canceled: &mut dyn FnMut() -> bool,
    owner: &super::super::Owner<'_>,
    started: Instant,
) -> Completed {
    run_owned_checked(
        ledger,
        engine,
        input,
        &mut |_| canceled(),
        owner,
        started,
        None,
    )
}
fn run_owned_checked<E: LLMEngine>(
    ledger: &Ledger,
    engine: &mut E,
    input: Input,
    stopped: &mut dyn FnMut(Check) -> bool,
    owner: &super::super::Owner<'_>,
    started: Instant,
    submitted: Option<(
        &crate::conversation::SubmittedUser,
        &mut Option<crate::conversation::notebook::NotebookStopped>,
    )>,
) -> Completed {
    let mut report = Report::new(&input);
    if !std::ptr::eq(owner.0, ledger.store().as_ref()) {
        report.failure = Some(Failure::InvalidOwner);
        return Completed {
            report,
            finalized: None,
        };
    }
    if input.admission.plan != input.payloads.plan {
        report.failure = Some(Failure::InvalidInput);
        return Completed {
            report,
            finalized: None,
        };
    }
    let result = (|| -> Result<Option<NotebookFinalized>> {
        if stopped(Check::Boundary) {
            report.status = Status::Canceled;
            report.failure = Some(Failure::Canceled);
            return Ok(None);
        }
        let Input {
            admission,
            payloads,
        } = input;
        let Some(cursor) =
            ledger.admit_notebook_input(admission, submitted.as_ref().map(|(user, _)| *user))?
        else {
            report.status = Status::Historical;
            return Ok(None);
        };
        report.admitted = true;
        let mut runner = Runner {
            ledger,
            engine: &mut *engine,
            stopped: &mut *stopped,
            report: &mut report,
            started,
            submitted_failure: submitted.map(|(user, failure)| (user.turn().id, failure)),
        };
        let Some(cursor) = run_sequence(
            cursor,
            &payloads,
            NotebookRunCursor::map_outputs,
            |cursor, kind, ordinal, parts, images| {
                runner.step(cursor, kind, ordinal, parts, images)
            },
        )?
        else {
            return Ok(None);
        };
        if let Some(failure) = final_stop(stopped(Check::Boundary), started.elapsed()) {
            report.status = Status::Canceled;
            report.failure = Some(failure);
            return Ok(None);
        }
        let Some((_, finalized)) = ledger.finalize_notebook_granted(cursor)? else {
            report.status = Status::Uncertain;
            report.unobserved_publication = true;
            return Ok(None);
        };
        if let Some(failure) = final_stop(stopped(Check::Boundary), started.elapsed()) {
            report.status = Status::Canceled;
            report.failure = Some(failure);
            report.draft = Some(finalized.draft().record_id);
            return Ok(None);
        }
        report.status = Status::Generated;
        report.draft = Some(finalized.draft().record_id);
        Ok(Some(finalized))
    })();
    match result {
        Ok(finalized) => Completed { report, finalized },
        Err(_) => {
            report.status = Status::Stale;
            report.failure = Some(Failure::Storage);
            report.unobserved_publication = true;
            report.remote_cost_unknown |= report.local_invocations > 0;
            Completed {
                report,
                finalized: None,
            }
        }
    }
}
pub(super) fn run_sequence<C>(
    mut cursor: C,
    payloads: &FrozenNotebookPayloads,
    outputs: impl FnOnce(&C) -> Result<Vec<NotebookMapOutput>>,
    mut step: impl FnMut(C, NotebookStageKind, usize, &[String], &[String]) -> Result<Option<C>>,
) -> Result<Option<C>> {
    for ordinal in 0..payloads.plan.chunks.len() {
        let Some(next) = step(
            cursor,
            NotebookStageKind::Map,
            ordinal,
            payloads.map_parts(ordinal)?,
            &[],
        )?
        else {
            return Ok(None);
        };
        cursor = next;
    }
    let parts = payloads.reducer_parts(&outputs(&cursor)?)?;
    step(
        cursor,
        NotebookStageKind::Reduce,
        0,
        &parts,
        &payloads.reducer_images.attachments,
    )
}

struct Runner<'a, E> {
    ledger: &'a Ledger,
    engine: &'a mut E,
    stopped: &'a mut dyn FnMut(Check) -> bool,
    report: &'a mut Report,
    started: Instant,
    submitted_failure: Option<(
        Uuid,
        &'a mut Option<crate::conversation::notebook::NotebookStopped>,
    )>,
}
impl<E: LLMEngine> Runner<'_, E> {
    fn step(
        &mut self,
        cursor: NotebookRunCursor,
        kind: NotebookStageKind,
        ordinal: usize,
        parts: &[String],
        images: &[String],
    ) -> Result<Option<NotebookRunCursor>> {
        let revision = match kind {
            NotebookStageKind::Map => MAP_PROMPT,
            NotebookStageKind::Reduce => REDUCE_PROMPT,
        };
        let input_digest = notebook_input_digest(revision, parts)?;
        let Some(prepared) =
            self.ledger
                .prepare_notebook_stage(cursor, kind, ordinal, input_digest.clone())?
        else {
            self.report.status = Status::Uncertain;
            self.report.unobserved_publication = true;
            return Ok(None);
        };
        ensure!(
            prepared.input_digest()? == input_digest,
            "notebook prepared input changed"
        );
        let stage_started = Instant::now();
        let mut stop = None;
        let mut invoked = false;
        let response = {
            let ledger = self.ledger;
            let stopped = &mut *self.stopped;
            let started = self.started;
            let mut check = |kind| -> Result<()> {
                if stopped(kind) {
                    stop = Some(Failure::Canceled);
                    anyhow::bail!("notebook canceled")
                }
                if started.elapsed() >= Duration::from_secs(600)
                    || stage_started.elapsed() >= Duration::from_secs(95)
                {
                    stop = Some(Failure::Deadline);
                    anyhow::bail!("notebook deadline")
                }
                if !ledger.notebook_stage_current(&prepared).unwrap_or(false) {
                    stop = Some(Failure::Stale);
                    anyhow::bail!("notebook state changed")
                }
                Ok(())
            };
            let content = super::super::Content(&mut *self.engine);
            content.0.clear_content();
            if check(Check::Boundary).is_err() {
                None
            } else {
                for part in parts {
                    content.0.add_text_content(part);
                }
                for image in images {
                    content.0.add_image_content(image);
                }
                invoked = true;
                self.report.local_invocations += 1;
                let response = content
                    .0
                    .execute_with_progress(&mut || check(Check::Progress));
                let _ = check(Check::Boundary);
                Some(response)
            }
        };
        let (result, status, reported) =
            classify_result(kind, response.as_ref(), stop, invoked, self.report)?;
        let failed_user = self
            .submitted_failure
            .as_ref()
            .filter(|_| status == Status::Failed)
            .map(|(user, _)| *user);
        let (publication, failure) =
            self.ledger
                .finish_notebook_stage_receiving(prepared, result, failed_user)?;
        if let Some((_, stopped)) = self.submitted_failure.as_mut() {
            **stopped = failure;
        }
        match publication {
            NotebookStagePublication::Generated(cursor) => {
                self.report.confirmed_stage_results += 1;
                Ok(Some(*cursor))
            }
            NotebookStagePublication::Stopped => {
                self.report.confirmed_stage_results += 1;
                self.report.status = status;
                self.report.failure = reported;
                Ok(None)
            }
            NotebookStagePublication::Unobserved => {
                self.report.status = Status::Uncertain;
                self.report.unobserved_publication = true;
                self.report.remote_cost_unknown |= invoked;
                Ok(None)
            }
        }
    }
}

pub(super) fn classify_result(
    kind: NotebookStageKind,
    response: Option<&Result<String>>,
    stop: Option<Failure>,
    invoked: bool,
    report: &mut Report,
) -> Result<(NotebookResult, Status, Option<Failure>)> {
    let body = response.and_then(|result| result.as_ref().ok());
    let retained = body
        .filter(|text| match kind {
            NotebookStageKind::Map => {
                serde_json::to_vec(text).is_ok_and(|bytes| bytes.len() <= MAX_MAP_REPLY)
            }
            NotebookStageKind::Reduce => text.len() <= super::super::MAX_DRAFT,
        })
        .cloned();
    let observed_output_digest = body.map(|body| digest(body.as_bytes()));
    let observed_output_bytes = body.map(|body| body.len() as u64);
    let (outcome, output, failure, status, reported) = if let Some(stop) = stop {
        report.remote_cost_unknown |= invoked;
        let (outcome, failure, status) = match stop {
            Failure::Canceled => (
                NotebookStageOutcome::Canceled,
                NotebookFailure::Canceled,
                Status::Canceled,
            ),
            Failure::Deadline => (
                NotebookStageOutcome::Canceled,
                NotebookFailure::Deadline,
                Status::Canceled,
            ),
            Failure::Storage => (
                NotebookStageOutcome::Uncertain,
                NotebookFailure::PublicationUnknown,
                Status::Uncertain,
            ),
            _ => (
                NotebookStageOutcome::Uncertain,
                NotebookFailure::PublicationUnknown,
                Status::Stale,
            ),
        };
        (outcome, retained, Some(failure), status, Some(stop))
    } else if let Some(body) = body {
        let valid = match kind {
            NotebookStageKind::Map => {
                !body.trim().is_empty()
                    && !body.contains('\0')
                    && serde_json::to_vec(body)?.len() <= MAX_MAP_REPLY
            }
            NotebookStageKind::Reduce => super::super::parse_draft(body).is_ok(),
        };
        if valid {
            (
                NotebookStageOutcome::Generated,
                retained,
                None,
                Status::Generated,
                None,
            )
        } else {
            (
                NotebookStageOutcome::Failed,
                retained,
                Some(NotebookFailure::InvalidOutput),
                Status::Failed,
                Some(Failure::Output),
            )
        }
    } else {
        report.remote_cost_unknown |= invoked;
        (
            NotebookStageOutcome::Failed,
            None,
            Some(NotebookFailure::Provider),
            Status::Failed,
            Some(Failure::Provider),
        )
    };
    Ok((
        NotebookResult {
            outcome,
            invoked,
            output,
            observed_output_digest,
            observed_output_bytes,
            failure,
        },
        status,
        reported,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        config::Personalization,
        conversation::{ArchivedNormalizedSource, ExpectedHeads, Mode, Outcome, Role, Turn},
        retrieval::{NormalizedDocument, SourceFormat, SourceUnit},
        storage::{Fault, Namespace, Store, StorePaths},
    };
    use std::{
        path::PathBuf,
        sync::{
            atomic::{AtomicBool, Ordering},
            Arc,
        },
    };
    struct Fixture(PathBuf);
    impl Fixture {
        fn new() -> Self {
            Self(std::env::temp_dir().join(format!("notebook-runner-{}", Uuid::new_v4())))
        }
        fn paths(&self) -> StorePaths {
            StorePaths {
                data: self.0.join("data"),
                cache: self.0.join("cache"),
                credentials: self.0.join("credentials"),
            }
        }
    }
    impl Drop for Fixture {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }
    fn input(ledger: &Ledger) -> Input {
        input_with_text(ledger, "Force = 10 N.".into(), 2)
    }
    fn input_with_text(ledger: &Ledger, text: String, max_model_calls: usize) -> Input {
        let conversation = Uuid::new_v4();
        let operation = Uuid::new_v4();
        ledger.create(conversation, Uuid::new_v4(), 0).unwrap();
        let document = NormalizedDocument {
            document: Uuid::new_v4(),
            format: SourceFormat::Notebook,
            source_sha256: "a".repeat(64),
            extractor_revision: "runner-fixture-v1".into(),
            units: vec![SourceUnit {
                page: Some(1),
                section: None,
                text,
            }],
        };
        let bytes = serde_json::to_vec(&document).unwrap();
        let source = ValidatedNotebook::from_bytes(&bytes, &digest(&bytes)).unwrap();
        let user_id = Uuid::new_v5(
            &Uuid::NAMESPACE_URL,
            format!("urn:rmb:writer:v1:{operation}:user").as_bytes(),
        );
        let archive = ArchivedNormalizedSource::from_notebook(
            conversation,
            user_id,
            &source,
            TextScope::SuppliedNotebook,
            None,
        )
        .unwrap();
        let preference = Personalization::default().snapshot().unwrap();
        let payloads = FrozenNotebookPayloads::new(
            &source,
            &archive,
            PayloadContext {
                operation,
                request: "Generate study notes",
                personalization: &preference,
                history: &[],
                history_range: None,
                prior: None,
                max_model_calls,
            },
        )
        .unwrap();
        let user = Turn {
            id: user_id,
            conversation,
            exchange: operation,
            sequence: 0,
            role: Role::User,
            mode: Mode::Writer,
            outcome: Outcome::Interpreted,
            text: Some(payloads.plan.request.clone()),
            sources: vec![archive.id],
            correction_of: None,
            created_ms: 0,
            updated_ms: 0,
            completion: None,
        };
        let expected: ExpectedHeads = ledger
            .expected(Namespace::Conversation, conversation)
            .unwrap();
        Input {
            admission: NotebookAdmission {
                plan: payloads.plan.clone(),
                archive,
                canonical: source.canonical_bytes().to_vec(),
                user,
                expected,
                guards: vec![],
            },
            payloads,
        }
    }
    struct Model {
        store: Arc<Store>,
        calls: usize,
        parts: Vec<String>,
        lost_result: Option<usize>,
        bad_output: bool,
        bad_reduce: bool,
        reduce_at: usize,
        cancel: Option<Arc<AtomicBool>>,
    }
    impl LLMEngine for Model {
        fn add_text_content(&mut self, text: &str) {
            self.parts.push(text.into());
        }
        fn add_image_content(&mut self, _: &str) {
            panic!("notebook runner is text-only")
        }
        fn clear_content(&mut self) {
            self.parts.clear();
        }
        fn execute(&mut self) -> Result<String> {
            assert!(self.store.writer_active.load(Ordering::Acquire));
            assert!(self.parts.len() >= 2);
            self.calls += 1;
            if self.lost_result == Some(self.calls) {
                self.store.set_fault(Fault::AfterCommit).unwrap();
            }
            if let Some(cancel) = &self.cancel {
                cancel.store(true, Ordering::Release);
            }
            Ok(if self.bad_output {
                "x".repeat(MAX_MAP_REPLY + 1)
            } else if self.bad_reduce && self.calls == 2 {
                "Bounded but invalid reduction: Force = 10 N.".into()
            } else if self.calls < self.reduce_at {
                "Force = 10 N. (page 1).".into()
            } else {
                "# Force\n\nForce = 10 N. (page 1).".into()
            })
        }
    }
    fn model(store: Arc<Store>) -> Model {
        Model {
            store,
            calls: 0,
            parts: vec![],
            lost_result: None,
            bad_output: false,
            bad_reduce: false,
            reduce_at: 2,
            cancel: None,
        }
    }
    #[test]
    fn production_runner_owns_all_calls_records_final_and_replays_with_no_engine_entry() {
        let f = Fixture::new();
        let store = Arc::new(Store::prepare_notebook(f.paths()).unwrap());
        let ledger = Ledger::new(store.clone());
        let input = input(&ledger);
        let replay = input.clone();
        let mut model = model(store.clone());
        let result = run(&ledger, &mut model, input, &mut || false);
        assert_eq!(result.report.status, Status::Generated);
        assert_eq!(model.calls, 2);
        assert_eq!(result.report.local_invocations, 2);
        assert_eq!(result.report.confirmed_stage_results, 2);
        let finalized = result.finalized.unwrap();
        assert!(finalized.is_for_store(&store));
        assert_eq!(
            store
                .value(Namespace::Conversation, finalized.root().record_id)
                .unwrap()
                .unwrap()
                .revision_id,
            finalized.root().revision_id
        );
        assert!(model.parts.is_empty());
        assert!(!store.writer_active.load(Ordering::Acquire));
        let result = run(&ledger, &mut model, replay, &mut || false);
        assert_eq!(result.report.status, Status::Historical);
        assert_eq!(result.report.local_invocations, 0);
        assert_eq!(model.calls, 2);
        assert!(result.finalized.is_none());
        let foreign = Fixture::new();
        let foreign_store = Store::prepare_notebook(foreign.paths()).unwrap();
        assert!(!finalized.is_for_store(&foreign_store));
        drop(foreign_store);
        drop(model);
        drop(ledger);
        drop(store);
        assert!(
            Store::open(f.paths()).is_err(),
            "fresh witness must retain its originating live lease"
        );
        drop(finalized);
        drop(Store::open(f.paths()).unwrap());
    }
    #[test]
    fn lost_map_or_reducer_result_ack_stops_before_next_call_or_final_grant() {
        for fault in [1, 2] {
            let f = Fixture::new();
            let store = Arc::new(Store::prepare_notebook(f.paths()).unwrap());
            let ledger = Ledger::new(store.clone());
            let input = input(&ledger);
            let replay = input.clone();
            let mut model = model(store.clone());
            model.lost_result = Some(fault);
            let result = run(&ledger, &mut model, input, &mut || false);
            assert_eq!(result.report.status, Status::Uncertain);
            assert_eq!(model.calls, fault);
            assert_eq!(result.report.confirmed_stage_results, fault - 1);
            assert!(result.report.unobserved_publication);
            assert!(result.finalized.is_none());
            assert!(model.parts.is_empty());
            let result = run(&ledger, &mut model, replay, &mut || false);
            assert_eq!(result.report.local_invocations, 0);
            assert_eq!(model.calls, fault);
        }
    }
    #[test]
    fn invalid_reply_or_post_response_cancellation_is_durably_stopped_without_reduction() {
        for canceled in [false, true] {
            let f = Fixture::new();
            let store = Arc::new(Store::prepare_notebook(f.paths()).unwrap());
            let ledger = Ledger::new(store.clone());
            let input = input(&ledger);
            let mut model = model(store.clone());
            model.bad_output = !canceled;
            let flag = Arc::new(AtomicBool::new(false));
            if canceled {
                model.cancel = Some(flag.clone());
            }
            let result = run(&ledger, &mut model, input, &mut || {
                flag.load(Ordering::Acquire)
            });
            assert_eq!(model.calls, 1);
            assert_eq!(result.report.confirmed_stage_results, 1);
            assert_eq!(
                result.report.status,
                if canceled {
                    Status::Canceled
                } else {
                    Status::Failed
                }
            );
            assert!(result.finalized.is_none());
            assert!(model.parts.is_empty());
        }
    }
    #[test]
    fn deterministic_pre_admission_mismatch_refuses_without_publication_or_engine_uncertainty() {
        let f = Fixture::new();
        let store = Arc::new(Store::prepare_notebook(f.paths()).unwrap());
        let ledger = Ledger::new(store.clone());
        let mut input = input(&ledger);
        let original = input.clone();
        let before = store.manifests().unwrap().len();
        input.admission.plan.request.push('!');
        let mut model = model(store.clone());
        let result = run(&ledger, &mut model, input, &mut || false);
        assert_eq!(result.report.status, Status::Refused);
        assert_eq!(result.report.failure, Some(Failure::InvalidInput));
        assert!(
            !result.report.unobserved_publication
                && !result.report.admitted
                && !result.report.remote_cost_unknown
        );
        assert_eq!(result.report.local_invocations, 0);
        assert_eq!(model.calls, 0);
        assert_eq!(store.manifests().unwrap().len(), before);
        let foreign = Fixture::new();
        let foreign_store = Store::prepare_notebook(foreign.paths()).unwrap();
        let owner = super::super::super::Owner::acquire(&foreign_store).unwrap();
        let result = run_owned(
            &ledger,
            &mut model,
            original,
            &mut || false,
            &owner,
            Instant::now(),
        );
        assert_eq!(result.report.status, Status::Refused);
        assert_eq!(result.report.failure, Some(Failure::InvalidOwner));
        assert!(!result.report.unobserved_publication);
        assert_eq!(model.calls, 0);
        assert_eq!(store.manifests().unwrap().len(), before);
    }
    #[test]
    fn final_guard_distinguishes_user_cancellation_and_inclusive_deadline_boundary() {
        assert_eq!(final_stop(false, Duration::from_secs(599)), None);
        assert_eq!(
            final_stop(false, Duration::from_secs(600)),
            Some(Failure::Deadline)
        );
        assert_eq!(
            final_stop(true, Duration::from_secs(599)),
            Some(Failure::Canceled)
        );
    }
    #[test]
    fn zero_engine_entries_and_confirmed_durable_no_call_are_separate_observations() {
        for after_admission in [false, true] {
            let f = Fixture::new();
            let store = Arc::new(Store::prepare_notebook(f.paths()).unwrap());
            let ledger = Ledger::new(store.clone());
            let input = input(&ledger);
            let mut model = model(store);
            let mut checks = 0;
            let result = run(&ledger, &mut model, input, &mut || {
                checks += 1;
                !after_admission || checks > 1
            });
            assert_eq!(result.report.status, Status::Canceled);
            assert_eq!(model.calls, 0);
            assert_eq!(result.report.local_invocations, 0);
            assert_eq!(result.report.admitted, after_admission);
            assert_eq!(
                result.report.confirmed_stage_results,
                usize::from(after_admission)
            );
            assert!(!result.report.unobserved_publication);
            assert!(result.finalized.is_none());
        }
    }
    #[test]
    fn final_publication_lost_ack_or_post_commit_cancel_never_grants_automatic_export() {
        for lose_ack in [false, true] {
            let f = Fixture::new();
            let store = Arc::new(Store::prepare_notebook(f.paths()).unwrap());
            let ledger = Ledger::new(store.clone());
            let input = input(&ledger);
            let conversation = input.admission.plan.conversation;
            let replay = input.clone();
            let mut model = model(store.clone());
            let mut injected = false;
            let result = run(&ledger, &mut model, input, &mut || {
                let records = ledger.inspect(conversation, false).unwrap();
                if lose_ack && !injected && records.iter().any(|r|matches!(r,crate::conversation::Record::NotebookStage(stage)
                    if stage.kind==NotebookStageKind::Reduce && stage.outcome==Some(NotebookStageOutcome::Generated))) {
                    store.set_fault(Fault::AfterCommit).unwrap();injected=true;
                }
                !lose_ack && records.iter().any(|r|matches!(r,crate::conversation::Record::Turn(turn) if turn.outcome==Outcome::Generated))
            });
            assert_eq!(
                result.report.status,
                if lose_ack {
                    Status::Uncertain
                } else {
                    Status::Canceled
                }
            );
            assert!(result.finalized.is_none());
            assert_eq!(model.calls, 2);
            assert_eq!(result.report.confirmed_stage_results, 2);
            assert_eq!(result.report.unobserved_publication, lose_ack);
            assert_eq!(ledger.inspect(conversation,false).unwrap().iter().filter(|r|matches!(r,crate::conversation::Record::Turn(t) if t.outcome==Outcome::Generated)).count(),1);
            let again = run(&ledger, &mut model, replay, &mut || false);
            assert_eq!(again.report.status, Status::Historical);
            assert_eq!(again.report.local_invocations, 0);
            assert_eq!(model.calls, 2);
            assert!(again.finalized.is_none());
        }
    }
    #[test]
    fn invalid_bounded_reducer_body_is_retained_as_failed_without_visible_proposal() {
        let f = Fixture::new();
        let store = Arc::new(Store::prepare_notebook(f.paths()).unwrap());
        let ledger = Ledger::new(store.clone());
        let input = input(&ledger);
        let conversation = input.admission.plan.conversation;
        let mut model = model(store);
        model.bad_reduce = true;
        let result = run(&ledger, &mut model, input, &mut || false);
        assert_eq!(result.report.status, Status::Failed);
        assert_eq!(result.report.failure, Some(Failure::Output));
        assert_eq!(model.calls, 2);
        assert!(result.finalized.is_none());
        let records = ledger.inspect(conversation, false).unwrap();
        assert!(records.iter().any(|r|matches!(r,crate::conversation::Record::NotebookStage(stage) if stage.kind==NotebookStageKind::Reduce
            && stage.outcome==Some(NotebookStageOutcome::Failed) && stage.output.as_deref()==Some("Bounded but invalid reduction: Force = 10 N."))));
        assert!(!records.iter().any(
            |r| matches!(r,crate::conversation::Record::Turn(t) if t.outcome==Outcome::Generated)
        ));
    }
    #[test]
    fn exact_maximum_selected_bytes_runs_all_eight_maps_and_one_reduction_through_store() {
        let f = Fixture::new();
        let store = Arc::new(Store::prepare_notebook(f.paths()).unwrap());
        let ledger = Ledger::new(store.clone());
        let mut text = "Force = 10 N. ".repeat(21_000);
        text.truncate(256 * 1024);
        assert_eq!(text.len(), 256 * 1024);
        let input = input_with_text(&ledger, text, 9);
        assert_eq!(input.admission.plan.chunks.len(), 8);
        let conversation = input.admission.plan.conversation;
        let mut model = model(store);
        model.reduce_at = 9;
        let result = run(&ledger, &mut model, input, &mut || false);
        assert_eq!(result.report.status, Status::Generated);
        assert_eq!(model.calls, 9);
        assert_eq!(result.report.local_invocations, 9);
        assert_eq!(result.report.confirmed_stage_results, 9);
        assert!(result.finalized.is_some());
        let records = ledger.inspect(conversation, false).unwrap();
        assert_eq!(records.iter().filter(|r|matches!(r,crate::conversation::Record::NotebookStage(stage) if stage.outcome==Some(NotebookStageOutcome::Generated))).count(),9);
        assert_eq!(
            records
                .iter()
                .filter(|r| matches!(r, crate::conversation::Record::Turn(_)))
                .count(),
            2
        );
        drop(result);
        drop(model);
        drop(ledger);
        let mut source = crate::storage::notebook_archive::ExportSource::open(f.paths()).unwrap();
        let prepared = source.prepare().unwrap();
        let destination = f.paths().data.parent().unwrap().join("archive");
        let (report, witness) = source.export(prepared, &destination).unwrap();
        assert!(report.complete_media);
        source.verify(&witness).unwrap();
        let (detached, _) =
            crate::storage::notebook_archive::Detached::inspect(&destination).unwrap();
        assert_eq!(report, detached);
    }
}
