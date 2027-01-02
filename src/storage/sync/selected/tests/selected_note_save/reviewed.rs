use super::*;
use crate::conversation::{
    selected_reviewed_save::submit, Mode, Role, SelectedWriterAcknowledgment, Turn,
};

pub(super) struct ReviewedCase<'a> {
    pub(super) fixture: &'a WriterFixture,
    pub(super) api: &'a http::Api,
    pub(super) destination: &'a ConfiguredDestination,
    pub(super) draft: &'a SelectedWriterAcknowledgment,
    pub(super) observation: SourceObservation,
}

pub(super) fn exercise(case: ReviewedCase<'_>, step_worker: impl Fn() + Sync) -> Result<()> {
    let ReviewedCase {
        fixture,
        api,
        destination,
        draft,
        observation,
    } = case;
    let store = &fixture.correction.a;
    let ledger = Ledger::new(store.clone());
    let conversation = draft.written.conversation;
    let page = observation.page;
    let document = observation.document;
    let markdown = draft
        .written
        .text
        .as_deref()
        .context("fixture draft absent")?;
    assert_eq!(markdown, "# Draft\n\nx = 7");
    assert!(api.state.lock().unwrap().requests.is_empty());

    const SAVE: &str = "save that note";
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?;
    let (_cancel, canceled) = tokio::sync::watch::channel(false);
    let mut original_association = None;
    let mut prior_user: Option<Turn> = None;
    for _ in 0..2 {
        let (policy, token) = ReaderPreferences::from_binding(
            store.clone(),
            fixture.path.clone(),
            &fixture.writer,
            Instant::now(),
            fixture.correction.binding.clone(),
            |_| panic!("established Reader opened new transport"),
        )?;
        let SelectedBindingInspection::HistoricalCandidate(binding) = fixture
            .writer
            .inspect_buddy_binding(&token, conversation, document, page)?
        else {
            anyhow::bail!("reviewed save lost its bound Buddy page");
        };
        let submit_user =
            |user| submit(&fixture.writer, &policy, &binding, &observation, user, SAVE);
        if let Some(repeated) = prior_user.take() {
            let requests = api.state.lock().unwrap().requests.len();
            assert!(
                submit_user(repeated).is_err(),
                "old submit was accepted again"
            );
            assert_eq!(api.state.lock().unwrap().requests.len(), requests);
        }
        let exchange = Uuid::new_v4();
        let now = u64::try_from(
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)?
                .as_millis(),
        )?;
        let user = Turn {
            id: writer::stage(exchange, "composer-user"),
            conversation,
            exchange,
            sequence: 0,
            role: Role::User,
            mode: Mode::Reader,
            outcome: Outcome::Interpreted,
            text: Some(SAVE.into()),
            sources: Vec::new(),
            correction_of: None,
            created_ms: now,
            updated_ms: now,
            completion: None,
        };
        assert!(crate::conversation::selected_reviewed_save::submit_reader(
            &fixture.writer,
            &policy,
            &binding,
            &observation,
            user.clone(),
            SAVE
        )
        .is_err());
        let submitted = submit_user(user.clone())?;
        prior_user = Some(user.clone());
        let journal =
            SelectedNoteExport::from_reviewed(&fixture.writer, &policy, &binding, &submitted)?;
        let note = journal.note();
        assert_eq!(note.title, "Draft");
        assert_eq!(note.markdown, "x = 7");
        assert_eq!(note.conversation, conversation);
        let association = destination.association_id(conversation, note.correlation);
        let original = original_association.get_or_insert(association);
        assert_eq!(*original, association);

        let owner = ExportOwner::acquire(&ledger).context("reviewed fixture exporter busy")?;
        let mut observed = ExportObservation::default();
        let mut after_admission = |phase, _: &Ledger| {
            if matches!(phase, ExportPhase::AfterAdmission) {
                step_worker();
            }
        };
        let mut control = ExportControl {
            input: None,
            guard: None,
            selected: Some(&journal),
            observation: &mut observed,
            event: &mut after_admission,
            deadline: Some(journal.deadline()),
        };
        let report = runtime.block_on(destination.export_owned(
            &ledger,
            note,
            canceled.clone(),
            &owner,
            Some(&mut control),
        ));
        assert_eq!(report.status, ExportStatus::VerifiedCurrent, "{report:?}");
        assert!(
            SelectedNoteExport::from_reviewed(&fixture.writer, &policy, &binding, &submitted)
                .is_err(),
            "an already-consumed reviewed receipt reopened the sender"
        );
        let persisted = ledger
            .export_association(conversation, association)?
            .context("reviewed export association absent")?;
        assert_eq!(persisted.outcome, Outcome::Completed);
        let state = api.state.lock().unwrap();
        let remote = state
            .capacities
            .as_ref()
            .context("Capacities fixture missing")?;
        let page = remote
            .page
            .as_ref()
            .context("reviewed export did not save a page")?;
        assert_eq!(page["id"], json!(remote.object));
        assert_eq!(
            persisted.native_note.as_deref(),
            Some(remote.object.to_string().as_str())
        );
        assert!(page["blocks"]["content"][1].to_string().contains("x = 7"));
        drop(state);
        assert_eq!(
            api.count("POST"),
            1,
            "fresh Save must not create a second note"
        );

        let selected = store
            .selected_snapshot(&fixture.scope, MAX_ITEMS)?
            .context("selected reviewed store missing")?;
        let records = SelectedDomainProjection::from_snapshot(&selected)?.inspect(conversation)?;
        assert_eq!(
            records
                .iter()
                .filter(|record| matches!(record, Record::Turn(turn)
                if turn.exchange == exchange && turn.role == Role::User && turn.id == user.id
                && turn.text.as_deref() == Some(SAVE)))
                .count(),
            1
        );
        assert!(records
            .iter()
            .any(|record| matches!(record, Record::Turn(turn) if turn == &draft.written)));
        assert!(!records.iter().any(|record| matches!(record, Record::Turn(turn)
            if turn.exchange == exchange && turn.role == Role::Assistant && turn.outcome == Outcome::Generated)));
    }
    Ok(())
}
