//! Typed source receiving. The application owns shortcut activation and presentation.
#[cfg(all(target_os = "linux", feature = "installed-resident-output"))]
pub(in crate::workflow) mod followup;
use super::*;
use crate::{
    conversation::{Record, TextScope},
    handwriting::{self, runtime},
    retrieval::notebook,
};
use anyhow::Context;
use std::{collections::BTreeSet, io::Write};

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum ImagePart {
    ImageUse(u32),
    ResidentOriginal {
        binding_revision: Uuid,
    },
    /// A Writer instruction can refer to a normalized source while its
    /// original ink belongs to a preparation turn in the same exchange.
    WriterInstruction {
        binding_revision: Uuid,
        preparation: (Uuid, Uuid),
        normalized: (Uuid, Uuid),
    },
}

#[derive(Clone)]
pub(crate) struct ImageRef {
    pub source: Uuid,
    pub revision: Uuid,
    pub turn: Uuid,
    pub turn_revision: Uuid,
    pub part: ImagePart,
    pub page: u32,
}
pub(crate) struct WriterImageRequest {
    pub image: ImageRef,
    pub request: String,
    pub guidance: Option<String>,
    pub model_profile: String,
}
pub(crate) struct WriterAbstention {
    store: Arc<crate::storage::Store>,
    scope: RequestScope,
    image: ImageRef,
    sample_sha256: String,
    profile: Uuid,
}

pub(crate) struct SourceReport {
    pub(crate) abstention: Option<WriterAbstention>,
    pub result: Result<(writer::Report, Option<PendingOutput>)>,
    _capture: Option<runtime::Capture>,
    #[cfg(test)]
    pub diagnostic: &'static str,
}
impl SourceReport {
    pub(crate) fn write_to(&self, output: &mut impl Write) -> Result<()> {
        let value = match &self.result {
            Ok((report, _)) => serde_json::to_value(report)?,
            Err(_) => serde_json::json!({"status":"refused"}),
        };
        serde_json::to_writer(&mut *output, &value)?;
        output.write_all(b"\n")?;
        output.flush()?;
        Ok(())
    }
}
struct ConfirmationSample {
    png: Vec<u8>,
    captured: Option<crate::storage::captured::Captured>,
}

fn checked_records(
    scope: &RequestScope,
    image: &ImageRef,
    source: &crate::storage::Envelope,
    user: &crate::storage::Envelope,
) -> Result<(Record, Turn)> {
    ensure!(image.page > 0, "invalid image page");
    ensure!(
        source.revision_id == image.revision,
        "source revision changed"
    );
    ensure!(
        user.revision_id == image.turn_revision,
        "source turn revision changed"
    );
    let Record::Turn(turn) = Ledger::decode(user)? else {
        anyhow::bail!("source turn unavailable");
    };
    ensure!(
        turn.id == image.turn
            && turn.conversation == scope.conversation
            && turn.role == Role::User
            && match image.part {
                ImagePart::WriterInstruction { normalized, .. } => {
                    turn.mode == Mode::Writer && turn.sources == [normalized.0]
                }
                _ => turn.sources.contains(&image.source),
            },
        "source turn association changed"
    );
    Ok((Ledger::decode(source)?, turn))
}

fn resolve(
    ledger: &Ledger,
    scope: &RequestScope,
    image: &ImageRef,
) -> Result<(crate::conversation::ImageUse, Turn, Vec<u8>)> {
    let source = ledger
        .store()
        .value(Namespace::Source, image.source)?
        .context("source absent")?;
    let user = ledger
        .store()
        .value(Namespace::Conversation, image.turn)?
        .context("turn absent")?;
    let (record, turn) = checked_records(scope, image, &source, &user)?;
    let Record::Source(source) = record else {
        anyhow::bail!("retained source has no exact ImageUse correspondence");
    };
    ensure!(
        image.part == ImagePart::ImageUse(source.ordinal)
            && source.turn == turn.id
            && source.conversation == scope.conversation
            && source.observation == scope.source,
        "source image association changed"
    );
    let bytes = ledger.read_retained_image(
        turn.conversation,
        &source.image,
        source.width,
        source.height,
    )?;
    Ok((source, turn, bytes))
}

fn confirmation_image(
    ledger: &Ledger,
    scope: &RequestScope,
    image: &ImageRef,
) -> Result<(Turn, ConfirmationSample)> {
    let binding_revision = match image.part {
        ImagePart::ResidentOriginal { binding_revision }
        | ImagePart::WriterInstruction {
            binding_revision, ..
        } => binding_revision,
        ImagePart::ImageUse(_) => {
            let (_, turn, png) = resolve(ledger, scope, image)?;
            ensure!(
                png.len() <= handwriting::MAX_SAMPLE,
                "retained sample exceeds correction bound"
            );
            return Ok((
                turn,
                ConfirmationSample {
                    png,
                    captured: None,
                },
            ));
        }
    };

    let binding_id = Ledger::binding_id(scope.source.document, scope.source.page);
    let mut keys = BTreeSet::from([
        (Namespace::Conversation, scope.conversation),
        (Namespace::Conversation, binding_id),
        (Namespace::Conversation, image.turn),
        (Namespace::Source, image.source),
    ]);
    if let ImagePart::WriterInstruction {
        preparation,
        normalized,
        ..
    } = image.part
    {
        keys.insert((Namespace::Conversation, preparation.0));
        keys.insert((Namespace::Source, normalized.0));
    }
    let captured = ledger.store().capture_values(keys)?;
    let value = |namespace, id| {
        captured
            .records
            .iter()
            .map(|(e, _)| e)
            .find(|e| e.namespace == namespace && e.record_id == id)
            .context("missing request or page binding")
    };
    let root = value(Namespace::Conversation, scope.conversation)?;
    ensure!(
        scope.root.0 == BTreeSet::from([root.revision_id]),
        "conversation changed"
    );
    let Record::Root(root) = Ledger::decode(root)? else {
        anyhow::bail!("conversation root absent");
    };
    let saved_binding = value(Namespace::Conversation, binding_id)?;
    ensure!(
        saved_binding.revision_id == binding_revision,
        "Question binding changed"
    );
    let Record::Binding(binding) = Ledger::decode(saved_binding)? else {
        anyhow::bail!("active Buddy page has no conversation binding");
    };
    let (source, turn) = checked_records(
        scope,
        image,
        value(Namespace::Source, image.source)?,
        value(Namespace::Conversation, image.turn)?,
    )?;
    let mut inputs = vec![source];
    if let ImagePart::WriterInstruction {
        preparation,
        normalized,
        ..
    } = image.part
    {
        for (namespace, (id, revision)) in [
            (Namespace::Conversation, preparation),
            (Namespace::Source, normalized),
        ] {
            let record = value(namespace, id)?;
            ensure!(
                record.revision_id == revision,
                "Writer instruction evidence changed"
            );
            inputs.push(Ledger::decode(record)?);
        }
    }
    let capture = crate::conversation::receiving::original_handwriting(&turn, &inputs)?;
    ensure!(
        capture.id == image.source
            && capture.before.document == scope.source.document
            && capture.before.page != scope.source.page
            && capture.before.order.get((image.page - 1) as usize) == Some(&capture.before.page),
        "original page and interpreted request do not correspond"
    );
    Ledger::validate_binding_receipt(&binding.receipt)?;
    ensure!(
        root.binding == Some(binding_id)
            && binding.conversation == scope.conversation
            && binding.receipt.conversation == scope.conversation
            && binding.receipt.evidence_origin == "installed-native-guarded-v1"
            && binding.receipt.observed_document == scope.source.document
            && binding.receipt.observed_page == scope.source.page
            && binding.receipt.source.page == capture.before.page,
        "Buddy page is not bound to the question's source page"
    );
    ensure!(
        capture.original_png.bytes <= handwriting::MAX_SAMPLE as u64,
        "retained sample exceeds correction bound"
    );
    let [width, height] = capture.original_dimensions;
    let png =
        ledger.read_retained_image(turn.conversation, &capture.original_png, width, height)?;
    Ok((
        turn,
        ConfirmationSample {
            png,
            captured: Some(captured),
        },
    ))
}

impl Dispatch<'_> {
    /// Called by an admitted typed image owner; native image ingress remains open.
    #[allow(dead_code)]
    pub(crate) fn writer_source_image<E: LLMEngine>(
        &mut self,
        ledger: &Ledger,
        engine: &mut E,
        input: &WriterImageRequest,
        admitted: &RequestScope,
        observe: &mut dyn FnMut() -> Result<SourceObservation>,
    ) -> SourceReport {
        let mut report = SourceReport {
            result: Err(anyhow::anyhow!("source not admitted")),
            _capture: None,
            abstention: None,
            #[cfg(test)]
            diagnostic: "source-admission",
        };
        report.result = (|| {
            self.require_ledger(ledger)?;
            ensure!(self.admits(Mode::Writer, false), "Writer disabled");
            admitted.check(ledger, observe)?;
            ensure!(
                admitted.operation != admitted.conversation,
                "invalid Writer operation identity"
            );
            writer::validate_request(&input.request)?;
            ensure!(
                input
                    .guidance
                    .as_ref()
                    .is_none_or(|s| !s.trim().is_empty() && s.len() <= 4096 && !s.contains('\0')),
                "invalid Writer guidance"
            );
            let (original_source, _, png) = resolve(ledger, admitted, &input.image)?;
            // A completed Writer request/root cannot enter a second normalization.
            ensure!(
                ledger
                    .store()
                    .value(
                        Namespace::Conversation,
                        writer::stage(admitted.operation, "user")
                    )?
                    .is_none(),
                "Writer operation already started"
            );
            let stage = writer::stage(admitted.operation, "source-normalization");
            ensure!(
                ledger
                    .store()
                    .value(Namespace::Conversation, stage)?
                    .is_none(),
                "source normalization already prepared; reconcile original stage"
            );
            ensure!(
                self.input_events.len() < 4096 && self.input_events.insert(stage),
                "source normalization already admitted"
            );
            let target = notebook::admit_target(input.image.page, png, &mut |_| {
                admitted.check(ledger, observe)
            })?;
            if let Some(runtime) = self.handwriting_runtime(ledger)? {
                let captured = runtime.capture(
                    ledger.store(),
                    &BTreeSet::from([target.sha256().to_owned()]),
                    &mut || {
                        admitted
                            .check(ledger, observe)
                            .map_err(|_| handwriting::ContextFailure::Canceled)
                    },
                );
                report._capture = Some(captured);
                ensure!(
                    report._capture.as_ref().is_none_or(|c| c.failure.is_none()),
                    "handwriting capture unavailable"
                );
            }
            // Reuse the existing durable prepared-turn/source records before inference.
            // This stage is never resumed by repeating recognition after restart.
            admitted.check(ledger, observe)?;
            let source_id = writer::stage(admitted.operation, "source-image");
            let now: u64 = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)?
                .as_millis()
                .try_into()?;
            let sample_sha256 = original_source.image.sha256.clone();
            let copied_source = crate::conversation::ImageUse {
                id: source_id,
                turn: stage,
                purpose: "retained image for source normalization; historical derivative".into(),
                stock_page_order: None,
                ..original_source
            };
            let prepared = ledger.append(
                writer::stage(admitted.operation, "source-normalization-admission"),
                admitted.root.clone(),
                Turn {
                    id: stage,
                    conversation: admitted.conversation,
                    exchange: admitted.operation,
                    sequence: 0,
                    role: Role::User,
                    mode: Mode::Writer,
                    outcome: Outcome::Prepared,
                    text: None,
                    sources: vec![source_id],
                    correction_of: None,
                    created_ms: now,
                    updated_ms: now,
                    completion: None,
                },
                vec![copied_source],
            )?;
            let receiving = RequestScope {
                conversation: admitted.conversation,
                operation: admitted.operation,
                root: crate::conversation::ExpectedHeads(BTreeSet::from([prepared
                    .historical
                    .applied_root_revision])),
                source: admitted.source.clone(),
            };
            receiving.check(ledger, observe)?;
            let (normalized, _) = notebook::normalize_admitted(
                admitted.source.document,
                &target,
                &input.model_profile,
                report._capture.as_ref().and_then(|c| c.context.as_deref()),
                notebook::TranscriptionPolicy::WholePage,
                engine,
                &mut |_| receiving.check(ledger, observe),
            );
            #[cfg(test)]
            {
                use notebook::{NormalizeFailure as Failure, Normalized};
                report.diagnostic = match &normalized {
                    Err(Failure::Canceled) => "normalization-canceled",
                    Err(Failure::InvalidInput) => "normalization-invalid-input",
                    Err(Failure::PromptLimit) => "normalization-prompt-limit",
                    Err(Failure::ProviderFailed) => "normalization-provider-failed",
                    Err(Failure::InvalidResponse) => "normalization-invalid-response",
                    Ok(Normalized::Unreadable) => "normalization-unreadable",
                    Ok(Normalized::Page(_)) => "normalized-source-revalidation",
                    Ok(_) => "normalization-incomplete-page",
                };
            }
            if matches!(&normalized, Ok(notebook::Normalized::Unreadable)) {
                receiving.check(ledger, observe)?;
                resolve(ledger, admitted, &input.image)?;
                if let (true, Some(profile)) = (
                    self.config.handwriting.enabled,
                    self.config.handwriting.profile,
                ) {
                    report.abstention = Some(WriterAbstention {
                        store: ledger.store().clone(),
                        scope: receiving,
                        image: input.image.clone(),
                        sample_sha256,
                        profile,
                    });
                }
                anyhow::bail!("source not a complete normalized page");
            }
            let notebook::Normalized::Page(page) =
                normalized.map_err(|_| anyhow::anyhow!("source normalization refused"))?
            else {
                anyhow::bail!("source not a complete normalized page");
            };
            receiving.check(ledger, observe)?;
            resolve(ledger, admitted, &input.image)?;
            let request = writer::Request::Generate {
                conversation: admitted.conversation,
                operation: admitted.operation,
                request: input.request.clone(),
                document: page.document,
                selection: TextScope::Page {
                    page: input.image.page,
                },
                guidance: input.guidance.clone(),
            };
            #[cfg(test)]
            {
                report.diagnostic = "normalized-writer-preflight";
            }
            request
                .preflight()
                .map_err(|_| anyhow::anyhow!("normalized Writer request refused"))?;
            #[cfg(test)]
            {
                report.diagnostic = "writer-receiving";
            }
            self.writer(ledger, engine, &request, &receiving, observe)
        })();
        report
    }
}

/// A distinct owner-supplied intent, never constructed from generic Refine/erasure.
pub(crate) struct ConfirmIntent {
    pub image: ImageRef,
    pub corrected_text: String,
    pub normalized_source: Option<(Uuid, Uuid)>,
}
pub(crate) struct PreparedConfirmation {
    #[cfg(test)]
    input: Vec<u8>,
    validated: handwriting::ValidatedInput,
    owner: handwriting::LocalCorrections,
    captured: Option<crate::storage::captured::Captured>,
    store: Arc<crate::storage::Store>,
    scope: RequestScope,
    image: ImageRef,
    normalized_source: Option<(Uuid, Uuid)>,
}
pub(crate) struct ConfirmationReport {
    pub report: handwriting::Report,
    #[cfg(test)]
    frozen_input: Vec<u8>,
}
impl PreparedConfirmation {
    #[cfg(test)]
    pub(crate) fn frozen_input(&self) -> &[u8] {
        &self.input
    }
    pub(crate) fn execute(
        self,
        ledger: &Ledger,
        observe: &mut dyn FnMut() -> Result<SourceObservation>,
    ) -> Result<ConfirmationReport> {
        ensure!(
            Arc::ptr_eq(&self.store, ledger.store()),
            "confirmation receiving store changed"
        );
        if let Some(captured) = &self.captured {
            captured.with_current(ledger.store(), || Ok(()))?;
            self.scope.check(ledger, observe)?;
        } else {
            self.scope.check(ledger, observe)?;
            resolve(ledger, &self.scope, &self.image)?;
        }
        if let Some((id, revision)) = self.normalized_source {
            ensure!(
                ledger.expected(Namespace::Source, id)?.0 == BTreeSet::from([revision]),
                "normalized interpretation changed"
            );
        }
        Ok(ConfirmationReport {
            report: self
                .owner
                .execute_with_capture(self.validated, self.captured.as_ref()),
            #[cfg(test)]
            frozen_input: self.input,
        })
    }
}
impl ConfirmationReport {
    #[cfg(test)]
    pub(crate) fn frozen_input(&self) -> &[u8] {
        &self.frozen_input
    }
    pub(crate) fn write_to(&self, output: &mut impl Write) -> Result<()> {
        self.report.write_to(output).map_err(anyhow::Error::from)
    }
}
impl Dispatch<'_> {
    /// A caller must supply a confirmed edit. Do not infer it from a draft or a save.
    #[allow(dead_code)]
    pub(crate) fn prepare_handwriting_confirmation(
        &mut self,
        ledger: &Ledger,
        intent: &ConfirmIntent,
        admitted: &RequestScope,
        observe: &mut dyn FnMut() -> Result<SourceObservation>,
    ) -> Result<PreparedConfirmation> {
        self.require_ledger(ledger)?;
        ensure!(
            self.config.handwriting.enabled,
            "handwriting profile disabled"
        );
        admitted.check(ledger, observe)?;
        let (turn, sample) = confirmation_image(ledger, admitted, &intent.image)?;
        notebook::static_png(&sample.png)?;
        let original = if turn.mode == Mode::Reader || sample.captured.is_some() {
            ensure!(
                intent.normalized_source.is_none(),
                "Request correction source mismatch"
            );
            turn.text
                .clone()
                .ok_or_else(|| anyhow::anyhow!("Request interpretation absent"))?
        } else {
            let (id, revision) = intent
                .normalized_source
                .ok_or_else(|| anyhow::anyhow!("Writer source interpretation absent"))?;
            ensure!(
                ledger.expected(Namespace::Source, id)?.0 == BTreeSet::from([revision]),
                "normalized source revision changed"
            );
            let envelope = ledger
                .store()
                .value(Namespace::Source, id)?
                .ok_or_else(|| anyhow::anyhow!("normalized source absent"))?;
            let Record::NormalizedText(normalized) = Ledger::decode(&envelope)? else {
                anyhow::bail!("source has no normalized interpretation");
            };
            normalized.validate()?;
            let target =
                notebook::admit_target(intent.image.page, sample.png.clone(), &mut |_| {
                    admitted.check(ledger, observe)
                })?;
            ensure!(
                normalized.conversation == admitted.conversation
                    && normalized.document.document == admitted.source.document
                    && normalized.document.source_sha256 == target.source_sha256(),
                "normalized text/image correspondence unavailable"
            );
            let interpreted = ledger
                .store()
                .value(Namespace::Conversation, normalized.turn)?
                .ok_or_else(|| anyhow::anyhow!("normalized source turn absent"))?;
            let Record::Turn(interpreted) = Ledger::decode(&interpreted)? else {
                anyhow::bail!("normalized source turn unavailable");
            };
            ensure!(
                interpreted.conversation == admitted.conversation
                    && interpreted.mode == Mode::Writer
                    && interpreted.role == Role::User
                    && interpreted.sources.contains(&normalized.id)
                    && normalized.document.format == crate::retrieval::SourceFormat::Notebook,
                "normalized source interpretation association unavailable"
            );
            let units = normalized
                .document
                .units
                .iter()
                .filter(|u| u.page == Some(intent.image.page))
                .collect::<Vec<_>>();
            ensure!(units.len() == 1, "ambiguous normalized page interpretation");
            units[0].text.clone()
        };
        self.prepare_confirmed_sample(ledger, admitted, intent, Some(original), sample, observe)
    }

    /// An input owner must supply the explicit save action and the exact abstention it presented.
    #[allow(dead_code)]
    pub(crate) fn prepare_writer_enrollment(
        &mut self,
        ledger: &Ledger,
        abstention: &WriterAbstention,
        corrected_text: String,
        admitted: &RequestScope,
        observe: &mut dyn FnMut() -> Result<SourceObservation>,
    ) -> Result<PreparedConfirmation> {
        self.require_ledger(ledger)?;
        ensure!(
            Arc::ptr_eq(&abstention.store, ledger.store())
                && admitted.conversation == abstention.scope.conversation
                && admitted.operation != abstention.scope.operation
                && admitted.root.0 == abstention.scope.root.0
                && admitted.source == abstention.scope.source
                && self.config.handwriting.enabled
                && self.config.handwriting.profile == Some(abstention.profile)
                && self.admits(Mode::Writer, false),
            "Writer abstention custody changed"
        );
        admitted.check(ledger, observe)?;
        let (source, turn, png) = resolve(ledger, admitted, &abstention.image)?;
        ensure!(
            turn.mode == Mode::Writer && source.image.sha256 == abstention.sample_sha256,
            "Writer abstention image changed"
        );
        notebook::static_png(&png)?;
        let intent = ConfirmIntent {
            image: abstention.image.clone(),
            corrected_text,
            normalized_source: None,
        };
        self.prepare_confirmed_sample(
            ledger,
            admitted,
            &intent,
            None,
            ConfirmationSample {
                png,
                captured: None,
            },
            observe,
        )
    }

    fn prepare_confirmed_sample(
        &mut self,
        ledger: &Ledger,
        admitted: &RequestScope,
        intent: &ConfirmIntent,
        original: Option<String>,
        sample: ConfirmationSample,
        observe: &mut dyn FnMut() -> Result<SourceObservation>,
    ) -> Result<PreparedConfirmation> {
        let profile = self
            .config
            .handwriting
            .profile
            .ok_or_else(|| anyhow::anyhow!("profile absent"))?;
        let enrollment = original.is_none();
        let mut confirm = handwriting::ConfirmInput::from_runtime(
            profile,
            admitted.operation,
            [
                admitted.conversation,
                intent.image.turn,
                intent.image.source,
            ],
            original,
            intent.corrected_text.clone(),
            &sample.png,
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)?
                .as_millis()
                .try_into()?,
        );
        let record = handwriting::record_id(profile, confirm.correction)
            .map_err(|_| anyhow::anyhow!("invalid correction identity"))?;
        let heads = ledger.store().heads(Namespace::Handwriting, record)?;
        ensure!(heads.len() <= 1, "conflicted correction");
        confirm.expected_heads = heads.iter().map(|e| e.revision_id).collect();
        let first = confirm.expected_heads.is_empty();
        #[cfg(test)]
        let input = {
            let mut value = serde_json::to_value(&confirm)?;
            value["command"] = serde_json::json!(if first { "confirm" } else { "update" });
            serde_json::to_vec(&value)?
        };
        let request = if first {
            handwriting::Request::Confirm(confirm)
        } else {
            handwriting::Request::Update(confirm)
        };
        let validated = if enrollment {
            handwriting::validate_enrollment_request(request)
        } else {
            handwriting::validate_request(request)
        }
        .map_err(|_| anyhow::anyhow!("confirmed correction validation refused"))?;
        admitted.check(ledger, observe)?;
        if let Some(captured) = &sample.captured {
            captured.with_current(ledger.store(), || Ok(()))?;
        } else {
            resolve(ledger, admitted, &intent.image)?;
        }
        // Reuse Dispatch's bounded event admission; unknown effects cannot be re-prepared.
        let event = writer::stage(admitted.operation, "handwriting-confirmation");
        ensure!(
            self.input_events.len() < 4096 && self.input_events.insert(event),
            "confirmation already prepared; use original status/input"
        );
        ensure!(
            ledger
                .store()
                .snapshot_revisions_matching(
                    &[
                        Namespace::Conversation,
                        Namespace::Source,
                        Namespace::Handwriting
                    ],
                    crate::storage::MAX_ITEMS,
                    |e| e.operation_id == admitted.operation
                )?
                .is_empty(),
            "confirmation operation already recorded; reconcile original status"
        );
        let owner = handwriting::LocalCorrections::new(ledger.store().clone(), self.config)
            .map_err(|_| anyhow::anyhow!("correction ownership unavailable"))?;
        Ok(PreparedConfirmation {
            #[cfg(test)]
            input,
            validated,
            owner,
            captured: sample.captured,
            store: ledger.store().clone(),
            scope: RequestScope {
                conversation: admitted.conversation,
                operation: admitted.operation,
                root: admitted.root.clone(),
                source: admitted.source.clone(),
            },
            image: intent.image.clone(),
            normalized_source: intent.normalized_source,
        })
    }
}
