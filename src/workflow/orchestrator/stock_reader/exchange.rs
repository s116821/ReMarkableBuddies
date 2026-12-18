//! One local presentation can be undone and restored in its original visit.
//! Persisted conversations and cached draft boundaries never arm this owner.
use super::*;
use crate::{
    device::interaction::Interaction,
    workflow::{
        exchange_history::{
            self, Content, Edit, EditAction, Effect, History, OutcomeStatus, PageBackend,
            PageOwner, PageState, PresentationReceipt,
        },
        resident_output::development::saved_reader::{
            draft_scene, project_reply_baseline, scene_characters,
        },
        resident_supervisor::{health::ServiceHealth, recovery::activation::Session},
    },
};
use remarkable_open_sdk::{
    native_adapter::{Reply, RuntimeIdentity, TextSpan},
    OperationId, Uuid as NativeId,
};

pub(in crate::workflow) struct LiveExchange {
    saved: StockTypedBaseline,
    history: History,
    armed: Option<OwnedSpan>,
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
        }
    }

    pub(in crate::workflow) fn handle(
        &mut self,
        action: Interaction,
        ledger: &Ledger,
        runtime: &RuntimeIdentity,
        session: &mut Session,
        health: &mut ServiceHealth,
        input: &mut RequestInput,
    ) -> Result<StockTypedBaseline> {
        input.require_quiet()?;
        let book = Notebook::installed()?.for_typed_reply();
        let opened = StockTypedBaseline::submitted_page(&book, runtime, self.saved.observation())?;
        let mut receipt = None;
        if self.armed.is_none() {
            let (owned, delivered) = claim(ledger, &self.saved, &opened)?;
            receipt = Some(delivered);
            self.armed = Some(owned);
        }
        let owned = self.armed.as_mut().context("Missing live exchange")?;
        let conversation = owned.conversation;
        let mut backend = Page {
            ledger,
            runtime,
            session,
            health,
            input,
            book,
            opened,
            receipt,
            saved: &mut self.saved,
            owned,
        };
        if backend.receipt.is_some() {
            self.history.arm(ledger, conversation, &mut backend)?;
        }
        match self.history.handle(action, ledger, &mut backend) {
            OutcomeStatus::Applied => {
                ensure!(
                    StockTypedBaseline::remember_native_reply(
                        ledger,
                        self.saved.observation.clone(),
                        self.saved.binding_revision,
                        self.saved
                            .root_revision
                            .context("Missing history revision")?,
                        self.saved.page.clone(),
                    ),
                    "History save could not update the draft boundary"
                );
            }
            OutcomeStatus::NoChange => {}
            OutcomeStatus::Refused => anyhow::bail!("History ownership changed"),
            OutcomeStatus::ReconcileRequired => anyhow::bail!("History save unconfirmed"),
        }
        Ok(self.saved.clone())
    }
}

// The latest completed ledger turn must refer to this exact local write.
// Its formatter determines the span. There is no search for Q/A delimiters.
fn claim(
    ledger: &Ledger,
    saved: &StockTypedBaseline,
    opened: &Selection,
) -> Result<(OwnedSpan, PresentationReceipt)> {
    let observation = saved.observation();
    let binding = saved.current_native_binding(ledger)?;
    let conversation = binding.receipt().conversation;
    let owner = PageOwner {
        document: observation.document,
        page: observation.page,
        session: observation.session.clone(),
        visit: observation.visit.clone(),
    };
    let view = exchange_history::project(ledger, conversation, &owner, "")?;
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
    let (header, body) = saved.draft_boundary()?;
    let handwritten = question.id != crate::writer::stage(pair.id, "composer-user");
    let (_, remainder, _) = revisit::question_boundary(&saved.page, &question.text, handwritten)?;
    let displayed = if handwritten {
        ledger.installed_answer_body(conversation, question.id, &answer.text)?
    } else {
        &answer.text
    };
    let tail = format_answer_after_question(displayed);
    let after = remainder
        .strip_prefix(&tail)
        .context("Latest answer changed")?;
    let span = TextSpan {
        page: opened.facts.page(),
        before: header.clone(),
        text: body[..body.len() - after.len()].to_owned(),
        after: after.to_owned(),
    };
    let state = PageState {
        owner,
        content: Content {
            header,
            composer: String::new(),
            status: String::new(),
            unrelated: String::new(),
            exchanges: view.exchanges,
        },
        seal: observation
            .content_revision
            .clone()
            .context("Missing presentation revision")?,
    };
    let receipt = PresentationReceipt {
        operation: completion.native_operation,
        page: state.clone(),
        root_revision: view.root,
        binding_revision: view.binding,
    };
    Ok((
        OwnedSpan {
            conversation,
            span,
            state,
        },
        receipt,
    ))
}

struct Page<'a> {
    ledger: &'a Ledger,
    runtime: &'a RuntimeIdentity,
    session: &'a mut Session,
    health: &'a mut ServiceHealth,
    input: &'a mut RequestInput,
    book: Notebook,
    opened: Selection,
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
        let (observation, bytes) = draft_scene(self.runtime, &self.opened.facts)?;
        ensure!(
            observation.visit == self.opened.visit
                && observation.content_revision.as_deref() == Some(self.owned.state.seal.as_str())
                && native_text::read(&bytes)? == self.saved.page,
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
        let expected = if remove {
            format!("{}{}", span.before, span.after)
        } else {
            format!("{}{}{}", span.before, span.text, span.after)
        };
        let conversation = self.owned.conversation;
        crate::workflow::resident_client::require_draft_available(
            self.ledger.store(),
            conversation,
        )?;
        let (current, page) =
            self.session
                .with_editor(self.health, true, |client, deadline, progress| {
                    let mut start = || {
                        self.saved.current_native_binding(self.ledger)?;
                        ensure!(watch.stable()?, "History changed during admission");
                        Ok(())
                    };
                    let mut check = || {
                        progress()?;
                        self.input.require_quiet()
                    };
                    let reply = if remove {
                        client.remove_text_with_progress(
                            conversation,
                            operation,
                            span.clone(),
                            deadline,
                            &mut start,
                            &mut check,
                        )?
                    } else {
                        client.insert_text_with_progress(
                            conversation,
                            operation,
                            span.clone(),
                            deadline,
                            &mut start,
                            &mut check,
                        )?
                    };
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
                        ensure!(page.text() == expected, "History save changed other text");
                        verify_surroundings(&self.saved.page, &page, remove)?;
                        if watch.stable()? {
                            break Ok((current, page));
                        }
                    }
                })?;
        self.owned.state.seal = current
            .content_revision
            .clone()
            .context("History save missing")?;
        self.owned.state.content = edit.expected.clone();
        self.saved.observation = current;
        self.saved.page = page;
        Ok(())
    }
}

pub(super) fn verify_surroundings(
    before: &native_text::NativeText,
    after: &native_text::NativeText,
    remove: bool,
) -> Result<()> {
    let (complete, shorter) = if remove {
        (before, after)
    } else {
        (after, before)
    };
    let mut projected = complete.clone();
    project_reply_baseline(&mut projected, scene_characters(shorter))?;
    ensure!(
        &projected == shorter,
        "History save changed layout, ink or older text"
    );
    Ok(())
}
