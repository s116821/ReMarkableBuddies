//! Explicit editor submissions on an existing shared Buddy page.
use super::*;
use crate::{
    conversation::{
        receiving::FrozenRequestContext,
        selected_reviewed_save::{
            submit, submit_reader, SelectedReaderRequest, SelectedReviewedSave,
            SelectedSubmittedReader,
        },
        SelectedBindingInspection, Turn,
    },
    conversation_layout::{stock_draft_matches, writer_draft_text},
    workflow::conversation_dispatch::{TypedReplyDelivery, CHOOSE_DRAFT},
};

mod page;
mod reply;

/// A typed question retained in shared storage before the editor clears the draft.
pub struct SharedStockReader {
    reader: Arc<SelectedAdmission>,
    policy: ReaderPreferences,
    binding: SelectedBindingCandidate,
    submitted: SelectedSubmittedReader,
    previous: native_text::NativeText,
}

impl SharedStockReader {
    pub fn user(&self) -> &Turn {
        self.submitted.user()
    }

    pub fn user_revision(&self) -> Uuid {
        self.submitted.user_ref().revision_id
    }

    fn commit(
        reader: Arc<SelectedAdmission>,
        (policy, token): (ReaderPreferences, SelectionToken),
        (conversation, operation): (Uuid, Uuid),
        observation: &SourceObservation,
        baseline: &[u8],
        edited: &[u8],
    ) -> Result<Self> {
        ensure!(
            !operation.is_nil()
                && observation.content_revision.as_deref() == Some(digest(edited).as_str()),
            "Shared Reader Submit no longer matches this edit"
        );
        let binding = bound_page(&reader, &token, conversation, observation)?;
        let previous = native_text::read(baseline)?;
        history_heading_steps(&previous)?;
        let text = crate::workflow::resident_output::development::saved_reader::TopInsertion::Draft
            .read(&previous, &native_text::read(edited)?)?;
        let mut user = turn(
            conversation,
            operation,
            Role::User,
            Outcome::Interpreted,
            Some(text.clone()),
        )?;
        user.id = crate::writer::stage(operation, "composer-user");
        let submitted = submit_reader(&reader, &policy, &binding, observation, user, &text)?;
        Ok(Self {
            reader,
            policy,
            binding,
            submitted,
            previous,
        })
    }
}

fn bound_page(
    reader: &SelectedAdmission,
    token: &SelectionToken,
    conversation: Uuid,
    observation: &SourceObservation,
) -> Result<SelectedBindingCandidate> {
    let SelectedBindingInspection::HistoricalCandidate(binding) = reader.inspect_buddy_binding(
        token,
        conversation,
        observation.document,
        observation.page,
    )?
    else {
        anyhow::bail!("Shared Submit requires a bound conversation page")
    };
    Ok(*binding)
}

fn checked_scene(
    origin: &SourceObservation,
    cleared: &SourceObservation,
    scene: &[u8],
) -> Result<native_text::NativeText> {
    ensure!(
        cleared.document == origin.document
            && cleared.page == origin.page
            && cleared.visit == origin.visit
            && cleared.session == origin.session
            && cleared.capability_revision == PROCEDURE
            && cleared.evidence_procedure == PROCEDURE
            && cleared.content_revision.as_deref() == Some(digest(scene).as_str()),
        "Shared stock visit or post-clear scene differs"
    );
    let page = native_text::read(scene)?;
    history_heading_steps(&page)?;
    Ok(page)
}

/// The selected Store has durably accepted this editor submission. Only the
/// original commit supplies the second half of the stock Save handoff.
pub struct SharedStockSave {
    reader: Arc<SelectedAdmission>,
    policy: ReaderPreferences,
    binding: SelectedBindingCandidate,
    submitted: SelectedReviewedSave,
}

impl SharedStockSave {
    pub fn user(&self) -> &Turn {
        self.submitted.user()
    }

    pub fn user_revision(&self) -> Uuid {
        self.submitted.user_ref().revision_id
    }
}

impl Workflow {
    fn shared_composer(
        &self,
        config_path: &Path,
        native_editor: bool,
    ) -> Result<(Arc<SelectedAdmission>, ReaderPreferences, SelectionToken)> {
        let reader = self
            .selected
            .as_ref()
            .context("Shared service absent")?
            .admission();
        let open = if native_editor {
            ReaderPreferences::open_editor
        } else {
            ReaderPreferences::open
        };
        let (policy, token) = open(
            reader.writer_store().clone(),
            config_path.to_owned(),
            &reader,
            Instant::now(),
        )?;
        Ok((reader, policy, token))
    }

    /// Called by the editor only on Submit. The operation identifies this edit
    /// across retries. The baseline is the conversation before typing began.
    pub fn submit_shared_stock_reader(
        &self,
        config_path: &Path,
        conversation: Uuid,
        operation: Uuid,
        observation: &SourceObservation,
        baseline: &[u8],
        edited: &[u8],
    ) -> Result<SharedStockReader> {
        let (reader, policy, token) = self.shared_composer(config_path, false)?;
        SharedStockReader::commit(
            reader,
            (policy, token),
            (conversation, operation),
            observation,
            baseline,
            edited,
        )
    }

    /// Consume the original submission once the editor has restored the page.
    /// A stale read leaves the original pending for the matching clear event.
    /// This prepares context only and does not send a request to the provider.
    pub fn prepare_shared_stock_reader(
        &self,
        pending: &mut Option<SharedStockReader>,
        cleared: &SourceObservation,
        cleared_scene: &[u8],
    ) -> Result<FrozenRequestContext> {
        self.take_shared_reader(pending, cleared, cleared_scene)
            .map(|(_, request)| request.context)
    }

    fn take_shared_reader(
        &self,
        pending: &mut Option<SharedStockReader>,
        cleared: &SourceObservation,
        cleared_scene: &[u8],
    ) -> Result<(SharedStockReader, SelectedReaderRequest)> {
        let submission = pending
            .as_ref()
            .context("No pending shared Reader submission")?;
        let current = self
            .selected
            .as_ref()
            .context("Shared service absent")?
            .admission();
        ensure!(
            Arc::ptr_eq(&submission.reader, &current),
            "Shared service changed after submission"
        );
        let page = checked_scene(submission.submitted.visit(), cleared, cleared_scene)?;
        ensure!(
            page == submission.previous,
            "Shared Reader clear changed the conversation"
        );
        let context =
            submission
                .submitted
                .context(&current, &submission.policy, &submission.binding)?;
        Ok((
            pending
                .take()
                .context("No pending shared Reader submission")?,
            context,
        ))
    }

    /// Retain a deliberate editor Save before the editor clears its input.
    pub fn submit_shared_stock_save(
        &self,
        config_path: &Path,
        observation: &SourceObservation,
        user: Turn,
        text: &str,
    ) -> Result<SharedStockSave> {
        let (reader, policy, token) = self.shared_composer(config_path, false)?;
        let binding = bound_page(&reader, &token, user.conversation, observation)?;
        let submitted = submit(&reader, &policy, &binding, observation, user, text)?;
        Ok(SharedStockSave {
            reader,
            policy,
            binding,
            submitted,
        })
    }

    /// Export the submitted draft after the editor has verified its post-clear
    /// scene. A later page change only affects where the status can be shown.
    pub fn finish_shared_stock_save(
        &mut self,
        submission: SharedStockSave,
        cleared: SourceObservation,
        cleared_scene: &[u8],
        mut input: RequestInput,
    ) -> Result<TypedReplyDelivery> {
        let SharedStockSave {
            reader,
            policy,
            binding,
            submitted,
        } = submission;
        let current = self
            .selected
            .as_ref()
            .context("Shared service absent")?
            .admission();
        ensure!(
            Arc::ptr_eq(&reader, &current),
            "Shared service changed after submission"
        );
        let ledger = Ledger::new(reader.writer_store().clone());
        ensure!(
            binding.binding_revision() == submitted.binding().revision_id
                && binding.receipt().conversation == submitted.user().conversation,
            "Submitted shared stock owner differs"
        );
        let previous = checked_scene(submitted.visit(), &cleared, cleared_scene)?;
        let text = previous.text();
        let (_, history) = text
            .split_once("\n\n")
            .context("Cleared stock heading absent")?;
        let reviewed = if let Some(draft) = submitted.draft() {
            if let Some(question) = &draft.request {
                let markdown = draft
                    .written
                    .text
                    .as_deref()
                    .context("Reviewed shared draft text missing")?;
                let rendered = writer_draft_text(markdown, draft.about.as_deref())?;
                let plain = writer_draft_text(markdown, None)?;
                stock_draft_matches(history, question, &rendered, &plain)
            } else {
                false
            }
        } else {
            false
        };

        let notebook = Notebook::installed()?.for_typed_reply();
        let (token, message) = if !reviewed {
            (submitted.token().clone(), CHOOSE_DRAFT)
        } else if !notebook.is_saved_notebook(cleared.document)? {
            (
                submitted.token().clone(),
                "Draft saved. Shared export from PDF pages is unavailable.",
            )
        } else {
            save::reviewed(&ledger, (&reader, &policy), &binding, &submitted)
        };
        let user = submitted.user();
        let request = user
            .text
            .as_deref()
            .context("Missing shared typed request")?;
        let result = (|| {
            let page = notebook.select_in(&cleared.session)?;
            ensure!(
                page.document() == cleared.document
                    && page.page() == cleared.page
                    && page.visit == cleared.visit,
                "Shared conversation page changed after submission"
            );
            let target = StockOutputTarget {
                notebook: &notebook,
                opened: &page,
                baseline: Some(cleared_scene),
                inserted: false,
            };
            writer::present(
                self,
                &reader,
                &policy,
                &binding,
                &target,
                (&mut input, None),
                (token, user.exchange),
                (request, message, message),
            )
        })();
        Ok(match result {
            Ok(()) => TypedReplyDelivery::Confirmed,
            Err(error) => {
                log::info!(
                    "Shared typed Save finished without a confirmed page receipt: {error:#}"
                );
                TypedReplyDelivery::AwaitingPage
            }
        })
    }
}

#[cfg(test)]
impl SharedStockReader {
    pub(crate) fn check_arithmetic_followup(
        reader: Arc<SelectedAdmission>,
        preferences: (ReaderPreferences, SelectionToken),
        receipt: &BindingReceipt,
        original: (&Turn, &Turn),
        model: &mut dyn LLMEngine,
        saved: &str,
        (prompt, expected): (&str, &str),
    ) -> Result<String> {
        use super::super::tests::staged_question_scene;
        let workflow = Workflow::selected_owned_reader_fixture(reader.clone());
        let baseline = staged_question_scene(saved);
        let insert = |exchange: &str| saved.replacen("\n\n", &format!("\n\n{exchange}"), 1);
        let edited = staged_question_scene(&saved.replacen("\n\n", &format!("\n{prompt}\n"), 1));
        let mut observation = SourceObservation {
            document: receipt.observed_document,
            page: receipt.observed_page,
            session: "typed-session".into(),
            visit: "typed-visit".into(),
            order_revision: Some(digest(&serde_json::to_vec(&receipt.observed_order)?)),
            content_revision: Some(digest(&edited)),
            capability_revision: PROCEDURE.into(),
            evidence_procedure: PROCEDURE.into(),
        };
        let submission = Self::commit(
            reader,
            preferences,
            (receipt.conversation, Uuid::new_v4()),
            &observation,
            &baseline,
            &edited,
        )?;
        let submitted = submission.user().clone();
        assert_eq!(submitted.text.as_deref(), Some(prompt));
        assert!(submitted.sources.is_empty());
        let mut pending = Some(submission);
        assert!(workflow
            .prepare_shared_stock_reader(&mut pending, &observation, &edited)
            .is_err());
        observation.content_revision = Some(digest(&baseline));
        let mut other = observation.clone();
        other.page = Uuid::new_v4();
        assert!(workflow
            .prepare_shared_stock_reader(&mut pending, &other, &baseline)
            .is_err());
        let (scope, request) =
            workflow.take_shared_reader(&mut pending, &observation, &baseline)?;
        assert!(workflow
            .prepare_shared_stock_reader(&mut pending, &observation, &baseline)
            .is_err());
        assert_eq!(request.context.request(), &submitted);
        if original.0.outcome == Outcome::Failed {
            assert!(request.context.history().is_empty());
            assert!(request.source.targets.is_empty());
            assert!(request.source.target_uses.is_empty());
        } else if prompt == "double that" {
            let [question, answer] = request.context.history() else {
                anyhow::bail!("Expected exactly the first exchange in prior history")
            };
            assert_eq!((question, answer), original);
        }
        assert_eq!(request.source.sources.len(), 1);
        assert_eq!(request.source.sources[0].turn, original.0.id);
        assert_eq!(
            request.source.bound_memory_document(observation.document),
            Some(observation.document)
        );

        // Use the same guarded scene claims as the installed keyboard path.
        // The editor and its save notifications are modeled here.
        use crate::workflow::resident_source::SelectedFirstOutputTarget;
        use remarkable_open_sdk::{native_adapter::ReaderFacts, PageKey, Uuid as PageUuid};
        let id = |value: Uuid| PageUuid::parse(&value.to_string()).context("invalid page ID");
        let document = id(observation.document)?;
        let target = id(observation.page)?;
        let opened = Selection {
            facts: ReaderFacts::new(
                PageKey {
                    document,
                    page: target,
                },
                vec![id(receipt.source.page)?, target],
            )
            .map_err(|error| anyhow::anyhow!("typed page: {error:?}"))?,
            session: observation.session.clone(),
            visit: observation.visit.clone(),
            template: "Blank".into(),
            pdf: None,
        };
        let proof = SelectedFirstOutputTarget::for_reused_stock(
            &scope.binding,
            &opened,
            &digest(&baseline),
        )?;
        let (pin, token) = page::claim_question(&scope, &proof)?;
        drop(pin);
        let (accepted, generated) = scope.respond(&token, request, model, &mut || Ok(()))?;
        assert_eq!(generated.user, submitted);
        assert_eq!(generated.written.text.as_deref(), Some(expected));
        assert_eq!(generated.written.exchange, submitted.exchange);
        assert_eq!(generated.written.outcome, Outcome::Generated);
        let prefix = crate::workflow::resident_output::format_question(prompt);
        let proof = SelectedFirstOutputTarget::for_reused_stock(
            &scope.binding,
            &opened,
            &digest(&staged_question_scene(&insert(&prefix))),
        )?;
        let (pin, pending, tail) = page::claim_answer(
            &scope,
            &proof,
            &accepted,
            &generated,
            Keyboard::rm2_maps_text,
        )?;
        drop(pin);
        let updated = insert(&format!("{prefix}{tail}"));
        let Some(pending) = pending else {
            assert_eq!(
                tail,
                format_answer_after_question(
                    crate::conversation_feedback::SAVED_ANSWER_UNDISPLAYABLE
                )
            );
            return Ok(updated);
        };
        assert_eq!(updated, insert(&format_exchange(prompt, expected)));
        let saved = SourceObservation {
            content_revision: Some(digest(&staged_question_scene(&updated))),
            evidence_procedure: crate::conversation::STOCK_SUBMITTED_READBACK.into(),
            ..proof.source().clone()
        };
        pending.complete(saved)?;
        Ok(updated)
    }
}
