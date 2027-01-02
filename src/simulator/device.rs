use super::{raster, scenario::*};
#[cfg(test)]
use crate::workflow::exchange_history::PageBackend;
use crate::{
    device::{
        backend::{DeviceBackend, Frame},
        interaction::{Contact, ContactReducer, Interaction},
        screenshot::{Screenshot, SCREENSHOT_VIRTUAL_HEIGHT, SCREENSHOT_VIRTUAL_WIDTH},
        touch::HoldTimer,
    },
    workflow::xochitl_integration::NavigationDirection,
    TriggerCorner,
};
use anyhow::{bail, Context, Result};
use base64::{engine::general_purpose::STANDARD, Engine};
use image::{imageops, DynamicImage, Rgba, RgbaImage};
use serde::Serialize;
use std::{
    cell::RefCell,
    collections::{BTreeMap, VecDeque},
    path::Path,
    rc::Rc,
    time::Duration,
};

pub type Shared = Rc<RefCell<State>>;

const OVERVIEW_SIZE: (u32, u32) = (SCREENSHOT_VIRTUAL_WIDTH, SCREENSHOT_VIRTUAL_HEIGHT);
const RM2_PORTRAIT_SIZE: (u32, u32) = (1404, 1872);

/// Scenario strokes and UI marks use overview coordinates at either input size.
fn draw_in_page_coordinates<T>(page: &mut RgbaImage, draw: impl FnOnce(&mut RgbaImage) -> T) -> T {
    if page.dimensions() == OVERVIEW_SIZE {
        return draw(page);
    }
    let mut marks = RgbaImage::new(OVERVIEW_SIZE.0, OVERVIEW_SIZE.1);
    let result = draw(&mut marks);
    let scaled = imageops::resize(
        &marks,
        page.width(),
        page.height(),
        imageops::FilterType::Nearest,
    );
    imageops::overlay(page, &scaled, 0, 0);
    result
}

fn overview(image: RgbaImage) -> RgbaImage {
    if image.dimensions() == OVERVIEW_SIZE {
        image
    } else {
        Screenshot::rgba_overview(&image)
    }
}

#[derive(Clone)]
pub struct Page {
    pub diagnostics: Vec<String>,
    pub status_capability: StatusCapability,
    pub trigger_overlay: TriggerOverlay,
    pub background: RgbaImage,
    pub text: String,
    pub lines: Vec<((i32, i32), (i32, i32))>,
    pub indicator_visible: bool,
    pub indicator_paths: Vec<(crate::workflow::indicator::Stroke, u8)>,
}
impl Page {
    pub fn image(&self) -> RgbaImage {
        overview(self.source_image())
    }
    fn source_image(&self) -> RgbaImage {
        let mut image = self.background.clone();
        if !self.text.is_empty() || !self.indicator_paths.is_empty() || !self.lines.is_empty() {
            draw_in_page_coordinates(&mut image, |canvas| self.draw_marks(canvas));
        }
        image
    }
    fn draw_marks(&self, image: &mut RgbaImage) {
        raster::text(image, &self.text);
        for (stroke, passes) in &self.indicator_paths {
            let shade = 180u8.saturating_sub(passes.saturating_mul(40));
            for pair in stroke.points().windows(2) {
                imageproc::drawing::draw_line_segment_mut(
                    image,
                    (pair[0].0 as f32, pair[0].1 as f32),
                    (pair[1].0 as f32, pair[1].1 as f32),
                    Rgba([shade, shade, shade, 255]),
                );
            }
        }
        for &(from, to) in &self.lines {
            imageproc::drawing::draw_line_segment_mut(
                image,
                (from.0 as f32, from.1 as f32),
                (to.0 as f32, to.1 as f32),
                Rgba([0, 0, 0, 255]),
            );
        }
    }
    /// Non-visual diagnostics, never inferred from source ink.
    pub fn failure_codes(&self) -> Vec<String> {
        self.diagnostics.clone()
    }
    pub fn x_count(&self) -> usize {
        self.lines
            .windows(2)
            .filter(|pair| {
                use crate::workflow::indicator::{BOTTOM, LEFT, RIGHT, TOP, X_INSET};
                let (left, top, right, bottom) = (
                    LEFT + X_INSET,
                    TOP + X_INSET,
                    RIGHT - X_INSET,
                    BOTTOM - X_INSET,
                );
                pair[0] == ((left, top), (right, bottom))
                    && pair[1] == ((right, top), (left, bottom))
            })
            .count()
    }
}

#[derive(Clone, Serialize)]
pub struct Event {
    pub at_ms: u64,
    pub page: usize,
    pub action: String,
    pub detail: String,
}

pub(super) struct SavedPage {
    pixels_sha256: String,
    pub modified_at_ms: Option<u64>,
}

pub struct State {
    #[cfg(test)]
    pub acquisition_kind: crate::device::backend::AcquisitionKind,
    #[cfg(test)]
    pub sdk_capture: Option<remarkable_open_sdk::capture::CapturedBatch>,
    #[cfg(test)]
    pub(super) marked_question: Option<super::marked_question::MarkedQuestion>,
    #[cfg(test)]
    pub detail_queries: usize,
    #[cfg(test)]
    pub refuse_repeated_details: bool,
    verified_navigation: bool,
    pub request_pin: Option<(usize, u64, u64)>,
    pub request_lost: bool,
    pub status_style_active: bool,
    pub status_style_restored: bool,
    #[cfg(test)]
    pub idle_events: VecDeque<Vec<crate::device::interaction::Interaction>>,
    pub pages: Vec<Page>,
    pub initial: Vec<RgbaImage>,
    pub(super) saved_pages: Option<Vec<SavedPage>>,
    pub active: usize,
    pub clock: u64,
    pub events: Vec<Event>,
    pub counts: BTreeMap<Operation, usize>,
    pub model_calls: usize,
    pub faults: Vec<Fault>,
    pub used_faults: usize,
    pub gestures: VecDeque<Vec<GestureFrame>>,
    pub corner: TriggerCorner,
    trigger_on_release: bool,
    pub last: Frame,
    pub visit: u64,
    pub session: u64,
    pub persisted: Option<crate::workflow::history::PageState>,
    pub deletion: Option<(usize, String, String)>,
}

impl State {
    #[cfg(test)]
    fn marked_page_is_active(&self) -> bool {
        self.active == 1
            && !self.request_lost
            && self.request_pin == Some((self.active, self.visit, self.session))
            && self.marked_question.as_ref().is_some_and(|model| {
                model.has_destination
                    && model.page.state.owner.visit == self.visit.to_string()
                    && model.page.state.owner.session == self.session.to_string()
            })
    }
    fn interrupt_request(&mut self, effect: Option<Effect>) {
        match effect {
            Some(Effect::OwnerChange) => self.visit += 1,
            Some(Effect::ExternalInput | Effect::KeyboardIdentityChanged) => {
                self.request_lost = true;
            }
            _ => {}
        }
    }
    fn observe_keyboard(&mut self, effect: Option<Effect>) {
        let identity = if effect == Some(Effect::KeyboardIdentityChanged) {
            "unmatched"
        } else {
            "owned"
        };
        self.event("keyboard_input", identity);
        self.interrupt_request(effect);
    }
    fn history_page(&self) -> Result<crate::workflow::history::PageState> {
        self.history_page_at(self.active)
    }
    fn history_page_at(&self, index: usize) -> Result<crate::workflow::history::PageState> {
        use crate::{
            device::native_text::{Character, NativeText, Paragraph},
            workflow::history::{Owner, PageState},
        };
        let page = &self.pages[index];
        Ok(PageState {
            owner: Owner {
                document: "simulated-document".into(),
                page: index.to_string(),
                visit: self.visit.to_string(),
                session: self.session.to_string(),
            },
            content: NativeText {
                paragraphs: page
                    .text
                    .split('\n')
                    .map(|line| Paragraph {
                        style: 1,
                        characters: line
                            .chars()
                            .map(|value| Character {
                                value,
                                bold: false,
                                italic: false,
                            })
                            .collect(),
                    })
                    .collect(),
                root_layout: vec![1],
                scene_records: vec![serde_json::to_vec(&page.lines)?],
            },
            seal: serde_json::to_vec(&(&page.text, &page.lines, page.indicator_visible))?,
            supported: !page.indicator_visible,
        })
    }

    pub fn new(scenario: &Scenario, root: &Path) -> Result<Self> {
        let mut pages = Vec::new();
        for spec in &scenario.pages {
            let mut background = if let Some(path) = &spec.image {
                image::open(root.join(path))
                    .with_context(|| format!("Load page {}", path.display()))?
                    .to_rgba8()
            } else {
                RgbaImage::from_pixel(768, 1024, Rgba([255, 255, 255, 255]))
            };
            anyhow::ensure!(
                matches!(background.dimensions(), OVERVIEW_SIZE | RM2_PORTRAIT_SIZE),
                "Page image is {}x{}; supported sizes are 768x1024 and 1404x1872",
                background.width(),
                background.height()
            );
            if let Some(path) = &spec.strokes {
                let strokes: Vec<Vec<[i32; 2]>> =
                    serde_json::from_slice(&std::fs::read(root.join(path))?)?;
                draw_in_page_coordinates(&mut background, |canvas| -> Result<()> {
                    for pair in strokes.iter().flat_map(|stroke| stroke.windows(2)) {
                        anyhow::ensure!(
                            pair.iter()
                                .all(|p| (0..768).contains(&p[0]) && (0..1024).contains(&p[1])),
                            "Stroke outside page"
                        );
                        imageproc::drawing::draw_line_segment_mut(
                            canvas,
                            (pair[0][0] as f32, pair[0][1] as f32),
                            (pair[1][0] as f32, pair[1][1] as f32),
                            Rgba([0, 0, 0, 255]),
                        );
                    }
                    Ok(())
                })?;
            }
            pages.push(Page {
                diagnostics: Vec::new(),
                status_capability: spec.status_capability,
                trigger_overlay: spec.trigger_overlay,
                background,
                text: spec.text.clone(),
                lines: Vec::new(),
                indicator_visible: false,
                indicator_paths: Vec::new(),
            });
        }
        let initial = pages.iter().map(Page::image).collect();
        Ok(Self {
            #[cfg(test)]
            acquisition_kind: crate::device::backend::AcquisitionKind::LegacyUnqualified,
            #[cfg(test)]
            sdk_capture: None,
            #[cfg(test)]
            marked_question: None,
            #[cfg(test)]
            detail_queries: 0,
            #[cfg(test)]
            refuse_repeated_details: false,
            #[cfg(test)]
            idle_events: VecDeque::new(),
            pages,
            initial,
            saved_pages: None,
            active: scenario.active_page,
            request_pin: None,
            request_lost: false,
            status_style_active: false,
            status_style_restored: false,
            clock: 0,
            events: Vec::new(),
            counts: BTreeMap::new(),
            model_calls: 0,
            faults: scenario.faults.clone(),
            used_faults: 0,
            gestures: scenario.gestures.clone().into(),
            corner: TriggerCorner::from_string(&scenario.trigger_corner)?,
            trigger_on_release: scenario.trigger_on_release,
            last: Frame::default(),
            visit: 0,
            session: 0,
            verified_navigation: scenario.verified_navigation,
            persisted: None,
            deletion: None,
        })
    }
    pub(super) fn save_visible_pages(&mut self) {
        use crate::storage::digest;

        let saved_pages = self.saved_pages.get_or_insert_with(|| {
            self.initial
                .iter()
                .map(|image| SavedPage {
                    pixels_sha256: digest(image.as_raw()),
                    modified_at_ms: None,
                })
                .collect()
        });
        for (page, saved) in self.pages.iter().zip(saved_pages) {
            let pixels_sha256 = digest(page.image().as_raw());
            if saved.pixels_sha256 != pixels_sha256 {
                let next_tick = saved.modified_at_ms.unwrap_or(0).saturating_add(1);
                saved.modified_at_ms = Some(self.clock.max(next_tick));
                saved.pixels_sha256 = pixels_sha256;
            }
        }
    }

    pub fn event(&mut self, action: &str, detail: impl Into<String>) {
        self.events.push(Event {
            at_ms: self.clock,
            page: self.active,
            action: action.into(),
            detail: detail.into(),
        });
    }
    fn operation(&mut self, operation: Operation) -> Result<Option<Effect>> {
        if matches!(
            operation,
            Operation::Capture
                | Operation::Next
                | Operation::Previous
                | Operation::Text
                | Operation::Body
                | Operation::HistorySnapshot
                | Operation::HistoryMutation
        ) {
            anyhow::ensure!(
                !self.status_style_active,
                "Status preferences not restored before {operation:?}"
            );
        }
        if matches!(
            operation,
            Operation::Capture
                | Operation::Next
                | Operation::Previous
                | Operation::Text
                | Operation::Body
                | Operation::Line
        ) {
            anyhow::ensure!(
                !self.pages[self.active].indicator_visible,
                "Temporary circle present before {operation:?}"
            );
        }
        let call = self.counts.entry(operation).or_default();
        *call += 1;
        let effect = self
            .faults
            .iter()
            .find(|f| f.operation == operation && f.call == *call)
            .map(|f| f.effect);
        if effect.is_some() {
            self.used_faults += 1;
        }
        self.event(
            &format!("{operation:?}").to_lowercase(),
            format!("{effect:?}"),
        );
        if effect == Some(Effect::Error) {
            bail!("Injected {operation:?} error");
        }
        Ok(effect)
    }
}

pub struct SimDevice(pub Shared);

#[cfg(test)]
impl PageBackend for SimDevice {
    fn take_presentation(
        &mut self,
    ) -> Option<crate::workflow::exchange_history::PresentationReceipt> {
        let mut state = self.0.borrow_mut();
        if !state.marked_page_is_active() {
            return None;
        }
        state.marked_question.as_mut()?.page.take_presentation()
    }
    fn observe(&mut self) -> Result<crate::workflow::exchange_history::PageState> {
        let after_pair = {
            let mut state = self.0.borrow_mut();
            state.marked_question.as_mut().and_then(|model| {
                model
                    .page
                    .pair_operation
                    .and_then(|_| model.after_pair.take())
            })
        };
        if let Some(after_pair) = after_pair {
            after_pair();
        }
        let mut state = self.0.borrow_mut();
        anyhow::ensure!(
            state.marked_page_is_active(),
            "modeled Buddy page is inactive"
        );
        state
            .marked_question
            .as_mut()
            .context("modeled Buddy page absent")?
            .page
            .observe()
    }
    fn apply(
        &mut self,
        edit: &crate::workflow::exchange_history::Edit,
    ) -> crate::workflow::exchange_history::Effect {
        use crate::workflow::exchange_history::{EditAction, Effect};
        let mut state = self.0.borrow_mut();
        if !state.marked_page_is_active() {
            return Effect::Refused;
        }
        match state.marked_question.as_mut() {
            Some(model)
                if edit.action != EditAction::PresentAnswer || model.has_answer_destination =>
            {
                model.page.apply(edit)
            }
            _ => Effect::Refused,
        }
    }

    fn bind_completed_answer(
        &mut self,
        operation: crate::storage::Uuid,
        verified: &crate::workflow::exchange_history::PageState,
        draft: crate::storage::Uuid,
        completed: crate::storage::Uuid,
    ) -> bool {
        let mut state = self.0.borrow_mut();
        state.marked_page_is_active()
            && state.marked_question.as_mut().is_some_and(|model| {
                model
                    .page
                    .bind_completed_answer(operation, verified, draft, completed)
            })
    }
}

fn png(image: &DynamicImage) -> Result<Vec<u8>> {
    let mut out = std::io::Cursor::new(Vec::new());
    image.write_to(&mut out, image::ImageFormat::Png)?;
    Ok(out.into_inner())
}

impl DeviceBackend for SimDevice {
    fn acquisition_kind(&self) -> crate::device::backend::AcquisitionKind {
        #[cfg(test)]
        {
            return self.0.borrow().acquisition_kind;
        }
        #[cfg(not(test))]
        crate::device::backend::AcquisitionKind::LegacyUnqualified
    }
    #[cfg(test)]
    fn capture_sdk(&mut self) -> Result<remarkable_open_sdk::capture::CapturedBatch> {
        self.0
            .borrow_mut()
            .sdk_capture
            .take()
            .context("SDK fixture capture absent")
    }
    #[cfg(test)]
    fn capture_sdk_with_marked_source(
        &mut self,
    ) -> Result<(
        remarkable_open_sdk::capture::CapturedBatch,
        Option<crate::device::backend::MarkedSourceBinding>,
    )> {
        let mut state = self.0.borrow_mut();
        let Some(model) = state.marked_question.as_ref() else {
            drop(state);
            return Ok((self.capture_sdk()?, None));
        };
        anyhow::ensure!(
            state.active == 0 && model.capture.is_none() && !state.request_lost,
            "modeled marked SDK capture already consumed or source unavailable"
        );
        let (batch, binding) = model.capture(state.session, state.visit)?;
        let exposed = model.has_source_binding;
        state.request_pin = Some((state.active, state.visit, state.session));
        state.verified_navigation = true;
        state
            .marked_question
            .as_mut()
            .expect("modeled source")
            .remember_capture(binding.clone());
        Ok((batch, exposed.then_some(binding)))
    }

    #[cfg(test)]
    fn prepare_marked_question_erase(
        &mut self,
        binding: &crate::device::backend::MarkedSourceBinding,
        operation: crate::storage::Uuid,
        region: [i32; 4],
    ) -> Option<crate::device::backend::PreparedMarkedErase<'_>> {
        super::marked_question::prepare_effect(self.0.clone(), binding, operation, region)
    }

    #[cfg(test)]
    fn marked_question_destination(
        &self,
    ) -> Option<crate::workflow::exchange_history::UserPresentationTarget> {
        let state = self.0.borrow();
        let model = state.marked_question.as_ref()?;
        (state.active == 0
            && state.pages.len() > 1
            && model.has_destination
            && model.document == model.target.document
            && model.page.state.owner.document == model.target.document
            && model.page.state.owner.page == model.target.page)
            .then_some(model.target)
    }

    #[cfg(test)]
    fn marked_answer_destination(
        &self,
    ) -> Option<crate::workflow::exchange_history::UserPresentationTarget> {
        let hook = self
            .0
            .borrow_mut()
            .marked_question
            .as_mut()
            .and_then(|model| model.before_pair_draft.take());
        if let Some(hook) = hook {
            hook();
        }
        self.marked_question_destination().filter(|_| {
            self.0
                .borrow()
                .marked_question
                .as_ref()
                .is_some_and(|model| model.has_answer_destination)
        })
    }

    #[cfg(test)]
    fn exchange_page_backend(
        &mut self,
    ) -> Option<&mut dyn crate::workflow::exchange_history::PageBackend> {
        let eligible = self.0.borrow().marked_page_is_active();
        if eligible {
            Some(self)
        } else {
            None
        }
    }
    #[cfg(test)]
    fn wait_for_interactions(
        &mut self,
        _timeout: Option<Duration>,
    ) -> Result<Vec<crate::device::interaction::Interaction>> {
        self.0
            .borrow_mut()
            .idle_events
            .pop_front()
            .context("Idle test has no remaining input")
    }
    fn history_snapshot(
        &mut self,
        expected: Option<&str>,
    ) -> Result<Option<crate::workflow::history::PageState>> {
        let mut state = self.0.borrow_mut();
        let effect = state.operation(Operation::HistorySnapshot)?;
        if effect == Some(Effect::Unavailable) {
            state.event(
                "history_identity_unavailable",
                "native current-document identity absent despite visible document",
            );
            return Ok(None);
        }
        if effect == Some(Effect::WrongPage) {
            anyhow::ensure!(state.pages.len() > 1, "Wrong-page fault needs another page");
            state.event(
                "history_wrong_page",
                "stable last-opened metadata refers to another document/page",
            );
            return Ok(Some(
                state.history_page_at((state.active + 1) % state.pages.len())?,
            ));
        }
        if effect == Some(Effect::Stale) {
            state.event(
                "history_persistence_timeout",
                "old snapshot remains stable; no ownership",
            );
            return Ok(state.persisted.clone());
        }
        if effect == Some(Effect::Lag) {
            state.event(
                "history_persistence_lag",
                "visible text precedes persisted text; wait for expected content",
            );
            // Native RM2 3.28 measurements were about 10.6-10.8 seconds.
            state.clock += 11_000;
        }
        let current = state.history_page()?;
        anyhow::ensure!(
            expected.is_none_or(|text| current.content.text() == text),
            "Simulated persisted text did not reach expected content"
        );
        state.persisted = Some(current.clone());
        Ok(Some(current))
    }

    fn history_discard(&mut self) {
        self.0.borrow_mut().deletion = None;
    }

    fn history_mutate(
        &mut self,
        command: crate::workflow::history::Command,
        _expected: &str,
    ) -> Result<crate::workflow::history::PageState> {
        use crate::workflow::history::Command;
        let mut state = self.0.borrow_mut();
        let effect = state.operation(Operation::HistoryMutation)?;
        let active = state.active;
        let applied = state.pages[active].text.clone();
        let next = match command {
            Command::DeleteSuffix {
                characters,
                paragraphs,
            } => {
                let length = applied.chars().count();
                anyhow::ensure!(characters <= length, "Simulated selection exceeds text");
                let suffix: String = applied.chars().skip(length - characters).collect();
                anyhow::ensure!(
                    suffix.bytes().filter(|value| *value == b'\n').count() == paragraphs,
                    "Simulated paragraph range differs from owned suffix"
                );
                let count = if effect == Some(Effect::Partial) {
                    characters / 2
                } else {
                    characters
                };
                let removed: String = applied.chars().take(length - count).collect();
                state.deletion = Some((active, applied, removed.clone()));
                removed
            }
            Command::RestoreDeletion | Command::RepeatDeletion => {
                let (page, applied, removed) = state
                    .deletion
                    .as_ref()
                    .context("Missing owned simulated deletion")?;
                anyhow::ensure!(
                    *page == active,
                    "Simulated native entry belongs to another page"
                );
                if command == Command::RestoreDeletion {
                    applied.clone()
                } else {
                    removed.clone()
                }
            }
        };
        state.pages[active].text = next;
        if effect == Some(Effect::Partial) {
            bail!("Injected partial history mutation");
        }
        if effect == Some(Effect::Corrupt) {
            state.pages[active].text.push_str("[unexpected]");
        }
        let result = state.history_page()?;
        state.persisted = Some(result.clone());
        Ok(result)
    }

    fn check_request_guard(&mut self) -> Result<()> {
        let mut state = self.0.borrow_mut();
        anyhow::ensure!(!state.request_lost, "Request ownership already lost");
        if let Some(pin) = state.request_pin {
            let result: Result<_> = (|| {
                state.operation(Operation::RequestGuard)?;
                anyhow::ensure!(
                    pin == (state.active, state.visit, state.session),
                    "Request page/session changed"
                );
                Ok(())
            })();
            state.request_lost |= result.is_err();
            return result;
        }
        Ok(())
    }
    fn finish_request_guard(&mut self) -> Result<()> {
        self.check_request_guard()?;
        self.0.borrow_mut().request_pin = None;
        Ok(())
    }
    fn record_failure(&mut self, failure: crate::workflow::indicator::Failure) {
        let mut state = self.0.borrow_mut();
        let page = state.active;
        state.pages[page].diagnostics.push(format!("{failure:?}"));
        state.event("failure_diagnostic", format!("{failure:?}"));
    }
    fn capture(&mut self) -> Result<Frame> {
        self.check_request_guard()?;
        let mut state = self.0.borrow_mut();
        if state.request_pin.is_none() {
            state.request_pin = Some((state.active, state.visit, state.session));
        }
        let result: Result<_> = (|| {
            let effect = state.operation(Operation::Capture)?;
            state.interrupt_request(effect);
            if effect == Some(Effect::Stale) {
                anyhow::ensure!(
                    !state.last.png.is_empty(),
                    "No previous capture for stale fault"
                );
                return Ok(state.last.clone());
            }
            if effect == Some(Effect::Corrupt) {
                return Ok(Frame {
                    png: vec![0],
                    details: Vec::new(),
                });
            }
            let captured = if effect == Some(Effect::WrongPage) {
                anyhow::ensure!(
                    state.pages.len() > 1,
                    "Wrong-page capture needs another page"
                );
                (state.active + 1) % state.pages.len()
            } else {
                state.active
            };
            let source = DynamicImage::ImageRgba8(state.pages[captured].source_image());
            let details = Screenshot::detail_pngs(&source)?
                .into_iter()
                .map(|tile| STANDARD.encode(tile))
                .collect();
            let image = DynamicImage::ImageRgba8(overview(source.into_rgba8()));
            state.last = Frame {
                png: png(&image)?,
                details,
            };
            Ok(state.last.clone())
        })();
        state.request_lost |= result.is_err();
        drop(state);
        let frame = result?;
        self.check_request_guard()?;
        Ok(frame)
    }
    fn detail_images(&self) -> Result<Vec<String>> {
        #[cfg(test)]
        {
            let mut state = self.0.borrow_mut();
            state.detail_queries += 1;
            anyhow::ensure!(
                !state.refuse_repeated_details || state.detail_queries == 1,
                "details changed after acquisition"
            );
        }
        Ok(self.0.borrow().last.details.clone())
    }
    fn wait_for_trigger(&mut self) -> Result<()> {
        let mut state = self.0.borrow_mut();
        state.operation(Operation::Trigger)?;
        let frames = state
            .gestures
            .pop_front()
            .context("Simulator gesture sequence exhausted")?;
        let base = state.clock;
        let mut hold = HoldTimer::default();
        let mut reader = state
            .trigger_on_release
            .then(|| ContactReducer::new(state.corner.clone()));
        for frame in frames {
            let now = Duration::from_millis(frame.at_ms);
            if hold.triggered(now) {
                state.clock = base + hold.deadline().unwrap().as_millis() as u64;
                state.event("hold_triggered", "two-second hold");
                return Ok(());
            }
            state.clock = base + frame.at_ms;
            state.event(
                "gesture_frame",
                format!("contact={} x={} y={}", frame.contact, frame.x, frame.y),
            );
            if let Some(reader) = &mut reader {
                let contact = frame.contact.then_some(Contact {
                    slot: 0,
                    tracking: 1,
                    x: frame.x,
                    y: frame.y,
                });
                if reader
                    .frame(contact.as_slice(), now)
                    .contains(&Interaction::Reader)
                {
                    state.event("hold_triggered", "corner hold released");
                    return Ok(());
                }
            } else {
                hold.contact(
                    frame.contact && state.corner.contains(frame.x, frame.y),
                    now,
                );
            }
        }
        if let Some(deadline) = hold.deadline() {
            state.clock = base + deadline.as_millis() as u64;
            state.event("hold_triggered", "stationary timeout without new events");
            return Ok(());
        }
        bail!("Simulator gesture sequence ended without a valid hold")
    }
    fn prepare_reader_trigger(&mut self) -> Result<()> {
        let mut state = self.0.borrow_mut();
        let effect = state.operation(Operation::TriggerDismiss)?;
        let page = state.active;
        match state.pages[page].trigger_overlay {
            TriggerOverlay::Closed => state.event("trigger_overlay_closed", "no dismissal input"),
            TriggerOverlay::Unknown => bail!("Unknown trigger overlay; no dismissal input"),
            TriggerOverlay::KnownOpen => {
                state.event(
                    "trigger_dismiss_tap",
                    "one outside-panel contact, no menu item",
                );
                state.clock += 100;
                anyhow::ensure!(
                    effect != Some(Effect::NoMove),
                    "Trigger panel did not dismiss before deadline"
                );
                state.pages[page].trigger_overlay = TriggerOverlay::Closed;
            }
        }
        Ok(())
    }
    fn navigate(
        &mut self,
        direction: NavigationDirection,
    ) -> Result<crate::device::backend::NavigationCompletion> {
        self.check_request_guard()?;
        let mut state = self.0.borrow_mut();
        let operation = match direction {
            NavigationDirection::Next => Operation::Next,
            NavigationDirection::Previous => Operation::Previous,
        };
        let result: Result<_> = (|| {
            let effect = state.operation(operation)?;
            let before = state.active;
            if effect != Some(Effect::NoMove) {
                state.active = match direction {
                    NavigationDirection::Next => (state.active + 1).min(state.pages.len() - 1),
                    NavigationDirection::Previous => state.active.saturating_sub(1),
                };
                if state.active != before {
                    state.visit += 1;
                }
            }
            // Transfer the exact modeled destination before a boundary fault.
            state.request_pin = Some((state.active, state.visit, state.session));
            #[cfg(test)]
            if state.active == 1 && before == 0 {
                let visit = state.visit.to_string();
                let session = state.session.to_string();
                if let Some(model) = state.marked_question.as_mut() {
                    model.page.state.owner.visit = visit;
                    model.page.state.owner.session = session;
                }
            }
            state.interrupt_request(effect);
            state.clock += 700;
            state.event("navigation_settled", "");
            Ok(if state.active == before {
                crate::device::backend::NavigationCompletion::NoMovement
            } else if state.verified_navigation {
                crate::device::backend::NavigationCompletion::Settled
            } else {
                crate::device::backend::NavigationCompletion::Legacy
            })
        })();
        state.request_lost |= result.is_err();
        drop(state);
        let completion = result?;
        self.check_request_guard()?;
        Ok(completion)
    }
    fn render_text(&mut self, text: &str) -> Result<()> {
        self.check_request_guard()?;
        let mut state = self.0.borrow_mut();
        let result: Result<_> = (|| {
            let effect = state.operation(Operation::Text)?;
            let page = state.active;
            state.pages[page].text.push_str(text);
            state.observe_keyboard(effect);
            Ok(())
        })();
        state.request_lost |= result.is_err();
        drop(state);
        result?;
        self.check_request_guard()
    }
    fn body_mode(&mut self) -> Result<()> {
        self.check_request_guard()?;
        let mut state = self.0.borrow_mut();
        let result = state.operation(Operation::Body);
        state.request_lost |= result.is_err();
        if let Ok(effect) = result {
            state.observe_keyboard(effect);
        }
        drop(state);
        result?;
        self.check_request_guard()
    }
    fn line(&mut self, from: (i32, i32), to: (i32, i32)) -> Result<()> {
        let mut state = self.0.borrow_mut();
        state.operation(Operation::Line)?;
        let page = state.active;
        state.pages[page].lines.push((from, to));
        Ok(())
    }
    fn erase(&mut self, from: (i32, i32), to: (i32, i32)) -> Result<()> {
        let mut state = self.0.borrow_mut();
        state.event("erase", format!("{from:?} {to:?}"));
        let page = state.active;
        let mut image = state.pages[page].source_image();
        draw_in_page_coordinates(&mut image, |canvas| {
            for y in from.1.max(0)..to.1.min(1024) {
                for x in from.0.max(0)..to.0.min(768) {
                    canvas.put_pixel(x as u32, y as u32, Rgba([255, 255, 255, 255]));
                }
            }
        });
        state.pages[page] = Page {
            diagnostics: state.pages[page].diagnostics.clone(),
            status_capability: state.pages[page].status_capability,
            trigger_overlay: state.pages[page].trigger_overlay,
            background: image,
            text: String::new(),
            lines: Vec::new(),
            indicator_visible: false,
            indicator_paths: Vec::new(),
        };
        Ok(())
    }
    fn bitmap(&mut self, bitmap: &[Vec<bool>]) -> Result<()> {
        let mut state = self.0.borrow_mut();
        state.event("bitmap", "");
        let page = state.active;
        draw_in_page_coordinates(&mut state.pages[page].background, |canvas| {
            for (y, row) in bitmap.iter().take(1024).enumerate() {
                for (x, pixel) in row.iter().take(768).enumerate() {
                    if *pixel {
                        canvas.put_pixel(x as u32, y as u32, Rgba([0, 0, 0, 255]));
                    }
                }
            }
        });
        Ok(())
    }
    fn progress(&mut self, message: Option<&str>) -> Result<()> {
        self.0.borrow_mut().event("progress", message.unwrap_or(""));
        Ok(())
    }
    fn status_stroke(&mut self, stroke: crate::workflow::indicator::Stroke) -> Result<()> {
        let mut state = self.0.borrow_mut();
        anyhow::ensure!(
            state.status_style_active && !state.status_style_restored,
            "Status stroke without style lease"
        );
        let page = state.active;
        // A failed native draw may already have emitted part of a stroke.
        state.pages[page].indicator_visible = true;
        if let Some((_, count)) = state.pages[page]
            .indicator_paths
            .iter_mut()
            .find(|(s, _)| *s == stroke)
        {
            *count = count.saturating_add(1);
        } else {
            state.pages[page].indicator_paths.push((stroke, 1));
        }
        state.event("status_path", format!("{stroke:?}"));
        state.operation(Operation::StatusStroke)?;
        Ok(())
    }
    fn status_clear(&mut self, strokes: &[crate::workflow::indicator::Stroke]) -> Result<()> {
        let mut state = self.0.borrow_mut();
        anyhow::ensure!(
            state.status_style_active && !state.status_style_restored,
            "Cleanup requires unrestored owned lease"
        );
        state.operation(Operation::StatusStyleRestore)?;
        state.status_style_restored = true;
        state.operation(Operation::StatusCleanupCheckpoint)?;
        let effect = state.operation(Operation::StatusClear)?;
        anyhow::ensure!(
            effect != Some(Effect::NoMove),
            "Native status cleanup left marks or the corner changed; further input stopped"
        );
        let page = state.active;
        state.pages[page]
            .indicator_paths
            .retain(|(stroke, _)| !strokes.contains(stroke));
        state.pages[page].indicator_visible = !state.pages[page].indicator_paths.is_empty();
        Ok(())
    }
    fn monotonic(&self) -> Duration {
        Duration::from_millis(self.0.borrow().clock)
    }
    fn status_style_begin(&mut self) -> Result<bool> {
        let mut state = self.0.borrow_mut();
        anyhow::ensure!(!state.status_style_active, "Duplicate style acquisition");
        if state.operation(Operation::StatusStyleBegin)? == Some(Effect::Unavailable) {
            return Ok(false);
        }
        if state.pages[state.active].status_capability != StatusCapability::CalibratedFinePdf {
            return Ok(false);
        }
        state.status_style_active = true;
        state.status_style_restored = false;
        Ok(true)
    }
    fn status_style_end(&mut self) -> Result<()> {
        let mut state = self.0.borrow_mut();
        if !state.status_style_restored {
            state.operation(Operation::StatusStyleRestore)?;
            state.status_style_restored = true;
        }
        state.operation(Operation::StatusStyleEnd)?;
        state.status_style_active = false;
        state.status_style_restored = false;
        Ok(())
    }
    fn status_suppressed(&mut self) {
        self.0
            .borrow_mut()
            .event("status_suppressed", "occupied or unknown region");
    }
    fn prepared_scene_is_empty(&mut self) -> Result<bool> {
        let state = self.0.borrow();
        let page = &state.pages[state.active];
        Ok(page.text.is_empty()
            && page.lines.is_empty()
            && page.background.pixels().all(|pixel| pixel.0 == [255; 4]))
    }
    fn delay(&mut self, duration: Duration) {
        let mut state = self.0.borrow_mut();
        state.event("delay", duration.as_millis().to_string());
        state.clock += duration.as_millis() as u64;
    }
}
