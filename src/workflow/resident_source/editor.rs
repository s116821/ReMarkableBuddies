//! One outstanding editor subscription in the installed Reader loop.
//! The application only receives text on a deliberate action. Navigating away
//! or starting another gesture drops the subscription without touching text.
use super::{operation, runtime_fingerprint, ResidentSourceOwner, ServiceHealth, Session};
use crate::{
    conversation::{HistoricalPageAssociation, Ledger, SelectedAdmission, SourceObservation},
    device::{
        request_input::RequestInput,
        stock_reader::{Notebook, Selection, VisitEvents},
        touch::TriggerCorner,
    },
    storage::Uuid,
    workflow::{
        conversation_dispatch::{AcceptedTyped, TypedReplyDelivery},
        orchestrator::stock_reader::{
            exchange::{LiveExchange, SharedGesture},
            revisit, stock_question_fits, StockTypedBaseline,
        },
        resident_output::ReplyKeyboard,
        Workflow,
    },
};
use anyhow::{ensure, Context, Result};
use remarkable_open_sdk::{
    native_adapter::{DraftBinding, Reply, RuntimeIdentity, TextInsertion},
    OperationId, PageKey, Uuid as NativeId,
};

enum DraftWait {
    Idle,
    Answering,
    SharedQuestion(std::time::Instant),
}

enum Subscription {
    WaitingForSave(DraftBinding),
    VerifiedEarly,
    Ordinary,
}

impl Subscription {
    fn confirm(&mut self, saved: Option<&StockTypedBaseline>) -> bool {
        let Self::WaitingForSave(offered) = self else {
            return false;
        };
        if saved.and_then(|page| page.subscription().ok()).as_ref() != Some(offered) {
            return false;
        }
        *self = Self::VerifiedEarly;
        true
    }
}

#[derive(Default)]
pub(super) struct DraftInput {
    corner: Option<TriggerCorner>,
    visits: Option<VisitEvents>,
    visit_pending: bool,
    history_supported: bool,
    history: Option<Box<LiveExchange>>,
    returned: Vec<revisit::ReturnedAnswer>,
    deferred: Option<Box<revisit::SharedReturn>>,
    pub(super) notices: revisit::Notices,
    baseline: Option<StockTypedBaseline>,
    subscription: Option<Subscription>,
    offer: Option<Offer>,
    // A replacement is already committed before the previous provider stops.
    shared_successor: Option<Box<crate::workflow::SharedStockReader>>,
    selected: Option<Uuid>,
    // A listener may retire while an input observer is still open.
    pub(super) shared_keyboard: Option<ReplyKeyboard>,
    #[cfg(test)]
    pub(super) scripted_followup: Option<super::tests::Followup>,
    #[cfg(test)]
    pub(super) pending_draft: Option<Box<crate::workflow::resident_client::DraftExchange>>,
}

pub(in crate::workflow) struct Offer {
    pub armed: StockTypedBaseline,
    pub draft: OperationId,
    pub text: String,
    pub input: RequestInput,
    // Present only when a second Submit displaced an active Reader answer.
    pub retained: Option<AcceptedTyped>,
}

impl Offer {
    fn retain(&mut self, ledger: &Ledger, config: &crate::config::Config) -> Result<()> {
        self.input.require_quiet()?;
        let operation = Uuid::from_bytes(*self.draft.0.as_bytes());
        self.retained = Some(AcceptedTyped {
            preference: config.request_personalization()?,
            user: self.armed.retain_live(ledger, operation, &self.text)?,
        });
        Ok(())
    }
}

// A verified failure notice can delimit the next draft even on a failed turn.
pub(in crate::workflow) struct EditorReply {
    pub delivery: Result<TypedReplyDelivery>,
    pub next: Option<StockTypedBaseline>,
}

impl EditorReply {
    fn finish(self, editor: Option<&mut DraftInput>) -> Result<()> {
        if let Some(editor) = editor {
            if matches!(self.delivery, Ok(TypedReplyDelivery::Confirmed)) {
                editor.delivered(self.next);
            } else if editor.enabled() {
                // A notice or a question without a rendered answer is not undoable.
                editor.stage(self.next);
            }
        }
        self.delivery.map(|_| ())
    }
}

// Unwind only the gesture wait. This wakeup does not admit a touch request.
#[derive(Debug)]
pub(in crate::workflow) struct Submitted;
impl std::fmt::Display for Submitted {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("Editor submitted a draft")
    }
}
impl std::error::Error for Submitted {}

// Protocol v4 also covers older plugins without draft or ink commands.
pub(in crate::workflow) fn matches_preview(identity: &RuntimeIdentity) -> bool {
    runtime_fingerprint(&identity.adapter_sha256)
        == include_str!("../../../cicd/deploy/rm2-resident/qt-editor-plugin.sha256").trim()
}

impl DraftInput {
    #[cfg(test)]
    pub(super) fn enable_history_fixture(&mut self, offered: DraftBinding) {
        self.enable_shortcut_fixture();
        self.history_supported = true;
        self.subscription = Some(Subscription::WaitingForSave(offered));
    }

    #[cfg(test)]
    pub(super) fn has_fixture_binding(&self) -> bool {
        let armed = self.baseline.is_some();
        assert_eq!(self.history.is_some(), armed);
        assert!(matches!(
            (&self.subscription, armed),
            (Some(Subscription::VerifiedEarly), true) | (None, false)
        ));
        armed
    }

    #[cfg(test)]
    pub(super) fn enable_shortcut_fixture(&mut self) {
        self.corner = Some(TriggerCorner::LowerRight);
    }

    #[cfg(test)]
    pub(super) fn selected_input_fixture(&self) -> Option<SourceObservation> {
        self.selected?;
        let armed = self.baseline.as_ref()?;
        armed
            .subscription()
            .expect("blank page has no draft boundary");
        Some(armed.observation().clone())
    }

    #[cfg(test)]
    pub(super) fn notice_fixture(&self) -> Option<(SourceObservation, Uuid)> {
        self.selected?;
        let armed = self.baseline.as_ref()?;
        armed
            .subscription()
            .expect("saved notice has no draft boundary");
        Some((armed.observation().clone(), armed.saved_notice_revision()?))
    }

    pub(super) fn configure_shortcut(&mut self, corner: TriggerCorner, identity: &RuntimeIdentity) {
        if matches_preview(identity) && super::editor_shortcut_configured() {
            self.corner = Some(corner);
        }
    }

    pub(super) fn configure(&mut self, corner: TriggerCorner, identity: &RuntimeIdentity) {
        self.configure_shortcut(corner, identity);
        if matches_preview(identity) {
            self.history_supported = true;
            self.watch_visits();
        }
    }

    pub(super) fn configure_shared(
        &mut self,
        corner: TriggerCorner,
        identity: &RuntimeIdentity,
    ) -> Result<()> {
        // Creating or dropping a virtual input device during the gesture
        // wait invalidates that observer. Share one keyboard across visits.
        let keyboard = crate::device::keyboard::Keyboard::try_new(false, true)?;
        self.shared_keyboard = Some(std::rc::Rc::new(std::cell::RefCell::new(keyboard)));
        self.configure(corner, identity);
        Ok(())
    }

    fn watch_visits(&mut self) {
        self.visit_pending = true;
        self.visits = Notebook::installed()
            .and_then(|book| VisitEvents::new(&book))
            .inspect_err(|err| log::warn!("Editor visit notifications unavailable: {err}"))
            .ok();
    }

    pub(super) fn has_successor(&self) -> bool {
        self.offer
            .as_ref()
            .is_some_and(|offer| offer.retained.is_some() || self.shared_successor.is_some())
    }

    pub(super) fn enabled(&self) -> bool {
        self.corner.is_some()
    }

    pub(super) fn composer_busy(&self) -> bool {
        self.subscription.is_some() || self.offer.is_some() || self.baseline.is_some()
    }

    pub(super) fn recheck_visit(&mut self) {
        self.visit_pending |= self.enabled();
    }

    fn confirm_clear(&mut self, receipt: &Reply) -> Result<()> {
        if self.selected.is_none() && matches!(receipt, Reply::DraftPreserved) {
            // The local ledger can verify a retained draft without a page turn.
            // A pending turn alone cannot authorize a shared submission.
            self.recheck_visit();
        }
        ensure!(
            matches!(receipt, Reply::DraftCleared),
            "Editor did not confirm the clear"
        );
        Ok(())
    }

    fn stage_offer(
        &mut self,
        draft: OperationId,
        text: String,
        input: RequestInput,
    ) -> Result<bool> {
        // Taking the baseline can interrupt a reply. Check the exact question
        // against the armed editor before committing to this submission.
        let armed = self.baseline.as_ref().context("Missing editor baseline")?;
        if text.len() > crate::conversation::MAX_REQUEST_BYTES
            || text.trim().is_empty()
            || text
                .chars()
                .any(|c| c.is_control() && !matches!(c, '\n' | '\t'))
            || !(self.enabled() && armed.editor_question_fits(&text)
                || stock_question_fits(false, &text))
        {
            log::warn!("Buddy kept a draft that cannot be submitted intact");
            return Ok(false);
        }
        self.history = None;
        self.offer = Some(Offer {
            armed: self.baseline.take().context("Missing editor baseline")?,
            draft,
            text,
            input,
            retained: None,
        });
        Ok(true)
    }

    pub(super) fn delivered(&mut self, baseline: Option<StockTypedBaseline>) {
        self.history = baseline
            .as_ref()
            .map(|saved| Box::new(LiveExchange::delivered(saved.clone())));
        if self.enabled() {
            self.stage(baseline);
        }
    }
    pub(super) fn arm_selected(
        &mut self,
        conversation: Uuid,
        mut next: Option<StockTypedBaseline>,
    ) {
        // A save may arrive while waiting for the next gesture. Only a fresh
        // completion carries the token. A restored input line can only Submit.
        self.history = next.as_mut().and_then(|saved| {
            LiveExchange::selected(conversation, saved)
                .filter(|_| self.history_supported)
                .map(Box::new)
        });
        if self.enabled() && next.is_some() {
            self.selected = Some(conversation);
            self.stage(next);
        }
    }

    pub(super) fn supports_history(&self) -> bool {
        self.history_supported
    }

    #[cfg(test)]
    pub(super) fn question_fixture(&self) -> Option<&StockTypedBaseline> {
        assert!(self.history.is_none() && self.offer.is_none());
        self.baseline.as_ref()
    }

    pub(super) fn resume_local_question(
        &mut self,
        ledger: &Ledger,
        opened: &super::OpenedOutput,
        root: Uuid,
        save: crate::workflow::resident_output::ReaderReplySave,
    ) {
        let Some(page) = save.baseline else { return };
        let saved = save.observation;
        let binding = opened.association.binding_revision();
        let receipt = opened.association.receipt();
        let runtime = &opened.placement.runtime;
        if saved.document != receipt.observed_document
            || saved.page != receipt.observed_page
            || saved.session != super::runtime_session(runtime)
            || saved.capability_revision != runtime_fingerprint(&runtime.profile_sha256)
            || saved.visit.is_empty()
        {
            return;
        }
        // An empty input line also passes the draft check. Arming Return
        // would suppress the pending visit even on the unchanged question.
        let exact = opened
            .prefix
            .as_ref()
            .and_then(|p| p.saved_revision())
            .is_some_and(|seal| saved.content_revision.as_deref() == Some(seal));
        if let Ok(armed) =
            StockTypedBaseline::arm_saved_question(ledger, saved, binding, root, page)
        {
            self.history = None;
            self.stage((!exact).then_some(armed));
            self.visit_pending |= exact;
        }
    }

    pub(super) fn stage(&mut self, baseline: Option<StockTypedBaseline>) {
        self.baseline = baseline;
    }

    pub(super) fn check_retained_answer(&mut self) {
        self.visit_pending = true;
    }
}

impl StockTypedBaseline {
    pub(in crate::workflow) fn arm_saved_question(
        ledger: &Ledger,
        saved: SourceObservation,
        binding: Uuid,
        root: Uuid,
        page: crate::device::native_text::NativeText,
    ) -> Result<Self> {
        let armed = Self::native_arm(ledger, saved.clone(), binding, root, page.clone())?;
        if !Self::remember_native_reply(ledger, saved, binding, root, page) {
            log::warn!("Could not cache the handwritten question for a later visit");
        }
        Ok(armed)
    }

    pub(in crate::workflow) fn submitted_page(
        notebook: &Notebook,
        identity: &RuntimeIdentity,
        expected: &SourceObservation,
    ) -> Result<Selection> {
        let editor = format!("{}:{}", identity.pid, identity.start_ticks);
        let selected = notebook.select_in(&editor)?;
        ensure!(
            super::runtime_session(identity) == expected.session
                && selected.document() == expected.document
                && selected.page() == expected.page
                && selected.visit == expected.visit,
            "Submitted native page changed"
        );
        Ok(selected)
    }

    pub(super) fn subscription(&self) -> Result<DraftBinding> {
        let (before, after) = self.draft_boundary()?;
        let source = self.observation();
        let page = page_key(source.document, source.page)?;
        Ok(draft_binding(page, before, after))
    }
}

fn page_key(document: Uuid, page: Uuid) -> Result<PageKey> {
    let key = |id: Uuid| NativeId::parse(&id.to_string()).context("Invalid editor page ID");
    Ok(PageKey {
        document: key(document)?,
        page: key(page)?,
    })
}

fn draft_binding(page: PageKey, before: String, after: String) -> DraftBinding {
    DraftBinding {
        page,
        key_combination: 0x0100_0004, // Qt::Key_Return without modifiers
        commit: "\n".into(),
        before,
        after,
    }
}

fn exchange_binding(page: PageKey, previous: &str, exchange: &str) -> Option<DraftBinding> {
    let (before, mut after) = StockTypedBaseline::composer_boundary(previous)?;
    // Prepend the new exchange after the empty input line, ahead of history.
    after.insert_str(1, exchange);
    Some(draft_binding(page, before, after))
}

impl super::ReaderSave {
    // Offer once. Only an exact match after save can authorize a clear.
    pub(super) fn early_subscription(&mut self) -> Option<DraftBinding> {
        if !matches!(
            self.pending,
            Some(
                super::ReaderSavePending::Ordinary(_)
                    | super::ReaderSavePending::Selected(
                        super::SelectedSave::Blank { .. } | super::SelectedSave::Answer(_)
                    )
            )
        ) {
            return None;
        }
        let page = self.released_page.take()?;
        if let Some(previous) = self.watch.prior_transcript() {
            return exchange_binding(page, &previous, &self.expected);
        }
        let (before, after) = StockTypedBaseline::composer_boundary(&self.expected)?;
        Some(draft_binding(page, before, after))
    }
}

impl ResidentSourceOwner {
    #[cfg(test)]
    pub(super) fn check_shared_first_draft(
        &mut self,
        health: &mut ServiceHealth,
        draft: &str,
        mut save: impl FnMut(String),
    ) -> Result<()> {
        use crate::workflow::orchestrator::stock_reader::staged_question_scene;

        assert!(self.editor.selected.is_none() && self.selected_editor_ready());
        let pending = self.reader_save.as_mut().context("Missing first answer")?;
        let offered = pending.early_subscription().context("No early listener")?;
        assert!(pending.early_subscription().is_none());
        assert_eq!(
            format!("{}{}", offered.before, offered.after),
            pending.expected
        );
        let text = format!("{}{draft}{}", offered.before, offered.after);
        self.editor.subscription = Some(Subscription::WaitingForSave(offered));
        for wrong in [
            text.trim_end().trim_end_matches('4').to_owned(),
            text.replace("A: 4", "A: 9"),
        ] {
            assert_ne!(wrong, text);
            save(wrong);
            self.progress_idle(health)?;
            assert!(self.reader_save.is_some() && self.editor.baseline.is_none());
        }
        save(text.clone());
        self.progress_idle(health)?;
        assert!(matches!(
            self.editor.subscription,
            Some(Subscription::VerifiedEarly)
        ));
        let scene = staged_question_scene(&text);
        let (observed, recovered) = self
            .editor
            .baseline
            .take()
            .context("No shared input line")?
            .saved_draft(&scene)?
            .context("First draft lost")?;
        assert!(self.editor.selected.is_some());
        assert_eq!(
            observed.content_revision,
            Some(crate::storage::digest(&scene))
        );
        assert_eq!(recovered, draft);
        Ok(())
    }

    pub(in crate::workflow) fn handle_exchange_history(
        &mut self,
        health: &mut ServiceHealth,
        mut released: crate::device::request_input::ReleasedReaderInput,
        shared: Option<SharedGesture<'_>>,
    ) {
        use crate::device::{interaction::Interaction, request_input::ResidentGesture};
        let action = match released.gesture {
            ResidentGesture::Undo => Interaction::Undo,
            ResidentGesture::Redo => Interaction::Redo,
            _ => return,
        };
        let Some(mut history) = self.editor.history.take() else {
            return;
        };
        let Some(runtime) = self.native_reply_identity() else {
            return;
        };
        // Retire a pending listener before acquiring the same editor connection.
        // It is safe to rearm only from a verified outcome.
        self.cancel_editor();
        self.reconnect = true;
        let ledger = Ledger::new(self.store.clone());
        let result = self.editor_session().and_then(|session| {
            let result = history.handle(
                action,
                (&ledger, shared),
                &runtime,
                session,
                health,
                &mut released.input,
            );
            // The dedicated editor connection has its own durable reservation.
            // Do not turn a missing history reply into a permanent navigation loss.
            session.retire_draft();
            result
        });
        match result {
            Ok(baseline) => {
                if let Some(conversation) = history.shared_conversation() {
                    self.editor.arm_selected(conversation, Some(baseline));
                } else if self.editor.enabled() {
                    self.editor.stage(Some(baseline));
                }
                self.editor.history = Some(history);
            }
            Err(error) => {
                self.editor.visit_pending = true;
                log::info!("Conversation history action stopped: {error:#}");
            }
        }
    }
    fn editor_session(&mut self) -> Result<&mut Session> {
        self.session
            .as_mut()
            .and_then(|s| s.editor())
            .context("Editor session absent")
    }

    fn insert_on_visit(
        &mut self,
        health: &mut ServiceHealth,
        conversation: Uuid,
        insertion: TextInsertion,
        start: &mut dyn FnMut() -> Result<()>,
    ) -> Result<Reply> {
        self.reconnect = true;
        let session = self.editor_session()?;
        let result = session.with_editor(health, true, |client, deadline, progress| {
            client.insert_text_with_progress(
                conversation,
                operation(),
                insertion,
                deadline,
                start,
                progress,
            )
        });
        session.finish_source_request();
        result
    }

    fn retire_subscription(&mut self) {
        if self.editor.subscription.take().is_some() {
            if let Ok(session) = self.editor_session() {
                session.retire_draft();
            }
            self.reconnect = true;
        }
    }

    pub(super) fn cancel_editor(&mut self) {
        self.retire_subscription();
        self.editor.history = None;
        self.editor.baseline = None;
        self.editor.offer = None;
        self.editor.shared_successor = None;
        self.editor.selected = None;
    }

    pub(super) fn confirm_saved_composer(&mut self) {
        if let Some(listener @ Subscription::WaitingForSave(_)) = self.editor.subscription.as_mut()
        {
            if !listener.confirm(self.editor.baseline.as_ref()) {
                // Retire the stale offer but keep the new baseline for a normal wait.
                self.retire_subscription();
            }
        }
    }

    fn finish_typed_listener(&mut self, next: Option<&StockTypedBaseline>) {
        if !self
            .editor
            .subscription
            .as_mut()
            .is_some_and(|listener| listener.confirm(next))
        {
            // Also retire offers rejected before the previous draft cleared.
            self.cancel_editor();
        }
    }

    pub(in crate::workflow) fn keep_reader_notice(
        &mut self,
        generation: Uuid,
        root: Uuid,
        question: &str,
        message: &'static str,
    ) {
        if !self.opened_foreground_interrupted() {
            return;
        }
        self.observe_saved_reader_prefix();
        let Some(opened) = self
            .opened_output
            .as_ref()
            .filter(|page| !page.render_started)
        else {
            return;
        };
        let Some(prefix) = opened
            .prefix
            .as_ref()
            .filter(|p| p.question.as_deref() == Some(question))
        else {
            return;
        };
        let Some(scene) = prefix.saved_revision() else {
            return;
        };
        self.keep_notice(
            opened.association.receipt().conversation,
            revisit::Notice {
                generation,
                root,
                binding: opened.association.binding_revision(),
                scene: scene.to_owned(),
                question: question.to_owned(),
                handwritten: true,
                message,
            },
        );
    }

    pub(in crate::workflow) fn keep_notice(&mut self, conversation: Uuid, notice: revisit::Notice) {
        self.editor.notices.insert(conversation, notice);
        self.editor.visit_pending = true;
    }

    fn check_visit(
        &mut self,
        health: &mut ServiceHealth,
        reader: bool,
        shared: Option<&SelectedAdmission>,
    ) {
        // A second notebook can reopen before the first has saved. Each
        // confirmed live edit keeps its own read-only watch until settlement.
        if !self.editor.returned.is_empty() {
            if let Some(runtime) = self.native_reply_identity() {
                let ledger = Ledger::new(self.store.clone());
                let listen = self.editor.enabled();
                let pending = &mut self.editor.visit_pending;
                self.editor.returned.retain_mut(|returned| {
                    match returned.confirm(&ledger, &runtime) {
                        Ok(false) => return true,
                        Ok(true) => *pending |= listen,
                        Err(err) => log::warn!("Returned answer save unconfirmed: {err:#}"),
                    }
                    false
                });
            }
        }
        let Some(identity) = self.next_visit() else {
            return;
        };
        // Handwriting does not need a keyboard shortcut, but a return edit
        // still requires the installed editor profile that supports InsertText.
        if shared.is_some() && !matches_preview(&identity) {
            return;
        }
        let store = self.store.clone();
        let mut attempted = false;
        let listen = self.editor.enabled();
        let mut deferred = self.editor.deferred.take();
        let mut notices = std::mem::take(&mut self.editor.notices);
        let insert = |conversation: Uuid, insertion, start: &mut dyn FnMut() -> Result<()>| {
            attempted = true;
            self.insert_on_visit(health, conversation, insertion, start)
        };
        let visit = match shared {
            Some(admission) => revisit::shared(admission, &identity, &mut deferred, insert),
            None => revisit::selected(
                &Ledger::new(store),
                &identity,
                reader,
                listen,
                &mut notices,
                insert,
            ),
        };
        self.editor.deferred = deferred;
        self.editor.notices = notices;
        match visit {
            Ok(Some(revisit::Visit::Listen(conversation, armed))) if shared.is_some() => {
                self.editor.arm_selected(conversation, Some(*armed));
            }
            Ok(Some(revisit::Visit::Listen(_, armed))) => self.editor.stage(Some(*armed)),
            Ok(Some(revisit::Visit::Saving(save))) => self.editor.returned.push(*save),
            Err(err) if shared.is_some() && err.is::<revisit::ChangedBeforeInsert>() => {
                // The deferred Shared edit was consumed before the claim. Read
                // the fresh scene once to authenticate the draft for Return.
                self.editor.visit_pending = true;
            }
            Err(err) if attempted => log::warn!("Returning saved answer: {err:#}"),
            // My files and unbound pages have no message to deliver.
            _ => {}
        }
    }

    fn listen_while_saving(
        &mut self,
        health: &mut ServiceHealth,
        binding: DraftBinding,
    ) -> Result<()> {
        self.editor.subscription = Some(Subscription::WaitingForSave(binding.clone()));
        self.editor_session()?
            .start_wait_for_draft(health, operation(), binding, false, None)
    }

    fn poll_editor(&mut self, health: &mut ServiceHealth, wait: DraftWait) -> Result<bool> {
        let request_end = match wait {
            DraftWait::SharedQuestion(end) => Some(end),
            _ => self
                .opened_output
                .as_ref()
                .map(|opened| opened.request_deadline),
        };
        let active_until = request_end
            .map(|end| end.min(std::time::Instant::now() + crate::workflow::indicator::CADENCE));
        if self.editor.subscription.is_none() {
            let binding = if let Some(armed) = self.editor.baseline.as_ref() {
                let binding = armed.subscription()?;
                self.editor.subscription = Some(Subscription::Ordinary);
                binding
            } else if self.editor.enabled() && matches!(wait, DraftWait::Idle) {
                let Some(binding) = self
                    .reader_save
                    .as_mut()
                    .and_then(super::ReaderSave::early_subscription)
                else {
                    return Ok(false);
                };
                self.listen_while_saving(health, binding)?;
                return Ok(false);
            } else {
                return Ok(false);
            };
            #[cfg(test)]
            if let Some(probe) = &mut self.editor.scripted_followup {
                if let Some(text) = probe.unsupported.take() {
                    probe.events.borrow_mut().push("unsupported draft offered");
                    let input = RequestInput::scripted(vec![Ok(vec![])]);
                    return self.receive_offer(
                        input,
                        Some(Reply::DraftSubmitted {
                            draft: operation(),
                            revision: 1,
                            text: text.into(),
                        }),
                    );
                }
                let (peer, reply) = crate::workflow::resident_client::DraftExchange::start(
                    &Ledger::new(self.store.clone()),
                    binding,
                    Uuid::new_v4(),
                    probe.text,
                    false,
                    matches!(wait, DraftWait::Answering),
                )?;
                probe.events.borrow_mut().push("draft offered");
                self.editor.pending_draft = Some(Box::new(peer));
                if probe.after_commit {
                    probe.queued = Some(reply);
                    return Ok(false);
                }
                // Sample input once when receiving the offer and again before retention.
                let input = RequestInput::scripted(vec![Ok(vec![]), Ok(vec![])]);
                return self.receive_offer(input, Some(reply));
            }
            self.editor_session()?.start_wait_for_draft(
                health,
                operation(),
                binding,
                !matches!(wait, DraftWait::Idle),
                active_until,
            )?;
            return Ok(false);
        }
        #[cfg(test)]
        if let Some(reply) = self
            .editor
            .scripted_followup
            .as_mut()
            .and_then(|probe| probe.queued.take())
        {
            let input = RequestInput::scripted(vec![Ok(vec![]), Ok(vec![])]);
            return self.receive_offer(input, Some(reply));
        }
        // Leave the offer on the original peer until the saved page agrees.
        if self.editor.baseline.is_none()
            || matches!(
                self.editor.subscription,
                Some(Subscription::WaitingForSave(_))
            )
            || !self.editor_session()?.draft_ready()?
        {
            return Ok(false);
        }
        let corner = self.editor.corner.clone().context("Shortcut not enabled")?;
        let input = RequestInput::new(corner, None)?;
        let reply = self
            .editor_session()?
            .finish_wait_for_draft(health, active_until)?;
        self.receive_offer(input, reply)
    }

    fn receive_offer(&mut self, mut input: RequestInput, reply: Option<Reply>) -> Result<bool> {
        match reply {
            Some(Reply::DraftSubmitted { draft, text, .. }) => {
                input.require_quiet()?;
                if self
                    .editor
                    .baseline
                    .as_ref()
                    .is_some_and(|armed| armed.already_retained(&text))
                {
                    // Retire this offer without acknowledging or clearing it.
                    // A correction on the same page must still reach Buddy.
                    self.cancel_editor();
                    self.editor.visit_pending = true;
                    return Ok(false);
                }
                let accepted = self.editor.stage_offer(draft, text, input)?;
                if !accepted {
                    // Close only this wait. A fresh Return can use the same
                    // verified page after the user edits the untouched draft.
                    self.retire_subscription();
                }
                Ok(accepted)
            }
            Some(Reply::Rejected(_)) => {
                self.refuse_subscription();
                Ok(false)
            }
            None => Ok(false),
            _ => anyhow::bail!("Unexpected response to editor subscription"),
        }
    }

    fn accept_next(
        &mut self,
        ledger: &Ledger,
        config: &crate::config::Config,
        check_page: impl FnOnce(&mut StockTypedBaseline) -> Result<()>,
    ) -> Result<()> {
        let offer = self
            .editor
            .offer
            .as_mut()
            .context("Missing submitted draft")?;
        check_page(&mut offer.armed)?;
        if let Some(opened) = &self.opened_output {
            crate::workflow::resident_request::before(
                opened.request_deadline,
                "Reader request expired",
            )?;
        }
        offer.retain(ledger, config)
    }

    pub(in crate::workflow) fn resume_shared_question(
        &mut self,
        attempt: &crate::workflow::reader_attempt::Attempt,
        page: &mut crate::workflow::selected_resident_reader::bound::FirstAnswerPage,
    ) -> Result<()> {
        if !self.editor.enabled() || self.canceled || self.fatal {
            return Ok(());
        }
        let Some(prefix) = page
            .prefix
            .as_mut()
            .filter(|p| p.question.is_some() && p.question == attempt.user.text)
        else {
            return Ok(());
        };
        let Some(save) = prefix.output.watch.question_input(&prefix.typed)? else {
            return Ok(());
        };
        let Some(scene) = save.baseline else {
            return Ok(());
        };
        let saved = save.observation;
        let receipt = page.binding.receipt();
        let selected = attempt.selected_first_answer()?;
        let (_, reader) = selected.first_output_admission()?;
        let Some((_, generated)) = selected
            .live_question(&page.binding, prefix.reused.is_some(), &saved)
            .and_then(|active| active.answer)
        else {
            return Ok(());
        };
        ensure!(
            generated.user == attempt.user
                && saved.document == receipt.observed_document
                && saved.page == receipt.observed_page
                && saved.session == receipt.source.session
                && saved.capability_revision == receipt.source.capability_revision
                && !saved.visit.is_empty(),
            "Handwritten follow-up belongs to a different visit"
        );
        // As for an undeliverable-answer notice, Submit must match the
        // generated turn and its original capture. No Save permission.
        let deliver = self.selected_foreground_interrupted()
            && prefix.saved_question().is_some_and(|question| {
                question.content_revision.is_some()
                    && question.content_revision == saved.content_revision
            });
        let root = generated.root.revision_id;
        let revision = generated.turn.revision_id;
        let armed = StockTypedBaseline::remember_shared_question(
            reader,
            saved,
            &page.binding,
            scene,
            root,
            revision,
        )?;
        // Arming Return on an empty draft blocks the pending visit.
        // Keep the saved boundary so a later draft can still reopen.
        if !deliver {
            self.editor.arm_selected(receipt.conversation, Some(armed));
        }
        Ok(())
    }

    /// Reuse the page already parsed by the save watcher. The original page
    /// might now be in the background, so accepting an offer still requires a
    /// fresh check of the editor visit, as it does for a typed question.
    fn watch_handwritten_question(
        &mut self,
        health: &mut ServiceHealth,
        ledger: &Ledger,
        config: &crate::config::Config,
        root: Uuid,
        generated_root: Option<Uuid>,
    ) -> Result<()> {
        if !self.editor.enabled() || self.fatal || self.canceled {
            return Ok(());
        }
        let Some(opened) = &mut self.opened_output else {
            return Ok(());
        };
        let binding_revision = opened.association.binding_revision();
        if self.editor.subscription.is_none() && generated_root.is_some() {
            return Ok(());
        }
        // A declined draft retires its wait, but the saved question is
        // already armed. Only the first wait needs the original save.
        if self.editor.subscription.is_none() && self.editor.baseline.is_none() {
            let Some(save) = opened
                .prefix
                .as_mut()
                .filter(|prefix| prefix.question.is_some())
                .and_then(|prefix| prefix.prewrite.as_mut().ok()?.as_mut())
            else {
                return Ok(());
            };
            let Some(page) = save.baseline.take() else {
                return Ok(());
            };
            ensure!(
                save.observation.capability_revision
                    == runtime_fingerprint(&opened.placement.runtime.profile_sha256),
                "Question save belongs to another editor profile"
            );
            let armed = StockTypedBaseline::native_arm(
                ledger,
                save.observation.clone(),
                binding_revision,
                root,
                page,
            )?;
            // WaitForDraftWithProgress now owns the heading on the new peer.
            self.clear_reader_progress();
            self.editor.stage(Some(armed));
        }
        #[cfg(test)]
        if generated_root.is_none()
            && self
                .editor
                .scripted_followup
                .as_ref()
                .is_some_and(|probe| probe.queued.is_some())
        {
            return Ok(());
        }
        if self.poll_editor(health, DraftWait::Answering)? {
            self.captured_progress(health)?;
            let identity = self
                .opened_output
                .as_ref()
                .context("Handwritten question closed")?
                .placement
                .runtime
                .clone();
            #[cfg(test)]
            let probe = self.editor.scripted_followup.take();
            self.accept_next(ledger, config, |armed| {
                if let Some(answer) = generated_root {
                    armed.advance_question(binding_revision, root, answer)?;
                }
                let expected = armed.observation();
                #[cfg(test)]
                if let Some(probe) = probe {
                    let opened = std::fs::read_to_string(probe.observed_page)?;
                    ensure!(
                        expected.document == probe.document
                            && expected.page == Uuid::parse_str(&opened)?,
                        "Submitted fixture page changed"
                    );
                    return Ok(());
                }
                StockTypedBaseline::submitted_page(
                    &Notebook::installed()?.for_typed_reply(),
                    &identity,
                    expected,
                )
                .map(|_| ())
            })?;
        }
        Ok(())
    }

    fn refuse_subscription(&mut self) {
        if matches!(self.editor.subscription, Some(Subscription::VerifiedEarly)) {
            // The early peer could already have closed before the save.
            // Keep the verified page for its ordinary post-save listener.
            self.retire_subscription();
        } else {
            self.cancel_editor();
        }
    }

    fn editor_submitted(&mut self, health: &mut ServiceHealth, wait: DraftWait) -> Result<bool> {
        self.poll_editor(health, wait).or_else(|error| {
            self.refuse_subscription();
            self.progress(health)?;
            log::warn!("Editor subscription ended: {error:#}");
            Ok(false)
        })
    }

    pub(in crate::workflow) fn shared_keyboard(&self) -> Result<ReplyKeyboard> {
        self.editor
            .shared_keyboard
            .clone()
            .context("Shared Reader keyboard absent")
    }

    pub(super) fn next_visit(&mut self) -> Option<RuntimeIdentity> {
        // A navigation signal can precede the old subscription's refusal.
        // Coalesce it until the editor and the previous save have both settled.
        if let Some(events) = &self.editor.visits {
            match events.changed() {
                Ok(changed) => self.editor.visit_pending |= changed,
                Err(err) => {
                    log::warn!("Editor visit notifications ended: {err}");
                    self.editor.visits = None;
                }
            }
        }
        if !self.editor.visit_pending
            || self.editor.baseline.is_some()
            || self.reader_save.is_some()
        {
            return None;
        }
        let identity = self.native_reply_identity()?;
        self.editor.visit_pending = false;
        Some(identity)
    }

    #[cfg(test)]
    pub(in crate::workflow) fn check_deferred_handwritten_answer(&self, saved: &str) -> Result<()> {
        self.editor
            .deferred
            .as_ref()
            .context("Verified question has no deferred shared answer")?
            .check_tail(saved, "4")
    }

    #[cfg(test)]
    pub(in crate::workflow) fn check_deferred_handwritten_notice(
        &mut self,
        reader: &SelectedAdmission,
        saved: &str,
        policy: (
            crate::storage::sync::selected::ReaderPreferences,
            crate::storage::selection::SelectionToken,
        ),
    ) -> Result<Option<(SourceObservation, Uuid)>> {
        let runtime = self
            .session
            .as_ref()
            .context("Missing shared editor session")?
            .identity();
        revisit::SharedReturn::check_notice_return(
            &mut self.editor.deferred,
            reader,
            &runtime,
            saved,
            policy,
        )
        .map(Some)
    }

    pub(in crate::workflow) fn revisit_shared_blank(&mut self) {
        self.editor.recheck_visit();
    }

    fn selected_editor_ready(&self) -> bool {
        self.editor.selected.is_some()
            || (self.editor.enabled()
                && self
                    .reader_save
                    .as_ref()
                    .is_some_and(|save| save.released_page.is_some()))
    }

    fn wait_when_idle(
        &self,
        idle: Option<&crate::device::input_observer::InputObserver>,
        watch_visits: bool,
    ) -> Result<()> {
        let Some(input) = idle else { return Ok(()) };
        // A held gesture, unconfirmed save or live composer still needs
        // short checks. A queued Submit must not wake us until its save.
        if !input.quiescent()
            || self.reader_save.is_some()
            || !self.editor.returned.is_empty()
            || self.editor.subscription.is_some()
            || self.editor.baseline.is_some()
            || (watch_visits && self.editor.visit_pending)
        {
            return input.wait_for_input(crate::device::request_input::INPUT_POLL_INTERVAL);
        }
        // Input and visit events wake immediately. Bound silent periods so
        // the service still checks its owner and the input device inventory.
        let visits = self.editor.visits.as_ref().filter(|_| watch_visits);
        input
            .wait_for_activity(
                std::time::Duration::from_millis(250),
                visits.map(VisitEvents::descriptor),
            )
            .map(|_| ())
    }

    pub(in crate::workflow) fn check_selected_editor(
        &mut self,
        health: &mut ServiceHealth,
        reader: Option<&SelectedAdmission>,
        idle: Option<&crate::device::input_observer::InputObserver>,
    ) -> Result<()> {
        // A saved handwritten reply needs the live editor but no shortcut.
        let watching = reader.filter(|_| {
            self.editor.enabled()
                || self.editor.deferred.is_some()
                || !self.editor.returned.is_empty()
        });
        if let Some(reader) = watching {
            self.check_visit(health, true, Some(reader));
        }
        if self.selected_editor_ready() && self.editor_submitted(health, DraftWait::Idle)? {
            return Err(Submitted.into());
        }
        self.wait_when_idle(idle, watching.is_some())
    }

    // Observe saves independently of visits so an unfinished question in one
    // notebook never prevents using another. Only a visit can deliver a reply.
    pub(super) fn check_late_question_save(&mut self) {
        let Some(mut question) = self.late_question.take() else {
            return;
        };
        let result = match question.observe() {
            Ok(None) => {
                self.late_question = Some(question);
                return;
            }
            Ok(Some(scene)) => question
                .pending
                .confirm(&Ledger::new(self.store.clone()), &scene),
            Err(error) => Err(error),
        };
        match result {
            Ok(()) => {
                log::info!("Late question save confirmed. Answer awaits the original page.");
                self.editor.visit_pending = true;
            }
            Err(_) => log::warn!("Late question save unconfirmed. Kept answer in history."),
        }
    }

    pub(in crate::workflow) fn check_editor(
        &mut self,
        health: &mut ServiceHealth,
        reader: bool,
        idle: Option<&crate::device::input_observer::InputObserver>,
    ) -> Result<()> {
        self.check_late_question_save();
        self.check_visit(health, reader, None);
        if self.editor_submitted(health, DraftWait::Idle)? {
            return Err(Submitted.into());
        }
        self.wait_when_idle(idle, true)
    }
}

impl Workflow {
    pub(in crate::workflow) fn insert_typed_text(
        &mut self,
        session: &str,
        conversation: Uuid,
        insertion: TextInsertion,
        start: &mut dyn FnMut() -> Result<()>,
    ) -> Result<Reply> {
        let owner = self
            .resident_source
            .as_mut()
            .context("Missing editor owner")?;
        let health = self
            .service_health
            .as_mut()
            .context("Missing editor health")?;
        let identity = owner
            .native_reply_identity()
            .context("Typed editor ended")?;
        ensure!(
            matches_preview(&identity)
                && super::runtime_session(&identity) == session
                && owner.editor.subscription.is_none()
                && owner.editor.offer.is_none(),
            "Typed editor changed or has another Submit"
        );
        owner.insert_on_visit(health, conversation, insertion, start)
    }

    /// The edit has finished. Queue Return on this connection until the
    /// saved reply provides the matching page, transcript and revision.
    pub(in crate::workflow) fn listen_for_typed_save(
        &mut self,
        selected: &Selection,
        previous: &crate::device::native_text::NativeText,
        exchange: &str,
    ) {
        let (Some(owner), Some(health)) = (&mut self.resident_source, &mut self.service_health)
        else {
            return;
        };
        if !owner.editor.enabled()
            || owner.editor.subscription.is_some()
            || owner.editor.offer.is_some()
        {
            return;
        }
        let Ok(page) = page_key(selected.document(), selected.page()) else {
            return;
        };
        let Some(binding) = exchange_binding(page, &previous.text(), exchange) else {
            return;
        };
        if let Err(error) = owner.listen_while_saving(health, binding) {
            owner.retire_subscription();
            log::warn!("Submit will wait for the saved reply: {error:#}");
        }
    }

    pub(in crate::workflow) fn defer_shared_answer(&mut self, answer: revisit::SharedReturn) {
        if let Some(owner) = self.resident_source.as_mut() {
            // A service follows one selected document. A later generated
            // answer supersedes the earlier selected winner.
            owner.editor.deferred = Some(Box::new(answer));
            owner.editor.visit_pending = true;
        }
    }

    pub(in crate::workflow) fn deliver_selected_offer(
        &mut self,
        config: &std::path::Path,
    ) -> Result<()> {
        let editor = &mut self
            .resident_source
            .as_mut()
            .context("Selected Reader ended")?
            .editor;
        let conversation = editor
            .selected
            .context("Selected Reader conversation missing")?;
        let offer = editor
            .offer
            .take()
            .context("Selected Reader offer missing")?;
        let retained = editor.shared_successor.take().map(|scope| *scope);
        let result = self.submit_selected_native_message(config, conversation, offer, retained);
        let healthy = !self.runtime_failed();
        let owner = self
            .resident_source
            .as_mut()
            .context("Selected Reader ended")?;
        let next = result
            .as_ref()
            .ok()
            .filter(|reply| healthy && reply.delivery.is_ok())
            .and_then(|reply| reply.next.as_ref());
        owner.finish_typed_listener(next);
        let reply = result?;
        reply.delivery?;
        if healthy {
            owner.editor.arm_selected(conversation, reply.next);
        }
        Ok(())
    }

    pub(in crate::workflow) fn has_editor_successor(&self) -> bool {
        self.resident_source
            .as_ref()
            .is_some_and(|owner| owner.editor.has_successor())
    }

    pub(in crate::workflow) fn check_handwritten_submit(
        &mut self,
        ledger: &Ledger,
        config: &crate::config::Config,
        root: Uuid,
        generated_root: Option<Uuid>,
    ) -> Result<()> {
        let (Some(owner), Some(health)) = (&mut self.resident_source, &mut self.service_health)
        else {
            return Ok(());
        };
        if !owner.editor.has_successor() {
            if let Err(error) =
                owner.watch_handwritten_question(health, ledger, config, root, generated_root)
            {
                owner.cancel_editor();
                owner.captured_progress(health)?;
                log::warn!("Handwritten follow-up listener unavailable: {error:#}");
            }
        }
        if owner.editor.has_successor() {
            return Err(Submitted.into());
        }
        Ok(())
    }

    pub(in crate::workflow) fn check_shared_handwritten_submit(
        &mut self,
        attempt: &crate::workflow::reader_attempt::Attempt,
        page: &mut crate::workflow::selected_resident_reader::bound::FirstAnswerPage,
    ) -> Result<()> {
        if self.has_editor_successor() {
            return Err(Submitted.into());
        }
        if let Err(error) = self.watch_shared_handwriting(attempt, page) {
            self.end_next_message_wait();
            self.check_captured_selected_answer_progress()?;
            log::warn!("Shared handwritten follow-up listener unavailable: {error:#}");
        }
        if self.has_editor_successor() {
            return Err(Submitted.into());
        }
        Ok(())
    }

    fn watch_shared_handwriting(
        &mut self,
        attempt: &crate::workflow::reader_attempt::Attempt,
        page: &mut crate::workflow::selected_resident_reader::bound::FirstAnswerPage,
    ) -> Result<()> {
        let (Some(owner), Some(health)) = (&mut self.resident_source, &mut self.service_health)
        else {
            return Ok(());
        };
        if !owner.editor.enabled() {
            return Ok(());
        }
        let Some(prefix) = &mut page.prefix else {
            return Ok(());
        };
        let Ok(Some(save)) = &mut prefix.prewrite else {
            return Ok(());
        };
        let selected = attempt.selected_first_answer()?;
        let Some(active) =
            selected.live_question(&page.binding, prefix.reused.is_some(), &save.observation)
        else {
            return Ok(());
        };
        let (policy, _) = selected.first_output_admission()?;
        if active.answer.is_some() && owner.editor.subscription.is_none() {
            // Generation may consume an existing Return, never start a new wait.
            return Ok(());
        }
        if owner.editor.subscription.is_none() && owner.editor.baseline.is_none() {
            let Some(baseline) = save.baseline.take() else {
                return Ok(());
            };
            // Keep the original readback for the claim. The composer uses the
            // same exact boundary for checking the user's subsequent draft.
            let mut observation = save.observation.clone();
            observation.evidence_procedure =
                crate::conversation::selected_reviewed_save::INSTALLED_SAVED_DRAFT.into();
            observation.order_revision = None;
            let armed = StockTypedBaseline::saved_selected_reply(
                observation,
                page.binding.binding_revision(),
                active.root.revision_id,
                baseline,
            )?;
            owner.clear_reader_progress();
            owner
                .editor
                .arm_selected(page.binding.receipt().conversation, Some(armed));
        }
        if !owner.poll_editor(health, DraftWait::SharedQuestion(policy.deadline()))? {
            return Ok(());
        }
        let mut offer = owner.editor.offer.take().context("Shared draft missing")?;
        owner.captured_progress(health)?;
        let identity = owner
            .session
            .as_ref()
            .context("Shared editor closed")?
            .identity();
        crate::workflow::resident_request::before(policy.deadline(), "Reader request expired")?;
        let Some(retained) = self.retain_shared_handwritten_submit(
            policy.config_path(),
            &identity,
            &mut offer,
            active,
        )?
        else {
            self.keep_shared_question(offer.armed);
            return Ok(());
        };
        // Only this live session can clear the draft. Keep it through finalization.
        let editor = &mut self
            .resident_source
            .as_mut()
            .context("Shared editor ended")?
            .editor;
        editor.shared_successor = Some(Box::new(retained));
        editor.offer = Some(offer);
        Ok(())
    }

    pub(in crate::workflow) fn take_editor_offer(&mut self) -> Option<Offer> {
        self.resident_source.as_mut()?.editor.offer.take()
    }

    pub(in crate::workflow) fn keep_shared_question(&mut self, armed: StockTypedBaseline) {
        if let Some(owner) = self.resident_source.as_mut() {
            owner.retire_subscription();
            owner.editor.stage(Some(armed));
        }
    }

    /// Use only the question just presented by the running request. A visit
    /// notification for a different page must never replace its listener.
    pub(in crate::workflow) fn poll_next_submit(
        &mut self,
        question: Option<StockTypedBaseline>,
        queued_only: bool,
    ) -> Result<bool> {
        let Some(owner) = self.resident_source.as_mut().filter(|o| o.editor.enabled()) else {
            return Ok(false);
        };
        // At commit only consume a ready offer on the existing peer.
        if queued_only && owner.editor.subscription.is_none() {
            return Ok(false);
        }
        if owner.editor.offer.is_some() {
            return Err(Submitted.into());
        }
        if let Some(armed) = question {
            owner.editor.stage(Some(armed));
        }
        let health = self
            .service_health
            .as_mut()
            .context("Missing editor health")?;
        // The question is already on the page. Share the successor listener
        // so displaying progress never competes with the next Submit.
        owner.editor_submitted(health, DraftWait::Answering)
    }

    pub(in crate::workflow) fn next_editor_message(
        &mut self,
        ledger: &Ledger,
        notebook: &Notebook,
        config: &crate::config::Config,
        question: Option<StockTypedBaseline>,
        generated: Option<(&HistoricalPageAssociation, Uuid)>,
    ) -> Result<()> {
        if self.poll_next_submit(question, generated.is_some())? {
            let owner = self
                .resident_source
                .as_mut()
                .context("Missing editor owner")?;
            let accepted = owner
                .native_reply_identity()
                .context("Editor visit ended")
                .and_then(|identity| {
                    owner.accept_next(ledger, config, |armed| {
                        if let Some((binding, root)) = generated {
                            armed.advance_question(
                                binding.binding_revision(),
                                binding.root_revision(),
                                root,
                            )?;
                        }
                        StockTypedBaseline::submitted_page(notebook, &identity, armed.observation())
                            .map(|_| ())
                    })
                });
            match accepted {
                Ok(()) => return Err(Submitted.into()),
                Err(error) => {
                    owner.cancel_editor();
                    log::warn!("Next draft was not accepted: {error:#}");
                }
            }
        }
        Ok(())
    }

    // The listener is about to retire. An explicit Submit always owns its
    // offer. Otherwise the verified question can still protect the next draft.
    pub(in crate::workflow) fn take_waiting_question(&mut self) -> Option<StockTypedBaseline> {
        let owner = self.resident_source.as_mut()?;
        if owner.editor.offer.is_some() {
            return None;
        }
        owner.editor.baseline.take()
    }

    pub(in crate::workflow) fn end_next_message_wait(&mut self) {
        if let Some(owner) = self.resident_source.as_mut() {
            if owner.editor.offer.is_none() {
                owner.cancel_editor();
            }
        }
    }

    pub(in crate::workflow) fn clear_editor_draft(
        &mut self,
        input: &mut RequestInput,
        conversation: Uuid,
        draft: OperationId,
    ) -> Result<()> {
        let owner = self
            .resident_source
            .as_mut()
            .context("Missing editor owner")?;
        let health = self
            .service_health
            .as_mut()
            .context("Missing editor health")?;
        let receipt =
            owner
                .editor_session()?
                .with_editor(health, false, |client, deadline, progress| {
                    client.acknowledge_draft_with_progress(
                        conversation,
                        draft,
                        draft,
                        true,
                        deadline,
                        &mut || {
                            progress()?;
                            input.require_quiet()
                        },
                    )
                })?;
        owner.editor.confirm_clear(&receipt)?;
        // The acknowledged draft no longer needs its connection. A later
        // question can now subscribe with its own operation and boundary.
        owner.cancel_editor();
        Ok(())
    }

    pub(in crate::workflow) fn finish_editor_offer(
        &mut self,
        reply: Result<EditorReply>,
    ) -> Result<()> {
        let healthy = !self.runtime_failed();
        let editor = self.resident_source.as_mut().and_then(|owner| {
            let next = reply
                .as_ref()
                .ok()
                .filter(|_| healthy)
                .and_then(|r| r.next.as_ref());
            owner.finish_typed_listener(next);
            healthy.then_some(&mut owner.editor)
        });
        reply?.finish(editor)
    }
}

#[cfg(test)]
pub(in crate::workflow) fn check_shared_draft_rearm(
    reader: &std::sync::Arc<SelectedAdmission>,
    armed: StockTypedBaseline,
    correction: &str,
) -> Result<StockTypedBaseline> {
    let mut workflow = Workflow::selected_owned_reader_fixture(reader.clone());
    let mut owner = ResidentSourceOwner::new(
        super::InstalledReaderSelection::fixture(),
        reader.writer_store().clone(),
    );
    owner.editor.enable_shortcut_fixture();
    owner.editor.subscription = Some(Subscription::Ordinary);
    workflow.resident_source = Some(owner);
    workflow.keep_shared_question(armed);
    // An answer finishing now must not open a new wait or submit the edit.
    assert!(!workflow.poll_next_submit(None, true)?);
    assert!(workflow.take_editor_offer().is_none());
    let owner = workflow.resident_source.as_mut().unwrap();
    assert!(owner.editor.subscription.is_none());
    owner.editor.subscription = Some(Subscription::Ordinary);
    assert!(owner.receive_offer(
        RequestInput::scripted(vec![Ok(vec![])]),
        Some(Reply::DraftSubmitted {
            draft: operation(),
            revision: 2,
            text: correction.into(),
        }),
    )?);
    let fresh = workflow
        .take_editor_offer()
        .context("Lost corrected Return")?;
    assert_eq!(fresh.text, correction);
    assert!(fresh.retained.is_none() && workflow.take_editor_offer().is_none());
    Ok(fresh.armed)
}

#[cfg(test)]
pub(in crate::workflow) fn check_typed_listener(
    previous: &str,
    exchange: &str,
    saved: &StockTypedBaseline,
) -> Result<()> {
    let expected = saved.subscription()?;
    let offered = exchange_binding(expected.page, previous, exchange)
        .context("Missing early Submit boundary")?;
    let mut changed = offered.clone();
    changed.after.push('!');
    assert!(!Subscription::WaitingForSave(changed).confirm(Some(saved)));
    let mut listener = Subscription::WaitingForSave(offered);
    assert!(listener.confirm(Some(saved)));
    assert!(matches!(listener, Subscription::VerifiedEarly));

    // The same verified Local or Shared page can accept an edited draft.
    let mut editor = DraftInput::default();
    editor.stage(Some(saved.clone()));
    let submit = |editor: &mut DraftInput, text: &str| {
        editor.stage_offer(operation(), text.to_owned(), RequestInput::scripted(vec![]))
    };
    let longest = "a".repeat(crate::device::keyboard::STOCK_TEXT_LIMIT - "Q: \n".len());
    for text in [
        "don’t look online",
        "24 ÷ 6",
        "a\x08b",
        "a\x1bb",
        &format!("{longest}b"),
    ] {
        assert!(!submit(&mut editor, text)?);
        assert!(editor.offer.is_none());
        assert_eq!(editor.baseline.as_ref().unwrap().subscription()?, expected);
    }
    assert!(submit(&mut editor, &longest)?);
    assert_eq!(editor.offer.unwrap().text, longest);

    let mut editor = DraftInput::default();
    editor.enable_shortcut_fixture();
    let limit = "÷".repeat(2048);
    editor.stage(Some(saved.clone()));
    for text in ["a\x08b", "a\x1bb", "a\0b", " \n", &format!("{limit}a")] {
        assert!(!submit(&mut editor, text)?);
        assert!(editor.offer.is_none());
        assert_eq!(editor.baseline.as_ref().unwrap().subscription()?, expected);
    }
    for text in [
        "don’t look online",
        "24 ÷ 6",
        "24 ÷ 6\nthen double it",
        &limit,
    ] {
        assert!(submit(&mut editor, text)?);
        let accepted = editor.offer.take().unwrap();
        assert_eq!(accepted.text, text);
        assert_eq!(accepted.armed.subscription()?, expected);
        editor.stage(Some(accepted.armed));
    }
    Ok(())
}

#[cfg(test)]
pub(in crate::workflow) fn check_failed_reply_subscription(
    saved: &StockTypedBaseline,
) -> Result<()> {
    let expected = saved.subscription()?;
    for (corner, next, armed) in [
        (Some(TriggerCorner::LowerRight), Some(saved.clone()), true),
        (Some(TriggerCorner::LowerRight), None, false),
        (None, Some(saved.clone()), false),
    ] {
        let mut editor = DraftInput {
            corner,
            ..Default::default()
        };
        let reply = EditorReply {
            delivery: Err(anyhow::anyhow!("provider failed")),
            next,
        };
        let error = reply.finish(Some(&mut editor)).unwrap_err();
        assert_eq!(error.to_string(), "provider failed");
        assert!(editor.history.is_none() && editor.offer.is_none() && !editor.visit_pending);
        let subscription = editor
            .baseline
            .take()
            .map(|page| page.subscription())
            .transpose()?;
        assert!(subscription.as_ref() == armed.then_some(&expected));
        assert!(editor.confirm_clear(&Reply::Indeterminate).is_err());
        assert!(!editor.visit_pending);
        editor.confirm_clear(&Reply::DraftCleared)?;
        assert!(!editor.visit_pending);
        assert!(editor.confirm_clear(&Reply::DraftPreserved).is_err());
        assert_eq!(editor.visit_pending, editor.enabled());
        editor.visit_pending = false;
        editor.selected = Some(Uuid::new_v4());
        assert!(editor.confirm_clear(&Reply::DraftPreserved).is_err());
        assert!(!editor.visit_pending);
    }
    Ok(())
}
