//! Classify the current handwritten submission from the ordinary resident input.
use super::source_recognition::{
    parse_source_submission, routing_prompt, routing_with_reader_prompt, SourceIntent,
};
use super::{Dispatch, ModelContent, Orchestrator};
use crate::{
    conversation::{target, AttemptReason, ContextBudget, Outcome, ResidentSourceCapture},
    llm::LLMEngine,
    storage::Namespace,
    writer,
};
use anyhow::{ensure, Context, Result};

#[derive(Debug)]
pub(super) struct RefusedSubmission(pub(super) AttemptReason);

impl std::fmt::Display for RefusedSubmission {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(crate::conversation_feedback::describe_reason(&self.0, false).2)
    }
}

impl std::error::Error for RefusedSubmission {}

/// The last conversation revision owned by the failed Reader generation.
#[derive(Debug)]
pub(super) struct OpenedReaderFailureAt {
    pub(super) generation: crate::storage::Uuid,
    pub(super) root: crate::conversation::ExpectedHeads,
}

impl std::fmt::Display for OpenedReaderFailureAt {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("Opened Reader answer could not be finished")
    }
}

pub(super) struct OpenedRequest {
    pub(super) exchange: crate::storage::Uuid,
    pub(super) mode: crate::conversation::Mode,
    pub(super) request: Option<String>,
    pub(super) routing_source: Option<ResidentSourceCapture>,
}

impl<M: LLMEngine> Orchestrator<M> {
    pub(super) fn classify_source_submission(
        &mut self,
        capture: &ResidentSourceCapture,
        dispatch: &Dispatch<'_>,
        opened: Option<&mut OpenedRequest>,
        interpret_reader: bool,
    ) -> Result<(SourceIntent, Option<String>)> {
        dispatch.require_ledger(&self.ledger)?;
        let association = self
            .workflow
            .installed_source_association(&self.ledger, capture)?;
        let history = association
            .as_ref()
            .map(|binding| -> Result<_> {
                let conversation = binding.receipt().conversation;
                let root = self
                    .ledger
                    .expected(Namespace::Conversation, conversation)?;
                const HISTORY_BYTES: usize = 24 * 1024;
                let turns = self.ledger.recent_model_turns(
                    binding,
                    interpret_reader,
                    &ContextBudget {
                        max_text_bytes: HISTORY_BYTES,
                        max_turns: 6,
                        provider_token_limit: Some(HISTORY_BYTES),
                    },
                    |turns| {
                        Ok(turns
                            .iter()
                            .filter_map(|turn| turn.text.as_deref())
                            .map(str::len)
                            .sum())
                    },
                )?;
                let turns: Vec<_> = turns
                    .into_iter()
                    .map(|turn| (turn.sequence, turn.role, turn.mode, turn.text))
                    .collect();
                let history = (!turns.is_empty())
                    .then(|| serde_json::to_string(&turns))
                    .transpose()?;
                Ok((conversation, root, history))
            })
            .transpose()?;

        let png = capture.original_source_png();
        ensure!(
            !png.is_empty() && png.len() <= 8 * 1024 * 1024,
            "Invalid source submission image"
        );
        let owner = self
            .workflow
            .resident_source
            .as_mut()
            .context("Installed source owner unavailable")?;
        let deadline = if interpret_reader {
            owner.opened_request_deadline()?
        } else {
            owner.check_source_delivery(
                self.workflow
                    .service_health
                    .as_mut()
                    .context("Installed source health unavailable")?,
            )?
        };
        if self.workflow.opened_submission().is_none() {
            self.require_same_resident_source(deadline)?;
        }
        let progress = |workflow: &mut super::Workflow| {
            if interpret_reader {
                workflow.check_captured_reader_progress()
            } else {
                workflow.check_request_progress()
            }
        };

        let handwriting = if interpret_reader {
            self.handwriting.as_ref().map(|runtime| {
                runtime.capture(
                    self.ledger.store(),
                    &[crate::storage::digest(png)].into_iter().collect(),
                    &mut || {
                        progress(&mut self.workflow)
                            .map_err(|_| crate::handwriting::ContextFailure::Canceled)
                    },
                )
            })
        } else {
            None
        };
        if let Some(failure) = handwriting
            .as_ref()
            .and_then(|capture| capture.failure.as_ref())
        {
            use crate::handwriting::ContextFailure;
            match failure {
                ContextFailure::Canceled => {
                    progress(&mut self.workflow)?;
                    anyhow::bail!("Handwriting context capture canceled");
                }
                ContextFailure::Storage => anyhow::bail!("Handwriting context storage unavailable"),
                ContextFailure::Invalid
                | ContextFailure::Stale
                | ContextFailure::Conflict
                | ContextFailure::Unavailable => {
                    log::debug!(
                        "Optional Reader handwriting examples unavailable for shared submission"
                    );
                }
            }
        }
        let handwriting_context = handwriting
            .as_ref()
            .filter(|capture| capture.failure.is_none())
            .and_then(|capture| capture.context.as_deref());
        let destination = dispatch.config.export_destination();
        let prompt = if interpret_reader {
            let targets = self.ledger.store().source_target_generation()?.is_some();
            let mut reading = super::ordinary_pdf::analysis_prompt(true, targets, true);
            if targets {
                reading.push('\n');
                reading.push_str(crate::conversation::target::GEOMETRY_CONTRACT);
            }
            routing_with_reader_prompt(destination, &reading)
        } else {
            routing_prompt(destination)
        };
        let reply = {
            let model = ModelContent(&mut self.llm);
            model.0.clear_content();
            if let Some(context) = handwriting_context {
                use base64::{engine::general_purpose::STANDARD, Engine};
                let parts = crate::handwriting::runtime::researched_reader_payload(
                    &prompt,
                    false,
                    &[STANDARD.encode(png)],
                    context,
                )?;
                crate::handwriting::runtime::send_parts(model.0, &parts);
            } else {
                model.0.add_text_content(&prompt);
            }
            if let Some((_, _, Some(context))) = &history {
                model.0.add_text_content(context);
            }
            if handwriting_context.is_none() {
                model.0.add_png_content(png);
            }
            if let Some(request) = opened {
                request.routing_source = Some(capture.clone());
            }
            let workflow = std::cell::RefCell::new(&mut self.workflow);
            let check = || {
                super::super::resident_request::before(deadline, "Source submission expired")?;
                progress(&mut workflow.borrow_mut())?;
                if let Some((conversation, root, _)) = &history {
                    ensure!(
                        self.ledger
                            .expected(Namespace::Conversation, *conversation)?
                            == *root,
                        "Conversation changed during source submission"
                    );
                }
                Ok(())
            };
            let submit = |call: &mut dyn FnMut() -> Result<()>| {
                check()?;
                call()?;
                // The owned transport worker can start before the optional write.
                if interpret_reader {
                    workflow
                        .borrow_mut()
                        .show_title_during_recognition(&self.ledger)?;
                }
                Ok(())
            };
            super::super::conversation_dispatch::followup_research::once(&submit, |handoff| {
                model
                    .0
                    .execute_with_deadline(&mut || check(), handoff, deadline)
            })?
        };
        if let Some((conversation, root, _)) = &history {
            ensure!(
                self.ledger
                    .expected(Namespace::Conversation, *conversation)?
                    == *root,
                "Conversation changed during source submission"
            );
        }
        ensure!(reply.len() <= 8192, "Source intent result exceeds bound");
        let (mut intent, guidance) = parse_source_submission(&reply)?;
        if interpret_reader && matches!(intent, SourceIntent::Reader { .. }) {
            progress(&mut self.workflow)?;
        } else {
            self.require_same_resident_source(deadline)?;
        }
        match &mut intent {
            SourceIntent::WriterCurrentPage { request }
            | SourceIntent::WriterWholeNotebook { request }
            | SourceIntent::WriterExportCurrentPage { request, .. }
            | SourceIntent::WriterExportWholeNotebook { request, .. }
            | SourceIntent::ClarifyExport { request } => writer::validate_request(request)?,
            SourceIntent::WriterCircled {
                request, target, ..
            }
            | SourceIntent::WriterExportCircled {
                request, target, ..
            } => {
                writer::validate_request(request)?;
                let missing_target = || SourceIntent::MissingCircledTarget {
                    request: request.clone(),
                };
                let Ok(candidate) = target.clone().canonicalize() else {
                    return Ok((missing_target(), None));
                };
                if !matches!(candidate.understanding, target::Understanding::Interpreted)
                    || !candidate.geometry.as_ref().is_some_and(|geometry| {
                        geometry.components.len() == 1
                            && geometry.components[0].iter().all(|point| {
                                point
                                    .iter()
                                    .all(|edge| (1..target::geometry::SCALE).contains(edge))
                            })
                    })
                {
                    return Ok((missing_target(), None));
                }
                *target = candidate;
            }
            SourceIntent::Reader { .. }
            | SourceIntent::Unresolved
            | SourceIntent::MissingCircledTarget { .. } => {}
        }
        Ok((intent, guidance))
    }
    pub(super) fn present_opened_failure(
        &mut self,
        binding: &crate::conversation::HistoricalPageAssociation,
        opened: OpenedRequest,
        error: &anyhow::Error,
    ) -> Result<()> {
        use crate::{
            conversation::{OutcomeFact, Record, Role, Turn},
            conversation_feedback::{describe, opened_reply_id},
            storage::{Namespace, Uuid},
        };

        let foreground_lost = self
            .workflow
            .resident_source
            .as_ref()
            .is_some_and(|owner| owner.opened_foreground_interrupted());
        let canceled = self.workflow.request_canceled() && !self.workflow.runtime_failed();
        let outcome = if canceled {
            Outcome::Canceled
        } else {
            Outcome::Failed
        };
        let conversation = binding.receipt().conversation;
        let exchange = opened.exchange;
        let id = opened_reply_id(exchange);
        let failure = error.downcast_ref::<OpenedReaderFailureAt>();
        let mut expected = if let Some(failure) = failure {
            let (generation, heads) = self
                .ledger
                .store()
                .conditional_snapshot(Namespace::Conversation, conversation)?;
            if generation != failure.generation
                || !matches!(heads.as_slice(), [head] if failure.root.0.contains(&head.revision_id))
            {
                // A later Submit can advance the conversation while the old
                // worker stops. Its failure reply must stay off the new root.
                return Ok(());
            }
            failure.root.clone()
        } else {
            self.ledger
                .expected(Namespace::Conversation, conversation)?
        };
        let records = self.ledger.inspect(conversation, false)?;
        let turns: Vec<_> = records
            .iter()
            .filter_map(|record| match record {
                Record::Turn(turn) if turn.exchange == exchange => Some(turn),
                _ => None,
            })
            .collect();
        if turns.iter().any(|turn| turn.id == id) {
            return Ok(());
        }
        let fallback = OutcomeFact {
            id,
            conversation,
            turn: id,
            outcome: outcome.clone(),
            reason: if canceled {
                AttemptReason::Canceled
            } else {
                super::request_failure_reason(error)
            },
            settlement: None,
        };
        let existing = records.iter().find_map(|record| match record {
            Record::OutcomeFact(fact)
                if fact.outcome == outcome && turns.iter().any(|turn| turn.id == fact.turn) =>
            {
                Some(fact)
            }
            _ => None,
        });
        let message =
            if !canceled && error.is::<crate::workflow::resident_output::ReaderTextUnavailable>() {
                crate::conversation_feedback::SAVED_ANSWER_UNDISPLAYABLE
            } else {
                describe(existing.unwrap_or(&fallback))?
                    .context("terminal Buddy feedback unavailable")?
                    .text
            };
        let timestamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)?
            .as_millis()
            .try_into()?;
        let user = turns
            .iter()
            .rev()
            .find(|turn| turn.role == Role::User && turn.text.is_some())
            .or_else(|| turns.iter().find(|turn| turn.role == Role::User))
            .copied();
        let request = user
            .and_then(|turn| turn.text.as_deref())
            .or(opened.request.as_deref());
        let original = Turn {
            id: Uuid::new_v4(),
            conversation,
            exchange,
            sequence: 0,
            role: Role::User,
            mode: opened.mode,
            outcome: Outcome::Prepared,
            text: None,
            sources: vec![],
            correction_of: None,
            created_ms: timestamp,
            updated_ms: timestamp,
            completion: None,
        };
        // A refusal during routing happens before Reader or Writer saves its own user turn.
        let routed_user = if let (None, Some(source)) = (user, opened.routing_source.as_ref()) {
            if let Err(error) = self.ledger.prepare_resident_historical(
                Uuid::new_v4(),
                expected.clone(),
                original.clone(),
                Uuid::new_v4(),
                source,
            ) {
                log::warn!("Could not retain the routed source for this request: {error:#}");
            }
            // Preparation can publish before readback fails. Honor the turn actually stored.
            expected = self
                .ledger
                .expected(Namespace::Conversation, conversation)?;
            self.ledger
                .store()
                .value(Namespace::Conversation, original.id)?
                .map(|value| match crate::conversation::Ledger::decode(&value)? {
                    Record::Turn(turn) => Ok(turn),
                    _ => anyhow::bail!("Expected the routed user turn"),
                })
                .transpose()?
        } else {
            None
        };
        if let Some(user) = user.or(routed_user.as_ref()) {
            if user.outcome == Outcome::Prepared {
                if let Some(request) = request {
                    let interpreted = Turn {
                        outcome: Outcome::Interpreted,
                        text: Some(request.to_owned()),
                        updated_ms: timestamp,
                        ..user.clone()
                    };
                    self.ledger.advance(
                        Uuid::new_v4(),
                        expected,
                        self.ledger.expected(Namespace::Conversation, user.id)?,
                        interpreted,
                    )?;
                    expected = self
                        .ledger
                        .expected(Namespace::Conversation, conversation)?;
                }
            }
        } else {
            let mut user = original.clone();
            if let Some(request) = request {
                user.outcome = Outcome::Interpreted;
                user.text = Some(request.to_owned());
            }
            self.ledger.append(Uuid::new_v4(), expected, user, vec![])?;
            expected = self
                .ledger
                .expected(Namespace::Conversation, conversation)?;
        }
        let feedback = self.ledger.append(
            Uuid::new_v4(),
            expected,
            Turn {
                id,
                role: Role::Assistant,
                outcome,
                text: Some(message.to_owned()),
                ..original
            },
            vec![],
        )?;
        if !canceled
            && !foreground_lost
            && !self.workflow.runtime_failed()
            && !self
                .workflow
                .resident_source
                .as_ref()
                .is_some_and(|owner| owner.opened_render_started())
        {
            use crate::workflow::resident_output::{
                format_answer_after_question, format_exchange, ResidentOutputOutcome,
                ResidentOutputText,
            };

            let shown = self
                .workflow
                .resident_source
                .as_ref()
                .and_then(|owner| owner.displayed_reader_question());
            if shown.is_some() && shown != request {
                return Ok(());
            }
            let reply = if shown.is_some() {
                format_answer_after_question(message)
            } else {
                format!("A: {message}\n")
            };
            let output = request
                .filter(|_| shown.is_none())
                .map(|request| format_exchange(request, message));
            let mut render = |body: &str| {
                self.workflow.render_resident_answer(
                    &self.ledger,
                    conversation,
                    ResidentOutputText::Plain(body),
                    Some(binding),
                    &mut || {
                        if let Some(failure) = failure {
                            self.ledger.store().with_current_heads(
                                failure.generation,
                                Namespace::Conversation,
                                [(conversation, feedback.historical.applied_root_revision)],
                                || (),
                            )?;
                        }
                        Ok(())
                    },
                )
            };
            let result = match output.as_deref() {
                Some(full) => match render(full) {
                    Ok(ResidentOutputOutcome::Unavailable) => render(&reply),
                    result => result,
                },
                None => render(&reply),
            };
            if !matches!(result, Ok(ResidentOutputOutcome::SubmittedUnverified)) {
                log::warn!("Buddy failure reply remains in conversation history: {result:?}");
            }
        }
        Ok(())
    }
}
