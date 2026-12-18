//! One outstanding editor subscription in the ordinary installed Reader loop.
//! The application only receives text on a deliberate action. Navigating away
//! or starting another gesture drops the subscription without touching text.
use super::{operation, runtime_fingerprint, ResidentSourceOwner, ServiceHealth, Session};
use crate::{
    conversation::Ledger,
    device::{
        request_input::RequestInput,
        stock_reader::{Notebook, VisitEvents},
        touch::TriggerCorner,
    },
    storage::Uuid,
    workflow::{orchestrator::stock_reader::StockTypedBaseline, Workflow},
};
use anyhow::{ensure, Context, Result};
use remarkable_open_sdk::{
    native_adapter::{DraftBinding, Reply, RuntimeIdentity},
    OperationId, PageKey, Uuid as NativeId,
};

#[derive(Default)]
pub(super) struct DraftInput {
    corner: Option<TriggerCorner>,
    visits: Option<VisitEvents>,
    visit_pending: bool,
    baseline: Option<StockTypedBaseline>,
    waiting: bool,
    offer: Option<Offer>,
}

pub(in crate::workflow) struct Offer {
    pub armed: StockTypedBaseline,
    pub draft: OperationId,
    pub text: String,
    pub input: RequestInput,
}

// Unwind only the gesture wait. This wakeup does not admit a touch request.
#[derive(Debug)]
pub(in crate::workflow) struct Submitted;
impl std::fmt::Display for Submitted {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("Editor submitted a draft")
    }
}
impl std::error::Error for Submitted {}

impl DraftInput {
    pub(super) fn configure(&mut self, corner: TriggerCorner, identity: &RuntimeIdentity) {
        // Optional preview mapping only. A v4 handshake alone also succeeds
        // with older plugins that have no draft commands.
        if std::env::var("REMARKABLE_BUDDIES_PREVIEW_SUBMIT").as_deref() == Ok("return")
            && runtime_fingerprint(&identity.adapter_sha256)
                == include_str!("../../../cicd/deploy/rm2-resident/qt-editor-plugin.sha256").trim()
        {
            self.corner = Some(corner);
            self.visit_pending = true;
            self.visits = Notebook::installed()
                .and_then(|book| VisitEvents::new(&book))
                .inspect_err(|err| log::warn!("Editor visit notifications unavailable: {err}"))
                .ok();
        }
    }

    pub(super) fn enabled(&self) -> bool {
        self.corner.is_some()
    }

    pub(super) fn stage(&mut self, baseline: Option<StockTypedBaseline>) {
        self.baseline = baseline;
    }
}

impl StockTypedBaseline {
    pub(super) fn subscription(&self) -> Result<DraftBinding> {
        let (before, after) = self.draft_boundary()?;
        let source = self.observation();
        let key = |id: Uuid| NativeId::parse(&id.to_string()).context("Invalid editor page ID");
        Ok(DraftBinding {
            page: PageKey {
                document: key(source.document)?,
                page: key(source.page)?,
            },
            key_combination: 0x0100_0004, // Qt::Key_Return without modifiers
            commit: "\n".into(),
            before,
            after,
        })
    }
}

impl ResidentSourceOwner {
    fn editor_session(&mut self) -> Result<&mut Session> {
        self.session
            .as_mut()
            .and_then(|s| s.editor())
            .context("Editor session absent")
    }

    pub(super) fn cancel_editor(&mut self) {
        if self.editor.waiting {
            if let Ok(session) = self.editor_session() {
                session.retire_draft();
            }
            self.reconnect = true;
        }
        self.editor.baseline = None;
        self.editor.offer = None;
        self.editor.waiting = false;
    }

    fn check_visit(&mut self) {
        // A navigation signal can precede the old subscription's refusal.
        // Coalesce it until the editor and the previous save have both settled.
        if let Some(events) = &self.editor.visits {
            match events.changed() {
                Ok(changed) => self.editor.visit_pending |= changed,
                Err(err) => {
                    log::warn!("Editor visit notifications ended: {err}");
                    self.editor.visits = None;
                }
            }
        }
        if !self.editor.visit_pending
            || self.editor.baseline.is_some()
            || self.reader_save.is_some()
        {
            return;
        }
        let Some(identity) = self.native_reply_identity() else {
            return;
        };
        self.editor.visit_pending = false;
        let ledger = Ledger::new(self.store.clone());
        // My files, an ordinary notebook, or an incomplete save has no
        // recoverable listener. Wait for a new event, never retry on a timer.
        if let Ok(Some((armed, _))) = StockTypedBaseline::selected_native(&ledger, &identity) {
            self.editor.stage(Some(armed));
        }
    }

    fn poll_editor(&mut self, health: &mut ServiceHealth) -> Result<bool> {
        self.check_visit();
        let Some(armed) = self.editor.baseline.as_ref() else {
            return Ok(false);
        };
        if !self.editor.waiting {
            let binding = armed.subscription()?;
            self.editor.waiting = true;
            self.editor_session()?
                .with_editor(health, true, |client, deadline, progress| {
                    client.start_wait_for_draft(operation(), binding, deadline, progress)
                })?;
            return Ok(false);
        }
        if !self.editor_session()?.draft_ready()? {
            return Ok(false);
        }
        let corner = self.editor.corner.clone().context("Shortcut not enabled")?;
        let mut input = RequestInput::new(corner, None)?;
        let reply =
            self.editor_session()?
                .with_editor(health, false, |client, deadline, progress| {
                    client.finish_wait_for_draft(deadline, progress)
                })?;
        match reply {
            Some(Reply::DraftSubmitted { draft, text, .. }) => {
                input.require_quiet()?;
                self.editor.offer = Some(Offer {
                    armed: self
                        .editor
                        .baseline
                        .take()
                        .context("Missing editor baseline")?,
                    draft,
                    text,
                    input,
                });
                Ok(true)
            }
            Some(Reply::Rejected(_)) => {
                self.cancel_editor();
                Ok(false)
            }
            None => Ok(false),
            _ => anyhow::bail!("Unexpected response to editor subscription"),
        }
    }

    pub(in crate::workflow) fn check_editor(&mut self, health: &mut ServiceHealth) -> Result<()> {
        match self.poll_editor(health) {
            Ok(true) => Err(Submitted.into()),
            Ok(false) => Ok(()),
            Err(error) => {
                self.cancel_editor();
                self.progress(health)?;
                log::warn!("Editor subscription ended: {error:#}");
                Ok(())
            }
        }
    }
}

impl Workflow {
    pub(in crate::workflow) fn take_editor_offer(&mut self) -> Option<Offer> {
        self.resident_source.as_mut()?.editor.offer.take()
    }

    pub(in crate::workflow) fn clear_editor_draft(
        &mut self,
        input: &mut RequestInput,
        conversation: Uuid,
        draft: OperationId,
    ) -> Result<()> {
        let owner = self
            .resident_source
            .as_mut()
            .context("Missing editor owner")?;
        let health = self
            .service_health
            .as_mut()
            .context("Missing editor health")?;
        let receipt =
            owner
                .editor_session()?
                .with_editor(health, false, |client, deadline, progress| {
                    client.acknowledge_draft_with_progress(
                        conversation,
                        draft,
                        draft,
                        true,
                        deadline,
                        &mut || {
                            progress()?;
                            input.require_quiet()
                        },
                    )
                })?;
        ensure!(
            matches!(receipt, Reply::DraftCleared),
            "Editor did not confirm the clear"
        );
        Ok(())
    }

    pub(in crate::workflow) fn finish_editor_offer(&mut self, next: Option<StockTypedBaseline>) {
        if let Some(owner) = self.resident_source.as_mut() {
            // Dropping the peer also cancels offers rejected before retention.
            owner.cancel_editor();
            owner.editor.stage(next);
        }
    }
}
