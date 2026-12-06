//! A locally acknowledged user turn that can be handed from input to a conversation.
use super::{ExpectedHeads, ImageUse, Ledger, Role, Turn};
use crate::storage::{Namespace, Store, Uuid};
use anyhow::{ensure, Result};
use std::sync::{Arc, Weak};

struct ComposerVisit {
    document: Uuid,
    page: Uuid,
    visit: String,
}

/// The original save of a submitted turn. Stored history cannot recreate this value.
pub struct SubmittedUser {
    store: Weak<Store>,
    prior_root: ExpectedHeads,
    pub(super) generation: Uuid,
    pub(super) root_revision: Uuid,
    pub(super) turn_revision: Uuid,
    turn: Turn,
    composer_visit: Option<ComposerVisit>,
}

impl SubmittedUser {
    /// Page visit supplied by the editor when it retained this draft.
    pub fn composer_visit(&self) -> Option<(Uuid, Uuid, &str)> {
        self.composer_visit
            .as_ref()
            .map(|origin| (origin.document, origin.page, origin.visit.as_str()))
    }

    pub fn turn(&self) -> &Turn {
        &self.turn
    }

    pub fn turn_revision(&self) -> Uuid {
        self.turn_revision
    }

    pub(crate) fn prior_root(&self) -> &ExpectedHeads {
        &self.prior_root
    }

    pub(crate) fn generation(&self) -> Uuid {
        self.generation
    }

    pub fn check_scope(
        &self,
        conversation: Uuid,
        exchange: Uuid,
        prior: &ExpectedHeads,
    ) -> Result<()> {
        ensure!(
            self.turn.conversation == conversation
                && self.turn.exchange == exchange
                && &self.prior_root == prior,
            "submission belongs to another request"
        );
        Ok(())
    }

    pub fn check_current(&self, ledger: &Ledger) -> Result<()> {
        ensure!(
            Weak::ptr_eq(&self.store, &Arc::downgrade(ledger.store())),
            "submission Store changed"
        );
        ledger.store().with_current_heads(
            self.generation,
            Namespace::Conversation,
            [
                (self.turn.conversation, self.root_revision),
                (self.turn.id, self.turn_revision),
            ],
            || (),
        )
    }

    pub fn heads(&self) -> (ExpectedHeads, ExpectedHeads) {
        (
            ExpectedHeads([self.root_revision].into()),
            ExpectedHeads([self.turn_revision].into()),
        )
    }
}

impl Ledger {
    /// Retain the exact text handed over by the editor. The input owner still
    /// decides when its field may be cleared.
    pub fn submit_composer_draft(
        &self,
        expected: ExpectedHeads,
        user: Turn,
        draft: &str,
    ) -> Result<SubmittedUser> {
        self.save_composer_draft(expected, user, draft, None)
    }

    /// Bind a fresh editor submission to the visit where the draft was read.
    pub fn submit_composer_draft_at(
        &self,
        expected: ExpectedHeads,
        user: Turn,
        draft: &str,
        document: Uuid,
        page: Uuid,
        visit: &str,
    ) -> Result<SubmittedUser> {
        ensure!(
            !document.is_nil() && !page.is_nil() && !visit.trim().is_empty(),
            "composer page visit missing"
        );
        let origin = ComposerVisit {
            document,
            page,
            visit: visit.to_owned(),
        };
        self.save_composer_draft(expected, user, draft, Some(origin))
    }

    fn save_composer_draft(
        &self,
        expected: ExpectedHeads,
        user: Turn,
        draft: &str,
        origin: Option<ComposerVisit>,
    ) -> Result<SubmittedUser> {
        ensure!(
            draft.len() <= super::MAX_REQUEST_BYTES,
            "typed request exceeds {} UTF-8 bytes",
            super::MAX_REQUEST_BYTES
        );
        ensure!(
            !draft.trim().is_empty() && !draft.contains('\0'),
            "invalid submitted composer text"
        );
        ensure!(
            user.role == Role::User && user.text.as_deref() == Some(draft),
            "submitted composer text differs"
        );
        ensure!(
            user.id == crate::writer::stage(user.exchange, "composer-user"),
            "composer submission identity differs"
        );
        ensure!(
            self.expected(Namespace::Conversation, user.id)?
                .0
                .is_empty(),
            "composer submission already retained"
        );
        self.append_with_origin(expected, user, origin)
    }

    /// Save a new user message and return its original commit. Replayed or
    /// unacknowledged writes never issue a second submission.
    pub(crate) fn append_submitted_user(
        &self,
        expected: ExpectedHeads,
        user: Turn,
    ) -> Result<SubmittedUser> {
        self.append_with_origin(expected, user, None)
    }

    fn append_with_origin(
        &self,
        expected: ExpectedHeads,
        mut user: Turn,
        composer_visit: Option<ComposerVisit>,
    ) -> Result<SubmittedUser> {
        ensure!(user.role == Role::User, "submission requires a User turn");
        Self::validate_append_input(&user, &[])?;
        let operation = user.exchange;
        ensure!(
            self.expected(Namespace::Conversation, Self::receipt_id(operation))?
                .0
                .is_empty(),
            "submission already saved"
        );
        let fingerprint = Self::fingerprint(&("append", &user, &[] as &[ImageUse]))?;
        let (generation, _) = self
            .store
            .conditional_snapshot(Namespace::Conversation, user.conversation)?;
        let (_, root) = self.live_root(user.conversation, Some(&expected))?;
        if let Some(origin) = &composer_visit {
            ensure!(
                root.binding == Some(Self::binding_id(origin.document, origin.page)),
                "composer page differs from the bound conversation"
            );
        }
        let batch = self.prepare_append(expected.clone(), user.clone(), Vec::new(), root)?;
        let root_revision = batch.root.revision_id;
        let (write, fresh) = self.publish_observed(
            operation,
            fingerprint,
            batch.root,
            batch.records,
            batch.binding,
        )?;
        ensure!(
            fresh && write.historical.applied_root_revision == root_revision,
            "submission was not freshly committed"
        );
        user.sequence = batch.sequence;
        Ok(SubmittedUser {
            store: Arc::downgrade(self.store()),
            prior_root: expected,
            generation,
            root_revision,
            turn_revision: batch.turn_revision,
            turn: user,
            composer_visit,
        })
    }
}
