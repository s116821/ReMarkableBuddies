//! One answer saved on this tablet can be undone and restored in its original visit.
//! Persisted conversations and cached draft boundaries never arm this owner.
use super::*;
use crate::{
    conversation::SelectedAdmission,
    device::interaction::Interaction,
    storage::{
        selection::{SelectedEffectPin, SelectionToken},
        sync::{
            mode::SyncModeToken,
            selected::{ReaderPhase, ReaderPreferences},
        },
    },
    workflow::{
        exchange_history::{
            self, Content, Edit, EditAction, Effect, History, OutcomeStatus, PageBackend,
            PageOwner, PageState, PresentationReceipt,
        },
        resident_output::development::saved_reader::draft_scene,
        resident_supervisor::{health::ServiceHealth, recovery::activation::Session},
    },
};
use remarkable_open_sdk::{
    native_adapter::{Command, Reply, RuntimeIdentity, TextSpan},
    OperationId, Uuid as NativeId,
};

#[cfg(test)]
mod tests;
#[cfg(test)]
pub(super) use tests::check_shared_history;

pub(in crate::workflow) struct LiveExchange {
    saved: StockTypedBaseline,
    history: History,
    armed: Option<OwnedSpan>,
    // The latest scene changes on every toggle. The selected completion does not.
    shared: Option<(Uuid, SourceObservation)>,
}

pub(in crate::workflow) struct SharedGesture<'a> {
    pub reader: &'a SelectedAdmission,
    pub config: &'a std::path::Path,
    pub mode: &'a SyncModeToken,
}

struct SharedEdit<'a> {
    reader: &'a SelectedAdmission,
    conversation: Uuid,
    original: &'a SourceObservation,
    // Keep the mode lease and the selected document, catalog and preference
    // pins until the actual page save has been checked. No mutex spans I/O.
    policy: ReaderPreferences,
    _pin: SelectedEffectPin<'a>,
}

impl<'a> SharedGesture<'a> {
    fn admit(
        self,
        saved: &StockTypedBaseline,
        original: &'a (Uuid, SourceObservation),
        started: Instant,
    ) -> Result<SharedEdit<'a>> {
        let (policy, current) = ReaderPreferences::open_editor(
            self.reader.writer_store().clone(),
            self.config.to_owned(),
            self.reader,
            started,
        )?;
        ensure!(
            policy.mode_token() == self.mode && saved.shared_history.as_deref() == Some(&current),
            "Shared answer or mode changed"
        );
        let pin = pin_history(self.reader, &policy, &current)?;
        Ok(SharedEdit {
            reader: self.reader,
            conversation: original.0,
            original: &original.1,
            policy,
            _pin: pin,
        })
    }
}

fn pin_history<'a>(
    reader: &'a SelectedAdmission,
    policy: &ReaderPreferences,
    token: &SelectionToken,
) -> Result<SelectedEffectPin<'a>> {
    let [catalog, preference] = policy.gates();
    let mut reads = policy.reads(ReaderPhase::Acquisition)?;
    SelectedAdmission::with_gates(&[reader, catalog, preference], |store| {
        policy.verify_locked(store, reader, token, &mut reads)?;
        policy.require_acquisition_time()?;
        reader.writer_store().pin_selected_effect(
            token,
            Uuid::new_v4(),
            &[catalog.scope(), preference.scope()],
            &mut reads,
        )
    })
}

struct OwnedSpan {
    conversation: Uuid,
    span: TextSpan,
    state: PageState,
}

impl LiveExchange {
    pub(in crate::workflow) fn delivered(saved: StockTypedBaseline) -> Self {
        Self {
            saved,
            history: History::default(),
            armed: None,
            shared: None,
        }
    }

    pub(in crate::workflow) fn selected(
        conversation: Uuid,
        saved: &mut StockTypedBaseline,
    ) -> Option<Self> {
        let token = saved.shared_history.take()?;
        let mut live = Self::delivered(saved.clone());
        live.saved.shared_history = Some(token);
        live.shared = Some((conversation, saved.observation.clone()));
        Some(live)
    }

    pub(in crate::workflow) fn shared_conversation(&self) -> Option<Uuid> {
        self.shared.as_ref().map(|(id, _)| *id)
    }

    pub(in crate::workflow) fn handle(
        &mut self,
        action: Interaction,
        (ledger, shared): (&Ledger, Option<SharedGesture<'_>>),
        runtime: &RuntimeIdentity,
        session: &mut Session,
        health: &mut ServiceHealth,
        input: &mut RequestInput,
    ) -> Result<StockTypedBaseline> {
        input.require_quiet()?;
        let shared = match (shared, &self.shared) {
            (Some(gesture), Some(original)) => {
                ensure!(
                    gesture.reader.uses_store(ledger.store()),
                    "History store changed"
                );
                Some(gesture.admit(&self.saved, original, Instant::now())?)
            }
            (None, None) => None,
            _ => anyhow::bail!("History mode changed"),
        };
        let book = Notebook::installed()?.for_typed_reply();
        let opened = StockTypedBaseline::submitted_page(&book, runtime, self.saved.observation())?;
        let (current, bytes) = draft_scene(runtime, &opened.facts)?;
        let (page, composer) = self.saved.history_scene(&current, &bytes)?;
        let owner = PageOwner {
            document: current.document,
            page: current.page,
            session: current.session.clone(),
            visit: current.visit.clone(),
        };
        let projected = shared
            .as_ref()
            .map(|held| {
                exchange_history::project_selected(
                    held.reader,
                    self.saved
                        .shared_history
                        .as_deref()
                        .context("Shared save absent")?,
                    held.conversation,
                    &owner,
                    &composer,
                    held.original,
                )
            })
            .transpose()?;
        let mut receipt = None;
        if self.armed.is_none() {
            let local;
            let (conversation, view, operation, displayed) =
                if let (Some(held), Some((view, operation, displayed))) = (&shared, &projected) {
                    (held.conversation, view, *operation, displayed.as_str())
                } else {
                    local = claim_local(ledger, &self.saved, &owner, &composer)?;
                    (local.0, &local.1, local.2, local.3.as_str())
                };
            let (owned, delivered) = claim(
                &self.saved,
                &opened,
                owner,
                composer,
                conversation,
                view,
                (operation, displayed),
            )?;
            receipt = Some(delivered);
            self.armed = Some(owned);
        }
        let owned = self.armed.as_mut().context("Missing live exchange")?;
        let conversation = owned.conversation;
        let mut backend = Page {
            ledger,
            shared: shared.as_ref(),
            runtime,
            session,
            health,
            input,
            book,
            opened,
            first_read: Some(current),
            page,
            receipt,
            saved: &mut self.saved,
            owned,
        };
        let result = if let Some((view, _, _)) = projected {
            if backend.receipt.is_some() {
                self.history
                    .arm_projected(ledger, conversation, &mut backend, view.clone())?;
            }
            self.history
                .handle_projected(action, ledger, &mut backend, &view)
        } else {
            if backend.receipt.is_some() {
                self.history.arm(ledger, conversation, &mut backend)?;
            }
            self.history.handle(action, ledger, &mut backend)
        };
        match result {
            OutcomeStatus::Applied | OutcomeStatus::NoChange => {}
            OutcomeStatus::Refused => anyhow::bail!("History ownership changed"),
            OutcomeStatus::ReconcileRequired => anyhow::bail!("History save unconfirmed"),
        }
        let mut next = self.saved.clone();
        if let Some(held) = shared {
            next.observation = held.original.clone();
            next.shared_history = None;
        }
        Ok(next)
    }
}

fn claim_local(
    ledger: &Ledger,
    saved: &StockTypedBaseline,
    owner: &PageOwner,
    composer: &str,
) -> Result<(Uuid, exchange_history::Projection, Uuid, String)> {
    let observation = saved.observation();
    let binding = saved.current_native_binding(ledger)?;
    let conversation = binding.receipt().conversation;
    let view = exchange_history::project(ledger, conversation, owner, composer)?;
    ensure!(
        view.root == binding.root_revision() && view.binding == binding.binding_revision(),
        "Conversation changed during presentation lookup"
    );
    let pair = view.exchanges.first().context("No rendered exchange")?;
    let [question, answer] = pair.turns.as_slice() else {
        anyhow::bail!("Latest exchange is incomplete");
    };
    let record = ledger
        .store()
        .value(Namespace::Conversation, answer.id)?
        .context("Missing presented answer")?;
    let Record::Turn(turn) = Ledger::decode(&record)? else {
        anyhow::bail!("Missing presented turn");
    };
    let completion = turn.completion.context("No confirmed answer save")?;
    ensure!(
        completion.observation == *observation
            && completion.exact_text == answer.text
            && turn.exchange == pair.id
            && record.revision_id == answer.revision,
        "The current answer differs from the original presentation"
    );
    let handwritten = question.id != crate::writer::stage(pair.id, "composer-user");
    let displayed = if handwritten {
        ledger.installed_answer_body(conversation, question.id, &answer.text)?
    } else {
        &answer.text
    }
    .to_owned();
    Ok((conversation, view, completion.native_operation, displayed))
}

fn claim(
    saved: &StockTypedBaseline,
    opened: &Selection,
    owner: PageOwner,
    composer: String,
    conversation: Uuid,
    view: &exchange_history::Projection,
    (operation, displayed): (Uuid, &str),
) -> Result<(OwnedSpan, PresentationReceipt)> {
    ensure!(
        Some(view.root) == saved.root_revision && view.binding == saved.binding_revision,
        "Saved exchange no longer owns this conversation"
    );
    let observation = saved.observation();
    let pair = view.exchanges.first().context("No rendered exchange")?;
    let [question, _] = pair.turns.as_slice() else {
        anyhow::bail!("Latest exchange is incomplete");
    };
    let handwritten = question.id != crate::writer::stage(pair.id, "composer-user");
    let (header, body) = saved.history_boundary()?;
    let (_, remainder, _) = revisit::question_boundary(&saved.page, &question.text, handwritten)?;
    let tail = format_answer_after_question(displayed);
    let after = remainder
        .strip_prefix(&tail)
        .context("Latest answer changed")?;
    let span = TextSpan {
        page: opened.facts.page(),
        before: format!(
            "{}\n{composer}\n",
            crate::conversation_layout::CONVERSATION_TITLE
        ),
        text: body[..body.len() - after.len()].to_owned(),
        after: after.to_owned(),
    };
    let state = PageState {
        owner,
        content: Content {
            header,
            composer,
            status: String::new(),
            unrelated: String::new(),
            exchanges: view.exchanges.clone(),
        },
        seal: observation
            .content_revision
            .clone()
            .context("Missing presentation revision")?,
    };
    Ok((
        OwnedSpan {
            conversation,
            span,
            state: state.clone(),
        },
        PresentationReceipt {
            operation,
            page: state,
            root_revision: view.root,
            binding_revision: view.binding,
        },
    ))
}

struct Page<'a> {
    ledger: &'a Ledger,
    shared: Option<&'a SharedEdit<'a>>,
    runtime: &'a RuntimeIdentity,
    session: &'a mut Session,
    health: &'a mut ServiceHealth,
    input: &'a mut RequestInput,
    book: Notebook,
    opened: Selection,
    first_read: Option<SourceObservation>,
    page: native_text::NativeText,
    receipt: Option<PresentationReceipt>,
    saved: &'a mut StockTypedBaseline,
    owned: &'a mut OwnedSpan,
}

impl PageBackend for Page<'_> {
    fn take_presentation(&mut self) -> Option<PresentationReceipt> {
        self.receipt.take()
    }

    fn observe(&mut self) -> Result<PageState> {
        self.input.require_quiet()?;
        // The first read supplied the exact live editor prefix. Subsequent
        // observations must match the seal, including every draft byte.
        let observation = match self.first_read.take() {
            Some(current) => current,
            None => draft_scene(self.runtime, &self.opened.facts)?.0,
        };
        ensure!(
            observation.visit == self.opened.visit
                && observation.content_revision.as_deref() == Some(self.owned.state.seal.as_str()),
            "History page changed"
        );
        Ok(self.owned.state.clone())
    }

    fn apply(&mut self, edit: &Edit) -> Effect {
        match self.apply_exact(edit) {
            Ok(()) => Effect::Verified {
                operation: edit.operation,
                page: Box::new(self.owned.state.clone()),
            },
            Err(error) => {
                log::info!("Owned exchange edit stopped: {error:#}");
                Effect::Unknown
            }
        }
    }
}

impl Page<'_> {
    fn apply_exact(&mut self, edit: &Edit) -> Result<()> {
        let remove = match edit.action {
            EditAction::Undo => true,
            EditAction::Redo => false,
            _ => anyhow::bail!("Not a history edit"),
        };
        let operation = OperationId(
            NativeId::parse(&edit.operation.to_string()).context("Invalid history operation")?,
        );
        let mut watch = SceneEvents::new(self.book.scene_path(&self.opened)?)?;
        ensure!(
            self.observe()? == edit.before && watch.stable()?,
            "History preimage changed"
        );
        let span = &self.owned.span;

        let proof = crate::workflow::resident_client::HistorySave::new(
            self.owned.state.seal.clone(),
            match self.shared {
                Some(held) => self.saved.shared_history_baseline(
                    held.reader,
                    held.original,
                    &self.page,
                    span,
                    remove,
                )?,
                None => self
                    .saved
                    .history_baseline(self.ledger, &self.page, span, remove)?,
            },
        );
        let conversation = self.owned.conversation;
        crate::workflow::resident_client::require_draft_available(
            self.ledger.store(),
            conversation,
        )?;
        let (current, page) =
            self.session
                .with_editor(self.health, true, |client, deadline, progress| {
                    let mut start = || {
                        if let Some(held) = self.shared {
                            held.policy.require_acquisition_time()?;
                        } else {
                            self.saved.current_native_binding(self.ledger)?;
                        }
                        ensure!(watch.stable()?, "History changed during admission");
                        Ok(())
                    };
                    let mut check = || {
                        progress()?;
                        self.input.require_quiet()
                    };
                    let command = if remove {
                        Command::RemoveText(span.clone())
                    } else {
                        Command::InsertText(span.clone())
                    };
                    let reply = client.edit_history_with_progress(
                        conversation,
                        operation,
                        (command, proof),
                        deadline,
                        &mut start,
                        &mut check,
                    )?;
                    ensure!(
                        matches!(
                            (remove, reply),
                            (true, Reply::TextRemoved) | (false, Reply::TextInserted)
                        ),
                        "History edit not confirmed by the editor"
                    );
                    // Reuse the editor exchange deadline. The save event wakes us immediately.
                    loop {
                        watch.wait_for_save(deadline, &mut check)?;
                        let (current, bytes) = draft_scene(self.runtime, &self.opened.facts)?;
                        ensure!(current.visit == self.opened.visit, "History visit changed");
                        if current.content_revision == self.saved.observation.content_revision {
                            continue;
                        }
                        let page = native_text::read(&bytes)?;

                        if watch.stable()? {
                            break Ok((current, page));
                        }
                    }
                })?;
        let transcript = if let Some(held) = self.shared {
            self.saved.confirm_shared_history(
                held.reader,
                conversation,
                held.original,
                &current,
                operation,
                page,
            )?
        } else {
            let binding = self.saved.current_native_binding(self.ledger)?;
            StockTypedBaseline::confirm_history(
                self.ledger,
                &binding,
                &current,
                Some(operation),
                || Ok(page),
            )?
            .context("History save missing")?
        };
        self.owned.state.seal = current
            .content_revision
            .clone()
            .context("History save missing")?;
        self.owned.state.content = edit.expected.clone();
        self.saved.observation = current;
        self.saved.page = transcript;
        Ok(())
    }
}
