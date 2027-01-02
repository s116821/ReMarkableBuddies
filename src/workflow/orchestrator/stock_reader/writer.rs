//! Save an ordinary Writer draft from the captured stock notebook page.
mod circled;
mod export;
pub(super) mod notebook;
pub(super) use circled::{generate_circled, AfterDraft};
pub(super) use export::{export_stock_draft, PageSave};

use super::{clock_ms, stock_binding, Orchestrator, PROCEDURE};
use crate::{
    conversation::{
        ExpectedHeads, ImageUse, Ledger, Mode, Outcome, Role, SourceObservation, TextScope, Turn,
        WriterSelection,
    },
    handwriting::ConfirmedContext,
    llm::LLMEngine,
    retrieval::notebook::admit_target,
    storage::{digest, Media, Namespace, Uuid},
    workflow::conversation_dispatch::Dispatch,
    writer,
};
use anyhow::{ensure, Context, Result};
use std::{io::Cursor, time::Instant};

pub(super) struct DraftInput<'a> {
    pub(super) conversation: Uuid,
    pub(super) operation: Uuid,
    pub(super) answer_page: Uuid,
    pub(super) expected_root: ExpectedHeads,
    pub(super) source: &'a SourceObservation,
    pub(super) page_number: u32,
    pub(super) png: Vec<u8>,
    pub(super) request: String,
    pub(super) guidance: Option<String>,
    pub(super) handwriting: Option<&'a ConfirmedContext>,
}

impl DraftInput<'_> {
    fn retain_source(&self, ledger: &Ledger) -> Result<ExpectedHeads> {
        self.retain_source_for(ledger, writer::stage(self.operation, "source-capture"))
    }

    fn retain_source_for(&self, ledger: &Ledger, turn: Uuid) -> Result<ExpectedHeads> {
        let binding = stock_binding(ledger, self.source.document, self.answer_page)?
            .context("Stock Writer conversation page has no binding")?;
        let receipt = binding.receipt();
        ensure!(
            receipt.evidence_origin == PROCEDURE
                && self.source.evidence_procedure == PROCEDURE
                && self.source.capability_revision == PROCEDURE
                && receipt.conversation == self.conversation
                && receipt.source.document == self.source.document
                && receipt.source.page == self.source.page
                && self.expected_root.0.len() == 1
                && self.expected_root.0.contains(&binding.root_revision()),
            "Stock Writer source or conversation changed"
        );
        ensure!(
            ledger.expected(Namespace::Conversation, turn)?.0.is_empty(),
            "Stock Writer already started this submission"
        );
        let (width, height) =
            image::ImageReader::with_format(Cursor::new(&self.png), image::ImageFormat::Png)
                .into_dimensions()?;
        let media = Media {
            sha256: digest(&self.png),
            bytes: self.png.len() as u64,
            media_type: "image/png".into(),
        };
        ledger.stage_image(&media, self.png.as_slice())?;
        let id = writer::stage(self.operation, "source-evidence");
        let captured_ms = clock_ms()?;
        let prepared = ledger.append(
            writer::stage(self.operation, "source-capture-admission"),
            self.expected_root.clone(),
            Turn {
                id: turn,
                conversation: self.conversation,
                exchange: self.operation,
                sequence: 0,
                role: Role::User,
                mode: Mode::Writer,
                outcome: Outcome::Prepared,
                text: None,
                sources: vec![id],
                correction_of: None,
                created_ms: captured_ms,
                updated_ms: captured_ms,
                completion: None,
            },
            vec![ImageUse {
                id,
                turn,
                conversation: self.conversation,
                image: media,
                observation: self.source.clone(),
                stock_page_order: None,
                width,
                height,
                purpose: "writer-saved-source".into(),
                ordinal: 0,
                parent: None,
                parent_dimensions: None,
                crop: None,
                transform: [
                    1.0 / f64::from(width),
                    0.,
                    0.,
                    1.0 / f64::from(height),
                    0.,
                    0.,
                ],
                target: None,
                captured_ms,
            }],
        )?;
        Ok(ExpectedHeads(
            [prepared.historical.applied_root_revision].into(),
        ))
    }
}

pub(super) use crate::conversation_feedback::draft_failure_message;

pub(super) fn decline(ledger: &Ledger, input: &DraftInput<'_>, message: &str) -> Result<()> {
    writer::validate_request(&input.request)?;
    let expected = input.retain_source(ledger)?;
    ledger.settle_stock_writer_capture(
        input.conversation,
        input.operation,
        expected,
        &input.request,
        Some(message),
        clock_ms()?,
    )
}

pub(super) fn generate<M: LLMEngine>(
    orchestrator: &mut Orchestrator<M>,
    dispatch: &Dispatch<'_>,
    input: DraftInput<'_>,
    deadline: Instant,
) -> Result<WriterSelection> {
    let ledger = &orchestrator.ledger;
    dispatch.require_ledger(ledger)?;
    let (_, model_profile) = dispatch.regional_writer_settings()?;
    writer::validate_request(&input.request)?;
    let store = ledger.store().clone();
    let owner = writer::Owner::acquire(&store).context("Writer is already active")?;
    ensure!(Instant::now() < deadline, "Stock Writer request expired");
    orchestrator.workflow.check_request_progress()?;
    let expected = input.retain_source(ledger)?;
    let mut progress = || -> Result<()> {
        ensure!(Instant::now() < deadline, "Stock Writer request expired");
        orchestrator.workflow.check_request_progress()?;
        ensure!(
            ledger.expected(Namespace::Conversation, input.conversation)? == expected,
            "Stock Writer conversation changed during recognition"
        );
        Ok(())
    };
    let normalized = (|| -> Result<_> {
        let page = admit_target(input.page_number, input.png, &mut |_| progress())?;
        let document = page.normalize_displayed_writer(
            input.source.document,
            model_profile,
            &input.request,
            input.guidance.as_deref(),
            input.handwriting,
            &mut writer::ModelStage::new(&mut orchestrator.llm, deadline),
            &mut |_| progress(),
        )?;
        progress()?;
        ensure!(!document.units.is_empty(), "Stock Writer source is blank");
        Ok(document)
    })();
    let document = match normalized {
        Ok(document) => document,
        Err(error) => {
            ledger
                .settle_stock_writer_capture(
                    input.conversation,
                    input.operation,
                    expected,
                    &input.request,
                    None,
                    clock_ms()?,
                )
                .with_context(|| {
                    format!("Stock Writer could not record normalization failure ({error:#})")
                })?;
            return Err(error);
        }
    };

    let request = writer::Request::Generate {
        conversation: input.conversation,
        operation: input.operation,
        request: input.request,
        document,
        selection: TextScope::Page {
            page: input.page_number,
        },
        guidance: input.guidance,
    };
    let mut produced = None;
    let memory = dispatch.local_memory();
    let report = writer::run_owned_with_memory(
        ledger,
        &mut writer::ModelStage::new(&mut orchestrator.llm, deadline),
        &request,
        &orchestrator.personalization,
        memory
            .as_deref()
            .map(|provider| provider as &dyn crate::memory::Provider),
        &mut || {
            Instant::now() >= deadline || orchestrator.workflow.check_request_progress().is_err()
        },
        writer::OwnedRun {
            owner: &owner,
            expected_root: Some(expected),
            historical_images: false,
            produced: &mut produced,
        },
    );
    ensure!(
        report.status == writer::Status::Generated,
        "Stock Writer did not generate a fresh draft: {:?}",
        report.status
    );
    let selected = produced.context("Stock Writer draft selection missing")?;
    let (draft, _, _) = selected.presentation()?;
    ensure!(
        draft.conversation == input.conversation && draft.exchange == input.operation,
        "Stock Writer draft belongs to another submission"
    );
    Ok(selected)
}

#[cfg(test)]
mod circled_tests;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::conversation::{target_source::tests::fixture, BindingReceipt, Record};
    use crate::storage::{ObjectRef, Store};
    use crate::workflow::{
        resident_source::tests::diagram_draft_model, selected_backend::RefusingBackend, Workflow,
    };
    use std::{sync::Arc, time::Duration};

    const DIAGRAM: &[u8] =
        include_bytes!("../../../../tests/fixtures/writer-current-page-labeled-diagram.png");

    pub(super) fn bind(ledger: &Ledger, conversation: Uuid) -> Result<(SourceObservation, Uuid)> {
        let mut receipt: BindingReceipt =
            serde_json::from_slice(include_bytes!("../../../../tests/fixtures/binding-v1.json"))?;
        receipt.conversation = conversation;
        receipt.evidence_origin = PROCEDURE.into();
        receipt.source.evidence_procedure = PROCEDURE.into();
        receipt.source.capability_revision = PROCEDURE.into();
        let source = receipt.source.clone();
        let answer_page = receipt.observed_page;
        ledger.bind(
            receipt.operation,
            ledger.expected(Namespace::Conversation, conversation)?,
            Default::default(),
            receipt,
        )?;
        Ok((source, answer_page))
    }

    #[test]
    fn stock_writer_reopens_bound_draft_and_original_page_without_export() -> Result<()> {
        let (_files, ledger, conversation, _) = fixture();
        let before = ledger.expected(Namespace::Conversation, conversation)?;
        let (source, answer_page) = bind(&ledger, conversation)?;
        let png = DIAGRAM;
        let (model, request, markdown) = diagram_draft_model(png, true, false);
        let operation = Uuid::new_v4();
        let input = |operation, expected_root| DraftInput {
            conversation,
            operation,
            answer_page,
            expected_root,
            source: &source,
            page_number: 1,
            png: png.to_vec(),
            request: request.into(),
            guidance: None,
            handwriting: None,
        };
        assert!(input(operation, before).retain_source(&ledger).is_err());
        let config = crate::config::Config {
            paths: ledger.store().paths.clone(),
            ..Default::default()
        };
        let destination = Arc::new(crate::writer_flow::tests::Destination::default());
        let run = |ledger: Ledger, model, operation| {
            let mut dispatch =
                Dispatch::local(&config, &ledger)?.with_regional_writer_model("fixture".into());
            dispatch.test_note_destination = Some(destination.clone());
            let workflow =
                Workflow::with_device(Box::new(RefusingBackend::with_owned_fixture()), false);
            let expected = ledger.expected(Namespace::Conversation, conversation)?;
            generate(
                &mut Orchestrator::new(workflow, model, ledger),
                &dispatch,
                input(operation, expected),
                Instant::now() + Duration::from_secs(30),
            )
        };
        let selected = run(ledger, model, operation)?;
        let (draft, document, _) = selected.presentation()?;
        assert_eq!(draft.id, writer::stage(operation, "draft"));
        assert_eq!(document, source.document);
        assert_eq!(destination.counts(), (0, 0, 0));
        drop(selected);

        let ledger = Ledger::new(Arc::new(Store::open_source_target_startup(&config)?));
        let persisted = ledger.writer_turn(draft.id, conversation)?;
        assert_eq!(persisted.exchange, operation);
        assert_eq!(persisted.text.as_deref(), markdown);
        let original = ledger.writer_turn(writer::stage(operation, "user"), conversation)?;
        assert_eq!(original.exchange, operation);
        assert_eq!(original.text.as_deref(), Some(request));
        let records = ledger.inspect(conversation, false)?;
        assert!(!records
            .iter()
            .any(|record| matches!(record, Record::Export(_))));
        let recorded = records
            .iter()
            .find_map(|record| match record {
                Record::Turn(turn) if turn.id == writer::stage(operation, "source-capture") => {
                    Some(turn)
                }
                _ => None,
            })
            .context("missing captured Writer turn")?;
        assert_eq!(recorded.mode, Mode::Writer);
        assert_eq!(recorded.outcome, Outcome::Prepared);
        let image = records
            .iter()
            .find_map(|record| match record {
                Record::Source(image) if image.turn == recorded.id => Some(image),
                _ => None,
            })
            .context("missing stock Writer image")?;
        assert_eq!(recorded.sources, [image.id]);
        let budget = crate::conversation::ContextBudget {
            max_text_bytes: 16 * 1024,
            max_turns: 64,
            provider_token_limit: Some(16 * 1024),
        };
        let context = ledger.context(conversation, &budget, |turns| Ok(turns.len()))?;
        assert_eq!(
            context.handwritten,
            std::collections::BTreeSet::from([original.id])
        );
        let mut unrelated = records.clone();
        unrelated.retain(|r| !matches!(r, Record::Turn(t) if t.id == recorded.id));
        assert!(
            crate::conversation::receiving::handwritten_inputs(&context.turns, &unrelated)
                .is_empty()
        );
        assert_eq!(image.observation, source);
        assert_eq!(image.image.sha256, digest(png));
        assert_eq!(
            ledger
                .store()
                .read_object(&ObjectRef {
                    sha256: image.image.sha256.clone(),
                    bytes: image.image.bytes,
                })?
                .as_slice(),
            png
        );
        let (next, _, _) = diagram_draft_model(png, true, true);
        run(ledger, next, Uuid::new_v4())?;
        assert_eq!(destination.counts(), (0, 0, 0));
        Ok(())
    }

    #[test]
    fn stock_writer_reopens_recognized_failures_and_clarifications_in_display_history() -> Result<()>
    {
        let (_files, ledger, conversation, _) = fixture();
        let (source, answer_page) = bind(&ledger, conversation)?;
        let config = crate::config::Config {
            paths: ledger.store().paths.clone(),
            ..Default::default()
        };
        let dispatch =
            Dispatch::local(&config, &ledger)?.with_regional_writer_model("fixture".into());
        let (model, request, _) = diagram_draft_model(DIAGRAM, false, false);
        let workflow =
            Workflow::with_device(Box::new(RefusingBackend::with_owned_fixture()), false);
        let mut orchestrator = Orchestrator::new(workflow, model, ledger);
        let input = |operation, expected_root, text: &str| DraftInput {
            conversation,
            operation,
            answer_page,
            expected_root,
            source: &source,
            page_number: 1,
            png: DIAGRAM.to_vec(),
            request: text.into(),
            guidance: None,
            handwriting: None,
        };
        let failed = Uuid::new_v4();
        let expected = orchestrator
            .ledger
            .expected(Namespace::Conversation, conversation)?;
        let unreadable = generate(
            &mut orchestrator,
            &dispatch,
            input(failed, expected, request),
            Instant::now() + Duration::from_secs(30),
        )
        .err()
        .context("unreadable input unexpectedly generated a draft")?;
        assert!(format!("{unreadable:#}").contains("notebook page unreadable"));
        let declined = Uuid::new_v4();
        let other_request = "Save this somewhere.";
        let message = crate::workflow::orchestrator::current_page_writer::EXPORT_CLARIFICATION;
        let expected = orchestrator
            .ledger
            .expected(Namespace::Conversation, conversation)?;
        decline(
            &orchestrator.ledger,
            &input(declined, expected, other_request),
            message,
        )?;
        drop((orchestrator, dispatch));

        let reopened = Ledger::new(Arc::new(Store::open_source_target_startup(&config)?));
        let budget = crate::conversation::ContextBudget {
            max_text_bytes: 4096,
            max_turns: 16,
            provider_token_limit: Some(4096),
        };
        let history =
            reopened.presentation_context(conversation, &budget, |turns| Ok(turns.len()))?;
        for (exchange, request, response, outcome) in [
            (failed, request, draft_failure_message(), Outcome::Failed),
            (declined, other_request, message, Outcome::Clarification),
        ] {
            let turns: Vec<_> = history
                .turns
                .iter()
                .filter(|turn| turn.exchange == exchange)
                .collect();
            let [user, reply] = turns.as_slice() else {
                anyhow::bail!("expected one Writer exchange")
            };
            assert_eq!(
                (&user.role, user.text.as_deref()),
                (&Role::User, Some(request))
            );
            assert_eq!(
                (&reply.role, reply.text.as_deref()),
                (&Role::Assistant, Some(response))
            );
            assert_eq!(reply.outcome, outcome);
            assert_eq!(reopened.image(user.sources[0])?.as_slice(), DIAGRAM);
        }
        let model = reopened.context(conversation, &budget, |turns| Ok(turns.len()))?;
        assert!(!model.turns.iter().any(|turn| turn.exchange == failed));
        Ok(())
    }
}
