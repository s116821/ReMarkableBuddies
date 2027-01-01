//! Closed read-only dispatch. No mutable connection or effect closure escapes.
use super::*;
use remarkable_open_sdk::native_adapter::{ReaderFacts, Reply};

pub enum ReadOnlyRequest {
    Observe,
    #[cfg(buddy_development_native_pre_enter)]
    CapturePreEnter {
        offset: u32,
        count: u16,
    },
    #[cfg(feature = "development-native-close")]
    ObserveClosed,
    CaptureSource(ReaderFacts),
    #[cfg(feature = "installed-resident-output")]
    InspectPreviousInk {
        selected: remarkable_open_sdk::PageKey,
        previous: remarkable_open_sdk::Uuid,
        region: remarkable_open_sdk::native_adapter::InkRect,
    },
    #[cfg(feature = "development-resident-bootstrap")]
    CaptureVisual,
}
pub trait ReadOnlyAdmission {
    fn pulse(&mut self, deadline: Instant) -> Result<()>;
    fn boundary(&mut self, deadline: Instant) -> Result<()>;
    fn boundary_with_pulse(
        &mut self,
        deadline: Instant,
        runtime_pulse: &mut dyn FnMut() -> Result<()>,
    ) -> Result<()> {
        runtime_pulse()?;
        self.boundary(deadline)?;
        runtime_pulse()
    }
    fn before_api(&mut self, _deadline: Instant) -> Result<()> {
        Ok(())
    }
    #[cfg(test)]
    fn reply_observed(&mut self) {} // Injection seam after a real successful SDK result.
    fn after_api(
        &mut self,
        _deadline: Instant,
        _invoked: bool,
        _result: &Result<Reply>,
    ) -> Result<()> {
        Ok(())
    }
}
impl ResidentRuntime {
    /// Cheap retained ownership checks, including while no socket/request exists.
    pub fn pulse(&mut self) -> Result<()> {
        self.prepared.current(true).map_err(integrity)?;
        check_children(&mut self.child, &mut self.prepared).map_err(integrity)
    }
    fn full_read_only_boundary(
        &mut self,
        deadline: Instant,
        admission: &mut dyn ReadOnlyAdmission,
    ) -> Result<()> {
        let Self {
            child, prepared, ..
        } = self;
        let mut pulse = || {
            before(deadline)?;
            prepared.current(true).map_err(integrity)?;
            check_children(child, prepared).map_err(integrity)?;
            before(deadline)
        };
        admission.boundary_with_pulse(deadline, &mut pulse)
    }
    pub fn read_only_boundary(
        &mut self,
        deadline: Instant,
        admission: &mut dyn ReadOnlyAdmission,
    ) -> Result<()> {
        before(deadline)?;
        self.full_read_only_boundary(deadline, admission)?;
        self.confirm_peer_and_services(deadline, admission)
    }
    fn confirm_peer_and_services(
        &mut self,
        deadline: Instant,
        admission: &mut dyn ReadOnlyAdmission,
    ) -> Result<()> {
        self.observe_companion(deadline, &mut |_| admission.pulse(deadline))?;
        self.pulse()?;
        self.full_read_only_boundary(deadline, admission)?;
        before(deadline)
    }
    pub fn request_read_only(
        &mut self,
        operation: OperationId,
        request: ReadOnlyRequest,
        deadline: Instant,
        admission: &mut dyn ReadOnlyAdmission,
    ) -> Result<Reply> {
        self.request_read_only_inner(operation, request, deadline, admission, false)
    }
    /// The Observe reply check is also the admission for an immediate capture.
    /// No page facts or permission to dispatch escape between the two reads.
    #[cfg(feature = "installed-resident-output")]
    pub(crate) fn read_opening_source(
        &mut self,
        observation: OperationId,
        capture: OperationId,
        end: Instant,
        admission: &mut dyn ReadOnlyAdmission,
    ) -> Result<(Reply, Option<Reply>)> {
        ensure!(observation != capture, "source operation IDs must differ");
        let deadline = || end.min(Instant::now() + Duration::from_secs(10));
        let observed = {
            let _timing = crate::measurement::Span::new("resident.source_observe");
            self.request_read_only(observation, ReadOnlyRequest::Observe, deadline(), admission)?
        };
        let Reply::Observed(facts) = &observed else {
            return Ok((observed, None));
        };
        if facts.order().len() > remarkable_open_sdk::native_adapter::MAX_EDITOR_CAPTURE_PAGES {
            // The owner reports the same limit as for an independent read.
            return Ok((observed, None));
        }
        let _timing = crate::measurement::Span::new("resident.source_pixels");
        let pixels = self.dispatch_read_only(
            capture,
            ReadOnlyRequest::CaptureSource(facts.clone()),
            deadline(),
            admission,
            false,
        )?;
        Ok((observed, Some(pixels)))
    }
    /// The final insertion check also admits the immediate selection read.
    /// Nothing can borrow the connection or act on the receipt in between.
    pub(crate) fn insert_and_observe(
        &mut self,
        conversation: crate::storage::Uuid,
        (operation, observe): (OperationId, Option<OperationId>),
        insertion: remarkable_open_sdk::native_adapter::InsertAfter,
        end: Instant,
        admission: &mut dyn ReadOnlyAdmission,
    ) -> Result<(Reply, Option<Reply>)> {
        ensure!(
            observe != Some(operation),
            "insertion and read IDs must differ"
        );
        let receipt = {
            let _timing = crate::measurement::Span::new("resident.insert_after");
            self.insert_admitted(
                conversation,
                operation,
                insertion,
                end.min(Instant::now() + Duration::from_secs(30)),
                admission,
            )?
        };
        // The journal validates the document, target and entire resulting
        // order against the original request before returning this receipt.
        let (Some(read), Reply::InsertionObserved { .. }) = (observe, &receipt) else {
            return Ok((receipt, None));
        };
        let _timing = crate::measurement::Span::new("resident.selection_after_insert");
        let selected = self
            .dispatch_read_only(
                read,
                ReadOnlyRequest::Observe,
                end.min(Instant::now() + Duration::from_secs(10)),
                admission,
                false,
            )
            .context(SelectionAfterInsert)?;
        Ok((receipt, Some(selected)))
    }

    /// Development capture has a separate bounded reconnect. Charge the actual
    /// request its own ten seconds only after fresh pre-dispatch admission, still
    /// capped by the caller's original setup/overall deadline.
    #[cfg(feature = "development-resident-bootstrap")]
    pub fn request_read_only_capture(
        &mut self,
        operation: OperationId,
        request: ReadOnlyRequest,
        deadline: Instant,
        admission: &mut dyn ReadOnlyAdmission,
    ) -> Result<Reply> {
        self.request_read_only_inner(operation, request, deadline, admission, true)
    }
    fn request_read_only_inner(
        &mut self,
        operation: OperationId,
        request: ReadOnlyRequest,
        deadline: Instant,
        admission: &mut dyn ReadOnlyAdmission,
        fresh_capture_budget: bool,
    ) -> Result<Reply> {
        let page_read = matches!(
            &request,
            ReadOnlyRequest::Observe | ReadOnlyRequest::CaptureSource(_)
        );
        #[cfg(feature = "installed-resident-output")]
        let page_read = page_read || matches!(&request, ReadOnlyRequest::InspectPreviousInk { .. });
        if !fresh_capture_budget && page_read {
            // The broker lookup only reads ownership. Poll cancellation and live
            // pins first, then sample both sides of the group check once, just
            // before dispatch. Never carry service state from a prior request.
            before(deadline)?;
            admission.pulse(deadline)?;
            self.pulse()?;
            self.confirm_peer_and_services(deadline, admission)?;
        } else {
            self.read_only_boundary(deadline, admission)?;
        }
        self.dispatch_read_only(
            operation,
            request,
            deadline,
            admission,
            fresh_capture_budget,
        )
    }

    fn dispatch_read_only(
        &mut self,
        operation: OperationId,
        request: ReadOnlyRequest,
        deadline: Instant,
        admission: &mut dyn ReadOnlyAdmission,
        fresh_capture_budget: bool,
    ) -> Result<Reply> {
        before(deadline)?;
        self.pulse()?;
        admission.pulse(deadline)?;
        ensure!(
            self.connection.is_some(),
            "resident connection absent; reconnect explicitly"
        );
        let deadline = if fresh_capture_budget {
            deadline.min(Instant::now() + Duration::from_secs(10))
        } else {
            deadline
        };
        let mut invoked = false;
        let result = (|| -> Result<Reply> {
            admission.before_api(deadline)?;
            before(deadline)?;
            let Self {
                child,
                connection,
                prepared,
                ..
            } = self;
            let result = {
                let mut pulse = || {
                    before(deadline)?;
                    admission.pulse(deadline)?;
                    prepared.current(true).map_err(integrity)?;
                    check_children(child, prepared).map_err(integrity)?;
                    before(deadline)
                };
                before(deadline)?;
                let connection = connection
                    .as_mut()
                    .context("resident connection absent; reconnect explicitly")?;
                invoked = true;
                match request {
                    #[cfg(buddy_development_native_pre_enter)]
                    ReadOnlyRequest::CapturePreEnter { offset, count } => connection
                        .capture_pre_enter_with_progress(
                            operation, offset, count, deadline, &mut pulse,
                        ),
                    ReadOnlyRequest::Observe => {
                        let _timing = crate::measurement::Span::new("resident.observe_transport");
                        connection.observe_with_progress(operation, deadline, &mut pulse)
                    }
                    #[cfg(feature = "development-native-close")]
                    ReadOnlyRequest::ObserveClosed => {
                        connection.observe_closed_with_progress(operation, deadline, &mut pulse)
                    }
                    ReadOnlyRequest::CaptureSource(expected) => {
                        let _timing = crate::measurement::Span::new("resident.capture_transport");
                        connection
                            .capture_source_with_progress(operation, expected, deadline, &mut pulse)
                    }
                    #[cfg(feature = "installed-resident-output")]
                    ReadOnlyRequest::InspectPreviousInk {
                        selected,
                        previous,
                        region,
                    } => connection.inspect_previous_ink_with_progress(
                        operation, selected, previous, region, deadline, &mut pulse,
                    ),
                    #[cfg(feature = "development-resident-bootstrap")]
                    ReadOnlyRequest::CaptureVisual => {
                        connection.capture_visual_with_progress(operation, deadline, &mut pulse)
                    }
                }
            };
            #[cfg(test)]
            if result.is_ok() {
                admission.reply_observed();
            }
            if result.is_ok() {
                before(deadline)?;
                admission.pulse(deadline)?;
                prepared.current(true).map_err(integrity)?;
                check_children(child, prepared).map_err(integrity)?;
                before(deadline)?;
            }
            result
        })();
        let retention = admission.after_api(deadline, invoked, &result);
        let result = match (result, retention) {
            (Err(error), Err(retention)) => {
                return Err(error.context(format!("API diagnostic retention failed: {retention:#}")))
            }
            (Err(error), Ok(())) => return Err(error),
            (Ok(_), Err(error)) => return Err(error),
            (Ok(value), Ok(())) => value,
        };
        self.observe_companion(deadline, &mut |_| admission.pulse(deadline))?;
        self.full_read_only_boundary(deadline, admission)?;
        self.pulse()?;
        before(deadline)?;
        Ok(result)
    }
    pub fn reconnect_read_only(
        &mut self,
        deadline: Instant,
        admission: &mut dyn ReadOnlyAdmission,
    ) -> Result<()> {
        // Existing reconnect retains loss and same-child semantics. Its recursive
        // callbacks now receive ONLY cheap pulses; full admission brackets it.
        before(deadline)?;
        self.full_read_only_boundary(deadline, admission)?;
        self.reconnect(deadline, &mut || admission.pulse(deadline))?;
        self.full_read_only_boundary(deadline, admission)?;
        self.pulse()?;
        before(deadline)
    }
}
