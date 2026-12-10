//! Durable deferral of installed Reader output. A saved scene carries no write authority.
use super::*;
use crate::storage::{captured::Captured, conditional::Refused};

impl Ledger {
    /// A prior exact readback supplies a baseline for rechecking the scene after a port.
    pub(crate) fn reader_reopen_scene_revision(
        &self,
        binding: &HistoricalPageAssociation,
    ) -> Result<String> {
        let receipt = binding.receipt();
        ensure!(
            binding.locally_installed() && receipt.acquisition.is_inserted(),
            "upgraded Reader page lacks a local installed binding"
        );
        let last = self
            .inspect(receipt.conversation, false)?
            .into_iter()
            .filter_map(|record| match record {
                Record::Turn(turn) if turn.role == Role::Assistant && turn.mode == Mode::Reader => {
                    Some(turn)
                }
                _ => None,
            })
            .max_by_key(|turn| turn.sequence)
            .context("upgraded Reader page has no saved reply")?;
        let completion = last
            .completion
            .filter(|completion| {
                last.outcome == Outcome::Completed
                    && completion.observation.document == receipt.observed_document
                    && completion.observation.page == receipt.observed_page
                    && matches!(
                        completion.procedure.as_str(),
                        "installed-quiet-fresh-scene-exact-readback-v1"
                            | "installed-quiet-reused-scene-exact-readback-v1"
                    )
            })
            .context("upgraded Reader page has no verified scene baseline")?;
        completion
            .observation
            .content_revision
            .filter(|revision| crate::storage::valid_digest(revision))
            .context("upgraded Reader scene revision absent")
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

    /// Retire the unwritten baseline before first input or when a scene is
    /// already present. The active conversation root revision stays unchanged.
    pub(crate) fn close_unwritten_scene(&self, binding: &HistoricalPageAssociation) -> Result<()> {
        let receipt = binding.receipt();
        ensure!(
            receipt.acquisition.is_inserted(),
            "first output requires an inserted page"
        );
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
                .context("first scene binding or conversation absent")
        };
        let current_binding = current(id)?;
        let root = current(receipt.conversation)?;
        ensure!(
            current_binding.revision_id == binding.binding_revision()
                && matches!(Self::decode(current_binding)?, Record::Binding(current)
                    if current.receipt == *receipt)
                && matches!(Self::decode(root)?, Record::Root(current) if current.binding == Some(id)),
            "first scene binding changed"
        );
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
                    applied_root_revision: root.revision_id,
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

    pub(crate) fn defer_resident_reader_answer(
        &self,
        draft: Turn,
        user: &Turn,
        opened: &HistoricalPageAssociation,
        scene_sha256: Option<&str>,
    ) -> Result<Turn> {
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

    fn capture_reader_prewrite(
        &self,
        user: &Turn,
        opened: &HistoricalPageAssociation,
        original: &Captured,
        scene_sha256: &str,
    ) -> Result<(ReaderPrewrite, Captured)> {
        let receipt = opened.receipt();
        let binding = Self::binding_id(receipt.observed_document, receipt.observed_page);
        let draft = &original.records[0].1;
        let captured = self.store.capture_values(
            [user.conversation, user.id, binding, draft.record]
                .map(|id| (Namespace::Conversation, id))
                .into(),
        )?;
        let current = |id| {
            captured
                .records
                .iter()
                .find(|(_, reference)| reference.record == id)
                .map(|(envelope, _)| envelope)
                .context("Reader prewrite record unavailable")
        };
        let question = current(user.id)?;
        if captured.generation != original.generation
            || current(draft.record)?.revision_id != draft.revision
            || current(binding)?.revision_id != opened.binding_revision()
            || !matches!(Self::decode(current(user.conversation)?)?,
                Record::Root(root) if root.binding == Some(binding))
            || !matches!(Self::decode(question)?, Record::Turn(turn) if turn == *user)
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
            question_revision: question.revision_id,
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
    ) -> Result<Turn> {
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
                Ok(()) => return Ok(draft),
                Err(error) if error.is::<Refused>() => (),
                Err(error) => return Err(error),
            }
        }
        // Losing the optional proof cannot authorize writing a different draft
        // or crossing a Store generation. The original draft read set is still required.
        draft.outcome = outcome(None);
        self.publish_reader_deferral(&draft, original, original)?;
        Ok(draft)
    }

    fn publish_reader_deferral(
        &self,
        retained: &Turn,
        original: &Captured,
        captured: &Captured,
    ) -> Result<()> {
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
        let Err(error) = result else {
            return Ok(());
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
        saved.with_current(&self.store, || Ok(()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::storage::{Fault, StorePaths};

    fn exercise_deferral(stale_question: bool, fault: Fault) -> Result<()> {
        let path = std::env::temp_dir().join(format!("reader-deferral-{}", Uuid::new_v4()));
        let result = (|| {
            let store = Arc::new(Store::open(StorePaths {
                data: path.join("data"),
                cache: path.join("cache"),
                credentials: path.join("credentials"),
            })?);
            let ledger = Ledger::new(store.clone());
            let receipt: BindingReceipt =
                serde_json::from_slice(include_bytes!("../../tests/fixtures/binding-v1.json"))?;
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
                let id = Uuid::new_v4();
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
            let user = append(Role::User, Outcome::Interpreted, "24 / 6")?;
            let draft = append(Role::Assistant, Outcome::Generated, "4")?;
            let original = ledger.reader_deferral_draft(&draft)?;
            let proof =
                ledger.capture_reader_prewrite(&user, &opened, &original, &digest(b"scene"))?;
            if stale_question {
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
            let retained = retained?;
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
            Ok(())
        })();
        std::fs::remove_dir_all(path)?;
        result
    }

    #[test]
    fn stale_scene_heads_keep_the_original_reply_without_the_scene() -> Result<()> {
        exercise_deferral(true, Fault::None)?;
        exercise_deferral(true, Fault::AfterCommit)
    }

    #[test]
    fn deferral_ack_loss_reconciles_the_exact_write_but_storage_failure_does_not_retry(
    ) -> Result<()> {
        exercise_deferral(false, Fault::AfterCommit)?;
        exercise_deferral(false, Fault::BeforeCommit)
    }
}
