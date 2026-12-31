use super::*;

struct Editor {
    receipt: Option<PresentationReceipt>,
    state: PageState,
    writes: u8,
}

impl PageBackend for Editor {
    fn take_presentation(&mut self) -> Option<PresentationReceipt> {
        self.receipt.take()
    }

    fn observe(&mut self) -> Result<PageState> {
        Ok(self.state.clone())
    }

    fn apply(&mut self, edit: &Edit) -> Effect {
        assert_eq!(self.state, edit.before);
        self.writes += 1;
        self.state.seal = edit.operation.to_string();
        self.state.content = edit.expected.clone();
        Effect::Verified {
            operation: edit.operation,
            page: Box::new(self.state.clone()),
        }
    }
}

/// Use the selected save and the actual native span from the blank-chat test.
/// The editor models applying the span without a physical tablet.
pub(in crate::workflow::orchestrator::stock_reader) fn check_shared_history(
    reader: &SelectedAdmission,
    policy: &ReaderPreferences,
    conversation: Uuid,
    opened: &Selection,
    saved: &StockTypedBaseline,
    bytes: &[u8],
    previous: &SelectionToken,
) -> Result<()> {
    let mut submit = saved.clone();
    let live = LiveExchange::selected(conversation, &mut submit).context("No live grant")?;
    assert!(LiveExchange::selected(conversation, &mut submit).is_none());
    let saved = &live.saved;
    let token = saved.shared_history.as_deref().unwrap();
    assert!(pin_history(reader, policy, previous).is_err());
    let _pin = pin_history(reader, policy, token)?;
    let original = saved.observation();
    let owner = PageOwner {
        document: original.document,
        page: original.page,
        session: original.session.clone(),
        visit: original.visit.clone(),
    };
    let (page, composer) = saved.history_scene(original, bytes)?;
    let (view, operation, text) = exchange_history::project_selected(
        reader,
        token,
        conversation,
        &owner,
        &composer,
        original,
    )?;
    let (owned, receipt) = claim(
        saved,
        opened,
        owner,
        composer,
        conversation,
        &view,
        (operation, &text),
    )?;
    let span = &owned.span;
    assert_eq!(
        page.text(),
        format!("{}{}{}", span.before, span.text, span.after)
    );
    saved.shared_history_baseline(reader, original, &page, span, true)?;
    let mut editor = Editor {
        receipt: Some(receipt),
        state: owned.state,
        writes: 0,
    };
    let full = editor.state.content.clone();
    let mut shorter = full.clone();
    shorter.exchanges.remove(0);
    let ledger = Ledger::new(reader.writer_store().clone());
    let mut history = History::default();
    history.arm_projected(&ledger, conversation, &mut editor, view.clone())?;
    for (gesture, expected) in [(Interaction::Undo, shorter), (Interaction::Redo, full)] {
        for status in [OutcomeStatus::Applied, OutcomeStatus::NoChange] {
            assert_eq!(
                history.handle_projected(gesture, &ledger, &mut editor, &view),
                status
            );
            assert_eq!(editor.state.content, expected);
        }
    }
    assert_eq!(editor.writes, 2);
    reader.with_current(token, |_| Ok(()))
}
