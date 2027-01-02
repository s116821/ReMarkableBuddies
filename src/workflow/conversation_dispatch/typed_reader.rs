use super::{identifies_page_revision, same_page_visit, Dispatch, OutputPage, RequestScope};
use crate::{
    conversation::{
        AttemptReason, ExpectedHeads, HistoricalPageAssociationInspection, Ledger, Mode, Outcome,
        ReaderPrewrite, Record, Role, SourceObservation, SubmittedUser, Turn,
    },
    device::native_page::NoOpenDocument,
    storage::{Namespace, Uuid},
    workflow::exchange_history::{
        verify_edit_result, Edit, EditAction, Effect, PageState, PresentedExchange, PresentedTurn,
        SubmittedReaderPage, VerifiedEdit,
    },
    writer, LLMEngine,
};
use anyhow::{bail, ensure, Context, Result};
use std::time::{Duration, Instant};
pub(super) mod reviewed_note;

/// Whether the original conversation page confirmed an answer write.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TypedReplyDelivery {
    Confirmed,
    AwaitingPage,
}

impl Dispatch<'_> {
    /// Receive a freshly saved composer turn and present its reply on its bound page.
    /// The caller owns the actual Submit event and clearing the input field.
    pub fn answer_typed_followup(
        &mut self,
        ledger: &Ledger,
        engine: &mut dyn LLMEngine,
        submitted: SubmittedUser,
        source: SourceObservation,
        page: &mut impl SubmittedReaderPage,
    ) -> Result<TypedReplyDelivery> {
        let accepted = super::AcceptedTyped {
            preference: self.config.request_personalization()?,
            user: submitted,
        };
        self.answer_accepted_followup(ledger, engine, accepted, source, page)
    }

    pub(in crate::workflow) fn answer_accepted_followup(
        &mut self,
        ledger: &Ledger,
        engine: &mut dyn LLMEngine,
        accepted: super::AcceptedTyped,
        source: SourceObservation,
        page: &mut impl SubmittedReaderPage,
    ) -> Result<TypedReplyDelivery> {
        self.require_ledger(ledger)?;
        let super::AcceptedTyped {
            user: submitted,
            preference,
        } = accepted;
        let user = submitted.turn();
        SubmittedUser::require_reader(user)?;
        ensure!(
            user.id == writer::stage(user.exchange, "composer-user"),
            "composer submission required"
        );
        submitted.check_current(ledger)?;
        let text = user.text.as_deref().context("submitted request missing")?;
        ensure!(
            self.admits(Mode::Writer, false) || self.admits(Mode::Reader, false),
            "no enabled buddy"
        );
        let mut scope = RequestScope {
            conversation: user.conversation,
            operation: user.exchange,
            root: submitted.prior_root().clone(),
            source,
        };
        let composer_bound = submitted.composer_visit().is_some();
        ensure!(
            composer_bound || self.admits(Mode::Reader, false),
            "Reader disabled"
        );
        let observed = page.observe_source();
        if let (true, Ok(current)) = (composer_bound, &observed) {
            // The editor binds the draft to its page. Adopt a new notebook order
            // only when every other part of the observation still matches.
            let reordered = SourceObservation {
                order_revision: current.order_revision.clone(),
                ..scope.source.clone()
            };
            if &reordered == current {
                scope.source = reordered;
            }
        }
        let before = if scope.submitted_page_changed(&submitted, observed)? {
            None
        } else {
            match scope.submitted_foreground(composer_bound, page.observe())? {
                Some(before) if before.matches_source(&scope.source) => Some(before),
                None => None,
                _ if scope.submitted_page_changed(&submitted, page.observe_source())? => None,
                _ => bail!("composer page changed"),
            }
        };
        let HistoricalPageAssociationInspection::HistoricalCandidate(binding) = ledger
            .inspect_page_association(
                user.conversation,
                scope.source.document,
                scope.source.page,
            )?
        else {
            bail!("composer page does not belong to this conversation")
        };
        let (saved_root, saved_user) = submitted.heads();
        ensure!(
            saved_root.0.contains(&binding.root_revision()),
            "submitted conversation changed"
        );
        let binding_head = (
            Ledger::binding_id(scope.source.document, scope.source.page),
            binding.binding_revision(),
        );
        let user_head = (user.id, submitted.turn_revision());
        let generation = submitted.generation();
        let operation = user.exchange;
        let deadline = Instant::now() + Duration::from_secs(90);
        let shown = if let Some(before) = before {
            let question = PresentedTurn {
                id: user.id,
                revision: user_head.1,
                text: text.to_owned(),
                about: None,
            };
            let shown = if let Some(index) = before
                .content
                .exchanges
                .iter()
                .position(|exchange| exchange.id == operation)
            {
                ensure!(
                    index == 0
                        && before.content.exchanges[0].turns.as_slice() == [question]
                        && !before.content.exchanges[1..]
                            .iter()
                            .any(|exchange| exchange.id == operation),
                    "submitted exchange already differs on the page"
                );
                before
            } else {
                let mut expected = before.content.clone();
                expected.exchanges.insert(
                    0,
                    PresentedExchange {
                        id: operation,
                        turns: vec![question],
                    },
                );
                let edit = Edit {
                    operation: writer::stage(operation, "composer-present-user"),
                    action: EditAction::PresentUser,
                    before,
                    expected,
                };
                let displayed = apply_edit(
                    ledger,
                    generation,
                    [
                        (user.conversation, binding.root_revision()),
                        binding_head,
                        user_head,
                    ],
                    page,
                    &edit,
                )?;
                let (shown, _) = displayed
                    .map_err(|failure| failure.record(ledger, &saved_root, &saved_user, user))?;
                *shown
            };
            let current = scope
                .submitted_foreground(composer_bound, page.observe_source())
                .map_err(|error| {
                    PageFailure::Unconfirmed(error).record(ledger, &saved_root, &saved_user, user)
                })?;
            if let Some(current) = current {
                if same_page_visit(&scope.source, &current)
                    && current.evidence_procedure == scope.source.evidence_procedure
                    && shown.matches_source(&current)
                {
                    scope.source = current;
                } else if !scope.confirms_foreground_change(composer_bound, &current) {
                    return Err(PageFailure::Unconfirmed(anyhow::anyhow!(
                        "submitted question lost its page confirmation"
                    ))
                    .record(ledger, &saved_root, &saved_user, user));
                }
            }
            Some(shown)
        } else {
            None
        };

        #[cfg(all(target_os = "linux", feature = "installed-resident-output"))]
        if composer_bound && writer::is_reviewed_save_command(text) {
            return reviewed_note::save(
                self,
                ledger,
                &scope,
                &submitted,
                binding_head,
                shown,
                page,
            );
        }

        let prior_page = shown.as_ref();
        #[cfg(all(target_os = "linux", feature = "installed-resident-output"))]
        let cleared = if composer_bound && prior_page.is_none() {
            page.cleared_page()
                .filter(|state| state.matches_source(&scope.source))
                .cloned()
        } else {
            None
        };
        #[cfg(all(target_os = "linux", feature = "installed-resident-output"))]
        let prior_page = prior_page.or(cleared.as_ref());
        let received = self.receive_reader(
            ledger,
            engine,
            super::ReaderInput::Submitted {
                submission: Box::new(submitted),
                preference: Some(preference),
                route_composer: composer_bound,
                prior_page,
            },
            None,
            &scope,
            &mut || page.observe_answer_progress(ledger, &binding),
        );
        // Both a generated answer and a saved failure advance the root while
        // the input line still belongs to the verified question.
        let reply_root = match &received {
            Ok(super::ReceivedReply::Reader(output)) => output.root.0.first().copied(),
            Err(error) => {
                if let (Some(saved), Some(_)) = (error.downcast_ref::<SavedCancellation>(), &shown)
                {
                    // A cancellation owns no reply or queued Submit. Recover
                    // only the saved question before retiring the listener.
                    page.remember_canceled_question(ledger, &binding, saved.0);
                }
                error
                    .downcast_ref::<SavedReaderFeedback>()
                    .map(|saved| saved.root)
            }
            _ => None,
        };
        let queued = reply_root.map_or(Ok(()), |root| {
            page.check_queued_submit(ledger, &binding, root)
        });
        page.finish_answer_progress();
        queued?;
        let received = match received {
            Ok(super::ReceivedReply::Reader(output)) => Ok(*output),
            Ok(super::ReceivedReply::Draft(writer)) => {
                let super::RoutedDraft {
                    submission,
                    history,
                    preference,
                    note,
                } = *writer;
                let reply = writer::run_submitted(
                    ledger,
                    engine,
                    (&submission, note),
                    history,
                    writer::SubmittedSettings {
                        personalization: &preference,
                        memory: self.memory.as_deref(),
                        #[cfg(target_os = "linux")]
                        region: self.regional_writer_settings().ok(),
                        #[cfg(not(target_os = "linux"))]
                        region: None,
                    },
                    deadline,
                    &mut || {
                        scope
                            .submitted_page_changed(&submission, page.observe_source())
                            .is_err()
                    },
                )?;
                let failed = reply.failed;
                let delivery = scope.present_saved_reply(
                    ledger,
                    &submission,
                    binding_head,
                    shown,
                    reply,
                    page,
                )?;
                ensure!(!failed, "Submitted Writer could not generate a draft");
                return Ok(delivery);
            }
            Ok(super::ReceivedReply::Notice(notice)) => {
                let (submission, mode, text) = *notice;
                let reply = writer::SubmittedReply::notice(ledger, &submission, mode, text)?;
                scope.present_saved_reply(ledger, &submission, binding_head, shown, reply, page)?;
                bail!("{text}");
            }
            Err(error) => Err(error),
        };

        let mut pending = match received {
            Ok(answer) => answer,
            Err(error) => {
                let (Some(feedback), Some(shown)) =
                    (error.downcast_ref::<SavedReaderFeedback>(), shown)
                else {
                    return Err(error);
                };
                if !shown.matches_source(&scope.source) {
                    return Err(error);
                }
                let display = (|| {
                    scope.validate_source()?;
                    let Some(target) = page.observe_answer_target().transpose() else {
                        // Leave the next draft and its question alone. No deferred write.
                        return Ok(());
                    };
                    let current = scope.submitted_foreground(composer_bound, target)?;
                    if current.as_ref().is_none_or(|now| {
                        (now.document, now.page) != (scope.source.document, scope.source.page)
                            && scope.confirms_foreground_change(composer_bound, now)
                    }) {
                        page.defer_reader_notice(
                            &binding,
                            generation,
                            feedback.root,
                            &shown,
                            &feedback.failure,
                        );
                        return Ok(());
                    }
                    ensure!(
                        current.as_ref() == Some(&scope.source),
                        "request visit changed"
                    );
                    feedback.present(ledger, &scope, generation, binding_head, shown, page)
                })();
                if let Err(display) = display {
                    return Err(error.context(format!(
                        "saved failure reply could not be confirmed on the page: {display:#}"
                    )));
                }
                return Err(error);
            }
        };
        let draft = pending.generated_turn(ledger)?;
        let draft_revision = *pending
            .revision
            .0
            .first()
            .context("answer revision missing")?;
        let root = *pending
            .root
            .0
            .first()
            .context("conversation revision missing")?;
        // Observe before any answer effect. An unavailable observation leaves
        // the saved draft intact without recording an uncertain native write.
        let Some(target) = page.observe_answer_target().transpose() else {
            // The user is drafting above the question. Keep the Generated turn
            // as context, without a page claim or a write on the next visit.
            return Ok(TypedReplyDelivery::AwaitingPage);
        };
        let current = scope.submitted_foreground(composer_bound, target)?;
        ensure!(
            current
                .as_ref()
                .is_none_or(|current| current == &scope.source
                    || scope.confirms_foreground_change(composer_bound, current)),
            "request visit changed"
        );
        let question_scene = shown
            .as_ref()
            .map(|page| page.seal.as_str())
            .filter(|seal| composer_bound && crate::storage::valid_digest(seal))
            .map(str::to_owned);
        let retain = |scene: Option<&str>| {
            let mut retained = draft.clone();
            retained.outcome = Outcome::AwaitingPage {
                document: binding.receipt().observed_document,
                page: binding.receipt().observed_page,
                prewrite: scene.map(|seal| {
                    Box::new(ReaderPrewrite {
                        binding_revision: binding_head.1,
                        question: user_head.0,
                        question_revision: user_head.1,
                        scene_sha256: seal.to_owned(),
                    })
                }),
            };
            ledger.advance(
                writer::stage(retained.id, "reader-awaiting-page"),
                pending.root.clone(),
                pending.revision.clone(),
                retained,
            )
        };
        let destination = match (shown, current) {
            (Some(shown), Some(current))
                if (current.document, current.page)
                    == (scope.source.document, scope.source.page) =>
            {
                scope
                    .submitted_foreground(composer_bound, page.observe())?
                    .filter(|fresh| {
                        fresh.matches_source(&current)
                            && fresh.seal == shown.seal
                            && fresh.content == shown.content
                    })
                    .map(|fresh| (fresh, current))
            }
            _ => None,
        };
        let answer_text = draft.text.as_deref().context("generated answer missing")?;
        let (destination, current) = match destination {
            Some(destination)
                if page.prepare_typed_reply(EditAction::PresentAnswer, answer_text) =>
            {
                destination
            }
            unwritten => {
                ledger.store().with_current_heads(
                    generation,
                    Namespace::Conversation,
                    [
                        (scope.conversation, root),
                        binding_head,
                        user_head,
                        (draft.id, draft_revision),
                    ],
                    || (),
                )?;
                let saved = retain(if unwritten.is_none() {
                    question_scene.as_deref()
                } else {
                    None
                })?;
                if let Some((before, _)) =
                    unwritten.filter(|(page, _)| page.content.status.is_empty())
                {
                    // This status is a page-only notice. Its readback cannot complete
                    // the saved answer, even when delivery of the notice succeeds.
                    let mut expected = before.content.clone();
                    expected.status =
                        crate::conversation_feedback::SAVED_ANSWER_UNDISPLAYABLE.into();
                    let edit = Edit {
                        operation: writer::stage(operation, "composer-saved-answer-notice"),
                        action: EditAction::PresentFeedback,
                        before,
                        expected,
                    };
                    let held = ledger
                        .store()
                        .value(Namespace::Conversation, pending.id)?
                        .context("saved typed answer is no longer present")?;
                    ensure!(
                        held.parents.contains(&draft_revision)
                            && matches!(Ledger::decode(&held)?, Record::Turn(turn)
                            if matches!(turn.outcome, Outcome::AwaitingPage { prewrite: None, document, page }
                                if (document, page) == (scope.source.document, scope.source.page))),
                        "saved typed answer changed before its page notice"
                    );
                    let displayed = apply_edit(
                        ledger,
                        generation,
                        [
                            (scope.conversation, saved.historical.applied_root_revision),
                            binding_head,
                            user_head,
                            (pending.id, held.revision_id),
                        ],
                        page,
                        &edit,
                    )?;
                    match displayed {
                        Ok(_) => {}
                        Err(PageFailure::Refused) => {
                            bail!("answer saved, but its page notice was refused")
                        }
                        Err(PageFailure::Unconfirmed(error)) => {
                            return Err(
                                error.context("answer saved, but its page notice was unconfirmed")
                            )
                        }
                    }
                }
                return Ok(TypedReplyDelivery::AwaitingPage);
            }
        };
        // Pin the verified current visit for the conditional write and its
        // readback. The original conversation and exchange stay unchanged.
        scope.source = current;
        pending.page = OutputPage::AfterTypedReply(scope.source.clone());
        let reply = PresentedTurn {
            id: draft.id,
            revision: draft_revision,
            text: answer_text.to_owned(),
            about: None,
        };
        let mut expected = destination.content.clone();
        expected.exchanges[0].turns.push(reply);
        let edit = Edit {
            operation,
            action: EditAction::PresentAnswer,
            before: destination,
            expected,
        };
        let effect = begin_edit(
            ledger,
            generation,
            [
                (scope.conversation, root),
                binding_head,
                user_head,
                (draft.id, draft_revision),
            ],
            page,
            &edit,
        )?;
        if composer_bound
            && matches!(effect, Effect::Refused)
            && scope
                .submitted_foreground(true, page.observe_source())
                .is_ok_and(|source| {
                    source.is_none_or(|observed| {
                        (observed.document, observed.page)
                            != (scope.source.document, scope.source.page)
                            && scope.confirms_foreground_change(true, &observed)
                    })
                })
        {
            retain(question_scene.as_deref())?;
            return Ok(TypedReplyDelivery::AwaitingPage);
        }
        let displayed = checked_edit(page, &edit, effect);
        let (saved, evidence) = displayed
            .map_err(|failure| failure.record(ledger, &pending.root, &pending.revision, &draft))?;
        scope.root = pending.root.clone();
        let confirmed = || -> Result<()> {
            let evidence = evidence.context("typed reply readback missing")?;
            ensure!(
                saved.matches_source(&evidence.observation) && !evidence.procedure.is_empty(),
                "typed reply readback differs from the saved page"
            );
            self.record_output(ledger, &scope, &pending, (*evidence).clone(), &mut || {
                page.observe_typed_answer(&evidence)
            })
        };
        confirmed().map_err(|error| {
            PageFailure::Unconfirmed(error).record(ledger, &pending.root, &pending.revision, &draft)
        })?;

        // Completing the turn changes its ledger revision, without changing visible text.
        let mut bind_revision = || -> Result<bool> {
            let Some(head) = ledger.store().value(Namespace::Conversation, draft.id)? else {
                return Ok(false);
            };
            if !head.parents.contains(&draft_revision)
                || !matches!(Ledger::decode(&head)?, Record::Turn(turn) if turn.outcome == Outcome::Completed
                && turn.completion.as_ref().is_some_and(|receipt| receipt.native_operation == operation && saved.matches_source(&receipt.observation)))
            {
                return Ok(false);
            }
            ledger.store().with_current_heads(
                generation,
                Namespace::Conversation,
                [binding_head, (draft.id, head.revision_id)],
                || page.bind_completed_answer(operation, &saved, draft_revision, head.revision_id),
            )
        };
        if !bind_revision().unwrap_or(false) {
            log::warn!("Typed reply completed without current presentation revision metadata");
        }
        Ok(TypedReplyDelivery::Confirmed)
    }
}

impl RequestScope {
    fn present_saved_reply(
        &self,
        ledger: &Ledger,
        submitted: &SubmittedUser,
        binding: (Uuid, Uuid),
        shown: Option<PageState>,
        reply: writer::SubmittedReply,
        page: &mut impl SubmittedReaderPage,
    ) -> Result<TypedReplyDelivery> {
        let Some(before) = shown else {
            return Ok(TypedReplyDelivery::AwaitingPage);
        };
        if self.submitted_page_changed(submitted, page.observe_source())? {
            return Ok(TypedReplyDelivery::AwaitingPage);
        }
        let Some(current) = self.submitted_foreground(true, page.observe())? else {
            return Ok(TypedReplyDelivery::AwaitingPage);
        };
        ensure!(current == before, "submitted draft page changed");
        let rendered = if reply.failed {
            reply.text
        } else {
            crate::conversation_layout::writer_draft_text(&reply.text, reply.about.as_deref())?
        };
        let user = submitted.turn();
        let revision = ledger
            .store()
            .value(Namespace::Conversation, user.id)?
            .context("submitted Writer turn missing")?;
        let notice = reply.failed
            && [
                crate::conversation_feedback::disabled_reply_id(self.operation),
                crate::conversation_feedback::refinement_notice_id(self.operation),
            ]
            .contains(&reply.head.0);
        let prepared_user = match reply.notebook_user_revision {
            Some(expected) => revision.revision_id == expected,
            None => revision.parents.contains(&submitted.turn_revision()),
        };
        ensure!(
            (notice && revision.revision_id == submitted.turn_revision())
                || (prepared_user
                    && matches!(Ledger::decode(&revision)?, Record::Turn(turn)
                    if turn.id == user.id && turn.conversation == user.conversation
                    && turn.role == Role::User && turn.mode == Mode::Writer
                    && turn.exchange == self.operation && turn.sequence == user.sequence
                    && turn.text == user.text)),
            "submitted Writer turn changed"
        );
        let mut expected = before.content.clone();
        let (operation, action) = if reply.failed {
            (reply.head.0, EditAction::PresentFeedback)
        } else {
            (self.operation, EditAction::PresentAnswer)
        };
        let supported = page.prepare_typed_reply(action, &rendered);
        let (operation, action) = if supported {
            expected.exchanges[0].turns.push(PresentedTurn {
                id: reply.head.0,
                revision: reply.head.1,
                text: rendered.clone(),
                about: None,
            });
            (operation, action)
        } else {
            let notice = crate::conversation_feedback::SAVED_DRAFT_NOTICE;
            if reply.failed
                || !expected.status.is_empty()
                || !page.prepare_typed_reply(EditAction::PresentFeedback, notice)
            {
                return Ok(TypedReplyDelivery::AwaitingPage);
            }
            expected.status = notice.into();
            (
                writer::stage(self.operation, "composer-saved-draft-notice"),
                EditAction::PresentFeedback,
            )
        };
        let edit = Edit {
            operation,
            action,
            before,
            expected,
        };
        match apply_edit(
            ledger,
            submitted.generation(),
            [
                (self.conversation, reply.root),
                binding,
                (user.id, revision.revision_id),
                reply.head,
            ],
            page,
            &edit,
        )? {
            Ok((saved, Some(evidence)))
                if evidence.exact_text == rendered
                    && saved.matches_source(&evidence.observation)
                    && !evidence.procedure.is_empty() =>
            {
                Ok(TypedReplyDelivery::Confirmed)
            }
            Ok((_, None)) if !supported || reply.failed => Ok(TypedReplyDelivery::AwaitingPage),
            Err(PageFailure::Refused) => Ok(TypedReplyDelivery::AwaitingPage),
            _ => bail!("Writer reply saved, but its page write could not be confirmed"),
        }
    }

    pub(super) fn submitted_page_changed(
        &self,
        submitted: &SubmittedUser,
        observation: Result<SourceObservation>,
    ) -> Result<bool> {
        self.validate_source()?;
        let origin = submitted.composer_visit();
        if let Some(origin) = origin {
            ensure!(
                origin
                    == (
                        self.source.document,
                        self.source.page,
                        self.source.visit.as_str()
                    ),
                "request differs from the submitted editor visit"
            );
        }
        let Some(current) = self.submitted_foreground(origin.is_some(), observation)? else {
            return Ok(true);
        };
        let changed = self.confirms_foreground_change(origin.is_some(), &current);
        ensure!(current == self.source || changed, "request visit changed");
        Ok(changed)
    }

    fn submitted_foreground<T>(
        &self,
        composer_bound: bool,
        observation: Result<T>,
    ) -> Result<Option<T>> {
        match observation {
            Err(error)
                if composer_bound
                    && (error
                        .downcast_ref::<NoOpenDocument>()
                        .is_some_and(|closed| closed.session == self.source.session)
                        || error
                            .downcast_ref::<super::LeftSubmittedPage>()
                            .is_some_and(|left| left.0.matches_source(&self.source))) =>
            {
                Ok(None)
            }
            result => result.map(Some),
        }
    }

    fn confirms_foreground_change(
        &self,
        composer_bound: bool,
        current: &SourceObservation,
    ) -> bool {
        let original = &self.source;
        composer_bound
            && current != original
            && identifies_page_revision(current)
            && current.session == original.session
            && current.capability_revision == original.capability_revision
            && current.evidence_procedure == original.evidence_procedure
    }
}

#[derive(Debug)]
pub(super) struct SavedCancellation(pub(super) Uuid);

impl std::fmt::Display for SavedCancellation {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Reader cancellation saved")
    }
}

/// The same transaction saved the failed question, its outcome and its chat reply.
#[derive(Debug)]
pub(super) struct SavedReaderFeedback {
    pub(super) root: Uuid,
    pub(super) failure: crate::conversation_feedback::ReaderFailure,
}

impl std::fmt::Display for SavedReaderFeedback {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self.failure.reason {
            AttemptReason::ProviderFailure => "Reader provider failure saved",
            _ => "Reader follow-up preparation failure saved",
        })
    }
}

impl SavedReaderFeedback {
    fn present(
        &self,
        ledger: &Ledger,
        scope: &RequestScope,
        generation: Uuid,
        binding: (Uuid, Uuid),
        shown: PageState,
        page: &mut impl SubmittedReaderPage,
    ) -> Result<()> {
        let mut expected = shown.content.clone();
        let exchange = &mut expected.exchanges[0];
        let question = &mut exchange.turns[0];
        let reply_id = crate::conversation_feedback::opened_reply_id(scope.operation);
        let read = |id| {
            ledger
                .store()
                .value(Namespace::Conversation, id)?
                .context("saved feedback turn missing")
        };
        let user = read(question.id)?;
        let response = read(reply_id)?;
        ensure!(
            matches!(Ledger::decode(&user)?, Record::Turn(turn) if turn.outcome == Outcome::Failed
                && turn.exchange == scope.operation && turn.conversation == scope.conversation
                && turn.text.as_deref() == Some(question.text.as_str())),
            "saved question differs from the displayed question"
        );
        let Record::Turn(reply) = Ledger::decode(&response)? else {
            bail!("feedback turn missing")
        };
        ensure!(
            reply.conversation == scope.conversation
                && reply.exchange == scope.operation
                && crate::conversation_feedback::is_opened_reply(&reply)
                && reply.text.as_deref() == Some(self.failure.message),
            "saved reply is not feedback for this question"
        );
        question.revision = user.revision_id;
        exchange.turns.push(PresentedTurn {
            id: reply_id,
            revision: response.revision_id,
            text: reply.text.context("feedback text missing")?,
            about: None,
        });
        let edit = Edit {
            operation: reply_id,
            action: EditAction::PresentFeedback,
            before: shown,
            expected,
        };
        let result = apply_edit(
            ledger,
            generation,
            [
                (scope.conversation, self.root),
                binding,
                (user.record_id, user.revision_id),
                (reply_id, response.revision_id),
            ],
            page,
            &edit,
        )?;
        match result {
            Ok(_) => Ok(()),
            Err(PageFailure::Refused) => bail!("feedback page edit refused"),
            Err(PageFailure::Unconfirmed(error)) => Err(error),
        }
    }
}

enum PageFailure {
    Refused,
    Unconfirmed(anyhow::Error),
}

impl PageFailure {
    fn record(
        self,
        ledger: &Ledger,
        root: &ExpectedHeads,
        head: &ExpectedHeads,
        saved: &Turn,
    ) -> anyhow::Error {
        let (outcome, reason, error) = match self {
            Self::Refused => (
                Outcome::Failed,
                AttemptReason::NativeOutputUnavailable,
                anyhow::anyhow!("typed exchange page edit was refused"),
            ),
            Self::Unconfirmed(error) => (
                Outcome::ReconcileRequired,
                AttemptReason::DeviceUncertain,
                error,
            ),
        };
        let mut turn = saved.clone();
        turn.outcome = outcome;
        match ledger.record_attempt_outcome(
            writer::stage(turn.id, "composer-page-outcome"),
            root.clone(),
            head.clone(),
            turn,
            reason,
        ) {
            Ok(_) => error,
            Err(save_error) => error.context(format!(
                "page outcome could not be recorded against the original turn: {save_error:#}"
            )),
        }
    }
}

fn apply_edit<const N: usize>(
    ledger: &Ledger,
    generation: Uuid,
    heads: [(Uuid, Uuid); N],
    page: &mut impl SubmittedReaderPage,
    edit: &Edit,
) -> Result<Result<VerifiedEdit, PageFailure>> {
    let effect = begin_edit(ledger, generation, heads, page, edit)?;
    Ok(checked_edit(page, edit, effect))
}

fn begin_edit<const N: usize>(
    ledger: &Ledger,
    generation: Uuid,
    heads: [(Uuid, Uuid); N],
    page: &mut impl SubmittedReaderPage,
    edit: &Edit,
) -> Result<Effect> {
    let accepted =
        ledger
            .store()
            .with_current_heads(generation, Namespace::Conversation, heads, || {
                page.begin_typed_edit(edit)
            })?;
    Ok(accepted.finish(|| {
        ledger
            .store()
            .with_current_heads(generation, Namespace::Conversation, heads, || ())
    }))
}

fn checked_edit(
    page: &mut impl SubmittedReaderPage,
    edit: &Edit,
    effect: Effect,
) -> Result<VerifiedEdit, PageFailure> {
    match verify_edit_result(page, edit, effect) {
        Ok(Some(saved)) => Ok(saved),
        Ok(None) => Err(PageFailure::Refused),
        Err(_) => Err(PageFailure::Unconfirmed(anyhow::anyhow!(
            "typed exchange page edit could not be confirmed"
        ))),
    }
}
