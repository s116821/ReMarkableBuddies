//! A restart hint for the top edit. The notebook remains the only draft store.
use super::*;
mod shared;
use crate::{
    storage::files,
    workflow::resident_output::development::saved_reader::{scene_characters, TopInsertion},
};
use sha2::{Digest, Sha256};
use std::borrow::Cow;

#[derive(serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct Boundary {
    characters: usize,
    fingerprint: String,
    // When staging a replacement, this keeps the previous edit consumed
    // even if Buddy exits before it can commit the next question.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    retained: Option<(Uuid, Uuid)>,
}

fn path(ledger: &Ledger, observation: &SourceObservation) -> PathBuf {
    let id = Ledger::binding_id(observation.document, observation.page);
    ledger
        .store()
        .paths
        .cache
        .join(format!("stock-composer-v1-{id}.json"))
}

fn fingerprint(
    ledger: &Ledger,
    binding: &HistoricalPageAssociation,
    page: &native_text::NativeText,
) -> Result<String> {
    fingerprint_at(ledger, binding, page, binding.root_revision(), None)
}

fn hash_layout_and_ink(hash: &mut Sha256, page: &native_text::NativeText) {
    // Stream opaque ink and layout bytes without building another scene.
    for bytes in std::iter::once(&page.root_layout).chain(&page.scene_records) {
        hash.update((bytes.len() as u64).to_le_bytes());
        hash.update(bytes);
    }
}

fn fingerprint_at(
    ledger: &Ledger,
    binding: &HistoricalPageAssociation,
    page: &native_text::NativeText,
    revision: Uuid,
    retained: Option<(Uuid, Uuid)>,
) -> Result<String> {
    let receipt = binding.receipt();
    let store = ledger.store();
    let (generation, heads) =
        store.conditional_snapshot(Namespace::Conversation, receipt.conversation)?;
    ensure!(
        matches!(heads.as_slice(), [root] if root.revision_id == binding.root_revision()),
        "Conversation changed during draft check"
    );
    let mut hash = Sha256::new();
    serde_json::to_writer(
        &mut hash,
        &(
            "stock-composer-v1",
            store.actor_id,
            generation,
            receipt.conversation,
            revision,
            binding.binding_revision(),
            receipt.observed_document,
            receipt.observed_page,
            &page.paragraphs,
        ),
    )?;
    hash_layout_and_ink(&mut hash, page);
    if let Some((previous, next)) = retained {
        hash.update(previous.as_bytes());
        hash.update(next.as_bytes());
    }
    Ok(format!("{:x}", hash.finalize()))
}

// A committed Submit advances exactly one root before the editor can
// acknowledge clearing. Recover only the original transcript and the prior
// question's identity. Never reconstruct a SubmittedUser or resend it.
fn interrupted_submit(
    ledger: &Ledger,
    binding: &HistoricalPageAssociation,
    page: &native_text::NativeText,
    boundary: &Boundary,
) -> Result<Option<(Uuid, String)>> {
    let receipt = binding.receipt();
    if receipt.evidence_origin != "installed-native-guarded-v1" {
        return Ok(None);
    }
    let (_, heads) = ledger
        .store()
        .conditional_snapshot(Namespace::Conversation, receipt.conversation)?;
    let [root] = heads.as_slice() else {
        return Ok(None);
    };
    if root.revision_id != binding.root_revision()
        || root.parents.len() != 1
        || root.actor_id != ledger.store().actor_id
    {
        return Ok(None);
    }
    let parent = *root.parents.iter().next().context("Missing draft parent")?;
    let matches = |revision| -> Result<bool> {
        Ok(
            fingerprint_at(ledger, binding, page, revision, boundary.retained)?
                == boundary.fingerprint,
        )
    };
    let staged = boundary.retained.is_some() && matches(root.revision_id)?;
    if !staged && !matches(parent)? {
        return Ok(None);
    }
    let records = ledger.inspect(receipt.conversation, false)?;
    let Some(turn) = records.iter().rev().find_map(|record| match record {
        Record::Turn(turn) => Some(turn),
        _ => None,
    }) else {
        return Ok(None);
    };
    if turn.role != Role::User
        || turn.outcome != Outcome::Interpreted
        || turn.id != crate::writer::stage(turn.exchange, "composer-user")
        || !records.iter().any(|record| {
            matches!(record, Record::Receipt(saved)
            if saved.acknowledgment.operation == turn.exchange
                && saved.acknowledgment.conversation == receipt.conversation
                && saved.acknowledgment.applied_root_revision == root.revision_id
                && saved.acknowledgment.records.contains(&turn.id))
        })
    {
        return Ok(None);
    }
    if let Some((previous, next)) = boundary.retained {
        if staged {
            ensure!(previous == turn.exchange, "Retained draft changed");
        } else {
            if next != turn.exchange {
                return Ok(None);
            }
            // Finish an interrupted journal update only with the durable
            // replacement receipt above and the exact preceding typed turn.
            let prior = records
                .iter()
                .find_map(|r| match r {
                    Record::Turn(t) if t.sequence.checked_add(1) == Some(turn.sequence) => Some(t),
                    _ => None,
                })
                .context("Missing prior submitted draft")?;
            ensure!(
                prior.role == Role::User
                    && prior.exchange == previous
                    && prior.id == crate::writer::stage(previous, "composer-user")
                    && prior.text != turn.text,
                "Previous draft differs"
            );
            crate::workflow::resident_client::supersede_draft_clear(
                ledger.store(),
                receipt.conversation,
                previous,
                turn.exchange,
            )?;
        }
    }
    Ok(turn.text.clone().map(|text| (turn.exchange, text)))
}

fn save_boundary(
    ledger: &Ledger,
    binding: &HistoricalPageAssociation,
    observation: &SourceObservation,
    page: &native_text::NativeText,
) -> Result<()> {
    let boundary = Boundary {
        characters: scene_characters(page),
        fingerprint: fingerprint(ledger, binding, page)?,
        retained: None,
    };
    files::atomic_json(&path(ledger, observation), &boundary)
}

pub(super) fn project_history<'a>(
    page: &'a native_text::NativeText,
    span: &remarkable_open_sdk::native_adapter::TextSpan,
    complete: bool,
    composer_omitted: bool,
) -> Result<(Cow<'a, native_text::NativeText>, usize)> {
    let text = page.text();
    let prefix = text
        .strip_suffix(&span.after)
        .and_then(|rest| {
            if complete {
                rest.strip_suffix(&span.text)
            } else {
                Some(rest)
            }
        })
        .context("History exchange or older text changed")?;
    let title = crate::conversation_layout::CONVERSATION_TITLE;
    let composer = prefix
        .strip_prefix(title)
        .and_then(|rest| rest.strip_prefix('\n'))
        .and_then(|rest| rest.strip_suffix('\n'))
        .context("History composer missing")?;
    ensure!(
        if composer_omitted {
            !composer.is_empty() && span.before == format!("{title}\n\n")
        } else {
            prefix == span.before
        },
        "History prefix changed"
    );
    // Only whole exchange paragraphs are Buddy's. The composer may have
    // any number of lines, including empty ones and text resembling a turn.
    let mut shorter = Cow::Borrowed(page);
    if complete {
        ensure!(span.text.ends_with('\n'), "History exchange incomplete");
        let start = prefix.lines().count();
        let end = start + span.text.lines().count();
        ensure!(end < page.paragraphs.len(), "History range changed");
        shorter.to_mut().paragraphs.drain(start..end);
    }
    Ok((shorter, composer.chars().count()))
}

impl StockTypedBaseline {
    pub(super) fn stage_replacement(
        &self,
        ledger: &Ledger,
        binding: &HistoricalPageAssociation,
        previous: Uuid,
        next: Uuid,
    ) -> Result<()> {
        let boundary = Boundary {
            characters: scene_characters(&self.page),
            fingerprint: fingerprint_at(
                ledger,
                binding,
                &self.page,
                binding.root_revision(),
                Some((previous, next)),
            )?,
            retained: Some((previous, next)),
        };
        files::atomic_json(&path(ledger, &self.observation), &boundary)
    }

    /// Only the original answer save can supply a composer for this grant.
    pub(in crate::workflow::orchestrator::stock_reader) fn history_scene(
        &self,
        current: &SourceObservation,
        bytes: &[u8],
    ) -> Result<(native_text::NativeText, String)> {
        ensure!(
            self.matches_visit(self.binding_revision, current)
                && current.content_revision.is_some()
                && current.content_revision == self.observation.content_revision,
            "History page changed"
        );
        let page = native_text::read(bytes)?;
        let composer = TopInsertion::Draft.read(&self.page, &page)?;
        Ok((page, composer))
    }

    /// Fingerprint the common page with the newest span absent. Include
    /// the local actor, selection, binding, paragraph metadata and every
    /// opaque record, using the same projection as a live history edit.
    pub(in crate::workflow::orchestrator::stock_reader) fn history_baseline(
        &self,
        ledger: &Ledger,
        page: &native_text::NativeText,
        span: &remarkable_open_sdk::native_adapter::TextSpan,
        remove: bool,
    ) -> Result<String> {
        let binding = self.current_native_binding(ledger)?;
        let (shorter, _) = project_history(page, span, remove, false)?;
        fingerprint(ledger, &binding, &shorter)
    }

    pub(in crate::workflow::orchestrator::stock_reader) fn confirm_history(
        ledger: &Ledger,
        binding: &HistoricalPageAssociation,
        current: &SourceObservation,
        expected: Option<remarkable_open_sdk::OperationId>,
        read: impl FnOnce() -> Result<native_text::NativeText>,
    ) -> Result<Option<native_text::NativeText>> {
        Self::settle_history(
            ledger.store(),
            binding.receipt().conversation,
            current,
            expected,
            read,
            |page| fingerprint(ledger, binding, page),
            |page| save_boundary(ledger, binding, current, page),
        )
    }

    // Both storage modes verify the same physical edit. Only the authority
    // included in the comparison and the resulting input boundary differ.
    fn settle_history(
        store: &crate::storage::Store,
        conversation: Uuid,
        current: &SourceObservation,
        expected: Option<remarkable_open_sdk::OperationId>,
        read: impl FnOnce() -> Result<native_text::NativeText>,
        fingerprint: impl FnOnce(&native_text::NativeText) -> Result<String>,
        save: impl FnOnce(&native_text::NativeText) -> Result<()>,
    ) -> Result<Option<native_text::NativeText>> {
        use remarkable_open_sdk::native_adapter::{Command, Message};
        let mut transcript = None;
        crate::workflow::resident_client::settle_history(
            store,
            conversation,
            expected,
            |frame, original, baseline, composer_omitted| {
                let (span, complete) = match &frame.message {
                    Message::Request(Command::RemoveText(span)) => (span, false),
                    Message::Request(Command::InsertText(span)) => (span, true),
                    _ => anyhow::bail!("History command changed"),
                };
                ensure!(
                    span.page.document.to_string() == current.document.to_string()
                        && span.page.page.to_string() == current.page.to_string(),
                    "History save belongs to another page"
                );
                let seal = current
                    .content_revision
                    .clone()
                    .context("History save missing")?;
                let mut page = read()?;

                // The old process can still save after a disconnect. Only a
                // different live editor may confirm the exact original file.
                let unchanged = seal == original;
                if unchanged {
                    ensure!(
                        expected.is_none()
                            && current.session
                                != crate::workflow::resident_output::runtime_session(
                                    &frame.scope.runtime
                                ),
                        "History edit may still save"
                    );
                }
                let (shorter, draft_chars) =
                    project_history(&page, span, complete != unchanged, composer_omitted)?;
                ensure!(
                    fingerprint(&shorter)? == baseline,
                    "History save changed layout, ink, binding or older text"
                );
                drop(shorter);
                // Rebuild the draft boundary before releasing the reservation.
                // A restart here may repeat this cache write, never the edit.
                let characters = scene_characters(&page) - draft_chars;
                TopInsertion::Draft.project(&mut page, characters)?;
                save(&page)?;
                transcript = Some(page);
                Ok(seal)
            },
        )?;
        Ok(transcript)
    }

    pub(in crate::workflow) fn native_arm(
        ledger: &Ledger,
        observation: SourceObservation,
        binding_revision: Uuid,
        root_revision: Uuid,
        page: native_text::NativeText,
    ) -> Result<Self> {
        let armed = Self {
            observation,
            binding_revision,
            root_revision: Some(root_revision),
            writer_display: None,
            retained_draft: None,
            shared_history: None,
            page,
        };
        armed.current_native_binding(ledger)?;
        history_heading_steps(&armed.page)?;
        Ok(armed)
    }

    pub(in crate::workflow::orchestrator::stock_reader) fn current_native_binding(
        &self,
        ledger: &Ledger,
    ) -> Result<HistoricalPageAssociation> {
        let saved = self.observation();
        let binding = stock_binding(ledger, saved.document, saved.page)?
            .context("Native draft binding absent")?;
        ensure!(
            binding.binding_revision() == self.binding_revision
                && Some(binding.root_revision()) == self.root_revision
                && binding.receipt().evidence_origin == "installed-native-guarded-v1",
            "Native draft binding or conversation root changed"
        );
        Ok(binding)
    }

    pub(in crate::workflow::orchestrator::stock_reader) fn remember(
        mut self,
        ledger: &Ledger,
    ) -> Option<Self> {
        let saved = &self.observation;
        let binding = stock_binding(ledger, saved.document, saved.page).ok()??;
        // An editor can finish saving a notice after a newer turn has taken its place.
        if binding.binding_revision() != self.binding_revision
            || binding.receipt().evidence_origin != PROCEDURE
            || self
                .root_revision
                .is_some_and(|root| root != binding.root_revision())
        {
            return None;
        }
        self.root_revision = Some(binding.root_revision());
        self.cache_input_boundary(ledger, &binding);
        Some(self)
    }

    fn cache_input_boundary(&self, ledger: &Ledger, binding: &HistoricalPageAssociation) {
        if save_boundary(ledger, binding, self.observation(), &self.page).is_err() {
            log::warn!("Could not cache the conversation for draft recovery");
        }
    }

    pub(in crate::workflow) fn remember_native_reply(
        ledger: &Ledger,
        observation: SourceObservation,
        binding_revision: Uuid,
        root_revision: Uuid,
        page: native_text::NativeText,
    ) -> bool {
        let Ok(Some(binding)) = stock_binding(ledger, observation.document, observation.page)
        else {
            return false;
        };
        let receipt = binding.receipt();
        binding.binding_revision() == binding_revision
            && binding.root_revision() == root_revision
            && receipt.observed_document == observation.document
            && receipt.observed_page == observation.page
            && receipt.evidence_origin == "installed-native-guarded-v1"
            && save_boundary(ledger, &binding, &observation, &page).is_ok()
    }

    pub(super) fn remember_typed_reply(
        ledger: &Ledger,
        conversation: Uuid,
        operation: Uuid,
        expected: &SourceObservation,
        saved: TypedReadback,
        reply_id: Option<Uuid>,
    ) -> Result<Option<Self>> {
        let (current, page, feedback) = match saved {
            TypedReadback::Answer(_, observation, page) => (observation, page, false),
            TypedReadback::Feedback(_, observation, page) => (observation, page, true),
            TypedReadback::ProtectedDraft(armed) => {
                // Cache only the verified question, never the unsent draft
                // or the generated answer that was not written.
                let binding = armed.current_native_binding(ledger)?;
                if binding.receipt().conversation != conversation
                    || !armed.matches_visit(binding.binding_revision(), expected)
                {
                    return Ok(None);
                }
                armed.cache_input_boundary(ledger, &binding);
                return Ok(Some(*armed));
            }
            TypedReadback::None => return Ok(None),
        };
        if current.document != expected.document
            || current.page != expected.page
            || current.session != expected.session
            || current.visit != expected.visit
        {
            return Ok(None);
        }
        let Some(binding) = stock_binding(ledger, current.document, current.page)?
            .filter(|binding| binding.receipt().conversation == conversation)
        else {
            return Ok(None);
        };

        // Do not attach a late save to a newer exchange on the same page.
        let latest = ledger
            .inspect(conversation, false)?
            .into_iter()
            .filter_map(|record| match record {
                Record::Turn(turn) => Some(turn),
                _ => None,
            })
            .max_by_key(|turn| turn.sequence);
        if !latest.is_some_and(|turn| {
            if turn.exchange != operation {
                return false;
            }
            // A verified notice is itself editable. A shown Writer draft
            // remains Generated until the user chooses to save it.
            feedback
                || (turn.role == Role::Assistant
                    && Some(turn.id) == reply_id
                    && ((turn.mode == Mode::Writer && turn.outcome == Outcome::Generated)
                        || (turn.outcome == Outcome::Completed
                            && turn.completion.is_some_and(|e| {
                                e.native_operation == operation && e.observation == current
                            }))))
        }) {
            return Ok(None);
        }
        let armed = Self::native_arm(
            ledger,
            current,
            binding.binding_revision(),
            binding.root_revision(),
            page,
        )?;
        armed.cache_input_boundary(ledger, &binding);
        Ok(Some(armed))
    }

    /// Only recover a transcript for a bound page. The saved selection can
    /// suggest a subscription, but the editor must check the live selection.
    pub(in crate::workflow) fn reopen_native(
        ledger: &Ledger,
        document: Uuid,
        page: Uuid,
        read: impl FnOnce() -> Result<(SourceObservation, Vec<u8>)>,
    ) -> Result<Option<(Self, Vec<u8>)>> {
        let Some((binding, current, scene)) =
            Self::bound_native_scene(ledger, document, page, read)?
        else {
            return Ok(None);
        };
        let Some(baseline) = Self::for_visit(None, ledger, &binding, &current, &scene)? else {
            return Ok(None);
        };
        Ok(Some((baseline.into_owned(), scene)))
    }

    pub(in crate::workflow::orchestrator::stock_reader) fn bound_native_scene(
        ledger: &Ledger,
        document: Uuid,
        page: Uuid,
        read: impl FnOnce() -> Result<(SourceObservation, Vec<u8>)>,
    ) -> Result<Option<(HistoricalPageAssociation, SourceObservation, Vec<u8>)>> {
        let Some(binding) = stock_binding(ledger, document, page)?
            .filter(|binding| binding.receipt().evidence_origin == "installed-native-guarded-v1")
        else {
            return Ok(None);
        };
        let (current, scene) = read()?;
        ensure!(
            current.document == document && current.page == page,
            "Native draft page changed"
        );
        Self::confirm_history(ledger, &binding, &current, None, || {
            native_text::read(&scene)
        })?;
        Ok(Some((binding, current, scene)))
    }

    pub(in crate::workflow) fn saved_draft(
        self,
        scene: &[u8],
    ) -> Result<Option<(SourceObservation, String)>> {
        Ok(self
            .draft(self.binding_revision, &self.observation, scene)?
            .map(|text| (self.observation, text)))
    }

    pub(in crate::workflow::orchestrator::stock_reader) fn for_visit<'a>(
        active: Option<&'a Self>,
        ledger: &Ledger,
        binding: &HistoricalPageAssociation,
        current: &SourceObservation,
        scene: &[u8],
    ) -> Result<Option<Cow<'a, Self>>> {
        if let Some(live) = active.filter(|b| {
            b.root_revision == Some(binding.root_revision())
                && b.matches_visit(binding.binding_revision(), current)
        }) {
            return Ok(Some(Cow::Borrowed(live)));
        }
        let Ok(boundary) = files::json::<Boundary>(&path(ledger, current), 256) else {
            return Ok(None);
        };
        let mut page = native_text::read(scene)?;
        if TopInsertion::Draft
            .project(&mut page, boundary.characters)
            .is_err()
        {
            return Ok(None);
        }
        let retained_draft = if boundary.retained.is_none()
            && fingerprint(ledger, binding, &page)? == boundary.fingerprint
        {
            None
        } else if let Some(prior) = interrupted_submit(ledger, binding, &page, &boundary)? {
            Some(prior)
        } else {
            return Ok(None);
        };
        Ok(Some(Cow::Owned(Self {
            observation: current.clone(),
            binding_revision: binding.binding_revision(),
            root_revision: Some(binding.root_revision()),
            writer_display: None,
            retained_draft,
            shared_history: None,
            page,
        })))
    }
}
