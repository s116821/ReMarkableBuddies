//! Installed RM2 3.29 Reader backed by saved notebook observations and stock UI.
use super::super::selected_resident_reader::feedback::RequestFailure;
use super::{ordinary_pdf, Orchestrator, Workflow};
use crate::{
    config::Config,
    conversation::{
        AttemptReason, BindingAcquisition, BindingReceipt, ContextBudget, ExpectedHeads,
        HistoricalPageAssociationInspection, ImageUse, Ledger, Mode, Outcome, Record, Role,
        SourceObservation, Turn,
    },
    device::{
        keyboard::Keyboard,
        native_text,
        request_input::RequestInput,
        screenshot::Screenshot,
        stock_reader::{Notebook, Selection, PROCEDURE, SAVE_PROCEDURE},
    },
    llm::LLMEngine,
    storage::{digest, Media, Namespace, Uuid},
    workflow::resident_output::{
        development::saved_reader::{read_revision, SceneEvents},
        format_answer_after_question, format_exchange, format_question,
    },
};
use anyhow::{ensure, Context, Result};
use base64::{engine::general_purpose::STANDARD, Engine};
use std::{
    path::PathBuf,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

const SAVE_BUDGET: Duration = Duration::from_secs(5);

impl<M: LLMEngine> Orchestrator<M> {
    /// Dedicated stock package entry. Native payloads and their profile are separate.
    pub fn run_stock_notebook_reader(&mut self, config: &Config) -> Result<()> {
        ensure!(config.reader_enabled(), "Stock notebook Reader is disabled");
        let notebook = Notebook::installed()?;
        log::info!("RM2 stock notebook Reader ready");
        loop {
            let _run = crate::measurement::Run::new();
            let released = self.workflow.wait_for_stock_reader()?;
            let deadline = released.released_at + Duration::from_secs(90);
            if let Err(err) = self.stock_question(config, &notebook, released.input, deadline) {
                log::warn!("Stock notebook Reader stopped this request: {err:#}");
                self.workflow.check_request_progress()?;
            }
        }
    }

    fn stock_question(
        &mut self,
        config: &Config,
        notebook: &Notebook,
        mut input: RequestInput,
        deadline: Instant,
    ) -> Result<()> {
        let captured = notebook.capture(&mut input)?;
        let source = &captured.selection;
        let scene = &captured.scene;
        let order = source.order();
        let index = order
            .iter()
            .position(|page| *page == source.page())
            .context("Saved source outside order")?;
        let binding = order
            .get(index + 1)
            .map(|page| {
                self.ledger.store().value(
                    Namespace::Conversation,
                    Ledger::binding_id(source.document(), *page),
                )
            })
            .transpose()?
            .flatten()
            .map(|record| {
                ensure!(
                    record.actor_id == self.ledger.store().actor_id,
                    "Saved page binding belongs to a different Store actor"
                );
                Ledger::decode(&record)
            })
            .transpose()?;
        let (conversation, existing_binding) = if let Some(Record::Binding(binding)) = &binding {
            let receipt = &binding.receipt;
            ensure!(
                receipt.evidence_origin == PROCEDURE
                    && receipt.source.document == source.document()
                    && receipt.source.page == source.page(),
                "Existing neighbor is not the bound stock Reader page"
            );
            let target = *order.get(index + 1).context("Bound successor missing")?;
            let HistoricalPageAssociationInspection::HistoricalCandidate(current) = self
                .ledger
                .inspect_page_association(binding.conversation, source.document(), target)?
            else {
                anyhow::bail!("Saved conversation binding is unresolved");
            };
            ensure!(
                current.receipt() == receipt,
                "Saved conversation owner changed"
            );
            (binding.conversation, Some(current))
        } else {
            ensure!(
                binding.is_none() && index + 1 == order.len(),
                "An unbound or occupied adjacent page cannot be used"
            );
            (Uuid::new_v4(), None)
        };
        let target = source.facts.order().get(index + 1).copied();
        let (mut input, opened, operation) = notebook.open(
            &captured,
            input,
            &self.ledger.store().paths.data,
            target,
            deadline,
            &mut || self.workflow.check_request_progress(),
        )?;
        let initial_scene = notebook.scene(&opened)?;
        let source_observation = SourceObservation {
            document: source.document(),
            page: source.page(),
            session: source.session.clone(),
            visit: source.visit.clone(),
            content_revision: Some(digest(scene)),
            order_revision: Some(digest(&serde_json::to_vec(&order)?)),
            capability_revision: PROCEDURE.into(),
            evidence_procedure: PROCEDURE.into(),
        };
        let history = if let Some(operation) = operation {
            self.ledger
                .create(conversation, Uuid::new_v4(), clock_ms()?)?;
            let receipt = BindingReceipt {
                operation,
                conversation,
                request_fingerprint: digest(&serde_json::to_vec(&source_observation)?),
                adapter_fingerprint: PROCEDURE.into(),
                source: source_observation.clone(),
                intended_target: Some(opened.page()),
                observed_document: opened.document(),
                observed_page: opened.page(),
                // The append state machine already witnessed this exact extension.
                observed_order: order.iter().copied().chain([opened.page()]).collect(),
                expected_order: order,
                persisted_revision: revision(initial_scene.as_deref()),
                observed_ms: clock_ms()?,
                evidence_origin: PROCEDURE.into(),
                acquisition: BindingAcquisition::Inserted,
            };
            let id = Ledger::binding_id(opened.document(), opened.page());
            self.ledger.bind(
                operation,
                self.ledger
                    .expected(Namespace::Conversation, conversation)?,
                self.ledger.expected(Namespace::Conversation, id)?,
                receipt,
            )?;
            None
        } else {
            let binding = existing_binding.context("Existing stock Reader binding missing")?;
            let prior = self.ledger.inspect(conversation, false)?;
            const HISTORY_BYTES: usize = 24 * 1024;
            let turns = Ledger::recent_bound_reader_turns(
                &prior,
                binding.receipt(),
                true,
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
            if turns.is_empty() {
                None
            } else {
                let transcript =
                    serde_json::to_string(&crate::conversation::receiving::model_history(&turns))?;
                ensure!(
                    transcript.len() <= 64 * 1024,
                    "Stock Reader transcript exceeds bound"
                );
                Some(format!(
                    "Previous turns are conversation context only. Use the current request and source as authority. Give an explicit user correction priority over an earlier reply. A generated, awaiting-page, or reconcile-required reply has unconfirmed delivery. Use its text without assuming it was shown.\nPRIOR_CONVERSATION: {transcript}"
                ))
            }
        };
        log::info!("Stock Reader saved destination selected before model dispatch");
        let original =
            crate::retrieval::notebook::saved_render::render_saved_blank_page_rows(scene, 1872)?;
        let mut png = std::io::Cursor::new(Vec::new());
        image::DynamicImage::ImageRgba8(original).write_to(&mut png, image::ImageFormat::Png)?;
        let png = png.into_inner();
        let images = Screenshot::reader_images_from_owned_png(&png)?
            .into_iter()
            .map(|bytes| STANDARD.encode(bytes))
            .collect::<Vec<_>>();
        check_bound_recognition_progress(&mut input, deadline, || {
            self.workflow.check_request_progress()
        })?;
        let source_id = Uuid::new_v4();
        let media = Media {
            sha256: digest(&png),
            bytes: png.len() as u64,
            media_type: "image/png".into(),
        };
        self.ledger.stage_image(&media, png.as_slice())?;
        let mut question = turn(
            conversation,
            Uuid::new_v4(),
            Role::User,
            Outcome::Prepared,
            None,
        )?;
        question.sources.push(source_id);
        let prepared = self.ledger.append(
            Uuid::new_v4(),
            self.ledger
                .expected(Namespace::Conversation, conversation)?,
            question.clone(),
            vec![ImageUse {
                id: source_id,
                conversation,
                turn: question.id,
                image: media,
                observation: source_observation,
                width: 1404,
                height: 1872,
                purpose: "reader-saved-source".into(),
                ordinal: 0,
                parent: None,
                parent_dimensions: None,
                crop: None,
                transform: [1.0 / 1404.0, 0.0, 0.0, 1.0 / 1872.0, 0.0, 0.0],
                target: None,
                captured_ms: question.created_ms,
            }],
        )?;
        let stored = self
            .ledger
            .store()
            .value(Namespace::Conversation, question.id)?
            .context("Stock Reader prepared question missing")?;
        let Record::Turn(stored_turn) = Ledger::decode(&stored)? else {
            anyhow::bail!("Stock Reader prepared record differs");
        };
        ensure!(
            stored_turn.exchange == question.exchange && stored_turn.outcome == Outcome::Prepared,
            "Stock Reader prepared request changed"
        );
        question = stored_turn;
        let mut expected_turn = ExpectedHeads([stored.revision_id].into());
        let mut root = ExpectedHeads([prepared.historical.applied_root_revision].into());
        let target = StockOutputTarget {
            notebook,
            opened: &opened,
            baseline: initial_scene.as_deref(),
            inserted: operation.is_some(),
        };
        let mut staged_question = None;
        let result = (|| -> Result<String> {
            let response = {
                let model = super::ModelContent(&mut self.llm);
                model.0.clear_content();
                model
                    .0
                    .add_text_content(&ordinary_pdf::analysis_prompt(true, false, true));
                for image in &images {
                    model.0.add_image_content(image);
                }
                // The request already owns its retained source. A later page turn
                // affects the final write, while health still bounds provider work.
                model
                    .0
                    .execute_with_progress(&mut || self.workflow.check_request_progress())
                    .map_err(|err| RequestFailure::after_handoff(&err))?
            };
            self.workflow.check_request_progress()?;
            let read_question = stock_recognition::<M>(&response)
                .ok_or(RequestFailure(AttemptReason::UnclearRequest))?;
            question.text = Some(read_question);
            question.outcome = Outcome::Interpreted;
            question.updated_ms = clock_ms()?;
            let interpreted = self.ledger.advance(
                Uuid::new_v4(),
                root.clone(),
                expected_turn.clone(),
                question.clone(),
            )?;
            root = ExpectedHeads([interpreted.historical.applied_root_revision].into());
            expected_turn = self.ledger.expected(Namespace::Conversation, question.id)?;
            if target.inserted {
                let prefix = stock_page_text(
                    true,
                    &format_question(
                        question
                            .text
                            .as_deref()
                            .context("Stock Reader question missing")?,
                    ),
                );
                let staged = (|| {
                    ensure!(
                        target.previous()?.is_none(),
                        "Stock Reader first page was edited"
                    );
                    let mut output = StockWrite::prepare(&target, &mut input, &prefix)?;
                    output.write(
                        &mut self.workflow,
                        &target,
                        &mut input,
                        &prefix,
                        target.revision().as_deref(),
                    )?;
                    Ok::<_, anyhow::Error>((output, prefix))
                })();
                if let Err(error) = &staged {
                    log::warn!("Stock Reader question could not be displayed: {error:#}");
                }
                staged_question = Some(staged);
            }
            let memory = self
                .memory
                .as_ref()
                .map(|provider| -> Result<_> {
                    let mut query = crate::memory::Query::new(
                        question.text.clone().unwrap_or_default(),
                        clock_ms()?,
                    );
                    query.document = Some(source.document());
                    provider.query_for_reader(&query)
                })
                .transpose()?;
            let usable_memory = memory.as_ref().filter(|memory| {
                matches!(
                    memory.status,
                    crate::memory::Status::Complete | crate::memory::Status::Partial
                ) && !memory.context.facts.is_empty()
            });
            let preference = config.request_personalization()?;
            crate::memory::context::answer_from_saved_notebook(
                &mut self.llm,
                question
                    .text
                    .as_deref()
                    .context("Stock Reader question missing")?,
                &images,
                usable_memory,
                &preference,
                history.as_deref(),
                &mut || self.workflow.check_request_progress(),
            )
            .map_err(|err| RequestFailure::after_handoff(&err).into())
        })();
        self.workflow.check_request_progress()?;
        let answer = match result {
            Ok(answer) => answer,
            Err(error) => {
                let Some(failure) = error.downcast_ref::<RequestFailure>() else {
                    return Err(error);
                };
                let message = crate::conversation_feedback::describe_reason(&failure.0, false).2;
                question.updated_ms = clock_ms()?;
                self.ledger.record_stock_reader_failure(
                    root,
                    expected_turn,
                    question.clone(),
                    failure.0.clone(),
                )?;
                let delivery = match staged_question {
                    Some(Ok((mut output, prefix))) => (|| {
                        let revision = output.wait_for_text(
                            &target,
                            None,
                            &prefix,
                            Instant::now() + SAVE_BUDGET,
                            &mut || {
                                require_target(&mut self.workflow, notebook, &opened, &mut input)
                            },
                        )?;
                        output.write(
                            &mut self.workflow,
                            &target,
                            &mut input,
                            &format_answer_after_question(message),
                            Some(&revision),
                        )
                    })(),
                    Some(Err(error)) => Err(error),
                    None => present_stock_failure(
                        &mut self.workflow,
                        &target,
                        &mut input,
                        question.text.as_deref(),
                        message,
                    ),
                };
                if let Err(error) = delivery {
                    log::warn!(
                        "Stock Reader failure reply remains in conversation history: {error:#}"
                    );
                }
                return Ok(());
            }
        };
        let mut result = turn(
            conversation,
            question.exchange,
            Role::Assistant,
            Outcome::Generated,
            Some(answer.clone()),
        )?;
        self.ledger
            .append(Uuid::new_v4(), root, result.clone(), vec![])?;
        // Keep the answer durable before input, including if the user has moved on.
        require_target(&mut self.workflow, notebook, &opened, &mut input)?;
        let previous = target.previous()?;
        let mut save_budget = SAVE_BUDGET;
        let (mut output, text, expected, before) = match staged_question {
            Some(staged) => {
                let (mut output, prefix) = staged?;
                let tail = format_answer_after_question(&answer);
                let expected = prefix.clone() + &tail;
                output.check_text(&expected)?;
                let started = Instant::now();
                let revision = output.wait_for_text(
                    &target,
                    None,
                    &prefix,
                    started + save_budget,
                    &mut || require_target(&mut self.workflow, notebook, &opened, &mut input),
                )?;
                save_budget = save_budget.saturating_sub(started.elapsed());
                (output, tail, expected, Some(revision))
            }
            None => {
                ensure!(
                    notebook.scene(&opened)? == initial_scene,
                    "Stock Reader answer page was edited"
                );
                let text = stock_page_text(
                    previous.is_none(),
                    &format_exchange(
                        question
                            .text
                            .as_deref()
                            .context("Stock Reader question missing")?,
                        crate::conversation_layout::normalize_line_endings(&answer),
                    ),
                );
                let output = StockWrite::prepare(&target, &mut input, &text)?;
                (output, text.clone(), text, target.revision())
            }
        };
        let HistoricalPageAssociationInspection::HistoricalCandidate(binding) = self
            .ledger
            .inspect_page_association(conversation, opened.document(), opened.page())?
        else {
            anyhow::bail!("Stock Reader answer binding changed");
        };
        let current = self
            .ledger
            .store()
            .value(Namespace::Conversation, result.id)?
            .context("Saved answer turn missing")?;
        let Record::Turn(saved) = Ledger::decode(&current)? else {
            anyhow::bail!("Saved answer record changed");
        };
        result = saved;
        result.outcome = Outcome::ReconcileRequired;
        result.updated_ms = clock_ms()?;
        let pending = self.ledger.record_resident_output_pending(
            Uuid::new_v4(),
            self.ledger
                .expected(Namespace::Conversation, conversation)?,
            self.ledger.expected(Namespace::Conversation, result.id)?,
            result,
        )?;
        output.write(
            &mut self.workflow,
            &target,
            &mut input,
            &text,
            before.as_deref(),
        )?;
        let mut guard = || require_target(&mut self.workflow, notebook, &opened, &mut input);
        let saved = output.wait_for_text(
            &target,
            previous.as_ref(),
            &expected,
            Instant::now() + save_budget,
            &mut guard,
        )?;
        guard()?;
        self.ledger.complete_saved_reader_output(
            &pending,
            binding.binding_revision(),
            &opened.session,
            PROCEDURE,
            SourceObservation {
                document: opened.document(),
                page: opened.page(),
                session: opened.session.clone(),
                visit: opened.visit.clone(),
                content_revision: Some(saved),
                order_revision: Some(digest(&serde_json::to_vec(&opened.order())?)),
                capability_revision: PROCEDURE.into(),
                evidence_procedure: SAVE_PROCEDURE.into(),
            },
            &answer,
        )
    }
}

fn check_bound_recognition_progress(
    input: &mut RequestInput,
    deadline: Instant,
    progress: impl FnOnce() -> Result<()>,
) -> Result<()> {
    progress()?;
    // Opening already established the destination. Activity still revokes
    // write custody, while the bound request can finish from its saved source.
    input.poll()?;
    ensure!(
        Instant::now() < deadline,
        "Stock Reader acquisition expired"
    );
    Ok(())
}

fn stock_recognition<M: LLMEngine>(response: &str) -> Option<String> {
    let interpretation = Orchestrator::<M>::parse_analysis_response(response)?;
    let split = Orchestrator::<M>::analysis_separator(response)?;
    let read = super::super::reader_intent::parse_ordinary_pdf_header(&response[..split]).ok()?;
    (read.question() == interpretation.question).then_some(interpretation.question)
}

struct StockOutputTarget<'a> {
    notebook: &'a Notebook,
    opened: &'a Selection,
    baseline: Option<&'a [u8]>,
    inserted: bool,
}

impl StockOutputTarget<'_> {
    fn revision(&self) -> Option<String> {
        self.baseline.map(digest)
    }

    fn previous(&self) -> Result<Option<native_text::NativeText>> {
        let Some(bytes) = self.baseline else {
            return Ok(None);
        };
        if native_text::recognizes_empty_scene(bytes).unwrap_or(false) {
            return Ok(None);
        }
        let prior = native_text::read(bytes)?;
        ensure!(
            !self.inserted
                && prior.text().split_once("\n\n").is_some_and(
                    |(title, _)| title == crate::conversation_layout::CONVERSATION_TITLE
                ),
            "Selected successor contains unrelated content"
        );
        Ok(Some(prior))
    }
}

struct StockWrite {
    keyboard: Keyboard,
    path: PathBuf,
    watch: SceneEvents,
}

impl StockWrite {
    fn prepare(
        target: &StockOutputTarget<'_>,
        input: &mut RequestInput,
        text: &str,
    ) -> Result<Self> {
        let keyboard = Keyboard::new(false, true);
        let path = target.notebook.scene_path(target.opened)?;
        let watch = SceneEvents::new(path.clone())?;
        let mut output = Self {
            keyboard,
            path,
            watch,
        };
        output.check_text(text)?;
        let keyboard_path = output
            .keyboard
            .owned_sysfs()?
            .context("Stock Reader keyboard unavailable")?;
        input.bind_owned_keyboard(&keyboard_path)?;
        Ok(output)
    }

    fn check_text(&self, text: &str) -> Result<()> {
        ensure!(
            text.chars().count() <= 512 && self.keyboard.supports_text(text),
            "Stock Reader output exceeds the keyboard's bounds"
        );
        Ok(())
    }

    fn write(
        &mut self,
        workflow: &mut Workflow,
        target: &StockOutputTarget<'_>,
        input: &mut RequestInput,
        text: &str,
        before: Option<&str>,
    ) -> Result<()> {
        self.check_text(text)?;
        let mut guard = || require_target(workflow, target.notebook, target.opened, input);
        guard()?;
        ensure!(
            !self.watch.ready()?
                && target
                    .notebook
                    .scene(target.opened)?
                    .as_deref()
                    .map(digest)
                    .as_deref()
                    == before,
            "Stock Reader target changed before typing"
        );
        write_stock(&mut self.keyboard, text, &mut guard)
    }

    fn wait_for_text(
        &mut self,
        target: &StockOutputTarget<'_>,
        previous: Option<&native_text::NativeText>,
        expected: &str,
        end: Instant,
        guard: &mut dyn FnMut() -> Result<()>,
    ) -> Result<String> {
        let baseline = target.revision();
        loop {
            guard()?;
            let revision = read_revision(
                &self.path,
                (0, 0),
                baseline.as_deref(),
                previous,
                expected,
                previous.is_none(),
            );
            let revision = if self.watch.stable()? {
                revision?
            } else {
                None
            };
            if let Some(revision) = revision {
                return Ok(revision);
            }
            self.watch.wait_for_save(end, guard)?;
        }
    }
}

fn stock_page_text(first: bool, body: &str) -> String {
    if first {
        format!(
            "{}\n\n{body}",
            crate::conversation_layout::CONVERSATION_TITLE
        )
    } else {
        body.to_owned()
    }
}

fn present_stock_failure(
    workflow: &mut Workflow,
    target: &StockOutputTarget<'_>,
    input: &mut RequestInput,
    question: Option<&str>,
    message: &str,
) -> Result<()> {
    require_target(workflow, target.notebook, target.opened, input)?;
    let first = target.previous()?.is_none();
    let mut keyboard = Keyboard::new(false, true);
    let reply = stock_page_text(first, &format!("A: {message}\n"));
    let exchange =
        question.map(|question| stock_page_text(first, &format_exchange(question, message)));
    let text = exchange
        .as_deref()
        .filter(|text| text.chars().count() <= 512 && keyboard.supports_text(text))
        .unwrap_or(&reply);
    ensure!(
        keyboard.supports_text(text),
        "Stock Reader feedback is unsupported"
    );
    let keyboard_path = keyboard
        .owned_sysfs()?
        .context("Stock Reader keyboard unavailable")?;
    input.bind_owned_keyboard(&keyboard_path)?;
    ensure!(
        target.notebook.scene(target.opened)?.as_deref() == target.baseline,
        "Stock Reader failure page was edited"
    );
    write_stock(&mut keyboard, text, &mut || {
        require_target(workflow, target.notebook, target.opened, input)
    })
}

fn clock_ms() -> Result<u64> {
    Ok(SystemTime::now()
        .duration_since(UNIX_EPOCH)?
        .as_millis()
        .try_into()?)
}

fn turn(
    conversation: Uuid,
    exchange: Uuid,
    role: Role,
    outcome: Outcome,
    text: Option<String>,
) -> Result<Turn> {
    let now = clock_ms()?;
    Ok(Turn {
        id: Uuid::new_v4(),
        conversation,
        exchange,
        sequence: 0,
        role,
        mode: Mode::Reader,
        outcome,
        text,
        sources: vec![],
        correction_of: None,
        created_ms: now,
        updated_ms: now,
        completion: None,
    })
}

fn revision(scene: Option<&[u8]>) -> String {
    scene.map_or_else(|| "unwritten-stock-page".into(), digest)
}

fn require_target(
    workflow: &mut Workflow,
    notebook: &Notebook,
    target: &Selection,
    input: &mut RequestInput,
) -> Result<()> {
    workflow.check_request_progress()?;
    input.require_quiet()?;
    let current = notebook.select_in(&target.session)?;
    ensure!(
        current.facts.page() == target.facts.page() && current.visit == target.visit,
        "Stock Reader destination changed"
    );
    input.require_quiet()
}

fn write_stock(
    keyboard: &mut Keyboard,
    text: &str,
    guard: &mut dyn FnMut() -> Result<()>,
) -> Result<()> {
    let written = (|| -> Result<()> {
        guard()?;
        keyboard.key_cmd_body()?;
        keyboard.release_all()?;
        guard()?;
        keyboard.start_keypresses()?;
        for ch in text.chars() {
            guard()?;
            keyboard.character_to_keypresses(ch, true)?;
        }
        guard()
    })();
    let cleanup = keyboard.release_all();
    written.and(cleanup)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::storage::{Store, StorePaths};
    use std::sync::Arc;

    #[test]
    fn stock_recognition_after_departure_keeps_writes_fenced() -> Result<()> {
        use crate::device::interaction::Interaction;

        let now = Instant::now();
        let deadline = now + Duration::from_secs(60);
        let mut departed =
            RequestInput::scripted(vec![Ok(vec![Interaction::Invalidated]), Ok(vec![])]);
        check_bound_recognition_progress(&mut departed, deadline, || Ok(()))?;
        assert!(
            departed.require_quiet().is_err(),
            "page input was reauthorized"
        );

        let stop = check_bound_recognition_progress(&mut departed, deadline, || {
            anyhow::bail!("service stopped")
        })
        .unwrap_err();
        assert_eq!(stop.to_string(), "service stopped");

        let mut lost = RequestInput::scripted(vec![Err(anyhow::anyhow!("input stream lost"))]);
        let error = check_bound_recognition_progress(&mut lost, deadline, || Ok(())).unwrap_err();
        assert_eq!(error.to_string(), "input stream lost");

        let mut quiet = RequestInput::scripted(vec![Ok(vec![])]);
        assert!(check_bound_recognition_progress(&mut quiet, now, || Ok(())).is_err());
        Ok(())
    }

    #[test]
    fn stock_reader_terminal_replies_keep_the_original_exchange_out_of_model_context() -> Result<()>
    {
        let path = std::env::temp_dir().join(format!("stock-reader-failure-{}", Uuid::new_v4()));
        let paths = || StorePaths {
            data: path.join("data"),
            cache: path.join("cache"),
            credentials: path.join("credentials"),
        };
        let result = (|| {
            let mut receipt: BindingReceipt =
                serde_json::from_slice(include_bytes!("../../../tests/fixtures/binding-v1.json"))?;
            receipt.evidence_origin = PROCEDURE.into();
            let conversation = receipt.conversation;
            let ledger = Ledger::new(Arc::new(Store::open(paths())?));
            let root = || ledger.expected(Namespace::Conversation, conversation);
            ledger.create(conversation, Uuid::new_v4(), 1)?;
            ledger.bind(
                receipt.operation,
                root()?,
                ExpectedHeads::default(),
                receipt,
            )?;

            let cases = [
                (Outcome::Prepared, None, AttemptReason::UnclearRequest),
                (Outcome::Prepared, None, AttemptReason::RequestFailed),
                (
                    Outcome::Interpreted,
                    Some("24 / 6"),
                    AttemptReason::ProviderFailure,
                ),
            ];
            let mut exchanges = Vec::new();
            for (outcome, recognized, reason) in cases {
                let exchange = Uuid::new_v4();
                let request = turn(
                    conversation,
                    exchange,
                    Role::User,
                    outcome,
                    recognized.map(str::to_owned),
                )?;
                let id = request.id;
                ledger.append(Uuid::new_v4(), root()?, request, vec![])?;
                let current = ledger
                    .store()
                    .value(Namespace::Conversation, id)?
                    .context("Test request missing")?;
                let Record::Turn(request) = Ledger::decode(&current)? else {
                    anyhow::bail!("Unexpected test request record");
                };
                ledger.record_stock_reader_failure(
                    root()?,
                    ExpectedHeads([current.revision_id].into()),
                    request,
                    reason.clone(),
                )?;
                exchanges.push((exchange, id, recognized, reason));
            }

            drop(ledger);
            let reopened = Ledger::new(Arc::new(Store::open(paths())?));
            let records = reopened.inspect(conversation, false)?;
            for (exchange, id, recognized, reason) in exchanges {
                assert!(records.iter().any(|record| matches!(record, Record::Turn(turn)
                    if turn.id == id && turn.outcome == Outcome::Failed && turn.text.as_deref() == recognized)));
                let mut replies = records.iter().filter_map(|record| match record {
                    Record::Turn(turn)
                        if turn.exchange == exchange && turn.role == Role::Assistant =>
                    {
                        Some(turn)
                    }
                    _ => None,
                });
                let reply = replies.next().context("Test failure reply missing")?;
                assert!(crate::conversation_feedback::is_opened_reply(reply));
                assert_eq!(
                    reply.text.as_deref(),
                    Some(crate::conversation_feedback::describe_reason(&reason, false).2)
                );
                assert!(replies.next().is_none());
                assert!(records.iter().any(|record| matches!(record, Record::OutcomeFact(fact)
                    if fact.turn == id && fact.reason == reason && fact.outcome == Outcome::Failed)));
            }
            let context = reopened.context(
                conversation,
                &ContextBudget {
                    max_text_bytes: 1024,
                    max_turns: 8,
                    provider_token_limit: Some(1024),
                },
                |turns| Ok(turns.len()),
            )?;
            assert!(context.turns.is_empty());
            Ok(())
        })();
        let cleanup = std::fs::remove_dir_all(path);
        result.and(cleanup.map_err(Into::into))
    }
}
