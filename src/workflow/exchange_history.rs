//! Live presentation ownership for one unified exchange. The installed
//! editor and simulator provide their own page effects and readback.
use super::history::Action;
use crate::{
    conversation::{
        marked_question::{MarkedAnswerOutput, PairRevisions},
        CompletionEvidence, ContextBudget, ContextView, HistoricalPageAssociationInspection,
        Ledger, Outcome, Role, SourceObservation, Turn,
    },
    conversation_layout::{self, Geometry, PresentationIdentity},
    storage::{Namespace, Uuid},
};
use anyhow::{ensure, Context, Result};
use std::sync::{Arc, Weak};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PresentedTurn {
    pub id: Uuid,
    pub revision: Uuid,
    pub text: String,
    pub about: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PresentedExchange {
    pub id: Uuid,
    pub turns: Vec<PresentedTurn>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PageOwner {
    pub document: Uuid,
    pub page: Uuid,
    pub visit: String,
    pub session: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Content {
    pub header: String,
    pub composer: String,
    pub status: String,
    pub unrelated: String,
    pub exchanges: Vec<PresentedExchange>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PageState {
    pub owner: PageOwner,
    pub content: Content,
    pub seal: String,
}

impl PageOwner {
    pub(super) fn matches_source(&self, source: &SourceObservation) -> bool {
        self.document == source.document
            && self.page == source.page
            && self.session == source.session
            && self.visit == source.visit
    }
}

impl PageState {
    pub(super) fn matches_source(&self, source: &SourceObservation) -> bool {
        self.owner.matches_source(source)
            && !self.seal.is_empty()
            && source.content_revision.as_deref() == Some(self.seal.as_str())
    }
}

pub struct PresentationReceipt {
    pub operation: Uuid,
    pub page: PageState,
    pub root_revision: Uuid,
    pub binding_revision: Uuid,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub struct UserPresentationTarget {
    pub conversation: Uuid,
    pub document: Uuid,
    pub page: Uuid,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EditAction {
    Undo,
    Redo,
    PresentUser,
    PresentAnswer,
    PresentFeedback,
}

pub struct Edit {
    pub operation: Uuid,
    pub action: EditAction,
    pub before: PageState,
    pub expected: Content,
}

pub enum Effect {
    Verified {
        operation: Uuid,
        page: Box<PageState>,
    },
    VerifiedPair {
        page: Box<PageState>,
        evidence: Box<CompletionEvidence>,
    },
    Refused,
    /// The editor received the operation and confirmed it made no change.
    /// Unlike a pre-dispatch departure, this cannot be sent again on return.
    RejectedByEditor,
    Unknown,
}

/// A backend must consume its live presentation receipt and report exact
/// observations. Stored page or turn IDs alone are insufficient.
pub trait PageBackend {
    /// Prior completed-exchange receipt for history admission.
    fn take_presentation(&mut self) -> Option<PresentationReceipt>;
    fn observe(&mut self) -> Result<PageState>;
    /// Recheck a verified answer without acquiring any new write authority.
    fn observe_verified_pair(&mut self, _evidence: &CompletionEvidence) -> Result<PageState> {
        self.observe()
    }

    /// Compare the complete before-state and active owner at the effect boundary.
    /// Refuse actions the owner does not support before applying any mutation.
    /// Pair acceptance is synchronous and cannot call Store or wait for readback.
    fn apply(&mut self, edit: &Edit) -> Effect;
    /// Associate a verified modeled page state with the final durable revision.
    /// Synchronous metadata only. Implementations cannot re-enter Store.
    fn bind_completed_answer(
        &mut self,
        _operation: Uuid,
        _verified: &PageState,
        _draft: Uuid,
        _completed: Uuid,
    ) -> bool {
        false
    }
}

/// The input owner supplies fresh observations of the active conversation page.
pub trait SubmittedReaderPage: PageBackend {
    fn observe_source(&mut self) -> Result<SourceObservation>;

    /// Original page verified when the editor cleared the submitted command.
    /// A later departure can prevent feedback without invalidating that review.
    #[cfg(all(target_os = "linux", feature = "installed-resident-output"))]
    fn cleared_page(&self) -> Option<&PageState> {
        None
    }

    /// Listen for a subsequent Submit while the provider works. Rendering also
    /// observes the page, sometimes while holding the store's write lock.
    fn observe_answer_progress(
        &mut self,
        _ledger: &Ledger,
        _binding: &crate::conversation::HistoricalPageAssociation,
    ) -> Result<SourceObservation> {
        self.observe_source()
    }

    /// Outside the write lock, accept a Submit queued during the answer
    /// commit before retiring the listener or starting a page edit.
    fn check_queued_submit(
        &mut self,
        _ledger: &Ledger,
        _binding: &crate::conversation::HistoricalPageAssociation,
        _generated_root: Uuid,
    ) -> Result<()> {
        Ok(())
    }

    /// Update the local input cache only. A canceled exchange grants no page edit.
    fn remember_canceled_question(
        &mut self,
        _ledger: &Ledger,
        _binding: &crate::conversation::HistoricalPageAssociation,
        _canceled_root: Uuid,
    ) {
    }

    fn finish_answer_progress(&mut self) {}

    /// Observe before any answer write. Only a verified next draft on the
    /// original question may reserve the input line by returning None.
    fn observe_answer_target(&mut self) -> Result<Option<SourceObservation>> {
        self.observe_source().map(Some)
    }

    /// A failed reply was saved after leaving a confirmed question. Only the
    /// original editor may offer it again, and only before any feedback edit.
    fn defer_provider_feedback(
        &mut self,
        _binding: &crate::conversation::HistoricalPageAssociation,
        _generation: Uuid,
        _root: Uuid,
        _shown: &PageState,
    ) {
    }

    /// Offer saved Reader failure feedback on the original page's next visit.
    fn defer_reader_feedback(
        &mut self,
        binding: &crate::conversation::HistoricalPageAssociation,
        generation: Uuid,
        root: Uuid,
        shown: &PageState,
        reason: &crate::conversation::AttemptReason,
    ) {
        if *reason == crate::conversation::AttemptReason::ProviderFailure {
            self.defer_provider_feedback(binding, generation, root, shown);
        }
    }

    /// Preserve the saved notice when a page supports specific failure messages.
    fn defer_reader_notice(
        &mut self,
        binding: &crate::conversation::HistoricalPageAssociation,
        generation: Uuid,
        root: Uuid,
        shown: &PageState,
        failure: &crate::conversation_feedback::ReaderFailure,
    ) {
        self.defer_reader_feedback(binding, generation, root, shown, &failure.reason);
    }

    /// Recheck the observation used to settle a completed typed answer.
    fn observe_typed_answer(
        &mut self,
        _evidence: &CompletionEvidence,
    ) -> Result<SourceObservation> {
        self.observe_source()
    }

    /// Choose an output path before claiming the edit. An answer may be a
    /// Reader reply or the display text of a saved Writer draft.
    fn prepare_typed_reply(&mut self, _action: EditAction, _text: &str) -> bool {
        true
    }

    /// Accept the edit against its current owner and revision. The conversation
    /// store is locked here. A tablet backend can start the edit now and return
    /// a one-shot readback to finish after the store lock is released.
    fn begin_typed_edit<'a>(&'a mut self, edit: &'a Edit) -> TypedPageEdit<'a> {
        TypedPageEdit::Immediate(self.apply(edit))
    }
}

type JournaledEdit<'a> = Box<dyn FnOnce(&mut dyn FnMut() -> Result<()>) -> Effect + 'a>;

pub enum TypedPageEdit<'a> {
    Immediate(Effect),
    Pending(Box<dyn FnOnce() -> Effect + 'a>),
    /// The native journal uses the same Store. Reserve after unlocking, then
    /// check the original heads again at the SDK dispatch boundary.
    Journaled(JournaledEdit<'a>),
}

impl TypedPageEdit<'_> {
    pub(super) fn finish(self, mut current: impl FnMut() -> Result<()>) -> Effect {
        match self {
            Self::Immediate(effect) => effect,
            Self::Pending(read_saved_page) => read_saved_page(),
            Self::Journaled(send) => send(&mut current),
        }
    }
}

pub(crate) struct VerifiedPairReceipt {
    target: UserPresentationTarget,
    revisions: PairRevisions,
    page: Box<PageState>,
    evidence: Box<CompletionEvidence>,
}

impl VerifiedPairReceipt {
    pub(super) fn page(&self) -> &PageState {
        &self.page
    }

    pub(super) fn operation(&self) -> Uuid {
        self.evidence.native_operation
    }

    pub(crate) fn consume(
        self,
        target: UserPresentationTarget,
        revisions: PairRevisions,
        draft: &Turn,
    ) -> Result<CompletionEvidence> {
        ensure!(
            self.target == target
                && self.revisions == revisions
                && self.evidence.native_operation
                    == crate::writer::stage(draft.exchange, "reader-present-marked-answer")
                && draft.text.as_deref() == Some(self.evidence.exact_text.as_str()),
            "verified pair does not belong to the captured answer"
        );
        Ok(*self.evidence)
    }
}

pub(super) enum PairPresentation {
    Verified(VerifiedPairReceipt),
    Refused,
    Uncertain,
}

#[cfg(all(target_os = "linux", feature = "installed-resident-output"))]
mod selected;
#[cfg(all(target_os = "linux", feature = "installed-resident-output"))]
pub(crate) use selected::project_selected;

pub(crate) const MODELED_PAIR_PROCEDURE: &str = "modeled-pair-edit-readback";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OutcomeStatus {
    Applied,
    NoChange,
    Refused,
    ReconcileRequired,
}

#[derive(Clone, PartialEq, Eq)]
pub(crate) struct Projection {
    pub(crate) root: Uuid,
    pub(crate) binding: Uuid,
    pub(crate) exchanges: Vec<PresentedExchange>,
    latest_complete: bool,
}

struct OwnedExchange {
    store: Weak<crate::storage::Store>,
    conversation: Uuid,
    observed: PageState,
    projection: Projection,
    exchange: PresentedExchange,
    applied: bool,
}

#[derive(Default)]
pub struct History {
    owned: Option<OwnedExchange>,
}

fn current_turn(ledger: &Ledger, turn: &Turn) -> Result<PresentedTurn> {
    let envelope = ledger
        .store()
        .value(Namespace::Conversation, turn.id)?
        .context("presentation turn is unavailable")?;
    ensure!(
        matches!(Ledger::decode(&envelope)?, crate::conversation::Record::Turn(current) if current == *turn),
        "presentation turn changed"
    );
    presented_turn(turn, envelope.revision_id)
}

fn presented_turn(turn: &Turn, revision: Uuid) -> Result<PresentedTurn> {
    let text = match &turn.text {
        Some(text) => text.clone(),
        None if turn.role == Role::User
            && matches!(
                turn.outcome,
                Outcome::Prepared | Outcome::Failed | Outcome::Canceled
            ) =>
        {
            // A failed submission may have no recognized wording. Keep its
            // exchange anchored without inventing a request to display.
            String::new()
        }
        None => anyhow::bail!("presentation text unavailable"),
    };
    Ok(PresentedTurn {
        about: None,
        id: turn.id,
        revision,
        text,
    })
}

pub(crate) fn project(
    ledger: &Ledger,
    conversation: Uuid,
    owner: &PageOwner,
    composer: &str,
) -> Result<Projection> {
    project_for(ledger, conversation, owner, composer, None)
}

fn project_for(
    ledger: &Ledger,
    conversation: Uuid,
    owner: &PageOwner,
    composer: &str,
    output: Option<&MarkedAnswerOutput>,
) -> Result<Projection> {
    let inspect = || ledger.inspect_page_association(conversation, owner.document, owner.page);
    let HistoricalPageAssociationInspection::HistoricalCandidate(before) = inspect()? else {
        anyhow::bail!("presentation binding unavailable")
    };
    let context = if let Some(output) = output {
        output.presentation_context(ledger, &presentation_budget(), presentation_size)?
    } else {
        ledger.presentation_context(conversation, &presentation_budget(), presentation_size)?
    };
    let (exchanges, latest_complete) =
        plan_projection(conversation, owner, composer, &context, |turn| {
            current_turn(ledger, turn)
        })?;
    let HistoricalPageAssociationInspection::HistoricalCandidate(after) = inspect()? else {
        anyhow::bail!("presentation binding became unavailable")
    };
    ensure!(before == after, "presentation binding or root changed");
    Ok(Projection {
        root: before.root_revision(),
        binding: before.binding_revision(),
        exchanges,
        latest_complete,
    })
}

fn presentation_budget() -> ContextBudget {
    ContextBudget {
        max_text_bytes: 64 * 1024,
        max_turns: 128,
        provider_token_limit: Some(64 * 1024),
    }
}

fn presentation_size(turns: &[Turn]) -> Result<usize> {
    Ok(turns
        .iter()
        .map(|turn| turn.text.as_ref().map_or(0, String::len))
        .sum())
}

fn plan_projection(
    conversation: Uuid,
    owner: &PageOwner,
    composer: &str,
    context: &ContextView,
    current: impl Fn(&Turn) -> Result<PresentedTurn>,
) -> Result<(Vec<PresentedExchange>, bool)> {
    ensure!(
        context.missing_media.is_empty(),
        "presentation source evidence unavailable"
    );
    let page = conversation_layout::plan(
        PresentationIdentity::Persisted {
            conversation,
            document: owner.document,
            page: owner.page,
        },
        context,
        composer,
        Geometry::default(),
    )?;
    let exchanges = page
        .exchanges
        .iter()
        .map(|exchange| {
            let turns = exchange
                .turns
                .iter()
                .map(|turn| {
                    let mut presented = current(turn)?;
                    presented.about = page
                        .about
                        .iter()
                        .find(|about| about.turn == turn.id)
                        .map(|about| about.text.to_owned());
                    Ok(presented)
                })
                .collect::<Result<_>>()?;
            Ok(PresentedExchange {
                id: exchange.id,
                turns,
            })
        })
        .collect::<Result<_>>()?;
    let latest_complete = page.exchanges.first().is_some_and(|exchange| {
        matches!(exchange.turns.as_slice(), [request, response]
            if request.role == Role::User && request.outcome == Outcome::Interpreted
                && response.role == Role::Assistant && response.outcome == Outcome::Completed)
    });
    Ok((exchanges, latest_complete))
}

fn verify_edit(
    backend: &mut dyn PageBackend,
    edit: &Edit,
) -> Result<Option<PageState>, OutcomeStatus> {
    let effect = backend.apply(edit);
    verify_edit_result(backend, edit, effect).map(|result| result.map(|(page, _)| *page))
}

pub(super) type VerifiedEdit = (Box<PageState>, Option<Box<CompletionEvidence>>);

pub(super) fn verify_edit_result(
    backend: &mut dyn PageBackend,
    edit: &Edit,
    effect: Effect,
) -> Result<Option<VerifiedEdit>, OutcomeStatus> {
    let verified = match effect {
        Effect::RejectedByEditor => return Ok(None),
        Effect::Refused
            if backend
                .observe()
                .is_ok_and(|current| current == edit.before) =>
        {
            return Ok(None);
        }
        Effect::Verified { operation, page }
            if operation == edit.operation && edit.action != EditAction::PresentAnswer =>
        {
            (page, None)
        }
        Effect::VerifiedPair { page, evidence }
            if evidence.native_operation == edit.operation
                && edit.action == EditAction::PresentAnswer =>
        {
            (page, Some(evidence))
        }
        _ => return Err(OutcomeStatus::ReconcileRequired),
    };
    let page = &verified.0;
    if page.owner != edit.before.owner
        || page.content != edit.expected
        || page.seal.is_empty()
        || page.seal == edit.before.seal
    {
        return Err(OutcomeStatus::ReconcileRequired);
    }
    let observed = match &verified.1 {
        Some(evidence) => backend.observe_verified_pair(evidence),
        None => backend.observe(),
    };
    if !observed.is_ok_and(|current| current == **page) {
        return Err(OutcomeStatus::ReconcileRequired);
    }
    Ok(Some(verified))
}

pub(super) fn present_answer(
    ledger: &Ledger,
    backend: &mut dyn PageBackend,
    output: &mut MarkedAnswerOutput,
    user: &Turn,
) -> Result<PairPresentation> {
    let before = backend.observe()?;
    let target = output.target();
    let revisions = output.revisions();
    ensure!(
        before.owner.document == target.document
            && before.owner.page == target.page
            && !before.owner.visit.is_empty()
            && !before.owner.session.is_empty()
            && !before.seal.is_empty(),
        "marked answer destination owner differs"
    );
    let projection = project_for(
        ledger,
        target.conversation,
        &before.owner,
        &before.content.composer,
        Some(output),
    )?;
    let (first, earlier) = projection
        .exchanges
        .split_first()
        .context("marked answer exchange absent")?;
    let [question, answer] = first.turns.as_slice() else {
        anyhow::bail!("marked answer exchange does not contain the exact pair");
    };
    let draft = output.draft();
    ensure!(
        projection.root == revisions.root
            && projection.binding == revisions.binding
            && first.id == user.exchange
            && question.id == user.id
            && question.revision == revisions.user
            && user.text.as_deref() == Some(question.text.as_str())
            && answer.id == draft.id
            && answer.revision == revisions.draft
            && draft.text.as_deref() == Some(answer.text.as_str())
            && earlier == before.content.exchanges.as_slice(),
        "marked answer pair or earlier presentation changed"
    );
    let mut expected = before.content.clone();
    expected.exchanges.insert(0, first.clone());
    let edit = Edit {
        operation: crate::writer::stage(user.exchange, "reader-present-marked-answer"),
        action: EditAction::PresentAnswer,
        before,
        expected,
    };
    let effect = output.accept_pair(ledger, || backend.apply(&edit))?;
    let draft = output.draft();
    // Readback and all Store-facing validation run after synchronous acceptance.
    Ok(match verify_edit_result(backend, &edit, effect) {
        Ok(None) => PairPresentation::Refused,
        Ok(Some((page, Some(evidence))))
            if draft.text.as_deref() == Some(evidence.exact_text.as_str())
                && evidence.observation.document == page.owner.document
                && evidence.observation.page == page.owner.page
                && evidence.observation.session == page.owner.session
                && evidence.observation.visit == page.owner.visit
                && evidence.observation.content_revision.as_deref() == Some(page.seal.as_str())
                && evidence.procedure == MODELED_PAIR_PROCEDURE
                && !evidence.observation.evidence_procedure.is_empty()
                && !evidence.observation.capability_revision.is_empty() =>
        {
            PairPresentation::Verified(VerifiedPairReceipt {
                target,
                revisions: output.revisions(),
                page,
                evidence,
            })
        }
        _ => PairPresentation::Uncertain,
    })
}

pub(super) fn present_user(
    ledger: &Ledger,
    backend: &mut dyn PageBackend,
    target: UserPresentationTarget,
    user: &Turn,
    head: (Uuid, Uuid),
    binding_revision: Uuid,
) -> Result<OutcomeStatus> {
    let before = backend.observe()?;
    ensure!(
        user.conversation == target.conversation
            && before.owner.document == target.document
            && before.owner.page == target.page
            && !before.owner.session.is_empty()
            && !before.owner.visit.is_empty()
            && !before.seal.is_empty(),
        "user-only presentation owner differs"
    );
    let current_projection = || {
        project(
            ledger,
            target.conversation,
            &before.owner,
            &before.content.composer,
        )
    };
    let projection = current_projection()?;
    let (first, earlier) = projection
        .exchanges
        .split_first()
        .context("saved exchange absent")?;
    let [turn] = first.turns.as_slice() else {
        anyhow::bail!("saved exchange is not user-only");
    };
    ensure!(
        projection.root == head.0
            && projection.binding == binding_revision
            && first.id == user.exchange
            && turn.id == user.id
            && turn.revision == head.1
            && user.text.as_deref() == Some(turn.text.as_str())
            && earlier == before.content.exchanges.as_slice(),
        "saved user or earlier presentation changed"
    );
    let mut expected = before.content.clone();
    expected.exchanges.insert(0, first.clone());
    let edit = Edit {
        operation: crate::writer::stage(user.exchange, "reader-present-marked-question"),
        action: EditAction::PresentUser,
        before: before.clone(),
        expected,
    };
    Ok(match verify_edit(backend, &edit) {
        Ok(Some(_)) if current_projection().is_ok_and(|view| view == projection) => {
            OutcomeStatus::Applied
        }
        Ok(None) => OutcomeStatus::Refused,
        _ => OutcomeStatus::ReconcileRequired,
    })
}

impl History {
    pub fn handle(
        &mut self,
        event: crate::device::interaction::Interaction,
        ledger: &Ledger,
        backend: &mut impl PageBackend,
    ) -> OutcomeStatus {
        self.handle_with(event, ledger, backend, |conversation, page, expected| {
            project(ledger, conversation, &page.owner, &page.content.composer)
                .is_ok_and(|view| view == *expected)
        })
    }

    #[cfg(all(target_os = "linux", feature = "installed-resident-output"))]
    pub(crate) fn handle_projected(
        &mut self,
        event: crate::device::interaction::Interaction,
        ledger: &Ledger,
        backend: &mut impl PageBackend,
        projection: &Projection,
    ) -> OutcomeStatus {
        self.handle_with(event, ledger, backend, |_, _, expected| {
            projection == expected
        })
    }

    fn handle_with(
        &mut self,
        event: crate::device::interaction::Interaction,
        ledger: &Ledger,
        backend: &mut impl PageBackend,
        matches_projection: impl Fn(Uuid, &PageState, &Projection) -> bool,
    ) -> OutcomeStatus {
        use crate::device::interaction::Interaction;
        match event {
            Interaction::Undo => self.perform(Action::Undo, ledger, backend, matches_projection),
            Interaction::Redo => self.perform(Action::Redo, ledger, backend, matches_projection),
            Interaction::Invalidated | Interaction::Reader | Interaction::BlankStart => {
                self.discard();
                OutcomeStatus::Refused
            }
        }
    }

    pub fn discard(&mut self) {
        self.owned = None;
    }

    pub fn arm(
        &mut self,
        ledger: &Ledger,
        conversation: Uuid,
        backend: &mut impl PageBackend,
    ) -> Result<()> {
        self.arm_with(ledger, conversation, backend, |page| {
            project(ledger, conversation, &page.owner, &page.content.composer)
        })
    }

    #[cfg(all(target_os = "linux", feature = "installed-resident-output"))]
    pub(crate) fn arm_projected(
        &mut self,
        ledger: &Ledger,
        conversation: Uuid,
        backend: &mut impl PageBackend,
        projection: Projection,
    ) -> Result<()> {
        self.arm_with(ledger, conversation, backend, |_| Ok(projection))
    }

    fn arm_with(
        &mut self,
        ledger: &Ledger,
        conversation: Uuid,
        backend: &mut impl PageBackend,
        project: impl FnOnce(&PageState) -> Result<Projection>,
    ) -> Result<()> {
        self.discard();
        let receipt = backend
            .take_presentation()
            .context("live presentation receipt unavailable")?;
        let observed = backend.observe()?;
        ensure!(
            !receipt.operation.is_nil()
                && receipt.page == observed
                && !observed.seal.is_empty()
                && !observed.owner.session.is_empty()
                && !observed.owner.visit.is_empty(),
            "live presentation changed"
        );
        let projection = project(&observed)?;
        ensure!(
            projection.root == receipt.root_revision
                && projection.binding == receipt.binding_revision,
            "presentation receipt is stale"
        );
        ensure!(
            projection.exchanges == observed.content.exchanges,
            "page projection changed"
        );
        ensure!(
            projection.latest_complete,
            "latest exchange is not one complete pair"
        );
        let exchange = projection
            .exchanges
            .first()
            .context("no exchange to own")?
            .clone();
        self.owned = Some(OwnedExchange {
            store: Arc::downgrade(ledger.store()),
            conversation,
            observed,
            projection,
            exchange,
            applied: true,
        });
        Ok(())
    }

    fn perform(
        &mut self,
        action: Action,
        ledger: &Ledger,
        backend: &mut impl PageBackend,
        matches_projection: impl Fn(Uuid, &PageState, &Projection) -> bool,
    ) -> OutcomeStatus {
        let Some(mut owned) = self.owned.take() else {
            return OutcomeStatus::Refused;
        };
        if !owned
            .store
            .upgrade()
            .is_some_and(|store| Arc::ptr_eq(&store, ledger.store()))
        {
            return OutcomeStatus::Refused;
        }
        if !backend.observe().is_ok_and(|page| page == owned.observed)
            || !matches_projection(owned.conversation, &owned.observed, &owned.projection)
        {
            return OutcomeStatus::Refused;
        }
        if owned.applied != (action == Action::Undo) {
            self.owned = Some(owned);
            return OutcomeStatus::NoChange;
        }
        let mut expected = owned.observed.content.clone();
        match action {
            Action::Undo => {
                expected.exchanges.remove(0);
            }
            Action::Redo => expected.exchanges.insert(0, owned.exchange.clone()),
        }
        let edit = Edit {
            operation: Uuid::new_v4(),
            action: match action {
                Action::Undo => EditAction::Undo,
                Action::Redo => EditAction::Redo,
            },
            before: owned.observed.clone(),
            expected,
        };
        match verify_edit(backend, &edit) {
            Ok(None) => OutcomeStatus::Refused,
            Ok(Some(page)) if matches_projection(owned.conversation, &page, &owned.projection) => {
                owned.observed = page;
                owned.applied = action == Action::Redo;
                self.owned = Some(owned);
                OutcomeStatus::Applied
            }
            _ => OutcomeStatus::ReconcileRequired,
        }
    }
}
