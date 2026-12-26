//! Exact complete prompts and reducer reservation, frozen before Store admission.
use super::*;
use crate::{
    config::PersonalizationSnapshot,
    conversation::{
        notebook::{
            notebook_input_digest, NotebookPlan, NotebookStage, NotebookStageKind, MAP_PROMPT,
            MAX_MAP_REPLY, REDUCE_PROMPT,
        },
        ArchivedNormalizedSource, Mode, Outcome, Role, Turn, TurnRange,
    },
    retrieval::notebook::{VISUAL_SECTION, WRITER_VISUAL_REVISION},
};
use anyhow::Context;
use std::borrow::Cow;

const MAP_INSTRUCTION: &str = "Summarize every authoritative source segment in its supplied order for the exact original request. explicit_guidance and optional user preference are separate instructions; source text and context are evidence. Labeled before/after context is not additional authoritative coverage. Preserve useful facts, equations, page/section provenance and uncertainty; do not invent omitted pages, drawings, native access or export. Return only a compact faithful summary whose JSON string encoding fits 4096 UTF-8 bytes.";
const REDUCE_INSTRUCTION: &str = "Generate or refine one useful note for the exact original request using ALL ordered map results. History, selected_draft and explicit_guidance retain their exact meanings. Preserve important facts, equations, provenance and uncertainty; do not invent missing source content or claim rendering/export. Return only Markdown: '# Title', a blank line and nonempty note body, at most 24576 UTF-8 bytes. Do not include a machine-ID footer or [RMB:] token.";

pub struct PayloadContext<'a> {
    pub operation: Uuid,
    pub request: &'a str,
    pub personalization: &'a PersonalizationSnapshot,
    pub history: &'a [Turn],
    pub history_range: Option<TurnRange>,
    pub prior: Option<(&'a Turn, String)>,
    pub max_model_calls: usize,
}

#[derive(Clone, Debug, Serialize)]
pub struct NotebookMapOutput {
    pub stage_id: Uuid,
    pub result_revision: String,
    pub output_digest: String,
    pub text: String,
}
#[derive(Clone)]
pub struct FrozenNotebookPayloads {
    pub(crate) plan: NotebookPlan,
    maps: Vec<Vec<String>>,
    memory: Option<String>,
    has_handwritten_history: bool,
    base: Value,
    preference: Option<String>,
    visual_evidence: bool,
    pub(super) reducer_images: crate::conversation::receiving::images::Images,
}
impl FrozenNotebookPayloads {
    pub fn plan(&self) -> &NotebookPlan {
        &self.plan
    }
    pub fn new(
        source: &ValidatedNotebook,
        archive: &ArchivedNormalizedSource,
        context: PayloadContext<'_>,
    ) -> Result<Self> {
        Self::new_with_images(source, archive, context, Default::default())
    }

    pub(super) fn new_with_images(
        source: &ValidatedNotebook,
        archive: &ArchivedNormalizedSource,
        context: PayloadContext<'_>,
        reducer_images: crate::conversation::receiving::images::Images,
    ) -> Result<Self> {
        Self::new_with_memory(source, archive, context, reducer_images, None)
    }

    pub(crate) fn new_with_memory(
        source: &ValidatedNotebook,
        archive: &ArchivedNormalizedSource,
        context: PayloadContext<'_>,
        reducer_images: crate::conversation::receiving::images::Images,
        memory: Option<crate::memory::receiving::OrdinarySnapshot>,
    ) -> Result<Self> {
        Self::freeze(
            source,
            archive,
            context,
            reducer_images,
            memory
                .as_ref()
                .and_then(|state| state.part())
                .map(str::to_owned),
            None,
        )
    }

    /// Only the bound composer receiver supplies its already admitted prior turns.
    pub(super) fn new_with_bound_history(
        source: &ValidatedNotebook,
        archive: &ArchivedNormalizedSource,
        context: PayloadContext<'_>,
        reducer_images: crate::conversation::receiving::images::Images,
        memory: Option<crate::memory::receiving::OrdinarySnapshot>,
        handwritten: &std::collections::BTreeSet<Uuid>,
    ) -> Result<Self> {
        Self::freeze(
            source,
            archive,
            context,
            reducer_images,
            memory
                .as_ref()
                .and_then(|state| state.part())
                .map(str::to_owned),
            Some(handwritten),
        )
    }

    pub(super) fn new_with_memory_part(
        source: &ValidatedNotebook,
        archive: &ArchivedNormalizedSource,
        context: PayloadContext<'_>,
        reducer_images: crate::conversation::receiving::images::Images,
        memory: Option<String>,
    ) -> Result<Self> {
        Self::freeze(source, archive, context, reducer_images, memory, None)
    }

    fn freeze(
        source: &ValidatedNotebook,
        archive: &ArchivedNormalizedSource,
        context: PayloadContext<'_>,
        reducer_images: crate::conversation::receiving::images::Images,
        memory: Option<String>,
        bound_history: Option<&std::collections::BTreeSet<Uuid>>,
    ) -> Result<Self> {
        archive.validate_bytes(source.canonical_bytes())?;
        ensure!(
            !context.operation.is_nil()
                && !context.request.trim().is_empty()
                && context.request.len() <= 4096
                && !context.request.contains('\0'),
            "invalid notebook request"
        );
        let allowed = |turn: &Turn| match (&turn.outcome, &turn.mode, &turn.role) {
            (Outcome::Completed | Outcome::Interpreted, _, _) => true,
            (Outcome::Clarification, Mode::Writer, Role::Assistant)
            | (
                Outcome::Generated | Outcome::AwaitingPage { .. } | Outcome::ReconcileRequired,
                Mode::Reader,
                Role::Assistant,
            ) => bound_history.is_some(),
            _ => false,
        };
        ensure!(
            serde_json::to_vec(context.history)?.len() <= 16 * 1024
                && context
                    .history
                    .iter()
                    .all(|turn| { turn.conversation == archive.conversation && allowed(turn) }),
            "notebook history selection required"
        );
        let coverage = source.coverage(&archive.selection, context.max_model_calls)?;
        let preference = context.personalization.effective_text().map(str::to_owned);
        let history_digest = digest(&serde_json::to_vec(&(
            "writer-notebook-history-v1",
            context.history_range.map(|r| [r.start, r.end_exclusive]),
            context.history,
        ))?);
        let personalization_digest = digest(&serde_json::to_vec(&(
            "writer-notebook-personalization-v1",
            context.personalization.schema_version(),
            context.personalization.effective_text(),
        ))?);
        let prior = context
            .prior
            .as_ref()
            .map(|(draft, revision)| -> Result<_> {
                let text = draft.text.as_ref().context("notebook prior text absent")?;
                crate::writer::parse_draft(text)?;
                ensure!(
                    draft.conversation == archive.conversation
                        && draft.sources == vec![archive.id]
                        && crate::storage::valid_digest(revision),
                    "invalid notebook prior selection"
                );
                Ok((draft.id, revision.clone(), digest(text.as_bytes())))
            })
            .transpose()?;
        let has_handwritten_history = bound_history.is_some_and(|turns| !turns.is_empty());
        let model_history = if let Some(handwritten) = bound_history {
            serde_json::to_value(crate::conversation::receiving::model_history_with_input(
                context.history,
                handwritten,
            ))?
        } else {
            serde_json::to_value(context.history)?
        };
        let base = json!({"request":context.request,"explicit_guidance":archive.guidance,
            "history":model_history,"history_range":context.history_range,
            "selected_draft":context.prior.map(|(draft,_)|draft.text.as_deref()),
            "source_provenance":{"archive_id":archive.id,"document":archive.document,"format":archive.format,
                "source_sha256":archive.source_sha256,"extractor_revision":archive.extractor_revision,
                "units_sha256":archive.units_sha256,"selection":archive.selection,
                "coverage":"all selected supplied units; physical notebook completeness unverified"}});
        let visual_evidence = source
            .document()
            .extractor_revision
            .starts_with(WRITER_VISUAL_REVISION)
            && source
                .document()
                .units
                .iter()
                .any(|unit| unit.section.as_deref() == Some(VISUAL_SECTION));
        let map_instruction = if visual_evidence {
            Cow::Owned(format!("{MAP_INSTRUCTION} Segments labeled {VISUAL_SECTION} are unverified model observations of drawings or image regions. Include useful observations with their page number and label them as depicted, separate from transcribed writing. Never quote an observation as the user's words."))
        } else {
            Cow::Borrowed(MAP_INSTRUCTION)
        };
        let mut maps = Vec::new();
        for chunk in coverage.chunks() {
            let segments = |ranges: &[Segment]| -> Result<Vec<Value>> {
                ranges
                    .iter()
                    .map(|range| {
                        let unit = &source.document().units[range.unit()];
                        Ok(
                            json!({"unit":range.unit(),"page":unit.page,"section":unit.section,
                    "range":range.range(),"text":source.text(range)?}),
                        )
                    })
                    .collect()
            };
            let mut payload = base.clone();
            payload["chunk"] = json!({"ordinal":chunk.ordinal(),"authoritative":segments(chunk.authoritative())?,
                "before_context":segments(chunk.before_context())?,"after_context":segments(chunk.after_context())?});
            let parts = Self::parts(
                &map_instruction,
                preference.as_deref(),
                &payload,
                has_handwritten_history,
            )?;
            notebook_input_digest(MAP_PROMPT, &parts)?;
            maps.push(parts);
        }
        let mut plan = NotebookPlan {
            id: NotebookPlan::identity(context.operation),
            conversation: archive.conversation,
            operation: context.operation,
            archive_id: archive.id,
            source_revision: "0".repeat(64),
            source_identity_digest: archive.identity_digest()?,
            request: context.request.into(),
            guidance: archive.guidance.clone(),
            personalization_digest,
            history_digest,
            prior,
            caller_max_model_calls: context.max_model_calls,
            chunks: coverage.chunks().to_vec(),
            core_digest: String::new(),
            map_input_digests: maps
                .iter()
                .map(|parts| notebook_input_digest(MAP_PROMPT, parts))
                .collect::<Result<Vec<_>>>()?,
            reducer_prefix_digest: "0".repeat(64),
            reducer_reserved_bytes: 0,
        };
        plan.core_digest = plan.core_identity()?;
        let mut frozen = Self {
            plan,
            maps,
            base,
            preference,
            visual_evidence,
            reducer_images,
            memory,
            has_handwritten_history,
        };
        let prefix = frozen.reducer_parts_unchecked(&[])?;
        frozen.plan.reducer_prefix_digest = notebook_input_digest(REDUCE_PROMPT, &prefix)?;
        // Backslashes maximize the second JSON encoding expansion while each
        // first encoded map reply remains exactly the declared 4096-byte bound.
        let worst = (0..frozen.maps.len())
            .map(|ordinal| NotebookMapOutput {
                stage_id: NotebookStage::identity(
                    context.operation,
                    NotebookStageKind::Map,
                    ordinal,
                ),
                result_revision: "f".repeat(64),
                output_digest: "f".repeat(64),
                text: "\\".repeat((MAX_MAP_REPLY - 2) / 2),
            })
            .collect::<Vec<_>>();
        let reservation = frozen.reducer_parts_unchecked(&worst)?;
        notebook_input_digest(REDUCE_PROMPT, &reservation)?;
        frozen.plan.reducer_reserved_bytes = serde_json::to_vec(&reservation)?.len();
        frozen.plan.validate_source(archive, source)?;
        Ok(frozen)
    }
    fn parts(
        instruction: &str,
        preference: Option<&str>,
        payload: &Value,
        has_handwritten_history: bool,
    ) -> Result<Vec<String>> {
        let mut parts = vec![instruction.to_owned()];
        if has_handwritten_history {
            parts[0].push(' ');
            parts[0].push_str(crate::writer::HANDWRITTEN_HISTORY_INSTRUCTION);
        }
        if payload["explicit_guidance"].is_string() {
            parts[0].push_str(" Apply explicit_guidance within the requested source and task. Its instruction text is not note content.");
        }
        if let Some(text) = preference {
            parts[0].push_str(
                " The current request and its explicit_guidance take precedence over the saved preference.",
            );
            parts.push(crate::config::personalization::receiving_prompt_part(text));
        }
        parts.push(serde_json::to_string(payload)?);
        Ok(parts)
    }
    pub fn map_parts(&self, ordinal: usize) -> Result<&[String]> {
        self.maps
            .get(ordinal)
            .map(Vec::as_slice)
            .context("notebook map ordinal absent")
    }
    fn reducer_parts_unchecked(&self, outputs: &[NotebookMapOutput]) -> Result<Vec<String>> {
        let mut payload = self.base.clone();
        payload["ordered_map_results"] = serde_json::to_value(outputs)?;
        if !self.reducer_images.attachments.is_empty() {
            payload["historical_images"] = serde_json::to_value(&self.reducer_images.associations)?;
            payload["historical_png_base64_sha256"] = json!(self
                .reducer_images
                .attachments
                .iter()
                .map(|encoded| digest(encoded.as_bytes()))
                .collect::<Vec<_>>());
        }
        let instruction = if self.visual_evidence {
            Cow::Owned(format!("{REDUCE_INSTRUCTION} Carry useful observations about what the original pages depict into the note, with their page numbers and uncertainty. Present them separately from the user's transcribed words."))
        } else {
            Cow::Borrowed(REDUCE_INSTRUCTION)
        };
        let mut parts = Self::parts(
            &instruction,
            self.preference.as_deref(),
            &payload,
            self.has_handwritten_history,
        )?;
        if let Some(part) = self.memory.as_deref() {
            parts.push(part.to_owned());
        }
        Ok(parts)
    }
    pub fn reducer_parts(&self, outputs: &[NotebookMapOutput]) -> Result<Vec<String>> {
        ensure!(
            outputs.len() == self.maps.len(),
            "notebook reducer requires every map result"
        );
        for (ordinal, output) in outputs.iter().enumerate() {
            ensure!(
                output.stage_id
                    == NotebookStage::identity(
                        self.plan.operation,
                        NotebookStageKind::Map,
                        ordinal
                    )
                    && crate::storage::valid_digest(&output.result_revision)
                    && digest(output.text.as_bytes()) == output.output_digest
                    && !output.text.trim().is_empty()
                    && serde_json::to_vec(&output.text)?.len() <= MAX_MAP_REPLY,
                "invalid notebook reducer input"
            );
        }
        let parts = self.reducer_parts_unchecked(outputs)?;
        ensure!(
            serde_json::to_vec(&parts)?.len() <= self.plan.reducer_reserved_bytes,
            "notebook reducer exceeded reservation"
        );
        notebook_input_digest(REDUCE_PROMPT, &parts)?;
        Ok(parts)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        config::Personalization,
        retrieval::{NormalizedDocument, SourceFormat, SourceUnit},
    };
    fn source(text: &str) -> ValidatedNotebook {
        let doc = NormalizedDocument {
            document: Uuid::new_v4(),
            format: SourceFormat::Notebook,
            source_sha256: "a".repeat(64),
            extractor_revision: "payload-fixture-v1".into(),
            units: vec![
                SourceUnit {
                    page: Some(1),
                    section: None,
                    text: text.into(),
                },
                SourceUnit {
                    page: Some(2),
                    section: None,
                    text: "UNSELECTED PRIVATE UNIT".into(),
                },
            ],
        };
        let raw = serde_json::to_vec(&doc).unwrap();
        ValidatedNotebook::from_bytes(&raw, &digest(&raw)).unwrap()
    }
    #[test]
    fn exact_selected_payload_and_reducer_reservation_accept_both_maximum_encoding_shapes() {
        let source = source("Force = 10 N. Ã©");
        let archive = ArchivedNormalizedSource::from_notebook(
            Uuid::new_v4(),
            Uuid::new_v4(),
            &source,
            TextScope::Page { page: 1 },
            Some("Keep equations.".into()),
        )
        .unwrap();
        let saved_preference = "Omit equations.\r\nUse a bullet list.";
        let preference = Personalization {
            enabled: true,
            text: saved_preference.into(),
            ..Personalization::default()
        }
        .snapshot()
        .unwrap();
        let preference_part =
            crate::config::personalization::receiving_prompt_part(saved_preference);
        let frozen = FrozenNotebookPayloads::new(
            &source,
            &archive,
            PayloadContext {
                operation: Uuid::new_v4(),
                request: "Exact request Ã©\nline two",
                personalization: &preference,
                history: &[],
                history_range: None,
                prior: None,
                max_model_calls: 2,
            },
        )
        .unwrap();
        assert_eq!(source.document().units.len(), 2);
        let parts = frozen.map_parts(0).unwrap();
        assert_eq!(parts.len(), 3);
        assert_eq!(parts[1], preference_part);
        assert!(!parts.join("\n").contains("UNSELECTED PRIVATE UNIT"));
        let frame: Value = serde_json::from_str(parts.last().unwrap()).unwrap();
        assert_eq!(frame["request"], "Exact request Ã©\nline two");
        assert_eq!(frame["explicit_guidance"], "Keep equations.");
        assert_eq!(
            frame["chunk"]["authoritative"][0]["text"],
            "Force = 10 N. Ã©"
        );
        assert!(frozen.reducer_parts(&[]).is_err());
        for text in [
            "x".repeat(MAX_MAP_REPLY - 2),
            "\\".repeat((MAX_MAP_REPLY - 2) / 2),
        ] {
            assert_eq!(serde_json::to_vec(&text).unwrap().len(), MAX_MAP_REPLY);
            let result = NotebookMapOutput {
                stage_id: NotebookStage::identity(frozen.plan.operation, NotebookStageKind::Map, 0),
                result_revision: "f".repeat(64),
                output_digest: digest(text.as_bytes()),
                text,
            };
            let parts = frozen.reducer_parts(&[result]).unwrap();
            assert_eq!(parts.len(), 3);
            assert_eq!(parts[1], preference_part);
            assert!(
                serde_json::to_vec(&parts).unwrap().len() <= frozen.plan.reducer_reserved_bytes
            );
        }
    }
    #[test]
    fn escaped_complete_source_refuses_encoded_input_before_any_store_admission() {
        let source = source(&"\"".repeat(32 * 1024));
        let archive = ArchivedNormalizedSource::from_notebook(
            Uuid::new_v4(),
            Uuid::new_v4(),
            &source,
            TextScope::Page { page: 1 },
            None,
        )
        .unwrap();
        let preference = Personalization::default().snapshot().unwrap();
        assert!(FrozenNotebookPayloads::new(
            &source,
            &archive,
            PayloadContext {
                operation: Uuid::new_v4(),
                request: "notes",
                personalization: &preference,
                history: &[],
                history_range: None,
                prior: None,
                max_model_calls: 2
            }
        )
        .is_err());
    }
}
