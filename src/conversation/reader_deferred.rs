//! Durable deferral of installed Reader output. A saved scene carries no write authority.
use super::*;
use crate::storage::{captured::Captured, conditional::Refused};

pub(crate) struct UnwrittenReaderReply {
    pub(crate) question: String,
    pub(crate) answer: String,
    pub(crate) handwritten: bool,
    pub(crate) installed_about: Option<String>,
    draft: Turn,
    root: Uuid,
    revision: Uuid,
    captured: Captured,
}

impl UnwrittenReaderReply {
    /// A stock source reply stores the About line with the answer but renders it above
    /// the question. Typed answers are literal, even if they start with "About:".
    pub(crate) fn display_parts(&self) -> Result<(Option<&str>, &str)> {
        if !self.handwritten {
            return Ok((None, &self.answer));
        }
        let (about, body) = self
            .answer
            .split_once('\n')
            .filter(|(line, _)| line.starts_with("About: "))
            .context("Saved source answer has no description")?;
        Ok((Some(about), body))
    }
}

/// A definite refusal released the claim. A listener must use this new root.
#[derive(Debug)]
pub(crate) struct ReaderReturnRefused(pub(crate) Uuid);

impl std::fmt::Display for ReaderReturnRefused {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Reader reply was refused before editing")
    }
}

impl std::error::Error for ReaderReturnRefused {}

struct ClaimedReaderReply {
    pending: PendingResidentReaderOutput,
    awaiting: Turn,
    heads: Captured,
}

/// The revision to settle or verify when the editor eventually saves.
pub(crate) enum ReaderReadback {
    Answer(PendingResidentReaderOutput, String),
    /// A title, Writer result or notice can establish an edit boundary only.
    Baseline(Uuid),
}

/// In-memory witness for a submitted handwritten question whose save is
/// still pending. It is never reconstructed during page reopening.
pub(crate) struct PendingReaderQuestion {
    captured: Captured,
    answer: Turn,
    root: Uuid,
    binding: Uuid,
    question: Uuid,
}

impl PendingReaderQuestion {
    pub(crate) fn confirm(self, ledger: &Ledger, scene_sha256: &str) -> Result<()> {
        ensure!(
            crate::storage::valid_digest(scene_sha256),
            "invalid saved question digest"
        );
        let mut answer = self.answer;
        let revision = reader_head(&self.captured, answer.id)?.revision_id;
        let Outcome::AwaitingPage { prewrite, .. } = &mut answer.outcome else {
            bail!("Reader answer no longer awaiting a page");
        };
        *prewrite = Some(Box::new(ReaderPrewrite {
            binding_revision: self.binding,
            question: self.question,
            question_revision: reader_head(&self.captured, self.question)?.revision_id,
            scene_sha256: scene_sha256.to_owned(),
        }));
        ledger.advance_with_capture(
            crate::writer::stage(answer.id, "reader-late-question-save"),
            ExpectedHeads([self.root].into()),
            ExpectedHeads([revision].into()),
            answer,
            Some(AdvanceReason::ConfirmLateReaderQuestion),
            None,
            None,
            Some(&self.captured),
            None,
            None,
        )?;
        Ok(())
    }
}

impl Ledger {
    /// Only a matching target record proves the first line is a separate
    /// source label. A literal answer can also begin with "About: ".
    pub(crate) fn installed_answer_body<'a>(
        &self,
        conversation: Uuid,
        question: Uuid,
        text: &'a str,
    ) -> Result<&'a str> {
        let Some(record) = self
            .store
            .value(Namespace::Conversation, target::TargetUse::id(question))?
        else {
            return Ok(text);
        };
        let Record::TargetUse(used) = Self::decode(&record)? else {
            bail!("Invalid answer source record");
        };
        Self::verified_installed_answer_body(&used, conversation, question, text)
    }

    pub(crate) fn verified_installed_answer_body<'a>(
        used: &target::TargetUse,
        conversation: Uuid,
        question: Uuid,
        text: &'a str,
    ) -> Result<&'a str> {
        ensure!(
            used.conversation == conversation && used.turn == question,
            "Source label belongs to a different exchange"
        );
        let Some(hash) = used.inline_body_sha256.as_deref() else {
            return Ok(text);
        };
        ensure!(
            crate::storage::digest(text.as_bytes()) == hash,
            "Source answer changed"
        );
        let label = used.about.as_deref().context("Source label missing")?;
        text.strip_prefix(label)
            .and_then(|s| s.strip_prefix('\n'))
            .context("Source label differs")
    }

    /// Recover only a local answer for the exact saved question or first heading.
    pub(crate) fn unwritten_reader_reply(
        &self,
        binding: &HistoricalPageAssociation,
        scene: &str,
    ) -> Result<Option<UnwrittenReaderReply>> {
        let bound = binding.receipt();
        let installed = binding.locally_installed();
        if !bound.acquisition.is_inserted()
            || !(installed || bound.evidence_origin == crate::device::stock_reader::PROCEDURE)
        {
            return Ok(None);
        }
        let conversation = bound.conversation.to_string();
        let (unavailable, heads) = self.store.snapshot_heads_matching_with_status(
            &[Namespace::Conversation],
            MAX_ITEMS,
            |head| {
                let record = &head.payload["record"];
                record["conversation"].as_str() == Some(conversation.as_str())
                    && record["outcome"]["awaiting-page"]["prewrite"]["scene_sha256"].as_str()
                        == Some(scene)
            },
        )?;
        ensure!(unavailable == 0, "Saved answer history is incomplete");
        let records = heads.iter().map(Self::decode).collect::<Result<Vec<_>>>()?;
        let mut matching = records.into_iter().filter_map(|record| {
            let Record::Turn(turn) = record else {
                return None;
            };
            let Outcome::AwaitingPage {
                document,
                page,
                prewrite: Some(proof),
            } = &turn.outcome
            else {
                return None;
            };
            let matches = *document == bound.observed_document
                && *page == bound.observed_page
                && proof.binding_revision == binding.binding_revision()
                && proof.scene_sha256 == scene
                && turn.role == Role::Assistant
                && turn.mode == Mode::Reader;
            if !matches {
                return None;
            }
            let proof = proof.as_ref().clone();
            Some((proof, turn))
        });
        let Some((proof, draft)) = matching.next() else {
            return Ok(None);
        };
        ensure!(
            matching.next().is_none(),
            "More than one saved answer matches this question"
        );
        let binding_id = Self::binding_id(bound.observed_document, bound.observed_page);
        let captured = self.store.capture_values(
            [bound.conversation, binding_id, proof.question, draft.id]
                .map(|id| (Namespace::Conversation, id))
                .into(),
        )?;
        let head = |id| {
            captured
                .records
                .iter()
                .map(|(head, _)| head)
                .find(|head| head.record_id == id)
                .context("Saved Reader answer record missing")
        };
        let question = head(proof.question)?;
        let saved = head(draft.id)?;
        ensure!(
            question.actor_id == self.store.actor_id
                && saved.actor_id == self.store.actor_id
                && question.revision_id == proof.question_revision
                && head(binding_id)?.revision_id == proof.binding_revision
                && head(bound.conversation)?.revision_id == binding.root_revision()
                && matches!(Self::decode(saved)?, Record::Turn(current) if current == draft),
            "Saved Reader answer no longer belongs to the current question"
        );
        let Record::Turn(question) = Self::decode(question)? else {
            bail!("Saved question is not a turn");
        };
        ensure!(
            question.exchange == draft.exchange && question.conversation == bound.conversation,
            "Saved Reader question belongs to another exchange"
        );
        let mut installed_about = None;
        let composer = question.id == crate::writer::stage(draft.exchange, "composer-user");
        let typed_draft = draft.id == crate::writer::stage(draft.exchange, "reader-draft");
        if composer || typed_draft {
            ensure!(
                composer && typed_draft,
                "Mismatched saved composer exchange"
            );
            SubmittedUser::require_reader(&question)?;
        } else {
            let [source] = question.sources.as_slice() else {
                return Ok(None);
            };
            let Some(image) = self.store.value(Namespace::Source, *source)? else {
                return Ok(None);
            };
            if image.actor_id != self.store.actor_id
                || question.role != Role::User
                || question.mode != Mode::Reader
                || question.outcome != Outcome::Interpreted
                || question.correction_of.is_some()
            {
                return Ok(None);
            }
            let matched = match Self::decode(&image)? {
                Record::Source(capture) if !installed => {
                    receiving::stock_captured_page_matches(&capture, &question, bound)
                }
                Record::ResidentCapture(capture) if installed => {
                    capture.validate()?;
                    installed_about = capture
                        .reader_subject
                        .as_ref()
                        .map(|subject| format!("About: {}", subject.as_str()));
                    // The capture links the handwritten request to the binding.
                    // The independent proof identifies the saved prefix.
                    capture.id == *source
                        && capture.conversation == question.conversation
                        && capture.turn == question.id
                        && capture.reader_target.is_some()
                        && capture.before.document == bound.source.document
                        && capture.before.page == bound.source.page
                        && bound.matches_resident_producer(
                            &capture.correspondence.adapter_sha256,
                            &capture.correspondence.profile_sha256,
                        )
                        && (capture.before.order == bound.expected_order
                            || bound.matches_resident_placement(
                                capture.before.page,
                                capture.before.order.iter().copied(),
                            ))
                }
                _ => false,
            };
            if !matched {
                return Ok(None);
            }
        }
        let revision = saved.revision_id;
        let stored = draft.text.as_deref().context("Saved answer has no text")?;
        let display = if installed && !composer {
            let body = self.installed_answer_body(bound.conversation, question.id, stored)?;
            // Only the verified target record can split off an inline About label.
            if let Some(label) = stored
                .strip_suffix(body)
                .and_then(|prefix| prefix.strip_suffix('\n'))
            {
                installed_about = Some(target::about_display_text(label));
            }
            body
        } else {
            stored
        };
        Ok(Some(UnwrittenReaderReply {
            handwritten: !composer,
            installed_about,
            question: question.text.context("Saved question has no text")?,
            answer: display.to_owned(),
            draft,
            root: binding.root_revision(),
            revision,
            captured,
        }))
    }

    /// Reserve before moving the cursor. A refusal before the first character
    /// leaves the saved question eligible. An uncertain write stays claimed.
    pub(crate) fn write_reader_return(
        &self,
        reply: UnwrittenReaderReply,
        notice: bool,
        write: impl FnOnce(&mut dyn FnMut() -> Result<()>) -> Result<()>,
    ) -> Result<ReaderReadback> {
        self.try_write_reader_return(reply, notice, |start| write(start).map(|()| true))
    }

    /// A confirmed refusal can release the claim after dispatch. Any other
    /// error after starting leaves the edit uncertain and the claim in place.
    pub(crate) fn try_write_reader_return(
        &self,
        reply: UnwrittenReaderReply,
        notice: bool,
        write: impl FnOnce(&mut dyn FnMut() -> Result<()>) -> Result<bool>,
    ) -> Result<ReaderReadback> {
        let mut claim = self.claim_unwritten_reader_reply(reply)?;
        let mut started = false;
        let result = write(&mut || {
            claim.heads.with_current(&self.store, || {
                ensure!(!started, "Reader reply already started");
                started = true;
                Ok(())
            })
        });
        if !started || matches!(&result, Ok(false)) {
            let root = self
                .release_unwritten_reader_reply(claim)
                .context("Could not release the unwritten Reader answer")?;
            if !result? {
                bail!(ReaderReturnRefused(root));
            }
            bail!("Reader reply was never submitted");
        }
        result?;
        if notice {
            // Only feedback was sent. Keep the full answer without making the
            // same question eligible again while the editor saves the notice.
            let Outcome::AwaitingPage { prewrite, .. } = &mut claim.awaiting.outcome else {
                bail!("Expected a saved Reader answer");
            };
            *prewrite = None;
            return self
                .release_unwritten_reader_reply(claim)
                .map(ReaderReadback::Baseline);
        }
        Ok(ReaderReadback::Answer(
            claim.pending,
            claim.awaiting.text.context("Saved answer has no text")?,
        ))
    }

    /// No question keys were sent. Preserve the original exchange without
    /// replay evidence, even if a newer turn has displaced it on the page.
    pub(crate) fn write_unstaged_reader_notice(
        &self,
        draft: Turn,
        question: &Turn,
        binding: &HistoricalPageAssociation,
        generated_root: &ExpectedHeads,
        write: impl FnOnce(&mut dyn FnMut() -> Result<()>) -> Result<()>,
    ) -> Result<ReaderReadback> {
        let (saved, _) = self.defer_resident_reader_answer(draft, question, binding, None)?;
        let captured = self.capture_reader_exchange(question, binding, saved.id)?;
        let root = reader_head(&captured, saved.conversation)?;
        ensure!(
            root.parents == generated_root.0
                && matches!(Self::decode(reader_head(&captured, saved.id)?)?,
                    Record::Turn(turn) if turn == saved),
            "Reader notice was superseded"
        );
        let mut check = || captured.with_current(&self.store, || Ok(()));
        check()?;
        write(&mut check)?;
        Ok(ReaderReadback::Baseline(root.revision_id))
    }

    pub(crate) fn deferred_reader_notice(
        &self,
        draft: Turn,
        question: &Turn,
        binding: &HistoricalPageAssociation,
        scene: &str,
    ) -> Result<UnwrittenReaderReply> {
        let (saved, _) =
            self.defer_resident_reader_answer(draft, question, binding, Some(scene))?;
        let bound = binding.receipt();
        let HistoricalPageAssociationInspection::HistoricalCandidate(current) = self
            .inspect_page_association(
                bound.conversation,
                bound.observed_document,
                bound.observed_page,
            )?
        else {
            bail!("Saved answer binding unavailable");
        };
        self.unwritten_reader_reply(&current, scene)?
            .filter(|reply| reply.draft == saved)
            .context("Saved notice no longer belongs to this question")
    }

    /// Claim the original answer before the first key. A crash never replays a claimed write.
    fn claim_unwritten_reader_reply(
        &self,
        original: UnwrittenReaderReply,
    ) -> Result<ClaimedReaderReply> {
        let mut turn = original.draft.clone();
        turn.updated_ms = turn.updated_ms.max(
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)?
                .as_millis()
                .try_into()?,
        );
        let updated_ms = turn.updated_ms;
        turn.outcome = Outcome::ReconcileRequired;
        let (pending, published) = self.publish_reader_output_pending(
            crate::writer::stage(
                original.revision,
                if original.handwritten {
                    "return-to-source-question"
                } else {
                    "return-to-typed-question"
                },
            ),
            ExpectedHeads([original.root].into()),
            ExpectedHeads([original.revision].into()),
            turn,
            Some(&original.captured),
        )?;
        let mut heads = original.captured;
        heads.advance(published)?;
        let mut awaiting = original.draft;
        awaiting.updated_ms = updated_ms;
        Ok(ClaimedReaderReply {
            pending,
            awaiting,
            heads,
        })
    }

    /// Release only when the writer knows no answer edit happened, or when
    /// it sent only the notice and surrendered the prewrite proof.
    fn release_unwritten_reader_reply(&self, claim: ClaimedReaderReply) -> Result<Uuid> {
        // The claim published its own receipt and outcome fact alongside the root and draft.
        // Pin those two new records as well as the original question and page binding.
        let current = self.store.capture_values(
            claim
                .heads
                .records
                .iter()
                .map(|(_, head)| (head.namespace, head.record))
                .collect(),
        )?;
        ensure!(
            current.generation == claim.heads.generation
                && current.actor == claim.heads.actor
                && current.digest()? == claim.heads.digest()?,
            "The unwritten answer claim changed"
        );
        let pending = claim.pending;
        let (revision, _) = pending
            .revisions
            .context("Original answer claim revision missing")?;
        let (commit, _) = self.advance_with_capture(
            crate::writer::stage(pending.acknowledgment.operation, "no-answer-key-attempted"),
            ExpectedHeads([pending.acknowledgment.applied_root_revision].into()),
            ExpectedHeads([revision].into()),
            claim.awaiting,
            Some(AdvanceReason::NoTypedAnswerKeyAttempted),
            None,
            None,
            Some(&current),
            None,
            None,
        )?;
        Ok(commit.historical.applied_root_revision)
    }
    fn first_scene_operation(binding: &HistoricalPageAssociation) -> Uuid {
        crate::writer::stage(binding.receipt().operation, "resident-first-scene-output")
    }

    pub(crate) fn first_scene_output_available(
        &self,
        binding: &HistoricalPageAssociation,
    ) -> Result<bool> {
        self.complete_store()?;
        Ok(self
            .store
            .heads(
                Namespace::Conversation,
                Self::receipt_id(Self::first_scene_operation(binding)),
            )?
            .is_empty())
    }

    /// Read just the two current owners in one snapshot. This does not
    /// validate earlier exchanges or authorize page input.
    fn capture_opened_binding(
        &self,
        binding: &HistoricalPageAssociation,
    ) -> Result<(Captured, Uuid)> {
        let receipt = binding.receipt();
        let id = Self::binding_id(receipt.observed_document, receipt.observed_page);
        let captured = self.store.capture_values(
            [id, receipt.conversation]
                .map(|id| (Namespace::Conversation, id))
                .into(),
        )?;
        let current = |id| {
            captured
                .records
                .iter()
                .find(|(_, reference)| reference.record == id)
                .map(|(envelope, _)| envelope)
                .context("opened page binding or conversation absent")
        };
        let current_binding = current(id)?;
        let root = current(receipt.conversation)?;
        ensure!(
            current_binding.revision_id == binding.binding_revision()
                && matches!(Self::decode(current_binding)?, Record::Binding(current)
                    if current.id == id && current.conversation == receipt.conversation && current.receipt == *receipt)
                && matches!(Self::decode(root)?, Record::Root(current)
                    if current.id == receipt.conversation && current.binding == Some(id)),
            "opened page binding changed"
        );
        let revision = root.revision_id;
        Ok((captured, revision))
    }

    pub(crate) fn check_render_setup(
        &self,
        binding: &HistoricalPageAssociation,
        retained_root: Option<Uuid>,
    ) -> Result<()> {
        let (_, current) = self.capture_opened_binding(binding)?;
        ensure!(
            retained_root.is_none_or(|expected| expected == current),
            "opened conversation changed after saving the reply"
        );
        Ok(())
    }

    /// Retire the unwritten baseline before first input or when a scene is
    /// already present. The active conversation root revision stays unchanged.
    pub(crate) fn close_unwritten_scene(&self, binding: &HistoricalPageAssociation) -> Result<()> {
        let receipt = binding.receipt();
        ensure!(
            receipt.acquisition.is_inserted(),
            "first output requires an inserted page"
        );
        let (captured, root_revision) = self.capture_opened_binding(binding)?;
        let id = Self::binding_id(receipt.observed_document, receipt.observed_page);
        let operation = Self::first_scene_operation(binding);
        let claim = self.envelope(
            Namespace::Conversation,
            Self::receipt_id(operation),
            ExpectedHeads::default(),
            Record::Receipt(Receipt {
                fingerprint: Self::fingerprint(&(
                    "resident-first-scene-output",
                    id,
                    binding.binding_revision(),
                ))?,
                acknowledgment: Acknowledgment {
                    operation,
                    conversation: receipt.conversation,
                    records: vec![],
                    applied_root_revision: root_revision,
                    binding: Some(id),
                },
                admitted_intent: None,
                marked_question: None,
            }),
            vec![],
        )?;
        let (_, fresh) = self.store.commit_captured(&captured, vec![claim], true)?;
        ensure!(fresh, "unwritten scene baseline is already closed");
        Ok(())
    }

    /// Return the saved turn and its acknowledged root, even if later edits advance the page.
    pub(crate) fn defer_resident_reader_answer(
        &self,
        draft: Turn,
        user: &Turn,
        opened: &HistoricalPageAssociation,
        scene_sha256: Option<&str>,
    ) -> Result<(Turn, Uuid)> {
        let receipt = opened.receipt();
        ensure!(
            draft.outcome == Outcome::Generated
                && draft.conversation == receipt.conversation
                && user.conversation == draft.conversation
                && draft.exchange == user.exchange,
            "answer differs from the opened conversation"
        );
        let original = self.reader_deferral_draft(&draft)?;
        let proof = match scene_sha256 {
            Some(digest) => match self.capture_reader_prewrite(user, opened, &original, digest) {
                Ok(proof) => Some(proof),
                Err(error) if error.is::<Refused>() => None,
                Err(error) => return Err(error),
            },
            None => None,
        };
        self.save_reader_deferral(draft, opened, &original, proof)
    }

    pub(crate) fn pending_reader_question(
        &self,
        answer: &Turn,
        user: &Turn,
        opened: &HistoricalPageAssociation,
        retained_root: Uuid,
    ) -> Result<PendingReaderQuestion> {
        let receipt = opened.receipt();
        ensure!(
            opened.locally_installed()
                && answer.conversation == receipt.conversation
                && user.conversation == answer.conversation
                && user.exchange == answer.exchange
                && user.id != crate::writer::stage(user.exchange, "composer-user")
                && user.role == Role::User
                && user.mode == Mode::Reader
                && user.outcome == Outcome::Interpreted
                && user.text.as_ref().is_some_and(|text| !text.is_empty())
                && answer.role == Role::Assistant
                && answer.mode == Mode::Reader
                && answer.completion.is_none()
                && matches!(answer.outcome, Outcome::AwaitingPage { document, page, prewrite: None }
                    if document == receipt.observed_document && page == receipt.observed_page),
            "Reader question no longer has a pending original save"
        );
        let captured = self.capture_reader_exchange(user, opened, answer.id)?;
        let question = reader_head(&captured, user.id)?;
        let current_answer = reader_head(&captured, answer.id)?;
        let operation = crate::writer::stage(answer.id, "reader-awaiting-page");
        let retained = self
            .replay(operation, &Self::fingerprint(&("advance", answer))?)?
            .context("Reader deferral receipt absent")?;
        ensure!(
            reader_head(&captured, answer.conversation)?.revision_id == retained_root
                && question.actor_id == self.store.actor_id
                && current_answer.actor_id == self.store.actor_id
                && matches!(Self::decode(current_answer)?, Record::Turn(current) if current == *answer)
                && retained.historical.conversation == answer.conversation
                && retained.historical.applied_root_revision == retained_root
                && retained.historical.records == [answer.id]
                && retained.historical.binding
                    == Some(Self::binding_id(
                        receipt.observed_document,
                        receipt.observed_page
                    )),
            "Reader question or retained answer changed"
        );
        Ok(PendingReaderQuestion {
            captured,
            answer: answer.clone(),
            root: retained_root,
            binding: opened.binding_revision(),
            question: user.id,
        })
    }

    fn reader_deferral_draft(&self, draft: &Turn) -> Result<Captured> {
        let original = self
            .store
            .capture_values([(Namespace::Conversation, draft.id)].into())?;
        let [(head, _)] = original.records.as_slice() else {
            bail!("Reader draft unavailable");
        };
        ensure!(
            matches!(Self::decode(head)?, Record::Turn(turn) if turn == *draft),
            "Reader draft changed before deferral"
        );
        Ok(original)
    }

    fn capture_reader_exchange(
        &self,
        user: &Turn,
        opened: &HistoricalPageAssociation,
        draft: Uuid,
    ) -> Result<Captured> {
        let receipt = opened.receipt();
        let binding = Self::binding_id(receipt.observed_document, receipt.observed_page);
        let captured = self.store.capture_values(
            [user.conversation, user.id, binding, draft]
                .map(|id| (Namespace::Conversation, id))
                .into(),
        )?;
        if reader_head(&captured, binding)?.revision_id != opened.binding_revision()
            || !matches!(Self::decode(reader_head(&captured, user.conversation)?)?,
                Record::Root(root) if root.binding == Some(binding))
            || !matches!(Self::decode(reader_head(&captured, user.id)?)?, Record::Turn(turn) if turn == *user)
        {
            return Err(Refused.into());
        }
        Ok(captured)
    }

    fn capture_reader_prewrite(
        &self,
        user: &Turn,
        opened: &HistoricalPageAssociation,
        original: &Captured,
        scene_sha256: &str,
    ) -> Result<(ReaderPrewrite, Captured)> {
        let draft = &original.records[0].1;
        let captured = self.capture_reader_exchange(user, opened, draft.record)?;
        if captured.generation != original.generation
            || reader_head(&captured, draft.record)?.revision_id != draft.revision
        {
            return Err(Refused.into());
        }
        ensure!(
            crate::storage::valid_digest(scene_sha256)
                && user.role == Role::User
                && user.mode == Mode::Reader
                && user.outcome == Outcome::Interpreted,
            "invalid Reader question scene"
        );
        let proof = ReaderPrewrite {
            binding_revision: opened.binding_revision(),
            question: user.id,
            question_revision: reader_head(&captured, user.id)?.revision_id,
            scene_sha256: scene_sha256.to_owned(),
        };
        Ok((proof, captured))
    }

    fn save_reader_deferral(
        &self,
        mut draft: Turn,
        opened: &HistoricalPageAssociation,
        original: &Captured,
        proof: Option<(ReaderPrewrite, Captured)>,
    ) -> Result<(Turn, Uuid)> {
        let receipt = opened.receipt();
        let outcome = |prewrite| Outcome::AwaitingPage {
            document: receipt.observed_document,
            page: receipt.observed_page,
            prewrite,
        };
        let now: u64 = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)?
            .as_millis()
            .try_into()?;
        draft.updated_ms = draft.updated_ms.max(now);
        if let Some((proof, captured)) = proof {
            draft.outcome = outcome(Some(Box::new(proof)));
            match self.publish_reader_deferral(&draft, original, &captured) {
                Ok(root) => return Ok((draft, root)),
                Err(error) if error.is::<Refused>() => (),
                Err(error) => return Err(error),
            }
        }
        // Losing the optional proof cannot authorize writing a different draft
        // or crossing a Store generation. The original draft read set is still required.
        draft.outcome = outcome(None);
        let root = self.publish_reader_deferral(&draft, original, original)?;
        Ok((draft, root))
    }

    fn publish_reader_deferral(
        &self,
        retained: &Turn,
        original: &Captured,
        captured: &Captured,
    ) -> Result<Uuid> {
        let operation = crate::writer::stage(retained.id, "reader-awaiting-page");
        let expected = ExpectedHeads([original.records[0].1.revision].into());
        let root = self.expected(Namespace::Conversation, retained.conversation)?;
        let result = self.advance_with_capture(
            operation,
            root,
            expected.clone(),
            retained.clone(),
            None,
            None,
            None,
            Some(captured),
            None,
            None,
        );
        let error = match result {
            Ok((commit, _)) => return Ok(commit.historical.applied_root_revision),
            Err(error) => error,
        };
        // Failure may occur after the commit. Reconcile only the exact operation
        // and current child of the original draft before considering a fallback.
        let fingerprint = Self::fingerprint(&("advance", retained))?;
        let Some(replayed) = self.replay(operation, &fingerprint)? else {
            return Err(error);
        };
        let saved = self
            .store
            .capture_values(
                [retained.id, Self::receipt_id(operation)]
                    .map(|id| (Namespace::Conversation, id))
                    .into(),
            )
            .map_err(|error| anyhow::anyhow!("Reader deferral readback unavailable: {error:#}"))?;
        ensure!(
            saved.generation == original.generation
                && replayed.historical.conversation == retained.conversation
                && replayed.historical.records == [retained.id]
                && saved.records.iter().any(|(head, _)| {
                    head.record_id == retained.id
                        && head.parents == expected.0
                        && matches!(Self::decode(head), Ok(Record::Turn(turn)) if turn == *retained)
                })
                && saved.records.iter().any(|(head, _)| {
                    head.record_id == Self::receipt_id(operation)
                        && matches!(Self::decode(head), Ok(Record::Receipt(receipt))
                            if receipt.fingerprint == fingerprint
                                && receipt.acknowledgment == replayed.historical)
                }),
            "Reader deferral receipt differs from the current saved reply"
        );
        saved.with_current(&self.store, || {
            Ok(replayed.historical.applied_root_revision)
        })
    }
}

fn reader_head(captured: &Captured, id: Uuid) -> Result<&Envelope> {
    captured
        .records
        .iter()
        .map(|(head, _)| head)
        .find(|head| head.record_id == id)
        .context("Reader exchange record unavailable")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::storage::{Fault, StorePaths};

    enum Case {
        Staged,
        Canceled,
        Revisit { installed: bool },
        Notice,
        NoticeInterrupted,
        LateQuestion { stale: bool },
    }

    fn exercise_deferral(case: Case, fault: Fault) -> Result<()> {
        let revisit = matches!(case, Case::Revisit { .. });
        let installed = matches!(
            case,
            Case::Revisit { installed: true } | Case::LateQuestion { .. }
        );
        let stale_question = matches!(case, Case::Canceled);
        let path = std::env::temp_dir().join(format!("reader-deferral-{}", Uuid::new_v4()));
        let result = (|| {
            let store = Arc::new(Store::open(StorePaths {
                data: path.join("data"),
                cache: path.join("cache"),
                credentials: path.join("credentials"),
            })?);
            let ledger = Ledger::new(store.clone());
            let mut receipt: BindingReceipt =
                serde_json::from_slice(include_bytes!("../../tests/fixtures/binding-v1.json"))?;
            if revisit || installed {
                receipt.evidence_origin = if installed {
                    "installed-native-guarded-v1"
                } else {
                    crate::device::stock_reader::PROCEDURE
                }
                .into();
            }
            let conversation = receipt.conversation;
            let (document, page) = (receipt.observed_document, receipt.observed_page);
            ledger.create(conversation, Uuid::new_v4(), 1)?;
            let root = || ledger.expected(Namespace::Conversation, conversation);
            ledger.bind(
                receipt.operation,
                root()?,
                ExpectedHeads::default(),
                receipt,
            )?;
            let HistoricalPageAssociationInspection::HistoricalCandidate(opened) =
                ledger.inspect_page_association(conversation, document, page)?
            else {
                bail!("test page association absent");
            };
            let exchange = Uuid::new_v4();
            let append = |role, outcome, text: &str| -> Result<Turn> {
                let id = if revisit {
                    crate::writer::stage(
                        exchange,
                        if role == Role::User {
                            "composer-user"
                        } else {
                            "reader-draft"
                        },
                    )
                } else {
                    Uuid::new_v4()
                };
                ledger.append(
                    Uuid::new_v4(),
                    root()?,
                    Turn {
                        id,
                        conversation,
                        exchange,
                        sequence: 0,
                        role,
                        mode: Mode::Reader,
                        outcome,
                        text: Some(text.into()),
                        sources: vec![],
                        correction_of: None,
                        created_ms: 20,
                        updated_ms: 20,
                        completion: None,
                    },
                    vec![],
                )?;
                let Record::Turn(turn) = Ledger::decode(
                    &store
                        .value(Namespace::Conversation, id)?
                        .context("test turn absent")?,
                )?
                else {
                    bail!("test turn decoded to a different record type");
                };
                Ok(turn)
            };
            let unstaged = matches!(case, Case::Notice | Case::NoticeInterrupted);
            let user = append(
                Role::User,
                Outcome::Interpreted,
                if unstaged { "24 ÷ 6" } else { "24 / 6" },
            )?;
            let draft = append(Role::Assistant, Outcome::Generated, "4")?;
            let cancel = || -> Result<()> {
                let mut canceled = user.clone();
                canceled.outcome = Outcome::Canceled;
                canceled.updated_ms += 1;
                ledger.record_attempt_outcome(
                    Uuid::new_v4(),
                    root()?,
                    ledger.expected(Namespace::Conversation, user.id)?,
                    canceled,
                    AttemptReason::Canceled,
                )?;
                Ok(())
            };
            if let Case::LateQuestion { stale } = case {
                let (retained, root) =
                    ledger.defer_resident_reader_answer(draft, &user, &opened, None)?;
                let pending = ledger.pending_reader_question(&retained, &user, &opened, root)?;
                let scene = digest(b"saved question");
                if stale {
                    cancel()?;
                    assert!(pending.confirm(&ledger, &scene).is_err());
                    let saved = store.value(Namespace::Conversation, retained.id)?.unwrap();
                    assert_eq!(Ledger::decode(&saved)?, Record::Turn(retained));
                } else {
                    pending.confirm(&ledger, &scene)?;
                    let saved = store.value(Namespace::Conversation, retained.id)?.unwrap();
                    let mut expected = retained.clone();
                    expected.outcome = Outcome::AwaitingPage {
                        document,
                        page,
                        prewrite: Some(Box::new(ReaderPrewrite {
                            binding_revision: opened.binding_revision(),
                            question: user.id,
                            question_revision: reader_head(
                                &ledger.capture_reader_exchange(&user, &opened, retained.id)?,
                                user.id,
                            )?
                            .revision_id,
                            scene_sha256: scene,
                        })),
                    };
                    assert_eq!(Ledger::decode(&saved)?, Record::Turn(expected));
                    assert!(ledger
                        .pending_reader_question(&retained, &user, &opened, root)
                        .is_err());
                }
                return Ok(());
            }
            if unstaged {
                let interrupted = matches!(case, Case::NoticeInterrupted);
                let mut typed = false;
                let mut reached_guard = false;
                let notice = ledger.write_unstaged_reader_notice(
                    draft.clone(),
                    &user,
                    &opened,
                    &root()?,
                    |start| {
                        if interrupted {
                            cancel()?;
                        }
                        reached_guard = true;
                        start()?;
                        typed = true;
                        Ok(())
                    },
                );
                assert!(reached_guard);
                assert_eq!(typed, !interrupted);
                if interrupted {
                    assert!(notice.is_err());
                } else {
                    assert!(
                        matches!(notice?, ReaderReadback::Baseline(id) if root()? == ExpectedHeads([id].into()))
                    );
                }
                let saved = store.value(Namespace::Conversation, draft.id)?.unwrap();
                assert!(matches!(Ledger::decode(&saved)?, Record::Turn(turn)
                    if turn.text == draft.text && turn.exchange == user.exchange
                        && matches!(turn.outcome, Outcome::AwaitingPage { prewrite: None, .. })));
                return Ok(());
            }
            let original = ledger.reader_deferral_draft(&draft)?;
            let proof =
                ledger.capture_reader_prewrite(&user, &opened, &original, &digest(b"scene"))?;
            if stale_question {
                cancel()?;
            }
            let before = store.manifests()?.len();
            store.set_fault(fault)?;
            let retained =
                ledger.save_reader_deferral(draft.clone(), &opened, &original, Some(proof));
            let saved = store
                .value(Namespace::Conversation, draft.id)?
                .context("saved reply absent")?;
            if fault == Fault::BeforeCommit {
                let error = retained.unwrap_err();
                assert!(error.to_string().contains("injected storage interruption"));
                assert_eq!(Ledger::decode(&saved)?, Record::Turn(draft));
                assert_eq!(store.manifests()?.len(), before);
                return Ok(());
            }
            let (retained, acknowledged_root) = retained?;
            assert_eq!(root()?, ExpectedHeads([acknowledged_root].into()));
            assert!(matches!(&retained.outcome, Outcome::AwaitingPage {
                document: saved_document, page: saved_page, prewrite
            } if *saved_document == document && *saved_page == page
                && prewrite.is_some() != stale_question));
            assert_eq!(retained.id, draft.id);
            assert_eq!(retained.exchange, draft.exchange);
            assert_eq!(retained.text, draft.text);
            assert!(retained.completion.is_none());
            assert_eq!(Ledger::decode(&saved)?, Record::Turn(retained));
            assert_eq!(store.manifests()?.len(), before + 1);
            if revisit {
                let paths = store.paths.clone();
                drop((ledger, store));
                let ledger = Ledger::new(Arc::new(Store::open(paths)?));
                let refresh = || -> Result<HistoricalPageAssociation> {
                    match ledger.inspect_page_association(conversation, document, page)? {
                        HistoricalPageAssociationInspection::HistoricalCandidate(current) => {
                            Ok(*current)
                        }
                        _ => bail!("Expected the bound page after restart"),
                    }
                };
                let binding = refresh()?;
                assert!(ledger
                    .unwritten_reader_reply(&binding, &digest(b"edited"))?
                    .is_none());
                let seal = digest(b"scene");
                let reply = ledger
                    .unwritten_reader_reply(&binding, &seal)?
                    .context("saved answer absent after restart")?;
                let reply = if installed {
                    let error = ledger
                        .try_write_reader_return(reply, false, |start| {
                            start()?;
                            Ok(false)
                        })
                        .err()
                        .context("Confirmed refusal must not claim an edit")?;
                    assert!(error.to_string().contains("refused before editing"));
                    ledger
                        .unwritten_reader_reply(&refresh()?, &seal)?
                        .context("Confirmed refusal must release the answer")?
                } else {
                    reply
                };
                let stale = ledger.unwritten_reader_reply(&refresh()?, &seal)?.unwrap();
                assert_eq!(reply.display_parts()?, (None, "4"));
                assert_eq!(
                    (reply.question.as_str(), reply.answer.as_str()),
                    ("24 / 6", "4")
                );
                let claim = ledger.claim_unwritten_reader_reply(reply)?;
                assert!(ledger.claim_unwritten_reader_reply(stale).is_err());
                assert!(ledger.unwritten_reader_reply(&refresh()?, &seal)?.is_none());
                let original_claim = claim.pending.acknowledgment.operation;
                ledger.release_unwritten_reader_reply(claim)?;
                let returned = ledger
                    .unwritten_reader_reply(&refresh()?, &seal)?
                    .context("An answer refused before the first key should remain available")?;
                assert_eq!(returned.answer, "4");
                let claim = ledger.claim_unwritten_reader_reply(returned)?;
                assert_ne!(claim.pending.acknowledgment.operation, original_claim);
                let profile = if installed {
                    "installed-profile"
                } else {
                    crate::device::stock_reader::PROCEDURE
                };
                let observation = SourceObservation {
                    document,
                    page,
                    session: "return-session".into(),
                    visit: "fresh-visit".into(),
                    capability_revision: profile.into(),
                    content_revision: Some(digest(b"saved answer")),
                    order_revision: None,
                    evidence_procedure: if installed {
                        settlement::INSTALLED_SUBMITTED_READBACK
                    } else {
                        STOCK_SUBMITTED_READBACK
                    }
                    .into(),
                };
                ledger.complete_saved_reader_output(
                    &claim.pending,
                    binding.binding_revision(),
                    "return-session",
                    profile,
                    observation,
                    "4",
                )?;
                assert!(ledger.release_unwritten_reader_reply(claim).is_err());
                let saved = ledger
                    .store()
                    .value(Namespace::Conversation, draft.id)?
                    .unwrap();
                assert!(matches!(Ledger::decode(&saved)?, Record::Turn(turn)
                    if turn.outcome == Outcome::Completed && turn.exchange == exchange
                        && turn.completion.as_ref().is_some_and(|e| e.observation.visit == "fresh-visit" && e.exact_text == "4")));
            }
            Ok(())
        })();
        std::fs::remove_dir_all(path)?;
        result
    }

    #[test]
    fn stale_scene_heads_keep_the_original_reply_without_the_scene() -> Result<()> {
        exercise_deferral(Case::Canceled, Fault::None)?;
        exercise_deferral(Case::Canceled, Fault::AfterCommit)?;
        exercise_deferral(Case::Notice, Fault::None)?;
        exercise_deferral(Case::NoticeInterrupted, Fault::None)
    }

    #[test]
    fn deferral_ack_loss_reconciles_the_exact_write_but_storage_failure_does_not_retry(
    ) -> Result<()> {
        exercise_deferral(Case::Staged, Fault::AfterCommit)?;
        exercise_deferral(Case::Staged, Fault::BeforeCommit)
    }

    #[test]
    fn returned_typed_answer_claims_the_original_exchange_once_after_restart() -> Result<()> {
        for installed in [false, true] {
            exercise_deferral(Case::Revisit { installed }, Fault::None)?;
        }
        Ok(())
    }

    #[test]
    fn late_saved_question_requires_the_exact_unclaimed_answer_and_question() -> Result<()> {
        exercise_deferral(Case::LateQuestion { stale: false }, Fault::None)?;
        exercise_deferral(Case::LateQuestion { stale: true }, Fault::None)
    }
}
