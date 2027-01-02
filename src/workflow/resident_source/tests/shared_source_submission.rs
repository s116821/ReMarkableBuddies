use super::*;
use crate::conversation::receiving::memory::research::ResearchPolicy;
use crate::conversation::{
    BindingAcquisition, BindingReceipt, ContextBudget, ExpectedHeads,
    HistoricalPageAssociationInspection, Mode, Outcome, Role, SourceObservation, Turn,
};
use crate::workflow::{
    conversation_dispatch::Dispatch, orchestrator::stock_reader::staged_question_scene,
    selected_backend::RefusingBackend,
};
use base64::{engine::general_purpose::STANDARD, Engine as _};

const NOTE: &str = "Make a note from this page.";
const SAVE: &str = "Save a note from this page.";
const AMBIGUOUS_SAVE: &str = "Can you save it?";
const UPDATED_SAVE: &str = "Save an updated note from this page.";
const SEPARATE_SAVE: &str = "Save a separate note from this page.";
const CLARIFICATION: &str = "Should I save a note from this page to your configured destination?";
const SAVED: &str = "Saved to your configured note destination.";
const UNCERTAIN: &str =
    "The destination may have received the note. Check the destination before retrying.";
const SAVE_NOTEBOOK: &str = "Save a note from this entire notebook.";
const SEPARATE_NOTEBOOK: &str = "Save a separate note from this entire notebook.";

fn complete_notebook_draft(revision: &str) -> String {
    format!("# Notebook note\n\nThe first and last pages each give an example. {revision}")
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Save {
    Explicit,
    Update,
    Separate,
    Compact,
    CompactUncertain,
    CompactRateLimited,
    Ambiguous,
}
impl Save {
    fn compact(self) -> bool {
        matches!(
            self,
            Self::Compact | Self::CompactUncertain | Self::CompactRateLimited
        )
    }

    fn wording(self) -> &'static str {
        match self {
            Self::Explicit | Self::Compact | Self::CompactUncertain | Self::CompactRateLimited => {
                SAVE
            }
            Self::Update => UPDATED_SAVE,
            Self::Separate => SEPARATE_SAVE,
            Self::Ambiguous => AMBIGUOUS_SAVE,
        }
    }
}
const CIRCLE_NOTE: &str = r"Make a note about the circled **V\_1** label.";
const CIRCLE_SUBJECT: &str = r"the **V\_1** label";
const CIRCLE_ABOUT: &str = r"About: the \*\*V\\\_1\*\* label";
const CIRCLE_DRAFT: &str = concat!(
    "# Circled note\n\n",
    r"About: the \*\*V\\\_1\*\* label",
    "\n\nThe selected equation gives four."
);
const CIRCLE_DISPLAY: &str = concat!(
    "Circled note\n\n",
    r"About: the **V\_1** label",
    "\n\nThe selected equation gives four."
);
const REGION_TEXT: &str = "Selected equation: 24 / 6 = 4.";
const INITIAL_CIRCLED_SAVE: usize = 3;
const EDITED_CIRCLED_SAVE: usize = 4;
const EDITED_REGION_TEXT: &str = "Corrected equation: 30 / 6 = 5.";

#[derive(Clone, Copy, PartialEq, Eq)]
enum Circled {
    Selected,
    MissingOutline,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum RegionAction {
    Save,
    Update,
    Separate,
    Review,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(in crate::workflow) enum RegionShape {
    Left,
    LeftSubpixel,
    Right,
    Overlap,
    Missing,
    Competing,
}
impl RegionShape {
    pub(in crate::workflow) fn geometry(self) -> serde_json::Value {
        let polygon = |left, right| {
            serde_json::json!([
                [left, 100000],
                [right, 100000],
                [right, 900000],
                [left, 900000]
            ])
        };
        let polygons = match self {
            Self::Left => vec![polygon(100000, 500000)],
            Self::LeftSubpixel => vec![polygon(100001, 500000)],
            Self::Right => vec![polygon(650000, 950000)],
            Self::Overlap => vec![polygon(400000, 550000)],
            Self::Missing => return serde_json::Value::Null,
            Self::Competing => vec![polygon(100000, 500000), polygon(650000, 950000)],
        };
        serde_json::json!({"components":polygons})
    }
}

impl RegionAction {
    fn request(self) -> &'static str {
        match self {
            Self::Save => "Save a note about only the circled part.",
            Self::Update => "Save an updated note about the circled part.",
            Self::Separate => "Save a separate note about the circled part.",
            Self::Review => "Make a note about the circled part for me to review before saving.",
        }
    }

    fn subject(self) -> &'static str {
        match self {
            Self::Update => "equation in the selection",
            _ => "selected equation",
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Submission {
    Reader,
    Unclear,
    CurrentPage,
    PageVisual(PageVisual),
    BoundHistory,
    Circled(Circled),
    WholeNotebook,
    SaveNotebook(Save),
    SaveRegion(RegionAction, RegionShape, usize),
    Save(Save),
}

impl Submission {
    fn expects_writer_output(self) -> bool {
        matches!(
            self,
            Self::CurrentPage
                | Self::PageVisual(_)
                | Self::Circled(Circled::Selected)
                | Self::Save(_)
        )
    }

    fn save(self) -> Option<Save> {
        match self {
            Self::Save(save) => Some(save),
            _ => None,
        }
    }

    fn page_request(self) -> &'static str {
        match self {
            Self::PageVisual(case) => case.request(),
            Self::Save(save) => save.wording(),
            _ => NOTE,
        }
    }

    fn circled(self) -> Option<Circled> {
        match self {
            Self::Circled(region) => Some(region),
            _ => None,
        }
    }
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PageVisual {
    DrawingOnly,
    Mixed,
    LabelPrefix,
    Blank,
    Unreadable,
    InlineRequestEcho,
    MultilineRequestEcho,
}

const TRIANGLE: &str = "A triangle is drawn above a short horizontal line.";
const DRAWING_DRAFT: &str =
    "# Page note\n\nDepicted: A triangle is drawn above a short horizontal line.";
const MIXED_REQUEST: &str = "Make a note from this page about the Pump diagram.";
const MIXED_LABELS: &str = "Pump\nTank";
const MIXED_VISUAL: &str = "Two rectangles are arranged horizontally, with a right-pointing arrow from the rectangle labeled Pump to the rectangle labeled Tank.";
// Recorded model output from the installed Pump-to-Tank trial.
const MIXED_MARKDOWN: &str = "**Page 1**\n\nThe diagram labels two components: **Pump** and **Tank**.\n\nThe depicted layout shows them as two rectangles arranged horizontally, with a right-pointing arrow from Pump to Tank.";
const MIXED_DRAFT: &str = concat!(
    "# Pump Diagram\n\n",
    "**Page 1**\n\nThe diagram labels two components: **Pump** and **Tank**.\n\n",
    "The depicted layout shows them as two rectangles arranged horizontally, with a right-pointing arrow from Pump to Tank."
);
const MIXED_DISPLAY: &str = concat!(
    "Pump Diagram\n\n",
    "Page 1\n\nThe diagram labels two components: Pump and Tank.\n\n",
    "The depicted layout shows them as two rectangles arranged horizontally, with a right-pointing arrow from Pump to Tank."
);
const PREFIX_LABEL: &str = "Draft a notebook";
const PREFIX_DRAFT: &str = "# Page note\n\nThe page label is Draft a notebook.";

impl PageVisual {
    fn request(self) -> &'static str {
        match self {
            Self::Mixed => MIXED_REQUEST,
            Self::LabelPrefix | Self::InlineRequestEcho => "Draft a note",
            Self::MultilineRequestEcho => "Make a note from this page.\nKeep the two labels.",
            _ => NOTE,
        }
    }

    fn reply(self) -> (&'static str, &'static str, &'static str) {
        match self {
            Self::DrawingOnly => ("readable", "", TRIANGLE),
            Self::Mixed => ("readable", MIXED_LABELS, MIXED_VISUAL),
            Self::LabelPrefix => ("readable", PREFIX_LABEL, ""),
            Self::Blank => ("blank", "", ""),
            Self::Unreadable => ("unreadable", "", ""),
            Self::InlineRequestEcho => ("readable", "Pump: Draft a note; Tank", TRIANGLE),
            Self::MultilineRequestEcho => (
                "readable",
                "",
                "Make a note from this page.\n  Keep the two labels.",
            ),
        }
    }

    fn draft(self) -> Option<&'static str> {
        match self {
            Self::DrawingOnly => Some(DRAWING_DRAFT),
            Self::Mixed => Some(MIXED_DRAFT),
            Self::LabelPrefix => Some(PREFIX_DRAFT),
            _ => None,
        }
    }

    fn display_png(self) -> Result<Vec<u8>> {
        use image::{DynamicImage, ImageFormat, Rgb, RgbImage};
        use imageproc::drawing::draw_line_segment_mut;
        use std::io::Cursor;

        if self == Self::Mixed {
            return Ok(include_bytes!(
                "../../../../tests/fixtures/writer-current-page-labeled-diagram.png"
            )
            .to_vec());
        }
        if self == Self::LabelPrefix {
            return Ok(include_bytes!(
                "../../../../tests/fixtures/writer-current-page-label-prefix.png"
            )
            .to_vec());
        }
        let mut canvas = RgbImage::from_pixel(192, 128, Rgb([255; 3]));
        for x in (24..192).step_by(16) {
            draw_line_segment_mut(
                &mut canvas,
                (x as f32, 0.0),
                (x as f32, 127.0),
                Rgb([235; 3]),
            );
        }
        for y in (16..128).step_by(16) {
            draw_line_segment_mut(
                &mut canvas,
                (20.0, y as f32),
                (191.0, y as f32),
                Rgb([235; 3]),
            );
        }
        for x in 0..20 {
            for y in 0..128 {
                canvas.put_pixel(x, y, Rgb([205; 3]));
            }
        }
        let mut mark = |from, to| draw_line_segment_mut(&mut canvas, from, to, Rgb([0; 3]));
        // Synthetic submission marks remain visible on every displayed page.
        mark((34.0, 109.0), (49.0, 115.0));
        mark((49.0, 115.0), (85.0, 109.0));
        if self != Self::Blank {
            mark((65.0, 58.0), (90.0, 32.0));
            mark((90.0, 32.0), (119.0, 58.0));
            mark((119.0, 58.0), (65.0, 58.0));
            mark((73.0, 66.0), (112.0, 66.0));
        }
        let mut png = Cursor::new(Vec::new());
        DynamicImage::ImageRgb8(canvas).write_to(&mut png, ImageFormat::Png)?;
        Ok(png.into_inner())
    }
}

const QUESTION: &str = "What's this?";
const PAGE_TEXT: &str = "24 / 6 = 4. This is the rest of the page.";
const DRAFT: &str = "# Page note\n\nThe page records an equation and its result.";
const UNPUBLISHED: &str = "A short generated draft with no completed placement.";
const SAVED_ANSWER: &str = "The answer to the original question is four.";

fn draft_at_export_display_boundary() -> String {
    use crate::{
        conversation_layout::CONVERSATION_TITLE, workflow::resident_output::format_exchange,
    };

    let prefix = format_exchange(SAVE, format_args!("{SAVED}\n\nPage note\n\n"));
    let body = "x".repeat(513 - (CONVERSATION_TITLE.len() + 2) - prefix.len());
    format!("# Page note\n\n{body}")
}

const GUIDE_TEXT: &str = "Keep the equations.";
const OTHER_PAGE_NOTE: &str = "△ Keep scratch notes.";

#[derive(Clone, Copy)]
enum GuidanceMark {
    Inscribed,
    DocumentHandwriting,
    DocumentPrint,
    Delta,
    Nabla,
    Circle,
    Diagram,
    Ambiguous,
}

impl GuidanceMark {
    fn writer_text(self) -> Option<&'static str> {
        matches!(self, Self::Inscribed | Self::DocumentHandwriting).then_some(GUIDE_TEXT)
    }

    fn recognition(self) -> serde_json::Value {
        let marker = match self {
            Self::Inscribed | Self::DocumentHandwriting | Self::DocumentPrint => {
                "inscribed-triangle"
            }
            Self::Delta => "delta",
            Self::Nabla => "nabla",
            Self::Circle => "circle",
            Self::Diagram => "diagram",
            Self::Ambiguous => "uncertain",
        };
        let origin = if matches!(self, Self::DocumentPrint) {
            "printed"
        } else {
            "handwriting"
        };
        serde_json::json!({"marker":marker,"origin":origin,"text":GUIDE_TEXT})
    }

    fn image(self) -> Result<Vec<u8>> {
        use image::{DynamicImage, ImageFormat, Rgb, RgbImage};
        use imageproc::drawing::draw_line_segment_mut;
        let mut canvas = RgbImage::from_pixel(192, 128, Rgb([255; 3]));
        if matches!(self, Self::DocumentHandwriting | Self::DocumentPrint) {
            // Four uniformly aligned rules represent the printed document layer.
            for y in [10, 18, 26, 34] {
                draw_line_segment_mut(&mut canvas, (7., y as f32), (92., y as f32), Rgb([86; 3]));
            }
        }
        let marker_color = if matches!(self, Self::DocumentHandwriting) {
            [37, 76, 129]
        } else {
            [0; 3]
        };
        let mut ink = |from, to| draw_line_segment_mut(&mut canvas, from, to, Rgb(marker_color));
        // A separate selected equation and the ordinary draft command.
        for (a, b) in [
            ((29., 31.), (37., 31.)),
            ((34., 31.), (34., 38.)),
            ((28., 53.), (61., 53.)),
            ((30., 55.), (60., 55.)),
            ((113., 93.), (121., 92.)),
            ((117., 92.), (117., 99.)),
            ((125., 94.), (132., 99.)),
            ((132., 99.), (136., 93.)),
        ] {
            ink(a, b);
        }
        let outline = [
            (147., 21.),
            (155., 23.),
            (162., 31.),
            (162., 40.),
            (158., 46.),
            (150., 50.),
            (141., 48.),
            (134., 44.),
            (132., 37.),
            (134., 29.),
            (139., 23.),
            (147., 21.),
        ];
        if matches!(
            self,
            Self::Inscribed
                | Self::DocumentHandwriting
                | Self::DocumentPrint
                | Self::Circle
                | Self::Diagram
                | Self::Ambiguous
        ) {
            for pair in outline.windows(2) {
                ink(pair[0], pair[1]);
            }
        }
        let corners = match self {
            Self::Inscribed | Self::DocumentHandwriting | Self::DocumentPrint => {
                Some([(147., 21.), (158., 46.), (134., 44.)])
            }
            Self::Ambiguous => Some([(147., 21.), (158., 46.), (138., 40.)]),
            Self::Diagram => Some([(146., 28.), (154., 41.), (140., 41.)]),
            Self::Delta => Some([(147., 21.), (158., 46.), (134., 44.)]),
            Self::Nabla => Some([(147., 46.), (158., 21.), (134., 21.)]),
            Self::Circle => None,
        };
        if let Some([a, b, c]) = corners {
            for (from, to) in [(a, b), (b, c), (c, a)] {
                ink(from, to);
            }
        }
        // A few irregular handwriting strokes represent the associated line.
        for x in [120., 128., 135., 145., 152., 165., 172.] {
            ink((x, 64.), (x + 2., 73.));
            ink((x + 2., 73.), (x + 5., 67.));
        }
        let mut png = std::io::Cursor::new(Vec::new());
        DynamicImage::ImageRgb8(canvas).write_to(&mut png, ImageFormat::Png)?;
        Ok(png.into_inner())
    }
}
struct SubmissionModel {
    reference: Option<String>,
    guidance: Option<GuidanceMark>,
    submission: Submission,
    last_visible_text: Option<String>,
    expect_reopened_history: bool,
    steps: Rc<Cell<usize>>,
    source: Rc<RefCell<Option<String>>>,
    images: Vec<String>,
    text: Vec<String>,
}

pub(in crate::workflow) fn diagram_draft_model(
    png: &[u8],
    readable: bool,
    expect_reopened_history: bool,
) -> (impl crate::LLMEngine, &'static str, Option<&'static str>) {
    // The caller already routed this request. Start at displayed-page recognition.
    let case = if readable {
        PageVisual::Mixed
    } else {
        PageVisual::Unreadable
    };
    let mut model = routed_draft_model(png, Submission::PageVisual(case));
    model.expect_reopened_history = expect_reopened_history;
    (model, case.request(), case.draft())
}

pub(in crate::workflow) fn circled_draft_model(
    png: &[u8],
    save_now: bool,
) -> (impl crate::LLMEngine, &'static str) {
    let action = if save_now {
        RegionAction::Save
    } else {
        RegionAction::Review
    };
    (
        routed_draft_model(
            png,
            Submission::SaveRegion(action, RegionShape::Left, INITIAL_CIRCLED_SAVE),
        ),
        action.request(),
    )
}

pub(in crate::workflow) fn reviewed_circled_draft_model(
    png: &[u8],
    shape: RegionShape,
) -> (impl crate::LLMEngine, &'static str) {
    let action = RegionAction::Review;
    (
        routed_draft_model(
            png,
            Submission::SaveRegion(action, shape, EDITED_CIRCLED_SAVE + 1),
        ),
        action.request(),
    )
}

pub(in crate::workflow) fn current_page_save_model(
    png: &[u8],
) -> (impl crate::LLMEngine, &'static str, &'static str) {
    (
        routed_draft_model(png, Submission::Save(Save::Explicit)),
        SAVE,
        DRAFT,
    )
}

fn routed_draft_model(png: &[u8], submission: Submission) -> SubmissionModel {
    SubmissionModel {
        reference: None,
        guidance: None,
        submission,
        last_visible_text: None,
        expect_reopened_history: false,
        steps: Rc::new(Cell::new(1)),
        source: Rc::new(RefCell::new(Some(STANDARD.encode(png)))),
        images: vec![],
        text: vec![],
    }
}

impl crate::LLMEngine for SubmissionModel {
    fn guarded_timeout(&self) -> Option<Duration> {
        Some(Duration::from_secs(2))
    }

    fn execute_with_handoff(
        &mut self,
        progress: &mut dyn FnMut() -> Result<()>,
        handoff: &mut crate::llm::ModelHandoff<'_>,
    ) -> Result<String> {
        progress()?;
        let mut result = None;
        handoff(&mut || {
            result = Some(self.execute());
            Ok(())
        })?;
        result.context("Shared submission never reached the model")?
    }

    fn add_text_content(&mut self, text: &str) {
        self.text.push(text.to_owned());
    }

    fn add_image_content(&mut self, image: &str) {
        self.images.push(image.to_owned());
    }

    fn clear_content(&mut self) {
        self.images.clear();
        self.text.clear();
    }

    fn execute(&mut self) -> Result<String> {
        let step = self.steps.get();
        if let Some(mark) = self.guidance {
            if step == 1 {
                let parts = self.text.join("\n");
                assert_eq!(
                    parts.contains("marked_writer_guidance"),
                    mark.writer_text().is_some()
                );
                if mark.writer_text().is_some() {
                    assert!(parts.contains(GUIDE_TEXT));
                }
                if matches!(self.submission, Submission::SaveNotebook(_)) {
                    let manifest = self
                        .text
                        .iter()
                        .filter_map(|part| serde_json::from_str::<serde_json::Value>(part).ok())
                        .find(|value| value["protocol"] == "writer-notebook-page-evidence-v1")
                        .context("missing ordered notebook manifest")?;
                    assert_eq!(
                        manifest["marked_writer_guidance"],
                        serde_json::json!({"page": 1, "text": GUIDE_TEXT})
                    );
                }
            } else if step >= 2 {
                let payload: serde_json::Value = serde_json::from_str(self.text.last().unwrap())?;
                assert_eq!(
                    payload["explicit_guidance"],
                    serde_json::json!(mark.writer_text())
                );
                let source = if matches!(self.submission, Submission::SaveNotebook(_)) {
                    let chunk = payload["chunk"].to_string();
                    if step == 2 {
                        assert!(chunk.contains(OTHER_PAGE_NOTE));
                    }
                    chunk
                } else {
                    payload["source_units"].to_string()
                };
                if mark.writer_text().is_some() {
                    assert!(!source.contains(GUIDE_TEXT));
                } else {
                    assert!(source.contains(GUIDE_TEXT));
                }
            }
        }
        if let Some(reference) = &self.reference {
            if step < 2 {
                let [example, target] = self.images.as_slice() else {
                    panic!("expected one confirmed example followed by the source");
                };
                assert_eq!(example, reference);
                assert_ne!(example, target);
                let descriptor: serde_json::Value = serde_json::from_str(&self.text[2])?;
                assert_eq!(descriptor["kind"], "confirmed-example");
                assert_eq!(descriptor["corrected_text"], "Reference handwriting only");
            } else {
                assert!(!self.text.join("\n").contains("Reference handwriting only"));
            }
        }
        let reply = self.scripted_reply()?;
        if let Some(mark) = self.guidance {
            if step == 0 {
                assert!(self.text[0].contains("three separate vertices all clearly meet"));
                assert_eq!(STANDARD.decode(&self.images[0])?, mark.image()?);
                let mut response: serde_json::Value = serde_json::from_str(&reply)?;
                response["guidance"] = mark.recognition();
                return Ok(response.to_string());
            }
            if step == 1 && mark.writer_text().is_none() {
                let mut response: serde_json::Value = serde_json::from_str(&reply)?;
                response["pages"][0]["writing"] = format!("{PAGE_TEXT} {GUIDE_TEXT}").into();
                return Ok(response.to_string());
            }
            if step == 1 && matches!(self.submission, Submission::SaveNotebook(_)) {
                let mut response: serde_json::Value = serde_json::from_str(&reply)?;
                response["pages"][1]["writing"] = format!("Last page. {OTHER_PAGE_NOTE}").into();
                return Ok(response.to_string());
            }
        }
        Ok(reply)
    }
}

impl SubmissionModel {
    fn scripted_reply(&mut self) -> Result<String> {
        let step = self.steps.get();
        self.steps.set(step + 1);
        if let Submission::SaveRegion(action, shape, revision) = self.submission {
            let edited = revision == EDITED_CIRCLED_SAVE;
            let transcription = if edited {
                EDITED_REGION_TEXT
            } else {
                REGION_TEXT
            };
            return match step {
                0 => {
                    assert_eq!(self.images.len(), 1);
                    assert!(self.text[0].contains("writer-export-circled"));
                    assert!(self.text[0].contains("highlight needs no surrounding circle"));
                    assert!(self.text[0].contains("Ignore printed shading"));
                    assert!(self.text[0].contains("before it is saved"));
                    *self.source.borrow_mut() = Some(self.images[0].clone());
                    let target = serde_json::json!({
                        "subject": action.subject(),
                        "geometry": shape.geometry(),
                        "understanding": {"status":"interpreted"},
                    });
                    let response = if action == RegionAction::Review {
                        serde_json::json!({
                            "intent":"writer-circled", "request":action.request(), "target":target
                        })
                    } else {
                        serde_json::json!({
                            "intent":"writer-export-circled", "request":action.request(), "target":target,
                            "separate_note":action == RegionAction::Separate
                        })
                    };
                    Ok(response.to_string())
                }
                1 => {
                    let original = image::load_from_memory(
                        &STANDARD.decode(self.source.borrow().as_deref().unwrap())?,
                    )?
                    .to_rgb8();
                    let [masked] = self.images.as_slice() else {
                        panic!("expected only the masked region")
                    };
                    let masked = image::load_from_memory(&STANDARD.decode(masked)?)?.to_rgb8();
                    let (inside, outside) = match shape {
                        RegionShape::Left | RegionShape::LeftSubpixel => (32, 150),
                        RegionShape::Right => (150, 32),
                        RegionShape::Overlap => (87, 150),
                        _ => panic!("ambiguous export reached recognition"),
                    };
                    assert_eq!(masked.get_pixel(inside, 32), original.get_pixel(inside, 32));
                    assert_eq!(masked.get_pixel(outside, 32).0, [255, 255, 255]);
                    assert_eq!(original.get_pixel(32, 32).0 == [255, 0, 240], edited);
                    Ok(serde_json::json!({"pages":[{"page":1,"status":"transcribed","text":transcription}]}).to_string())
                }
                2 => {
                    assert!(self.images.is_empty());
                    let input: serde_json::Value = serde_json::from_str(self.text.last().unwrap())?;
                    assert_eq!(input["request"], action.request());
                    assert_eq!(input["source_units"][0]["text"], transcription);
                    assert_eq!(
                        input["source_provenance"]["region"]["about"],
                        format!("About: {}", action.subject())
                    );
                    let body = if edited || revision == INITIAL_CIRCLED_SAVE {
                        transcription.to_owned()
                    } else {
                        format!("Regional draft revision {revision}.")
                    };
                    Ok(format!("# Circled note\n\n{body}"))
                }
                _ => panic!("unexpected circled Writer stage"),
            };
        }
        if let Submission::SaveNotebook(save) = self.submission {
            let request = if save == Save::Separate {
                SEPARATE_NOTEBOOK
            } else {
                SAVE_NOTEBOOK
            };
            return match step {
                0 => {
                    assert_eq!(self.images.len(), 1);
                    assert!(self.text[0].contains("writer-export-whole-notebook"));
                    Ok(serde_json::json!({
                        "intent": "writer-export-whole-notebook",
                        "request": request,
                        "separate_note": save == Save::Separate,
                    })
                    .to_string())
                }
                1 => {
                    assert_eq!(self.images.len(), 2);
                    assert!(self
                        .text
                        .iter()
                        .any(|text| text.contains("writer-notebook-page-evidence-v1")));
                    Ok(serde_json::json!({
                        "pages": [
                            {"page":1,"status":"readable","writing":"First page.","visual_observation":""},
                            {"page":2,"status":"readable","writing":"Last page.","visual_observation":""}
                        ]
                    })
                    .to_string())
                }
                2 => {
                    assert!(self.images.is_empty());
                    let prompt = self.text.join("\n");
                    assert!(prompt.contains("First page."));
                    assert!(prompt.contains("Last page."));
                    Ok("The notebook records examples on both original pages.".into())
                }
                3 => {
                    assert!(self.images.is_empty());
                    Ok(complete_notebook_draft(
                        self.last_visible_text.as_deref().unwrap(),
                    ))
                }
                _ => panic!("unexpected whole-notebook Writer stage"),
            };
        }
        match (step, self.submission.expects_writer_output()) {
            (0, writer) => {
                let [image] = &self.images[usize::from(self.reference.is_some())..] else {
                    panic!("expected exactly one original page at intent intake");
                };
                assert!(self.text[0].contains("circled or highlighted"));
                assert!(STANDARD.decode(image)?.starts_with(b"\x89PNG"));
                *self.source.borrow_mut() = Some(image.clone());
                if let Some(latest) = &self.last_visible_text {
                    assert_eq!(self.text.len(), 2);
                    let history: Vec<(u64, Role, Mode, String)> =
                        serde_json::from_str(&self.text[1])?;
                    assert_eq!(history.len(), 6);
                    assert_eq!(history[0].3, "Prior question 3");
                    assert_eq!(&history[4].3, latest);
                    assert_eq!(history[5].1, Role::Assistant);
                    assert_eq!(history[5].2, Mode::Reader);
                    assert_eq!(history[5].3, SAVED_ANSWER);
                    assert!(!history.iter().any(|turn| turn.3 == UNPUBLISHED));
                    assert!(!history.iter().any(|turn| turn.3 == "Other page's answer"));
                    return Ok(r#"{"intent":"unresolved"}"#.into());
                }
                if self.expect_reopened_history {
                    assert_eq!(self.text.len(), 2);
                    let history: Vec<(u64, Role, Mode, String)> =
                        serde_json::from_str(&self.text[1])?;
                    let [question, answer] = history.as_slice() else {
                        panic!("expected the previous exchange, found {history:?}");
                    };
                    assert_eq!(
                        (&question.1, &question.2, question.3.as_str()),
                        (&Role::User, &Mode::Reader, "Earlier question")
                    );
                    assert_eq!(
                        (&answer.1, &answer.2, answer.3.as_str()),
                        (&Role::Assistant, &Mode::Reader, "Earlier answer")
                    );
                } else {
                    let parts = if self.reference.is_some() { 4 } else { 1 };
                    assert_eq!(self.text.len(), parts, "fresh notebook has no history part");
                }
                if self.submission == Submission::Unclear {
                    return Ok(r#"{"intent":"unresolved"}"#.into());
                }
                if self.submission == Submission::WholeNotebook {
                    return Ok(serde_json::json!({
                        "intent": "writer-whole-notebook",
                        "request": "Make a note from my whole notebook.",
                    })
                    .to_string());
                }
                if let Some(circled) = self.submission.circled() {
                    let target = match circled {
                        Circled::Selected => serde_json::json!({
                            "subject": CIRCLE_SUBJECT,
                            "geometry": {"components": [[[100000,100000],[500000,100000],[500000,900000],[100000,900000]]]},
                            "understanding": {"status": "interpreted"}
                        }),
                        Circled::MissingOutline => serde_json::json!({
                            "subject": "selected equation", "geometry": null,
                            "understanding": {"status": "uncertain", "reason": "No closed outline"}
                        }),
                    };
                    return Ok(serde_json::json!({
                        "intent": "writer-circled", "request": CIRCLE_NOTE, "target": target,
                    })
                    .to_string());
                }
                if let Some(save) = self.submission.save() {
                    let intent = if save == Save::Ambiguous {
                        serde_json::json!({"intent":"clarify-export","request":save.wording()})
                    } else {
                        serde_json::json!({"intent":"writer-export-current-page","request":save.wording(),"separate_note":save == Save::Separate})
                    };
                    return Ok(intent.to_string());
                }
                if writer {
                    Ok(
                        serde_json::json!({"intent":"writer-current-page","request":self.submission.page_request()})
                            .to_string(),
                    )
                } else {
                    Ok(r#"{"intent":"reader"}"#.into())
                }
            }
            (1, true) if self.submission == Submission::Circled(Circled::Selected) => {
                let original = image::load_from_memory(
                    &STANDARD.decode(self.source.borrow().as_deref().unwrap())?,
                )?
                .to_rgb8();
                let [masked] = self.images.as_slice() else {
                    panic!("expected only the masked source")
                };
                let masked = image::load_from_memory(&STANDARD.decode(masked)?)?.to_rgb8();
                assert_eq!(masked.dimensions(), original.dimensions());
                assert_eq!(masked.get_pixel(32, 32), original.get_pixel(32, 32));
                let (x, y) = if self.guidance.is_some() {
                    (147, 21)
                } else {
                    (150, 30)
                };
                assert_ne!(original.get_pixel(x, y).0, [255, 255, 255]);
                assert_eq!(masked.get_pixel(x, y).0, [255, 255, 255]);
                Ok(serde_json::json!({"pages":[{"page":1,"status":"transcribed","text":REGION_TEXT}]}).to_string())
            }
            (1, true) => {
                assert_eq!(
                    &self.images[usize::from(self.reference.is_some())..],
                    &[self.source.borrow().clone().unwrap()]
                );
                let manifest: serde_json::Value =
                    serde_json::from_str(&self.text[self.text.len() - 2])?;
                assert_eq!(manifest["protocol"], "writer-notebook-page-evidence-v1");
                let request = self.submission.page_request();
                assert_eq!(manifest["submission_request"], request);
                assert!(self.text[0].contains("Ignore application controls"));
                assert!(self.text[0].contains("paper templates"));
                assert!(self.text[0].contains("Exclude that occurrence of the instruction"));
                assert!(self.text[0].contains("Keep matching words elsewhere in the source"));
                assert!(self.text[0].contains("no source content after the exclusions above"));
                let (status, writing, visual_observation) = match self.submission {
                    Submission::PageVisual(case) => case.reply(),
                    _ => ("readable", PAGE_TEXT, ""),
                };
                Ok(serde_json::json!({"pages":[{"page":1,"status":status,"writing":writing,"visual_observation":visual_observation}]}).to_string())
            }
            (2, true) => {
                assert!(self.images.is_empty());
                let input = serde_json::from_str::<serde_json::Value>(self.text.last().unwrap())?;
                if self.submission == Submission::Circled(Circled::Selected) {
                    assert_eq!(input["request"], CIRCLE_NOTE);
                    assert_eq!(input["history"], serde_json::json!([]));
                    assert_eq!(input["source_units"][0]["text"], REGION_TEXT);
                    assert_eq!(input["source_provenance"]["region"]["about"], CIRCLE_ABOUT);
                    Ok("# Circled note\n\nThe selected equation gives four.".into())
                } else {
                    assert_eq!(input["request"], self.submission.page_request());
                    if let Submission::PageVisual(case) = self.submission {
                        if self.expect_reopened_history {
                            let prior = input["history"]
                                .as_array()
                                .unwrap()
                                .iter()
                                .find(|turn| turn["text"] == case.request())
                                .context("missing earlier handwritten note request")?;
                            assert_eq!(prior["input"], "handwriting");
                            assert!(self
                                .text
                                .iter()
                                .any(|part| part.contains("latest explicit user correction")));
                        }
                        assert_eq!(
                            input["source_provenance"]["selection"],
                            serde_json::json!({"scope":"page","page":1})
                        );
                        assert!(input["source_provenance"]["coverage"]
                            .as_str()
                            .unwrap()
                            .contains("one displayed source page"));
                        let units = input["source_units"].as_array().unwrap();
                        if case == PageVisual::LabelPrefix {
                            assert_eq!(
                                units,
                                &[serde_json::json!({"page":1,"section":null,"text":PREFIX_LABEL})]
                            );
                            return Ok(PREFIX_DRAFT.into());
                        }
                        assert!(self.text.iter().any(|part| {
                            part.contains("model-visual-observation")
                                && part.contains("separately from transcribed writing")
                        }));
                        assert_eq!(units.len(), if case == PageVisual::Mixed { 2 } else { 1 });
                        if case == PageVisual::Mixed {
                            assert_eq!(
                                units[0],
                                serde_json::json!({"page":1,"section":null,"text":MIXED_LABELS})
                            );
                        }
                        assert_eq!(
                            units.last().unwrap(),
                            &serde_json::json!({"page":1,"section":"model-visual-observation","text":case.reply().2})
                        );
                        return Ok(case.draft().expect("refused pages cannot generate").into());
                    }
                    let expected = match self.guidance {
                        Some(mark) if mark.writer_text().is_none() => {
                            format!("{PAGE_TEXT} {GUIDE_TEXT}")
                        }
                        _ => PAGE_TEXT.to_owned(),
                    };
                    assert_eq!(input["source_units"][0]["text"], expected);
                    match self.submission.save() {
                        Some(Save::Update) => Ok("# Page note\n\nThe page computes four from twenty-four divided by six.".into()),
                        Some(save) if save.compact() => Ok(draft_at_export_display_boundary()),
                        _ => Ok(DRAFT.into()),
                    }
                }
            }
            (1, false) => {
                assert!(!self.images.is_empty());
                let intent = serde_json::json!({"version":1,"intent":"no-restriction"});
                Ok(format!(
                    "QUESTION: {QUESTION}\nQUESTION_BOX: 130,35,200,50\nSELECTION_CENTER: 385,230\nSELECTION_SUBJECT: 24 / 6\nREQUEST_WEB_JSON: {intent}\n---\nANSWER: Deferred"
                ))
            }
            (2, false) => Ok(serde_json::json!({
                "version": 1,
                "transcription": "What’s this?",
                "request_web": {"version":1,"intent":"no-restriction"}
            })
            .to_string()),
            (3, false) => Ok(serde_json::json!({
                "status":"answered","text":"Four.","citations":[]
            })
            .to_string()),
            _ => panic!("unexpected extra submission or export"),
        }
    }
}

fn seed_history(
    ledger: &Ledger,
    runtime: &RuntimeIdentity,
    document: ConversationId,
    page: ConversationId,
) -> Result<String> {
    let conversation = ConversationId::new_v4();
    ledger.create(conversation, ConversationId::new_v4(), 1)?;
    let latest = "Prior context: two  spaces, exact words, and a paragraph.\n\n".repeat(50);
    assert!(latest.len() > 2048);
    let earlier = (0..7).map(|index| {
        (
            Role::User,
            Mode::Reader,
            Outcome::Interpreted,
            format!("Prior question {index}"),
        )
    });
    let recent = [
        (
            Role::User,
            Mode::Reader,
            Outcome::Interpreted,
            latest.clone(),
        ),
        (
            Role::Assistant,
            Mode::Reader,
            Outcome::AwaitingPage {
                document,
                page,
                prewrite: None,
            },
            SAVED_ANSWER.to_owned(),
        ),
        (
            Role::Assistant,
            Mode::Reader,
            Outcome::AwaitingPage {
                document,
                page: ConversationId::new_v4(),
                prewrite: None,
            },
            "Other page's answer".to_owned(),
        ),
        (
            Role::Assistant,
            Mode::Writer,
            Outcome::Generated,
            UNPUBLISHED.to_owned(),
        ),
    ];
    for (role, mode, outcome, text) in earlier.chain(recent) {
        ledger.append(
            ConversationId::new_v4(),
            ledger.expected(Namespace::Conversation, conversation)?,
            Turn {
                id: ConversationId::new_v4(),
                conversation,
                exchange: ConversationId::new_v4(),
                sequence: 0,
                role,
                mode,
                outcome,
                text: Some(text),
                sources: vec![],
                correction_of: None,
                created_ms: 2,
                updated_ms: 2,
                completion: None,
            },
            vec![],
        )?;
    }
    let hex = |bytes: [u8; 32]| {
        bytes
            .into_iter()
            .map(|byte| format!("{byte:02x}"))
            .collect::<String>()
    };
    let operation = ConversationId::new_v4();
    ledger.bind(
        operation,
        ledger.expected(Namespace::Conversation, conversation)?,
        ExpectedHeads::default(),
        BindingReceipt {
            operation,
            conversation,
            request_fingerprint: "shared-submission".into(),
            adapter_fingerprint: hex(runtime.adapter_sha256),
            source: SourceObservation {
                document,
                page,
                session: "shared-submission-session".into(),
                visit: "shared-submission-visit".into(),
                content_revision: None,
                order_revision: None,
                capability_revision: hex(runtime.profile_sha256),
                evidence_procedure: "shared-submission-fixture".into(),
            },
            intended_target: Some(page),
            observed_document: document,
            observed_page: page,
            expected_order: vec![page],
            observed_order: vec![page],
            persisted_revision: "shared-submission-binding".into(),
            observed_ms: 3,
            evidence_origin: "installed-native-guarded-v1".into(),
            acquisition: BindingAcquisition::ExistingCurrent,
        },
    )?;
    Ok(latest)
}

#[test]
fn installed_circled_save_keeps_an_exact_region_association() -> Result<()> {
    use RegionAction::{Review, Save, Separate, Update};
    use RegionShape::{Competing, Left, Missing, Overlap, Right};

    let base = std::env::temp_dir().join(format!("region-save-{}", ConversationId::new_v4()));
    let config: crate::config::Config = serde_json::from_value(serde_json::json!({
        "paths": StorePaths {
            data: base.join("data"),
            cache: base.join("cache"),
            credentials: base.join("credentials"),
        },
        "product_settings": {
            "reader_enabled": true,
            "writer_enabled": true,
            "export_destination": "mem",
        }
    }))?;
    let store = crate::reader_runtime::ordinary_store(&config, None)
        .map_err(|report| report.into_ordinary_startup_error())?;
    let ledger = Ledger::new(store.clone());
    let mut dispatch =
        Dispatch::local(&config, &ledger)?.with_regional_writer_model("fixture".into());
    let destination = Arc::new(crate::writer_flow::tests::Destination::default());
    dispatch.test_note_destination = Some(destination.clone());
    let document = ConversationId::new_v4();
    let page = ConversationId::new_v4();
    let mut primary = None;
    let mut initial_proof = None;

    let attempts = [
        (Save, Missing, 0, 0),
        (Save, Competing, 0, 0),
        (Review, Left, 0, 0),
        (Save, Left, 1, 1),
        (Update, RegionShape::LeftSubpixel, 2, 1),
        (Save, Right, 3, 2),
        (Save, Overlap, 3, 2),
        (Separate, Left, 4, 3),
        (Update, Left, 5, 3),
        (Save, Left, 5, 3),
        (Update, Right, 6, 3),
    ];
    for (index, (action, shape, writes, notes)) in attempts.into_iter().enumerate() {
        let displayed = index + 1 == attempts.len();
        let mode = if displayed {
            "reconnect-source-handoff-writer-insert"
        } else {
            "reconnect-source-handoff-text-refusal"
        };
        let (mut workflow, events, _notify) =
            workflow_with_store(mode, vec![], Duration::ZERO, &store);
        let native = Fixture::new();
        native.declare_source(document, page);
        if index == EDITED_CIRCLED_SAVE {
            native.declare_edited_selection();
        }
        let runtime = native.start_with_store(store.clone(), mode, Duration::from_secs(10))?;
        let owner = workflow.resident_source.as_mut().unwrap();
        owner.selection = InstalledReaderSelection::fixture_for_installed_output(
            &base.join(format!("profile-{index}")),
            runtime.identity(),
        )?;
        owner.session = Some(Box::new(OwnedSession {
            runtime,
            _fixture: native,
            events: events.clone(),
            delivery_fault: false,
            observe_file_change: None,
            writer_slot: None,
            writer_slot_fault: false,
            refinement_slot: None,
        }));
        let written = Rc::new(RefCell::new(Vec::new()));
        workflow.device = Box::new(
            RefusingBackend::with_resident_releases(vec![released(Instant::now())])
                .with_test_output(Box::new(RecognitionProbe {
                    confirmed_source: displayed,
                    refuse_writer_text: !displayed,
                    insertion_source: displayed.then_some(page),
                    rendered_text: Some(written.clone()),
                    ..RecognitionProbe::default()
                })),
        );
        let steps = Rc::new(Cell::new(0));
        let model = SubmissionModel {
            reference: None,
            guidance: None,
            submission: Submission::SaveRegion(action, shape, index),
            last_visible_text: None,
            expect_reopened_history: false,
            steps: steps.clone(),
            source: Rc::new(RefCell::new(None)),
            images: vec![],
            text: vec![],
        };
        if index == 8 {
            destination.lose_next_ack();
        }
        let before = destination.counts();
        assert!(workflow.wait_for_idle_batch(None, Some(&config))?);
        let mut service = Orchestrator::new(workflow, model, Ledger::new(store.clone()));
        let result = service.run_iteration_with_trigger(false, Some(&dispatch), Some(&config));
        if matches!(shape, Missing | Competing) {
            result?;
            assert_eq!(steps.get(), 1);
            assert_eq!(destination.counts(), before);
        } else if displayed {
            result?;
            assert_eq!(
                written.borrow().as_slice(),
                &[crate::workflow::resident_output::format_exchange(
                    action.request(),
                    format!(
                        "{SAVED}\n\nCircled note\n\nAbout: {}\n\nRegional draft revision {index}.",
                        action.subject()
                    ),
                )]
            );
        } else {
            let refusal = result.unwrap_err();
            assert!(
                refusal.to_string().contains("Writer draft cannot be typed"),
                "{refusal:#}"
            );
            assert_eq!(steps.get(), 3);
            assert!(written.borrow().is_empty());
        }
        assert_eq!(events.borrow().contains(&"insert"), displayed);
        assert_eq!(destination.counts().2, writes);
        assert_eq!(destination.remote_note_count(), notes);
        if matches!(index, 6 | 9) {
            assert_eq!(destination.counts(), before);
        }
        let exports =
            store.snapshot_heads_matching(&[Namespace::ExportAssociation], 8, |_| true)?;
        assert_eq!(exports.len(), notes);
        for export in exports {
            let Record::Export(export) = Ledger::decode(&export)? else {
                anyhow::bail!("expected circled association");
            };
            assert!(export.source_scope.starts_with(&format!(
                "normalized-document:{document}:installed-region:{page}:",
            )));
            if index == INITIAL_CIRCLED_SAVE {
                primary = Some((export.id, export.native_note.clone()));
            }
            if primary.as_ref().is_some_and(|(id, _)| *id == export.id) {
                assert_eq!(primary.as_ref().unwrap().1, export.native_note);
                if matches!(index, INITIAL_CIRCLED_SAVE | EDITED_CIRCLED_SAVE) {
                    let content = destination
                        .remote_note_content(export.native_note.as_deref().context("no remote ID")?)
                        .context("remote note absent")?;
                    if index == INITIAL_CIRCLED_SAVE {
                        assert!(content.contains(REGION_TEXT), "{content}");
                    } else {
                        assert!(content.contains(EDITED_REGION_TEXT), "{content}");
                        assert!(!content.contains(REGION_TEXT), "{content}");
                    }
                    let records = ledger.inspect(export.conversation, false)?;
                    let latest = records
                        .iter()
                        .filter_map(|record| match record {
                            Record::Turn(turn)
                                if turn.role == Role::Assistant
                                    && turn.outcome == Outcome::Generated =>
                            {
                                Some(turn)
                            }
                            _ => None,
                        })
                        .max_by_key(|turn| turn.sequence)
                        .context("no generated regional draft")?;
                    let source = store
                        .value(Namespace::Source, latest.sources[0])?
                        .context("no retained region")?;
                    let Record::RegionSource(source) = Ledger::decode(&source)? else {
                        anyhow::bail!("unexpected retained source");
                    };
                    let proof = source
                        .installed_region
                        .clone()
                        .context("no installed proof")?;
                    if index == INITIAL_CIRCLED_SAVE {
                        assert!(serde_json::to_value(&proof)?
                            .get("association_mask_sha256")
                            .is_none());
                        initial_proof = Some((proof, source.original.sha256, source.target));
                    } else {
                        let (prior, original, target) = initial_proof.as_ref().unwrap();
                        assert!(proof.same_footprint(prior));
                        assert_eq!(proof.id, prior.id);
                        assert_ne!(proof.mask_sha256, prior.mask_sha256);
                        assert_ne!(&source.original.sha256, original);
                        assert_ne!(&source.target, target);
                    }
                }
                assert_eq!(
                    export.outcome,
                    if index >= 8 {
                        Outcome::ReconcileRequired
                    } else {
                        Outcome::Completed
                    }
                );
            }
        }
    }
    drop((dispatch, ledger, store));
    std::fs::remove_dir_all(base)?;
    Ok(())
}

#[test]
fn installed_notebook_save_reuses_one_external_note_across_original_pages() -> Result<()> {
    check_installed_notebook_save(false, None)
}

#[test]
fn installed_ordinary_reader_leaves_archived_notebook_text_out_of_the_request() -> Result<()> {
    check_installed_notebook_save(true, None)
}

#[test]
fn installed_notebook_writer_guidance_is_scoped_to_the_request_page() -> Result<()> {
    check_installed_notebook_save(false, Some(GuidanceMark::Inscribed))
}

fn check_installed_notebook_save(
    check_reader_scope: bool,
    guidance: Option<GuidanceMark>,
) -> Result<()> {
    use std::{
        fs,
        io::Write,
        os::unix::fs::{DirBuilderExt, OpenOptionsExt},
    };

    let base = std::env::temp_dir().join(format!("notebook-save-{}", ConversationId::new_v4()));
    let root = base.join("xochitl");
    let templates = base.join("templates");
    let document = ConversationId::new_v4();
    let pages = [ConversationId::new_v4(), ConversationId::new_v4()];
    let saved_pages = root.join(document.to_string());
    for path in [&base, &root, &templates, &saved_pages] {
        fs::DirBuilder::new().mode(0o700).create(path)?;
    }
    let private_write = |path: PathBuf, bytes: &[u8]| -> Result<()> {
        fs::OpenOptions::new()
            .create_new(true)
            .write(true)
            .mode(0o600)
            .open(path)?
            .write_all(bytes)?;
        Ok(())
    };
    let rows: Vec<_> = pages
        .iter()
        .zip(["a", "b"])
        .map(|(page, idx)| {
            serde_json::json!({
                "id": page, "idx": {"value": idx}, "template": {"value": "Blank"},
            })
        })
        .collect();
    private_write(
        root.join(format!("{document}.content")),
        &serde_json::to_vec(&serde_json::json!({
            "fileType":"notebook", "formatVersion":2, "pageCount":2,
            "orientation":"portrait",
            "cPages":{"pages":rows,"lastOpened":{"value":pages[0]}},
        }))?,
    )?;
    private_write(
        templates.join("templates.json"),
        br#"{"templates":[{"filename":"Blank","name":"Blank"}]}"#,
    )?;
    // Built-in Blank has no companion artwork on firmware 3.29.
    let original_scene = include_bytes!("../../../../tests/fixtures/notebook-ink/pens-small.rm");
    let changed_scene = include_bytes!("../../../../tests/fixtures/native-history/applied.rm");
    for page in pages {
        private_write(saved_pages.join(format!("{page}.rm")), original_scene)?;
    }

    let config: crate::config::Config = serde_json::from_value(serde_json::json!({
        "paths": StorePaths {
            data: base.join("data"),
            cache: base.join("cache"),
            credentials: base.join("credentials"),
        },
        "product_settings": {
            "reader_enabled": true,
            "writer_enabled": true,
            "export_destination": "mem"
        }
    }))?;
    drop(Store::open(config.paths.clone())?);
    let store = Arc::new(Store::prepare_notebook(config.paths.clone())?);
    let ledger = Ledger::new(store.clone());
    let mut dispatch =
        Dispatch::local(&config, &ledger)?.with_regional_writer_model("fixture".into());
    let destination = Arc::new(crate::writer_flow::tests::Destination::default());
    dispatch.test_note_destination = Some(destination.clone());

    #[derive(Clone, Copy, PartialEq, Eq)]
    enum ResultPath {
        RefusedDisplay,
        LostAcknowledgment,
        ChangedOriginal,
        Displayed,
    }
    use ResultPath::*;

    for (index, (save, path, writes, notes)) in [
        (Save::Explicit, RefusedDisplay, 1, 1),
        (Save::Update, RefusedDisplay, 2, 1),
        (Save::Separate, RefusedDisplay, 3, 2),
        (Save::Explicit, LostAcknowledgment, 4, 2),
        (Save::Update, RefusedDisplay, 4, 2),
        (Save::Separate, ChangedOriginal, 4, 2),
        (Save::Separate, Displayed, 5, 3),
    ]
    .into_iter()
    .take(if guidance.is_some() { 1 } else { usize::MAX })
    .enumerate()
    {
        let mode = if path == Displayed {
            "reconnect-source-handoff-writer-insert"
        } else {
            "reconnect-source-handoff-text-refusal"
        };
        let (mut workflow, events, _notify) =
            workflow_with_store(mode, vec![], Duration::ZERO, &store);
        let native = Fixture::new();
        // The fixture can insert directly after the last original without navigating.
        let current = if path == Displayed {
            pages[1]
        } else {
            pages[index % 2]
        };
        native.declare_source(document, current);
        native.declare_source_order(&pages);
        if let Some(mark) = guidance {
            native.declare_displayed_writer_png(&mark.image()?);
        }
        let position = native.successor_position();
        let runtime = native.start_with_store(store.clone(), mode, Duration::from_secs(10))?;
        let owner = workflow.resident_source.as_mut().unwrap();
        owner.selection = InstalledReaderSelection::fixture_for_installed_output(
            &base.join(format!("profile-{index}")),
            runtime.identity(),
        )?;
        owner.session = Some(Box::new(OwnedSession {
            runtime,
            _fixture: native,
            events: events.clone(),
            delivery_fault: false,
            observe_file_change: None,
            writer_slot: None,
            writer_slot_fault: false,
            refinement_slot: None,
        }));
        let conversation = Rc::new(Cell::new(None));
        let written = Rc::new(RefCell::new(Vec::new()));
        workflow.device = Box::new(
            RefusingBackend::with_resident_releases(vec![released(Instant::now())])
                .with_test_output(Box::new(RecognitionProbe {
                    conversation: conversation.clone(),
                    confirmed_source: path == Displayed,
                    refuse_writer_text: matches!(path, RefusedDisplay | LostAcknowledgment),
                    insertion_source: (path == Displayed).then_some(current),
                    rendered_text: Some(written.clone()),
                    ..RecognitionProbe::default()
                })),
        );
        let steps = Rc::new(Cell::new(0));
        let revision = format!("Draft revision {}.", index + 1);
        let draft = complete_notebook_draft(&revision);
        let model = SubmissionModel {
            reference: None,
            guidance,
            submission: Submission::SaveNotebook(save),
            last_visible_text: Some(revision),
            expect_reopened_history: false,
            steps: steps.clone(),
            source: Rc::new(RefCell::new(None)),
            images: vec![],
            text: vec![],
        };
        let before = destination.counts();
        let off_screen = saved_pages.join(format!("{}.rm", pages[(index + 1) % 2]));
        if path == LostAcknowledgment {
            destination.lose_next_ack();
        }
        if path == ChangedOriginal {
            let off_screen = off_screen.clone();
            destination.on_next_discovery(move || {
                // Change a different original after the draft is saved, leaving
                // its identity and the native page order intact.
                fs::write(off_screen, changed_scene).unwrap();
            });
        }
        assert!(workflow.wait_for_idle_batch(None, Some(&config))?);
        let mut service = Orchestrator::new(workflow, model, Ledger::new(store.clone()));
        let result =
            super::original_pdf::saved_notebook::with_fixture_paths(&root, &templates, || {
                service.run_iteration_with_trigger(false, Some(&dispatch), Some(&config))
            });
        if path == Displayed {
            result?;
            let response = format!("{SAVED}\n\n{}", draft.strip_prefix("# ").unwrap());
            assert_eq!(
                written.borrow().as_slice(),
                &[crate::workflow::resident_output::format_exchange(
                    SEPARATE_NOTEBOOK,
                    response,
                )]
            );
        } else {
            let refusal = result.unwrap_err();
            if path == ChangedOriginal {
                assert_eq!(
                    refusal.to_string(),
                    "saved notebook changed before placement"
                );
                assert_eq!(destination.counts().1, before.1 + 1);
                assert_eq!(fs::read(&off_screen)?, changed_scene);
                fs::write(&off_screen, original_scene)?;
            } else {
                assert!(
                    refusal.to_string().contains("Writer draft cannot be typed"),
                    "{refusal:#}"
                );
            }
            assert!(written.borrow().is_empty());
        }
        let drafts = store.snapshot_heads_matching(&[Namespace::Conversation], 8, |entry| {
            entry.payload["record"]["text"].as_str() == Some(&draft)
        })?;
        let [head] = drafts.as_slice() else {
            anyhow::bail!("expected exactly one retained draft");
        };
        let Record::Turn(turn) = Ledger::decode(head)? else {
            anyhow::bail!("expected a retained Writer draft");
        };
        assert_eq!(turn.mode, Mode::Writer);
        assert_eq!(turn.outcome, Outcome::Generated);
        if matches!(path, ChangedOriginal | Displayed) {
            let correlation = crate::writer::stage(turn.exchange, "separate-whole-notebook-note");
            let export = ledger
                .export_association(turn.conversation, correlation)?
                .context("expected a journal entry for this draft's export")?;
            if path == Displayed {
                assert_eq!(conversation.get(), Some(turn.conversation));
                assert_eq!(export.outcome, Outcome::Completed);
                assert!(export.native_note.is_some());
            } else {
                assert_eq!(export.outcome, Outcome::Canceled);
                assert!(export.attempt.is_some_and(|attempt| attempt.no_send));
            }
        }
        assert_eq!(steps.get(), 4);
        assert!(!position.exists());
        assert_eq!(events.borrow().contains(&"insert"), path == Displayed);
        assert_eq!(destination.counts().2, writes);
        assert_eq!(destination.remote_note_count(), notes);
        if check_reader_scope {
            installed_reader_memory::check_ordinary_reader_with_archived_notebook(
                &store, &root, &templates, document, &pages,
            )?;
            break;
        }
    }
    fs::remove_dir_all(base)?;
    Ok(())
}

#[test]
fn installed_source_page_saves_reuse_the_note_after_placement_refusal() -> Result<()> {
    let base = std::env::temp_dir().join(format!("page-save-{}", ConversationId::new_v4()));
    let config: crate::config::Config = serde_json::from_value(serde_json::json!({
        "paths": StorePaths {
            data: base.join("data"),
            cache: base.join("cache"),
            credentials: base.join("credentials"),
        },
        "product_settings": {
            "reader_enabled": true,
            "writer_enabled": true,
            "export_destination": "mem"
        }
    }))?;
    let store = Arc::new(Store::open(config.paths.clone())?);
    let ledger = Ledger::new(store.clone());
    let mut dispatch =
        Dispatch::local(&config, &ledger)?.with_regional_writer_model("fixture".into());
    let destination = Arc::new(crate::writer_flow::tests::Destination::default());
    dispatch.test_note_destination = Some(destination.clone());
    let document = ConversationId::new_v4();
    let page = ConversationId::new_v4();
    let mut primary = None;
    let mut conversation = None;

    for (index, (save, writes, notes)) in [
        (Save::Explicit, 1, 1),
        (Save::Update, 2, 1),
        (Save::Separate, 3, 2),
        (Save::Explicit, 4, 2),
        (Save::Update, 4, 2),
    ]
    .into_iter()
    .enumerate()
    {
        let mode = "reconnect-source-handoff-text-refusal";
        let (mut workflow, events, _notify) =
            workflow_with_store(mode, vec![], Duration::ZERO, &store);
        let native = Fixture::new();
        native.declare_source(document, page);
        let position = native.successor_position();
        let runtime = native.start_with_store(store.clone(), mode, Duration::from_secs(5))?;
        let owner = workflow.resident_source.as_mut().unwrap();
        owner.selection = InstalledReaderSelection::fixture_for_installed_output(
            &base.join(format!("profile-{index}")),
            runtime.identity(),
        )?;
        owner.session = Some(Box::new(OwnedSession {
            runtime,
            _fixture: native,
            events: events.clone(),
            delivery_fault: false,
            observe_file_change: None,
            writer_slot: None,
            writer_slot_fault: false,
            refinement_slot: None,
        }));
        workflow.device = Box::new(
            RefusingBackend::with_resident_releases(vec![released(Instant::now())])
                .with_test_output(Box::new(RecognitionProbe {
                    refuse_writer_text: true,
                    ..RecognitionProbe::default()
                })),
        );
        let steps = Rc::new(Cell::new(0));
        let model = SubmissionModel {
            reference: None,
            guidance: None,
            submission: Submission::Save(save),
            last_visible_text: None,
            expect_reopened_history: false,
            steps: steps.clone(),
            source: Rc::new(RefCell::new(None)),
            images: vec![],
            text: vec![],
        };
        if index == 3 {
            destination.lose_next_ack();
        }
        let before = destination.counts();
        assert!(workflow.wait_for_idle_batch(None, Some(&config))?);
        let mut service = Orchestrator::new(workflow, model, Ledger::new(store.clone()));
        let result = service.run_iteration_with_trigger(false, Some(&dispatch), Some(&config));
        let refusal = result.unwrap_err();
        assert!(
            refusal.to_string().contains("Writer draft cannot be typed"),
            "{refusal:#}"
        );
        assert_eq!(steps.get(), 3);
        assert!(!position.exists());
        assert!(!events.borrow().contains(&"insert"));
        assert_eq!(destination.counts().2, writes);
        assert_eq!(destination.remote_note_count(), notes);
        if index == 4 {
            assert_eq!(
                destination.counts(),
                before,
                "uncertain write belongs to reconciliation"
            );
        }

        let heads = store.snapshot_heads_matching(&[Namespace::ExportAssociation], 8, |_| true)?;
        assert_eq!(heads.len(), notes);
        for head in heads {
            let Record::Export(association) = Ledger::decode(&head)? else {
                anyhow::bail!("expected export association");
            };
            assert_eq!(
                *conversation.get_or_insert(association.conversation),
                association.conversation
            );
            let (id, note) =
                primary.get_or_insert_with(|| (association.id, association.native_note.clone()));
            if *id == association.id {
                assert_eq!(*note, association.native_note);
                assert_eq!(
                    association.outcome,
                    if index >= 3 {
                        Outcome::ReconcileRequired
                    } else {
                        Outcome::Completed
                    }
                );
            } else {
                assert_ne!(*note, association.native_note);
                assert_eq!(association.outcome, Outcome::Completed);
            }
        }
        let root = store
            .value(Namespace::Conversation, conversation.unwrap())?
            .context("save conversation missing")?;
        let Record::Root(root) = Ledger::decode(&root)? else {
            anyhow::bail!("expected conversation root");
        };
        assert!(
            root.binding.is_none(),
            "test requires an unbound source for each save"
        );
    }

    let records = ledger.inspect(conversation.unwrap(), false)?;
    let captures: Vec<_> = records
        .iter()
        .filter_map(|record| match record {
            Record::ResidentCapture(evidence) => Some(evidence),
            _ => None,
        })
        .collect();
    assert_eq!(captures.len(), 5);
    assert!(captures
        .iter()
        .all(|evidence| evidence.before.document == document && evidence.before.page == page));
    assert_eq!(
        captures
            .iter()
            .map(|evidence| evidence.correspondence.capture_operation)
            .collect::<std::collections::BTreeSet<_>>()
            .len(),
        5
    );
    drop((dispatch, ledger, store));
    std::fs::remove_dir_all(base)?;
    Ok(())
}

#[test]
fn shared_lower_right_submission_routes_reader_and_unqueued_writer() -> Result<()> {
    check_shared_lower_right_submissions(
        [
            (true, Submission::Reader),
            (true, Submission::CurrentPage),
            (false, Submission::CurrentPage),
            (true, Submission::PageVisual(PageVisual::DrawingOnly)),
            (false, Submission::PageVisual(PageVisual::Mixed)),
            (true, Submission::PageVisual(PageVisual::LabelPrefix)),
            (true, Submission::PageVisual(PageVisual::Blank)),
            (true, Submission::PageVisual(PageVisual::Unreadable)),
            (true, Submission::PageVisual(PageVisual::InlineRequestEcho)),
            (
                true,
                Submission::PageVisual(PageVisual::MultilineRequestEcho),
            ),
            (true, Submission::BoundHistory),
            (true, Submission::Circled(Circled::Selected)),
            (false, Submission::Circled(Circled::Selected)),
            (true, Submission::Circled(Circled::MissingOutline)),
            (true, Submission::WholeNotebook),
            (false, Submission::WholeNotebook),
            (true, Submission::Save(Save::Explicit)),
            (false, Submission::Save(Save::Ambiguous)),
            (true, Submission::Save(Save::Compact)),
            (false, Submission::Save(Save::CompactUncertain)),
        ],
        None,
    )
}

#[test]
fn installed_writer_shows_a_retryable_export_limit_and_keeps_the_draft() -> Result<()> {
    check_shared_lower_right_submissions([(true, Submission::Save(Save::CompactRateLimited))], None)
}

#[test]
fn installed_writer_guidance_mark_is_separate_from_current_and_circled_source() -> Result<()> {
    check_shared_lower_right_submissions(
        [
            (true, Submission::CurrentPage),
            (true, Submission::Circled(Circled::Selected)),
        ],
        Some(GuidanceMark::Inscribed),
    )
}

#[test]
fn installed_writer_accepts_handwritten_guidance_over_document_source() -> Result<()> {
    check_shared_lower_right_submissions(
        [
            (true, Submission::CurrentPage),
            (true, Submission::Circled(Circled::Selected)),
        ],
        Some(GuidanceMark::DocumentHandwriting),
    )
}

#[test]
fn a_guidance_mark_does_not_supply_a_missing_selection() -> Result<()> {
    check_shared_lower_right_submissions(
        [(true, Submission::Circled(Circled::MissingOutline))],
        Some(GuidanceMark::Inscribed),
    )
}

#[test]
fn installed_writer_leaves_lookalike_marks_in_source() -> Result<()> {
    for mark in [
        GuidanceMark::Delta,
        GuidanceMark::Nabla,
        GuidanceMark::Circle,
        GuidanceMark::Diagram,
        GuidanceMark::Ambiguous,
        GuidanceMark::DocumentPrint,
    ] {
        check_shared_lower_right_submissions([(true, Submission::CurrentPage)], Some(mark))?;
    }
    Ok(())
}

fn check_shared_lower_right_submissions(
    cases: impl IntoIterator<Item = (bool, Submission)>,
    guidance: Option<GuidanceMark>,
) -> Result<()> {
    for (reader_enabled, submission) in cases {
        let writer_request = submission.expects_writer_output();
        let circled = submission.circled();
        let bound_history = submission == Submission::BoundHistory;
        let save = submission.save();
        let compact = save.is_some_and(Save::compact);
        let inserts = compact || circled == Some(Circled::Selected);
        let mode = match (inserts, writer_request) {
            (true, _) => "reconnect-source-handoff-writer-insert",
            (_, true) => "reconnect-source-handoff-text-refusal",
            _ => "reconnect-source-handoff",
        };
        let base = std::env::temp_dir().join(format!("shared-source-{}", ConversationId::new_v4()));
        let mut config: crate::config::Config = serde_json::from_value(serde_json::json!({
            "paths": StorePaths {
                data: base.join("data"),
                cache: base.join("cache"),
                credentials: base.join("credentials"),
            },
            "research_policy": "disabled",
            "product_settings": {
                "reader_enabled": reader_enabled,
                "writer_enabled": true,
                "export_destination": if compact || save == Some(Save::Ambiguous) { "mem" } else { "disabled" }
            }
        }))?;
        let store = if circled.is_some() {
            crate::reader_runtime::ordinary_store(&config, None)
                .map_err(|report| report.into_ordinary_startup_error())?
        } else {
            Arc::new(Store::open(config.paths.clone())?)
        };
        let reference = if !reader_enabled
            && submission == Submission::PageVisual(PageVisual::Mixed)
        {
            use crate::handwriting::{self, LocalCorrections, Provider};
            let profile = ConversationId::new_v4();
            config.handwriting = handwriting::Configuration {
                enabled: true,
                profile: Some(profile),
            };
            let sample = STANDARD.encode(PageVisual::DrawingOnly.display_png()?);
            let command = serde_json::json!({
                "handwriting_version": 1, "command": "confirm", "profile": profile,
                "correction": ConversationId::new_v4(), "operation": ConversationId::new_v4(),
                "expected_heads": [], "confirmation": "user-confirmed", "confirmed_ms": 1,
                "original_text": "Earlier reading", "corrected_text": "Reference handwriting only",
                "provenance": {"kind": "caller-confirmed-sample", "description": "Synthetic Writer instruction", "source": null},
                "sample_png_base64": sample,
            });
            let input =
                handwriting::parse(&mut std::io::Cursor::new(serde_json::to_vec(&command)?))
                    .unwrap();
            let result = LocalCorrections::new(store.clone(), &config)
                .unwrap()
                .execute(input);
            assert_eq!(result.status, handwriting::Status::Complete);
            Some(sample)
        } else {
            None
        };
        let (mut workflow, events, _notify) =
            workflow_with_store(mode, vec![], Duration::ZERO, &store);
        let native = Fixture::new();
        let document = ConversationId::new_v4();
        let page = ConversationId::new_v4();
        native.declare_source(document, page);
        if let Some(mark) = guidance {
            native.declare_displayed_writer_png(&mark.image()?);
        } else if let Submission::PageVisual(case) = submission {
            native.declare_displayed_writer_png(&case.display_png()?);
        }
        let position = native.successor_position();
        let runtime = native
            .start_with_store(store.clone(), mode, Duration::from_secs(5))
            .unwrap();
        let ledger = Ledger::new(store.clone());
        let last_visible_text = if bound_history {
            Some(seed_history(&ledger, runtime.identity(), document, page)?)
        } else {
            None
        };
        let owner = workflow.resident_source.as_mut().unwrap();
        owner.selection = InstalledReaderSelection::fixture_for_installed_output(
            &base.join("output-profile"),
            runtime.identity(),
        )?;
        owner.session = Some(Box::new(OwnedSession {
            runtime,
            _fixture: native,
            events: events.clone(),
            delivery_fault: false,
            observe_file_change: None,
            writer_slot: None,
            writer_slot_fault: false,
            refinement_slot: None,
        }));
        let conversation = Rc::new(Cell::new(None));
        let written = Rc::new(RefCell::new(Vec::new()));
        let output = RecognitionProbe {
            conversation: conversation.clone(),
            confirmed_source: writer_request,
            insertion_source: inserts.then_some(page),
            successor: (writer_request && !inserts).then(|| SuccessorProbe {
                position: position.clone(),
                interrupt_restore: false,
            }),
            rendered_text: writer_request.then(|| written.clone()),
            ..RecognitionProbe::default()
        };
        workflow.device = Box::new(
            RefusingBackend::with_resident_releases(vec![released(Instant::now())])
                .with_test_output(Box::new(output)),
        );
        let mut dispatch =
            Dispatch::local(&config, &ledger)?.with_regional_writer_model("fixture".into());
        let destination = Arc::new(crate::writer_flow::tests::Destination::default());
        dispatch.test_note_destination = Some(destination.clone());
        if save == Some(Save::CompactUncertain) {
            destination.lose_next_ack();
        } else if save == Some(Save::CompactRateLimited) {
            destination.rate_limit_next_discovery();
        }
        let steps = Rc::new(Cell::new(0));
        let source = Rc::new(RefCell::new(None));
        let model = SubmissionModel {
            reference,
            guidance,
            submission,
            last_visible_text,
            expect_reopened_history: false,
            steps: steps.clone(),
            source: source.clone(),
            images: vec![],
            text: vec![],
        };

        assert!(workflow.wait_for_idle_batch(None, Some(&config))?);
        let mut service = Orchestrator::new(workflow, model, Ledger::new(store.clone()));
        let mut run = || service.run_iteration_with_trigger(false, Some(&dispatch), Some(&config));
        let result = if guidance.is_some_and(|mark| {
            matches!(
                mark,
                GuidanceMark::DocumentHandwriting | GuidanceMark::DocumentPrint
            )
        }) {
            use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
            let root = base.join("saved-guide-source");
            std::fs::DirBuilder::new().mode(0o700).create(&root)?;
            let layout = serde_json::json!({
                "fileType": "pdf", "formatVersion": 2,
                "cPages": {"pages": [{"id": page, "idx": {"value": "a"}}]}
            });
            use std::io::Write as _;
            std::fs::OpenOptions::new()
                .create_new(true)
                .write(true)
                .mode(0o600)
                .open(root.join(format!("{document}.content")))?
                .write_all(&serde_json::to_vec(&layout)?)?;
            super::original_pdf::saved_notebook::with_fixture_paths(&root, &root, run)
        } else {
            run()
        };
        if let Submission::PageVisual(case) = submission {
            if case.draft().is_none() {
                let error = result.expect_err("displayed input without usable source must refuse");
                let expected = match case {
                    PageVisual::Blank => "current-page Writer source is blank",
                    PageVisual::Unreadable => "notebook page unreadable",
                    PageVisual::InlineRequestEcho | PageVisual::MultilineRequestEcho => {
                        "submitting instruction returned as Writer source"
                    }
                    _ => unreachable!(),
                };
                assert!(
                    format!("{error:#}").contains(expected),
                    "{case:?}: {error:#}"
                );
                assert_eq!(steps.get(), 2);
                assert!(written.borrow().is_empty());
                assert!(!events.borrow().contains(&"insert"));
                assert!(!position.exists());
                assert_eq!(destination.counts(), (0, 0, 0));
                assert!(store
                    .snapshot_heads_matching(
                        &[Namespace::Conversation],
                        crate::storage::MAX_ITEMS,
                        |record| record.payload["record"]["outcome"] == "generated",
                    )?
                    .is_empty());
                drop((service, dispatch, ledger, store));
                std::fs::remove_dir_all(base)?;
                continue;
            }
        }
        let notebook_unavailable = submission == Submission::WholeNotebook;
        if notebook_unavailable {
            assert_eq!(
                result.unwrap_err().to_string(),
                "Whole-notebook Writer needs complete ordered coverage of the notebook's source pages"
            );
            assert!(!events.borrow().contains(&"insert"));
            assert!(!position.exists());
            assert_eq!(destination.counts(), (0, 0, 0));
        } else {
            result?;
        }
        if bound_history || circled == Some(Circled::MissingOutline) || notebook_unavailable {
            assert_eq!(steps.get(), 1);
            assert!(written.borrow().is_empty());
            assert!(conversation.get().is_none());
            drop((service, dispatch, ledger, store));
            std::fs::remove_dir_all(base)?;
            continue;
        }
        if save == Some(Save::Ambiguous) {
            assert_eq!(steps.get(), 1);
            assert!(position.exists());
            assert_eq!(
                written.borrow().as_slice(),
                &[format!("Q: {AMBIGUOUS_SAVE}\n\nA: {CLARIFICATION}\n")]
            );
            assert_eq!(destination.counts(), (0, 0, 0));
            let id = conversation
                .get()
                .context("Placement conversation absent")?;
            drop((service, dispatch, ledger, store));
            let reopened = Ledger::new(Arc::new(Store::open(config.paths.clone())?));
            let history = reopened.context(
                id,
                &ContextBudget {
                    max_text_bytes: 4096,
                    max_turns: 4,
                    provider_token_limit: Some(4096),
                },
                |_| Ok(40),
            )?;
            let [user, answer] = history.turns.as_slice() else {
                anyhow::bail!("expected one saved clarification exchange");
            };
            assert_eq!(user.role, Role::User);
            assert_eq!(user.text.as_deref(), Some(AMBIGUOUS_SAVE));
            assert_eq!(answer.role, Role::Assistant);
            assert_eq!(answer.outcome, Outcome::Clarification);
            assert_eq!(answer.text.as_deref(), Some(CLARIFICATION));
            assert_eq!(user.exchange, answer.exchange);
            assert!(!reopened
                .inspect(id, false)?
                .iter()
                .any(|record| matches!(record, Record::Export(_))));
            drop(reopened);
            std::fs::remove_dir_all(base)?;
            continue;
        }
        assert_eq!(steps.get(), if writer_request { 3 } else { 4 });
        assert!(!events.borrow().contains(&"current-target-writer-received"));
        assert_eq!(
            events
                .borrow()
                .iter()
                .filter(|event| **event == "insert")
                .count(),
            usize::from(inserts)
        );
        let records = ledger.inspect(
            conversation
                .get()
                .context("Placement conversation absent")?,
            false,
        )?;

        if compact {
            use crate::workflow::resident_output::{
                development::fits_test_keyboard, format_exchange,
                ResidentOutputText::WriterSourceDraft,
            };

            let draft = draft_at_export_display_boundary();
            let draft_body = draft.strip_prefix("# ").unwrap();
            let draft_only = format_exchange(SAVE, draft_body);
            let complete_save = format_exchange(SAVE, format_args!("{SAVED}\n\n{draft_body}"));
            assert!(fits_test_keyboard(WriterSourceDraft(&draft_only), true));
            assert!(fits_test_keyboard(WriterSourceDraft(&complete_save), false));
            assert!(!fits_test_keyboard(WriterSourceDraft(&complete_save), true));
            let (status, outcome, writes) = match save {
                Some(Save::CompactUncertain) => (UNCERTAIN, Outcome::ReconcileRequired, 1),
                Some(Save::CompactRateLimited) => (
                    "Your note destination reached a limit. Try exporting again later.",
                    Outcome::Failed,
                    0,
                ),
                Some(Save::Compact) => (SAVED, Outcome::Completed, 1),
                _ => unreachable!("compact export case"),
            };
            assert_eq!(
                written.borrow().as_slice(),
                &[format!("{status}\n\nFull draft saved in Buddy history.\n")]
            );
            assert!(records.iter().any(|record| matches!(record, Record::Turn(turn)
                if turn.outcome == Outcome::Generated && turn.text.as_deref() == Some(draft.as_str()))));
            assert!(records
                .iter()
                .any(|record| matches!(record, Record::Export(export)
                if export.outcome == outcome)));
            assert_eq!(
                destination.counts().2,
                writes,
                "presentation must not resend the write"
            );
        } else if writer_request {
            let (exact_request, saved_draft) = if circled == Some(Circled::Selected) {
                assert!(!position.exists(), "native insertion selected the new page");
                let (region, draft) = (
                    records
                        .iter()
                        .find_map(|record| match record {
                            Record::RegionSource(region)
                                if region.normalized.document.document == document
                                    && region.about == CIRCLE_ABOUT =>
                            {
                                Some(region)
                            }
                            _ => None,
                        })
                        .context("canonical region About absent")?,
                    records
                        .iter()
                        .find_map(|record| match record {
                            Record::Turn(turn)
                                if turn.role == Role::Assistant
                                    && turn.outcome == Outcome::Generated
                                    && turn.text.as_deref() == Some(CIRCLE_DRAFT) =>
                            {
                                Some(turn)
                            }
                            _ => None,
                        })
                        .context("canonical regional draft absent")?,
                );
                let source = crate::conversation::WriterSource::decode(Record::RegionSource(
                    region.clone(),
                ))?;
                let note = crate::writer::note_from_draft(
                    draft,
                    &source,
                    ConversationId::new_v4(),
                    ConversationId::new_v4(),
                )?;
                assert_eq!(
                    note.markdown,
                    format!("{CIRCLE_ABOUT}\n\nThe selected equation gives four.")
                );
                (CIRCLE_NOTE, CIRCLE_DRAFT)
            } else {
                assert!(position.exists(), "draft must go onto the adjacent page");
                (
                    submission.page_request(),
                    match submission {
                        Submission::PageVisual(case) => case.draft().unwrap(),
                        _ => DRAFT,
                    },
                )
            };
            let draft_body = match submission {
                Submission::PageVisual(PageVisual::Mixed) => MIXED_DISPLAY,
                Submission::Circled(Circled::Selected) => CIRCLE_DISPLAY,
                _ => saved_draft.strip_prefix("# ").unwrap(),
            };
            let response = if save == Some(Save::Explicit) {
                format!("Draft saved. Note export is disabled.\n\n{draft_body}")
            } else {
                draft_body.to_owned()
            };
            assert_eq!(
                written.borrow().as_slice(),
                &[format!("Q: {exact_request}\n\nA: {response}\n")]
            );
            assert_eq!(records.iter().filter(|record| matches!(record, Record::Turn(turn)
                if turn.role == Role::User && turn.mode == Mode::Writer && turn.text.as_deref() == Some(exact_request))).count(), 1);
            assert!(records.iter().any(|record| matches!(record, Record::Turn(turn)
                if turn.role == Role::Assistant && turn.mode == Mode::Writer
                    && turn.outcome == Outcome::Generated && turn.text.as_deref() == Some(saved_draft))));
            if submission == Submission::PageVisual(PageVisual::Mixed) {
                let source = records
                    .iter()
                    .find_map(|record| match record {
                        Record::NormalizedText(source) => Some(source),
                        _ => None,
                    })
                    .context("persisted displayed source absent")?;
                assert_eq!(source.document.document, document);
                let [writing, visual] = source.document.units.as_slice() else {
                    panic!("expected separate writing and drawing evidence");
                };
                assert_eq!(writing.text, MIXED_LABELS);
                assert_eq!(writing.section, None);
                assert_eq!(visual.text, MIXED_VISUAL);
                assert_eq!(visual.section.as_deref(), Some("model-visual-observation"));
                let draft = records
                    .iter()
                    .find_map(|record| match record {
                        Record::Turn(turn)
                            if turn.outcome == Outcome::Generated
                                && turn.sources.contains(&source.id)
                                && turn.text.as_deref() == Some(MIXED_DRAFT) =>
                        {
                            Some(turn)
                        }
                        _ => None,
                    })
                    .context("canonical Markdown draft absent")?;
                let export = crate::writer::note_from_draft(
                    draft,
                    &crate::conversation::WriterSource::ordinary(source.as_ref().clone()),
                    ConversationId::new_v4(),
                    ConversationId::new_v4(),
                )?;
                assert_eq!(export.title, "Pump Diagram");
                assert_eq!(export.markdown, MIXED_MARKDOWN);
                assert_eq!(destination.counts(), (0, 0, 0));
            }
            let evidence = records
                .iter()
                .find_map(|record| match record {
                    Record::ResidentCapture(capture) => Some(capture.id),
                    _ => None,
                })
                .context("Writer source evidence absent")?;
            let captured = ledger.stored_resident_images(evidence)?;
            assert_eq!(captured.evidence.before.document, document);
            assert_eq!(captured.evidence.before.page, page);
            assert_eq!(
                source.borrow().as_deref(),
                Some(STANDARD.encode(captured.original_png).as_str())
            );
        } else {
            assert!(!position.exists());
            assert!(written.borrow().is_empty());
            assert!(records.iter().any(|record| matches!(record, Record::Turn(turn)
                if turn.role == Role::Assistant && turn.mode == Mode::Reader && turn.text.as_deref() == Some("Four."))));
        }
        drop((service, dispatch, ledger, store));
        std::fs::remove_dir_all(base)?;
    }
    Ok(())
}

struct QuestionDisplay {
    events: Events,
    writes: Rc<RefCell<Vec<String>>>,
    scene: Rc<RefCell<Vec<String>>>,
    previous: String,
    readback: Option<SavedReadback>,
}

// The question can save before its answer. Both saves insert at the same
// boundary, with the older history still below the new exchange.
fn scene_edges(previous: &str) -> (&str, &str) {
    if previous.is_empty() {
        return ("", "");
    }
    let heading = "ReMarkableBuddies\n\n";
    (
        heading,
        previous
            .strip_prefix(heading)
            .expect("missing prior heading"),
    )
}

pub(super) fn scene_with_exchange(previous: &str, inserted: &str) -> String {
    let (heading, history) = scene_edges(previous);
    format!("{heading}{inserted}{history}")
}

struct NotebookSwitch {
    signal: std::path::PathBuf,
    step: usize,
    destination: [ConversationId; 2],
    confirm_save_first: bool,
}

struct PageFirstModel {
    inner: SubmissionModel,
    case: String,
    title_save: Option<TitleSave>,
    writer_readback: bool,
    reading_progress: Option<Events>,
    question_display: Option<QuestionDisplay>,
    observed_open_page: std::path::PathBuf,
    preserved_neighbor: Option<ConversationId>,
    switch_notebook: Option<NotebookSwitch>,
    source_digest: Rc<RefCell<Option<String>>>,
    first: bool,
    answer: String,
    legacy_answer_binding: bool,
    refuse_at: Option<usize>,
    submit_during_answer: bool,
    fail_source_readback: Option<(Arc<Store>, usize)>,
    reader_enabled: bool,
    writer_enabled: bool,
    reader_proposal: Option<&'static str>,
    unclear_web: Option<ResearchPolicy>,
    marked_question: bool,
    fresh_page: bool,
    preference_file: Option<std::path::PathBuf>,
    skip_question_display_while_away: Option<std::path::PathBuf>,
    replacement_history: Option<bool>,
    target_geometry: bool,
}

const NEXT_WRITER_PREFERENCE: &str = "Keep the original units.\nUse α.";
const IN_FLIGHT_WRITER_EDIT: &str = "Use a different style.";

// A short response can exceed the keyboard limit after attribution.
fn cited_math_answer() -> String {
    format!(
        "24 ÷ 6 = 4\n\nReferences:\nhttps://example.invalid/{}",
        "source/".repeat(70)
    )
}

fn oversized_reader_answer() -> String {
    format!(
        "{}The final answer is four.",
        "Dividing 24 by 6 gives four. ".repeat(22)
    )
}

fn long_writer_note() -> String {
    format!(
        "Page note\n\n{}24 ÷ 6 = 4",
        "The equation is 24 ÷ 6 = 4. ".repeat(20)
    )
}

fn answer_that_only_fits_without_legacy_markers() -> String {
    let blank = crate::workflow::resident_output::format_exchange(QUESTION, "");
    let mut answer = "Dividing 24 by 6 gives four. ".repeat(20);
    answer.truncate(512 - blank.len());
    answer.trim_end().to_owned()
}

const READABLE_QUESTION_WITHOUT_SELECTION: &str = r#"{
    "status":"marked-only","question":"Explain this?",
    "question_box":[130,35,200,50],"handwritten_question_mark":"present",
    "request_web":{"version":1,"intent":"no-restriction"}
}"#;

impl crate::LLMEngine for PageFirstModel {
    fn supports_optional_web(&self) -> bool {
        // The default tool execution fails if the request offers search.
        self.unclear_web.is_some()
    }

    fn guarded_timeout(&self) -> Option<Duration> {
        if self.first && self.reader_enabled && self.writer_enabled {
            // The first shared call still has its normal provider budget after page opening.
            Some(crate::llm::openai::DEFAULT_TIMEOUT)
        } else {
            self.inner.guarded_timeout()
        }
    }

    fn add_text_content(&mut self, text: &str) {
        if let (true, Some(timing)) = (self.first, self.title_save) {
            let display = self.question_display.as_ref().unwrap();
            let writes = display.writes.borrow();
            match timing {
                TitleSave::NoWatch => assert!(writes.is_empty()),
                TitleSave::PartialInput => assert_eq!(writes.as_slice(), ["ReMarkable"]),
                _ => assert_eq!(writes.as_slice(), ["ReMarkableBuddies\n\n"]),
            }
            assert!(
                display.scene.borrow().is_empty(),
                "recognition setup waited for a save"
            );
        }
        self.inner.add_text_content(text);
    }

    fn add_image_content(&mut self, image: &str) {
        self.inner.add_image_content(image);
    }

    fn clear_content(&mut self) {
        self.inner.clear_content();
    }

    fn execute_with_handoff(
        &mut self,
        progress: &mut dyn FnMut() -> Result<()>,
        handoff: &mut crate::llm::ModelHandoff<'_>,
    ) -> Result<String> {
        progress()?;
        let step = self.inner.steps.get();
        let mut result = None;
        let reading = self.reading_progress.take();
        if let Some(events) = &reading {
            assert!(!events.borrow().contains(&"progress requested"));
        }
        let resuming_blank = !self.first
            && self.skip_question_display_while_away.is_some()
            && step == usize::from(!self.writer_enabled);
        if (self.title_save.is_some() && self.first) || resuming_blank {
            let display = self.question_display.as_ref().unwrap();
            {
                let events = display.events.borrow();
                let admitted = events.iter().rposition(|e| *e == "title admitted").unwrap();
                let opening = &events[admitted + 1..];
                assert!(!opening.contains(&"reconnect"), "{opening:?}");
                assert_eq!(
                    opening.contains(&"opened renderer"),
                    self.title_save != Some(TitleSave::NoWatch),
                    "the first heading uses the verified opening"
                );
                assert_eq!(
                    opening.iter().filter(|event| **event == "observe").count(),
                    usize::from(self.title_save != Some(TitleSave::NoWatch)),
                    "check the selected page once per heading input step"
                );
            }
            if self.title_save == Some(TitleSave::BeforeDispatchFailure) {
                display
                    .scene
                    .borrow_mut()
                    .push(display.writes.borrow().concat());
                anyhow::bail!("recognition setup failed");
            }
            handoff(&mut || {
                assert_eq!(
                    display.writes.borrow().is_empty(),
                    self.title_save == Some(TitleSave::NoWatch)
                );
                display.events.borrow_mut().push("recognition dispatched");
                Ok(())
            })?;
            progress()?;
            result = Some(self.execute());
        } else {
            handoff(&mut || {
                result = Some(self.execute());
                Ok(())
            })?;
        }
        if let Some(events) = reading {
            let events = events.borrow();
            let captured = events.iter().position(|e| *e == "capture").unwrap();
            let opening = &events[captured + 1..];
            assert!(!opening.contains(&"reconnect"), "{opening:?}");
            assert_eq!(opening.last(), Some(&"progress requested"), "{opening:?}");
        }
        if let Some(switch) = &self.switch_notebook {
            if step == switch.step && switch.confirm_save_first {
                // Confirm the title or question save while A is still current.
                progress()?;
                std::fs::write(&switch.signal, serde_json::to_vec(&switch.destination)?)?;
            }
        }
        if step == 1 && self.submit_during_answer {
            // The first Return cannot be echoed. The edited draft may
            // interrupt generation only after the next explicit Return.
            progress()?;
            progress()?;
        }
        // Fault the next read after the model handoff releases Store locks.
        if self
            .fail_source_readback
            .as_ref()
            .is_some_and(|(_, after_step)| *after_step == step)
        {
            let (store, _) = self.fail_source_readback.take().unwrap();
            store.set_fault(crate::storage::Fault::ReadObject)?;
        }
        result.context("fixture provider did not receive a request")?
    }

    fn execute(&mut self) -> Result<String> {
        if self.first {
            self.first = false;
            if let Some(path) = &self.preference_file {
                crate::config::personalization::fixture_save_live(path, IN_FLIGHT_WRITER_EDIT)?;
            }
            // Keep the response gated on an independent resident Observe.
            // The old router-first order reaches this gate before the marker.
            let opened = std::fs::read_to_string(&self.observed_open_page)
                .context("provider reached before a Buddy page was observed")?;
            let opened = ConversationId::parse_str(&opened)?;
            assert_ne!(
                Some(opened),
                self.preserved_neighbor,
                "provider reached on the ordinary neighbor"
            );
            if self.inner.steps.get() == 0 {
                let digest = crate::storage::digest(&STANDARD.decode(&self.inner.images[0])?);
                assert_eq!(
                    self.source_digest.borrow().as_deref(),
                    Some(digest.as_str()),
                    "{}: shared source recognition must receive the original PNG",
                    self.case,
                );
            }
        }
        let step = self.inner.steps.get();
        let reader = self.inner.submission == Submission::Reader;
        let reader_first = usize::from(!self.writer_enabled);
        let interpreting = reader && step == reader_first;
        let answering = reader && self.reader_enabled && step == reader_first + 1;
        let question = handwritten_question(self.title_save);
        let question_display = self.question_display.as_ref().filter(|_| {
            self.skip_question_display_while_away
                .as_ref()
                .is_none_or(|switch| !switch.exists())
        });
        if let (Some(display), Some(timing)) = (question_display, self.title_save) {
            let writes = display.writes.borrow();
            let heading = format!("{}\n\n", crate::conversation_layout::CONVERSATION_TITLE);
            if interpreting {
                assert_eq!(
                    super::super::FULL_RENDER_INSPECTIONS.get(),
                    usize::from(timing == TitleSave::DuringAnswer),
                    "only a publication during heading setup requires another inspection"
                );
                assert!(
                    display.scene.borrow().is_empty(),
                    "recognition starts before the title saves"
                );
                if matches!(
                    timing,
                    TitleSave::BeforeAnswer
                        | TitleSave::ProviderRefused
                        | TitleSave::LeaveAfterTitle
                ) {
                    display.scene.borrow_mut().push(heading);
                }
            } else if answering {
                let mut saved = display.scene.borrow_mut();
                match timing {
                    TitleSave::BeforeAnswer => {
                        assert_eq!(super::super::FULL_RENDER_INSPECTIONS.get(), 1, "question");
                        assert_eq!(
                            writes.as_slice(),
                            [heading, format!("About: 24 / 6\nQ: {question}\n")]
                        );
                        saved.push(writes.concat());
                    }
                    TitleSave::DuringAnswer | TitleSave::LateFailure => {
                        assert_eq!(writes.as_slice(), [heading.as_str()]);
                        assert!(
                            saved.is_empty(),
                            "answer request must not wait for the title save"
                        );
                        saved.push(heading);
                        if timing == TitleSave::LateFailure {
                            return Err(crate::llm::ProviderRefused.into());
                        }
                    }
                    TitleSave::LeaveAfterTitle | TitleSave::SaveAfterLeaving => {
                        assert_eq!(writes.as_slice(), [heading.as_str()]);
                        assert!(self
                            .switch_notebook
                            .as_ref()
                            .is_some_and(|switch| switch.signal.is_file()));
                        if timing == TitleSave::SaveAfterLeaving {
                            assert!(saved.is_empty());
                            saved.push(heading);
                        } else {
                            assert_eq!(saved.as_slice(), [heading.as_str()]);
                        }
                    }
                    TitleSave::Edited => {
                        assert_eq!(writes.as_slice(), [heading.as_str()]);
                        saved.push("Independent user edit".into());
                    }
                    TitleSave::NoWatch => {
                        assert_eq!(
                            writes.as_slice(),
                            [format!("{heading}About: 24 / 6\nQ: {QUESTION}\n")]
                        );
                        saved.push(writes.concat());
                    }
                    TitleSave::PartialInput => assert_eq!(writes.as_slice(), ["ReMarkable"]),
                    TitleSave::BeforeDispatchFailure | TitleSave::ProviderRefused => unreachable!(),
                }
            }
        } else if let Some(display) = question_display {
            let writes = display.writes.borrow();
            if self.skip_question_display_while_away.is_some() {
                // The resumed page saves every write immediately.
                let title = format!("{}\n\n", crate::conversation_layout::CONVERSATION_TITLE);
                if interpreting {
                    assert_eq!(writes.as_slice(), [title.as_str()]);
                } else if answering {
                    assert_eq!(writes.len(), 2);
                    assert_eq!(writes[0], title);
                    assert!(writes[1]
                        .ends_with(&crate::workflow::resident_output::format_question(QUESTION)));
                }
            } else if self.writer_readback && step == 0 && self.fresh_page {
                assert_eq!(writes.as_slice(), ["ReMarkableBuddies\n\n"]);
                display.scene.borrow_mut().push(writes.concat());
            } else if interpreting {
                assert!(
                    writes.is_empty(),
                    "do not present a question before interpreting it"
                );
            } else if answering {
                assert_eq!(
                    writes.len(),
                    1,
                    "show the interpreted question before answering"
                );
                if !display.previous.is_empty() && display.readback == Some(SavedReadback::Exact) {
                    let events = display.events.borrow();
                    let setup = events.iter().rposition(|e| *e == "question setup").unwrap();
                    let checks = events[setup + 1..]
                        .iter()
                        .copied()
                        .filter(|e| matches!(*e, "observe" | "opened renderer"))
                        .collect::<Vec<_>>();
                    // This renderer uses one guarded step. A reopened page
                    // already has its watch when recognition starts.
                    if self.inner.expect_reopened_history {
                        assert_eq!(checks, ["opened renderer", "observe"], "{events:?}");
                    } else {
                        assert_eq!(
                            checks,
                            ["observe", "opened renderer", "observe"],
                            "{events:?}"
                        );
                    }
                }
                assert!(writes[0]
                    .ends_with(&crate::workflow::resident_output::format_question(QUESTION)));
                assert!(!writes[0].contains("\nA:"));
                if !Rc::ptr_eq(&display.scene, &display.writes)
                    && !matches!(display.readback, Some(SavedReadback::LateQuestion { .. }))
                {
                    let mut saved = scene_with_exchange(&display.previous, &writes[0]);
                    match display.readback {
                        Some(SavedReadback::EditedWhileAnswering) => {
                            saved = "My new page text".into()
                        }
                        Some(SavedReadback::DraftWhileAnswering) => {
                            let first_line = saved.find('\n').context("missing title")? + 1;
                            saved.insert_str(first_line, "double that");
                        }
                        _ => {}
                    }
                    display.scene.borrow_mut().push(saved);
                }
            }
        }
        if self.preference_file.is_some() {
            let snapshot =
                crate::config::personalization::receiving_prompt_part(NEXT_WRITER_PREFERENCE);
            assert_eq!(
                self.inner
                    .text
                    .iter()
                    .filter(|part| **part == snapshot)
                    .count(),
                usize::from(self.inner.steps.get() == 2),
            );
            assert!(self
                .inner
                .text
                .iter()
                .all(|part| !part.contains(IN_FLIGHT_WRITER_EDIT)));
        }
        if let Some(switch) = &self.switch_notebook {
            if step == switch.step && !switch.confirm_save_first {
                std::fs::write(&switch.signal, serde_json::to_vec(&switch.destination)?)?;
            }
        }
        if self.refuse_at == Some(self.inner.steps.get()) {
            self.refuse_at = None;
            return Err(crate::llm::ProviderRefused.into());
        }
        if answering {
            let instructions = &self.inner.text[0];
            let request: serde_json::Value = serde_json::from_str(&self.inner.text[1])?;
            if let Some(policy) = self.unclear_web {
                let research = &request["research"];
                assert_eq!(research["policy"], serde_json::json!(policy));
                assert_eq!(research["status"], "disabled");
                assert_eq!(research["queries"], serde_json::json!([]));
            }
            assert_eq!(
                request["context"]["request_context"]["request"]["text"],
                question
            );
            if let Some(reopened) = self.replacement_history {
                let history = request["context"]["request_context"]["history"]
                    .as_array()
                    .context("missing Reader conversation history")?;
                let texts: Vec<_> = history.iter().map(|turn| turn["text"].as_str()).collect();
                if reopened {
                    assert_eq!(texts, [Some(QUESTION), Some("Four.")]);
                    assert!(instructions.contains("Give an explicit user correction priority"));
                    assert!(instructions.contains(&format!(
                        "sequence values [{}] are handwriting transcriptions",
                        history[0]["sequence"]
                    )));
                } else {
                    assert!(!instructions.contains("handwriting transcriptions"));
                    assert!(
                        texts.is_empty(),
                        "new conversation imported the orphan transcript"
                    );
                }
            }
            if self
                .skip_question_display_while_away
                .as_ref()
                .is_some_and(|switch| !switch.exists())
            {
                let history = request["context"]["request_context"]["history"]
                    .as_array()
                    .context("second handwritten request has no answer history")?;
                let [question, answer] = history.as_slice() else {
                    anyhow::bail!("expected exactly one prior exchange in the answer frame");
                };
                assert_eq!(question["text"], QUESTION);
                assert_eq!(answer["text"], "Four.");
                assert_eq!(answer["role"], "assistant");
                assert!(answer["outcome"].get("awaiting-page").is_some());
                assert_ne!(
                    question["id"],
                    request["context"]["request_context"]["request"]["id"]
                );
                assert!(instructions.contains("delivery unconfirmed"));
                assert!(instructions.contains("Give an explicit user correction priority"));
                assert!(instructions.contains(&format!(
                    "sequence values [{}] are handwriting transcriptions",
                    question["sequence"]
                )));
                let descriptor: serde_json::Value = serde_json::from_str(
                    self.inner
                        .text
                        .last()
                        .context("answer attachment descriptor absent")?,
                )?;
                let attachments = descriptor["historical_images"]
                    .as_array()
                    .context("answer source images absent")?;
                assert_eq!(
                    self.inner.images.len(),
                    4,
                    "the overview and three detail images"
                );
                assert_eq!(attachments.len(), self.inner.images.len());
                let current_source =
                    &request["context"]["request_context"]["request"]["sources"][0];
                assert!(current_source.is_string());
                assert!(attachments
                    .iter()
                    .all(|image| &image["source"] == current_source));
            }
            let new = self.fresh_page
                && self.title_save.is_none_or(|timing| {
                    matches!(timing, TitleSave::NoWatch | TitleSave::PartialInput)
                });
            let heading = if new { "ReMarkableBuddies\n\n" } else { "" };
            let question_was_written = question_display.is_some()
                && self.title_save.is_none_or(|timing| {
                    matches!(timing, TitleSave::BeforeAnswer | TitleSave::NoWatch)
                });
            let body = if question_was_written {
                "\nA: \n".to_owned()
            } else {
                format!("{heading}Q: {QUESTION}\n\nA: \n")
            };
            let available = 512 - body.len();
            assert_eq!(
                instructions.contains(&format!("at most {available} ASCII characters")),
                !self.legacy_answer_binding,
            );
            let center = crate::analysis::SelectionCenter::from_pixels(385.0, 230.0, 768, 1024)
                .expect("fixture center");
            let fits = super::super::super::resident_output::development::fits_test_keyboard;
            let fits_answer = |answer: &str| {
                if question_was_written {
                    fits(
                        ResidentOutputText::Plain(&format!("\nA: {answer}\n")),
                        false,
                    )
                } else {
                    fits(
                        ResidentOutputText::Reader {
                            question: QUESTION,
                            answer,
                            center,
                            about: None,
                        },
                        new,
                    )
                }
            };
            let exact_fit = "x".repeat(available);
            let oversized = format!("{exact_fit}x");
            assert!(fits_answer(&exact_fit));
            assert!(!fits_answer(&oversized));
        }
        if interpreting {
            let prompt = &self.inner.text[0];
            assert!(prompt.contains("When a separate question is written nearby"));
            assert!(prompt.contains("question_box"));
            assert!(!prompt.contains("QUESTION:"));
            assert!(!prompt.contains("ANSWER:"));
            assert!(prompt.contains("A marked equation, label, or passage is source material"));
            if self.target_geometry && self.reader_enabled {
                assert!(prompt.contains(crate::conversation::target::candidate_geometry_contract()));
            } else {
                assert!(prompt.contains("selection_subject"));
            }
            assert!(!prompt.contains(QUESTION));
            if self.writer_enabled
                && (self.replacement_history == Some(true)
                    || self
                        .skip_question_display_while_away
                        .as_ref()
                        .is_some_and(|switch| !switch.exists()))
            {
                let [_, history] = self.inner.text.as_slice() else {
                    anyhow::bail!("expected the prior exchange from the same bound page");
                };
                let turns: Vec<(u64, Role, Mode, Option<String>)> = serde_json::from_str(history)?;
                assert_eq!(
                    turns
                        .iter()
                        .map(|(_, role, mode, text)| (role, mode, text.as_deref()))
                        .collect::<Vec<_>>(),
                    [
                        (&Role::User, &Mode::Reader, Some(QUESTION)),
                        (&Role::Assistant, &Mode::Reader, Some("Four.")),
                    ]
                );
                self.inner.text.pop();
            }
            self.inner.execute()?;
            let reading = if let Some(proposal) = self.reader_proposal {
                serde_json::from_str::<serde_json::Value>(proposal)?
            } else {
                let mut value = serde_json::json!({
                    "status":"complete", "question":question, "question_box":[130,35,200,50],
                    "handwritten_question_mark": if self.marked_question {"present"} else {"absent"},
                    "request_web":{"version":1,"intent":"no-restriction"},
                    "selection_center":[385,230],
                });
                if self.unclear_web.is_some() {
                    value["request_web"]["intent"] = "unclear".into();
                }
                if self.target_geometry && self.reader_enabled {
                    value["target"] = serde_json::json!({
                        "subject": "24 / 6",
                        "geometry": {
                            "components": [[[450000,180000],[550000,180000],[550000,270000],[450000,270000]]]
                        },
                        "understanding": {"status": "interpreted"}
                    });
                } else {
                    value["selection_subject"] = "24 / 6".into();
                }
                value
            };
            if self.writer_enabled {
                assert_eq!(
                    self.inner.images.len(),
                    1,
                    "interpret the retained original"
                );
                // A repeat hold can return the Reader-only transcription, even
                // when only the question is legible.
                if !self.fresh_page && reading["status"] != "none" {
                    return Ok(reading.to_string());
                }
                return Ok(serde_json::json!({"intent":"reader","reading":reading}).to_string());
            }
            assert_eq!(
                self.inner.images.len(),
                4,
                "Reader-only input keeps the detail views"
            );
            return Ok(reading.to_string());
        }
        if answering {
            self.inner.steps.set(step + 1);
            if self.inner.text[0].contains("Return only the answer text") {
                assert!(!self.inner.text[0].contains("Return only one JSON object"));
                return Ok(self.answer.to_owned());
            }
            return Ok(
                serde_json::json!({"status":"answered","text":self.answer,"citations":[]})
                    .to_string(),
            );
        }
        let reply = self.inner.execute()?;
        if self.writer_readback && reply == DRAFT {
            return Ok(format!("# {}", long_writer_note()));
        }
        Ok(reply)
    }
}

#[derive(Clone, Copy, Debug)]
enum OversizedObservation {
    NativeRefusal,
    FullOrder,
    EditorFullOrder,
}

#[derive(Clone, Copy, Debug)]
enum SubmissionFailure {
    AnswerTooLong,
    LegacyAnswerTooLong,
    UpgradedBinding(UpgradeEdit),
    EarlyTitle(TitleSave),
    AnswerWriteUncertain,
    OpeningRefused,
    NotebookHeading(NotebookHeading),
    StockAssignedPage {
        opening: StockOpening,
        preceding_pages: usize,
    },
    StockAdjacentPage {
        reject_after_visit: bool,
    },
    InsertBeforeInk,
    InsertBeforeInkLong(usize),
    ReuseLongBinding,
    InsertBeforeText,
    BlankStartBeforeText,
    InterruptBeforeBinding {
        edited: bool,
    },
    DepartAfterOpening,
    Provider(usize),
    InvalidAnswer,
    MissingResearchKey {
        has_reference: bool,
    },
    SupersededAnswer {
        after_commit: bool,
    },
    SourceReadback(usize),
    UnclearSelection,
    UnclearWebIntent(ResearchPolicy),
    ReadableQuestionWithoutSelection,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum TitleSave {
    BeforeAnswer,
    LeaveAfterTitle,
    SaveAfterLeaving,
    DuringAnswer,
    LateFailure,
    NoWatch,
    PartialInput,
    BeforeDispatchFailure,
    ProviderRefused,
    Edited,
}

fn handwritten_question(timing: Option<TitleSave>) -> &'static str {
    static LONG: std::sync::LazyLock<String> =
        std::sync::LazyLock::new(|| format!("{}What is 24 ÷ 6?", "Explain each step. ".repeat(30)));
    match timing {
        Some(TitleSave::BeforeAnswer | TitleSave::LateFailure) => LONG.as_str(),
        _ => QUESTION,
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum UpgradeEdit {
    BeforeBaseline,
    AfterBaseline,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum StockOpening {
    LaggedTable,
    SavedTable,
    Unobserved,
    Occupied,
    ChangedBacking,
    ReorderedLivePrefix,
    ChangedSavedPrefix,
    DeletedTwice,
    LegacyDeleted,
    RemovedHistory,
    RestoredDeleted,
    RestoredMissing,
    RestoredMoved,
    RestoredLocalAttempt,
    MovedPage,
    NativeDeleted,
    UnprovenDeletion,
    UncertainAppend,
}

#[test]
fn installed_reader_starts_a_new_conversation_after_stock_page_deletion() -> Result<()> {
    check_stock_deletion(StockOpening::DeletedTwice)
}

#[test]
fn installed_reader_refuses_an_ambiguous_legacy_stock_claim() -> Result<()> {
    check_stock_deletion(StockOpening::LegacyDeleted)
}

#[test]
fn installed_reader_can_replace_a_stock_page_after_history_removal() -> Result<()> {
    check_stock_deletion(StockOpening::RemovedHistory)
}

#[test]
fn installed_reader_starts_fresh_after_replacement_restore_and_stock_page_deletion() -> Result<()> {
    check_stock_deletion(StockOpening::RestoredDeleted)
}

#[test]
fn installed_reader_restore_does_not_infer_stock_deletion_from_absence() -> Result<()> {
    check_stock_deletion(StockOpening::RestoredMissing)
}

#[test]
fn installed_reader_restore_respects_a_moved_stock_page() -> Result<()> {
    check_stock_deletion(StockOpening::RestoredMoved)
}

#[test]
fn installed_reader_restore_preserves_an_unresolved_local_stock_attempt() -> Result<()> {
    check_stock_deletion(StockOpening::RestoredLocalAttempt)
}

#[test]
fn installed_reader_preserves_a_moved_stock_page() -> Result<()> {
    check_stock_deletion(StockOpening::MovedPage)
}

#[test]
fn installed_reader_native_deletion_preserves_the_neighbor() -> Result<()> {
    check_stock_deletion(StockOpening::NativeDeleted)
}

#[test]
fn installed_reader_preserves_a_stock_page_without_verified_deletion() -> Result<()> {
    check_stock_deletion(StockOpening::UnprovenDeletion)
}

#[test]
fn installed_reader_preserves_an_uncertain_stock_append() -> Result<()> {
    check_stock_deletion(StockOpening::UncertainAppend)
}

fn check_stock_deletion(opening: StockOpening) -> Result<()> {
    check_ordinary_submissions(
        [(
            None,
            Submission::Reader,
            false,
            false,
            Some(SubmissionFailure::StockAssignedPage {
                opening,
                preceding_pages: 0,
            }),
            None,
        )],
        false,
        None,
    )
}

fn restore_bound_reader_profile(config: &std::path::Path, archive: &std::path::Path) -> Result<()> {
    use crate::restore_maintenance::{run, Operation};
    let request = |operation, body: serde_json::Value| -> Result<serde_json::Value> {
        let input = serde_json::to_vec(&body)?;
        let mut output = Vec::new();
        run(
            operation,
            std::path::Path::new("-"),
            Some(config.to_owned()),
            &mut input.as_slice(),
        )
        .write_to(&mut output)?;
        Ok(serde_json::from_slice(&output)?)
    };
    let prepare = request(
        Operation::PrepareReplacement,
        serde_json::json!({
            "restore_version": 3, "operation": ConversationId::new_v4(), "source": archive,
        }),
    )?;
    ensure!(
        prepare["outcome"] == "prepared",
        "replacement prepare: {prepare}"
    );
    let apply = request(
        Operation::ApplyReplacement,
        serde_json::json!({
            "source": archive, "intent": prepare["data"]["intent"],
        }),
    )?;
    ensure!(
        apply["outcome"] == "restored"
            && apply["disk_readback_verified"] == true
            && apply["data"]["configuration_applied"] == false,
        "replacement apply: {apply}"
    );
    Ok(())
}

#[derive(Clone, Copy, Debug)]
enum NotebookHeading {
    SavedInk,
    Lined,
    UnknownPaper,
    TextAndInk,
    UnsavedOverlay,
    SavedLegacyText,
}

pub(super) struct SavedScene {
    pub(super) switch: Option<PathBuf>,
    pub(super) hold_for_handoff: bool,
    pub(super) question_save_pending: bool,
    pub(super) native_scene: bool,
    pub(super) scene: Rc<RefCell<Vec<String>>>,
    pub(super) immediate_writes: bool,
    pub(super) previous: String,
    pub(super) session: String,
    pub(super) document: ConversationId,
    pub(super) page: ConversationId,
    pub(super) evidence_procedure: &'static str,
}

const UNSENT_READER_DRAFT: &str = "double that\n\n";

impl SavedScene {
    fn observation(&self, saved: &str, procedure: &str) -> SourceObservation {
        SourceObservation {
            document: self.document,
            page: self.page,
            session: self.session.clone(),
            visit: "fixture-open-page-visit".into(),
            content_revision: Some(crate::storage::digest(saved.as_bytes())),
            order_revision: None,
            capability_revision: crate::storage::digest(b"profile"),
            evidence_procedure: procedure.into(),
        }
    }
}

impl crate::workflow::resident_output::ReaderSaveObservation for SavedScene {
    fn prior_transcript(&self) -> Option<String> {
        (!self.previous.is_empty()).then(|| self.previous.clone())
    }

    fn verify_prewrite(&mut self) -> Result<()> {
        let scene = self.scene.borrow();
        let saved = scene.last().map(String::as_str).unwrap_or_default();
        ensure!(saved == self.previous, "upgraded Reader scene changed");
        Ok(())
    }

    fn question_input(
        &mut self,
        expected: &str,
    ) -> Result<Option<crate::workflow::resident_output::ReaderReplySave>> {
        if self.switch.as_ref().is_some_and(|switch| switch.is_file()) {
            return Ok(None);
        }
        let mut input = self.submitted_scene(expected)?;
        if let Some(save) = &mut input {
            save.observation.evidence_procedure =
                crate::conversation::selected_reviewed_save::INSTALLED_SAVED_DRAFT.into();
        }
        Ok(input)
    }

    fn confirm_question(
        &mut self,
        expected: &str,
        deadline: Instant,
        progress: &mut dyn FnMut() -> Result<()>,
    ) -> Result<()> {
        progress()?;
        if self.question_save_pending {
            // The editor finishes replacing the question scene only after
            // the refusal. A one-shot check still sees the previous scene.
            assert!(self.observe(expected)?.is_none());
            self.question_save_pending = false;
        }
        ensure!(
            Instant::now() < deadline && self.observe(expected)?.is_some(),
            "fixture question save is not exact"
        );
        progress()
    }

    fn confirm_writer_draft(
        &mut self,
        expected: &str,
        deadline: Instant,
        progress: &mut dyn FnMut() -> Result<()>,
    ) -> Result<Option<crate::workflow::resident_output::ReaderReplySave>> {
        progress()?;
        ensure!(Instant::now() < deadline, "Writer save timed out");
        self.submitted_scene(expected)
    }

    fn observe(&mut self, expected: &str) -> Result<Option<SourceObservation>> {
        ensure!(
            !self.switch.as_ref().is_some_and(|switch| switch.is_file()),
            "fixture Reader save visit changed"
        );
        if self.question_save_pending || (self.hold_for_handoff && expected.contains("\nQ: ")) {
            return Ok(None);
        }
        Ok(self
            .observe_original_prefix(expected)?
            .map(|save| save.observation))
    }

    fn recheck_on_handoff(&mut self) {
        self.hold_for_handoff = false;
    }

    fn observe_original_prefix(
        &mut self,
        expected: &str,
    ) -> Result<Option<crate::workflow::resident_output::ReaderReplySave>> {
        ensure!(
            !self.hold_for_handoff || !expected.contains("\nQ: "),
            "question saved only on departure"
        );
        let scene = self.scene.borrow();
        let saved = if self.immediate_writes {
            scene.concat()
        } else {
            scene.last().cloned().unwrap_or_default()
        };
        if saved == self.previous {
            return Ok(None);
        }
        let (heading, history) = scene_edges(&self.previous);
        let added = saved
            .strip_prefix(heading)
            .and_then(|body| body.strip_suffix(history))
            .context("fixture history changed")?;
        ensure!(
            expected.starts_with(added),
            "fixture scene differs from the submitted Reader output"
        );
        if added != expected {
            return Ok(None);
        }
        let mut observation = self.observation(&saved, self.evidence_procedure);
        let baseline = if self.native_scene {
            let bytes = staged_question_scene(&saved);
            observation.content_revision = Some(crate::storage::digest(&bytes));
            Some(crate::device::native_text::read(&bytes)?)
        } else {
            None
        };
        Ok(Some(crate::workflow::resident_output::ReaderReplySave {
            observation,
            baseline,
        }))
    }

    fn observe_released(
        &mut self,
        expected: &str,
        _shared_answer: bool,
    ) -> Result<Option<(crate::workflow::resident_output::ReaderReplySave, bool)>> {
        let here = !self.switch.as_ref().is_some_and(|switch| switch.is_file());
        let saved = if self.native_scene {
            self.observe_original_prefix(expected)?
        } else {
            self.submitted_scene(expected)?
        };
        Ok(saved.map(|save| (save, here)))
    }
}

impl SavedScene {
    fn submitted_scene(
        &mut self,
        expected: &str,
    ) -> Result<Option<crate::workflow::resident_output::ReaderReplySave>> {
        use crate::workflow::resident_output::ReaderSaveObservation;
        use crate::{
            conversation::INSTALLED_SUBMITTED_READBACK,
            device::native_text,
            workflow::resident_output::{development::saved_reader::TopInsertion, ReaderReplySave},
        };

        if !matches!(
            self.evidence_procedure,
            INSTALLED_SUBMITTED_READBACK | crate::conversation::INSTALLED_FIRST_COMPOSER_READBACK
        ) {
            return self.observe_original_prefix(expected);
        }
        let scene = self.scene.borrow();
        let full_scene;
        let saved = if self.immediate_writes {
            full_scene = scene.concat();
            Some(&full_scene)
        } else {
            scene.last()
        };
        let Some(saved) = saved.filter(|saved| *saved != &self.previous) else {
            return Ok(None);
        };
        if self.immediate_writes
            && saved.len() < expected.len()
            && expected.starts_with(saved.as_str())
        {
            return Ok(None);
        }
        let bytes = staged_question_scene(saved);
        let mut baseline = native_text::read(&bytes)?;
        TopInsertion::Draft.project(
            &mut baseline,
            self.previous.chars().count() + expected.chars().count(),
        )?;
        let added = if self.previous.is_empty() {
            baseline.text()
        } else {
            let prior = native_text::read(&staged_question_scene(&self.previous))?;
            TopInsertion::Exchange.read(&prior, &baseline)?
        };
        if added != expected {
            return Ok(None);
        }
        let mut observation = self.observation(saved, self.evidence_procedure);
        observation.content_revision = Some(crate::storage::digest(&bytes));
        Ok(Some(ReaderReplySave {
            observation,
            baseline: Some(baseline),
        }))
    }
}

pub(super) struct SavedSceneOutput {
    pub(super) output: RecordedOutput,
    pub(super) newly_created: bool,
    pub(super) ledger: Ledger,
    pub(super) conversation: ConversationId,
    pub(super) fail_after_answer_input: bool,
    pub(super) expire_after_question: bool,
    pub(super) question_scene: Option<Rc<RefCell<Vec<String>>>>,
    pub(super) editor_scene: Option<Rc<RefCell<Vec<String>>>>,
    pub(super) fail_title_input: bool,
    pub(super) edit_at_release: bool,
}

impl SavedSceneOutput {
    fn check_question(&self, question: &str) -> Result<()> {
        let records = self.ledger.inspect(self.conversation, false)?;
        let request = records
            .iter()
            .filter_map(|record| match record {
                Record::Turn(turn) if turn.role == Role::User && turn.mode == Mode::Reader => {
                    Some(turn)
                }
                _ => None,
            })
            .max_by_key(|turn| turn.sequence)
            .context("verified Reader question missing")?;
        assert_eq!(request.outcome, Outcome::Interpreted);
        assert_eq!(request.text.as_deref(), Some(question));
        assert_ne!(
            crate::conversation::evidence::LAST_CONTEXT_REQUEST.get(),
            Some(request.id),
            "show the saved question before preparing the answer context"
        );
        Ok(())
    }
}

impl ResidentRenderer for SavedSceneOutput {
    fn insert_local_text(
        &mut self,
        conversation: ConversationId,
        edit: remarkable_open_sdk::native_adapter::TextInsertion,
        lease: &mut DevelopmentTargetLease<'_>,
    ) -> Result<()> {
        assert_eq!(conversation, self.conversation);
        assert_eq!(edit.page, self.output.target);
        lease.check_local_insertion(&edit)?;
        let scene = self.editor_scene.as_ref().unwrap().borrow();
        let saved = scene
            .last()
            .context("expected a saved conversation")?
            .clone();
        drop(scene);
        if matches!(lease.reply_save, super::super::ReplySavePhase::Inactive) {
            assert_eq!(edit.before, "ReMarkableBuddies\n\n");
            if edit.after.is_empty() {
                assert!(matches!(lease.cursor, StockCursor::AfterOwnedPrefix));
                assert_eq!(self.output.text.borrow().as_slice(), [edit.before.as_str()]);
            } else {
                assert!(matches!(lease.cursor, StockCursor::AfterHeading(_)));
                assert!(
                    self.output.text.borrow().is_empty(),
                    "question inserted twice"
                );
                assert!(edit.after.starts_with("Q: Earlier question\n"));
            }
            let question = edit
                .text
                .strip_prefix("About: 24 / 6\nQ: ")
                .and_then(|q| q.strip_suffix('\n'))
                .context("expected the complete question and About line")?;
            self.check_question(question)?;
            self.render(&edit.text, lease)?;
            assert_eq!(format!("{}{}", edit.before, edit.after), saved);
            if let Some(scene) = &self.question_scene {
                // A setup failure can precede the first model callback.
                scene
                    .borrow_mut()
                    .push(format!("{}{}{}", edit.before, edit.text, edit.after));
            }
            return Ok(());
        }
        if edit.text.starts_with(&format!("Q: {NOTE}\n")) {
            assert!(matches!(
                lease.reply_save,
                super::super::ReplySavePhase::Typing
            ));
            assert_eq!(edit.before, "ReMarkableBuddies\n\n");
            if saved == edit.before {
                assert!(matches!(lease.cursor, StockCursor::AfterOwnedPrefix));
                assert_eq!(self.output.text.borrow().as_slice(), [edit.before.as_str()]);
                assert!(edit.after.is_empty());
            } else {
                assert!(matches!(lease.cursor, StockCursor::AfterHeading(_)));
                assert!(self.output.text.borrow().is_empty());
                assert_eq!(edit.after, "Q: Earlier question\n\nA: Earlier answer\n");
            }
            let note = long_writer_note();
            assert!(note.chars().count() > 512 && !note.is_ascii());
            assert_eq!(edit.text, format!("Q: {NOTE}\n\nA: {note}\n"));
        } else if edit.before == "ReMarkableBuddies\n\n" {
            assert!(edit.after.is_empty());
            if edit.text.starts_with("Q: ") {
                let question = handwritten_question(Some(TitleSave::LateFailure));
                assert!(edit.text.starts_with(&format!("Q: {question}\n\nA: ")));
            } else {
                assert_eq!(
                    edit.text,
                    format!(
                        "About: 24 / 6\nQ: {QUESTION}\n\nA: {}\n",
                        cited_math_answer()
                    )
                );
            }
        } else {
            let writes = self.output.text.borrow();
            let staged = writes.last().context("expected a staged question")?;
            assert!(edit.before.ends_with(staged.as_str()));
            assert!(edit.text.starts_with("\nA: "));
        }
        assert_eq!(format!("{}{}", edit.before, edit.after), saved);
        self.render(&edit.text, lease)?;
        ensure!(
            !self.fail_after_answer_input,
            "fixture lost the answer input acknowledgment"
        );
        let closing = lease.current();
        lease.after_text_release(closing)
    }

    fn render(&mut self, text: &str, lease: &mut DevelopmentTargetLease<'_>) -> Result<()> {
        self.output.render(text, lease)
    }

    fn render_output(
        &mut self,
        text: ResidentOutputText<'_>,
        lease: &mut DevelopmentTargetLease<'_>,
    ) -> Result<Option<String>> {
        if self.editor_scene.is_some() {
            assert!(
                !matches!(text, ResidentOutputText::WriterSourceDraft(_)),
                "the full Writer exchange must use one editor insertion"
            );
            assert!(
                !matches!(text, ResidentOutputText::Plain(tail) if tail.starts_with("\nA: ")),
                "a saved question takes one editor insertion, never a second typing attempt"
            );
        }
        if let Some(opened) = &lease.owner.opened_output {
            if opened.prefix.is_some() {
                assert!(matches!(lease.cursor, StockCursor::AfterOwnedPrefix));
                assert!(
                    self.editor_scene.is_none()
                        || !matches!(text, ResidentOutputText::ReaderQuestion { .. }),
                    "the editor inserts the question below a saved heading"
                );
            } else if !self.newly_created
                && matches!(text, ResidentOutputText::ReaderQuestion { .. })
            {
                assert!(
                    self.editor_scene.is_none(),
                    "reused question fell back to typing"
                );
                assert!(
                    matches!(lease.cursor, StockCursor::AfterHeading(steps)
                        if steps == "ReMarkableBuddies\n\n".chars().count()),
                    "a reused question must start between the input line and older exchanges"
                );
            }
        }
        if let ResidentOutputText::ReaderQuestion { question, .. } = text {
            self.check_question(question)?;
        }
        let typed = crate::workflow::resident_output::development::test_keyboard_text(
            text,
            self.newly_created,
        )
        .context("expected qualified keyboard text")?;
        if self.fail_title_input && matches!(text, ResidentOutputText::Plain("")) {
            self.render("ReMarkable", lease)?;
            anyhow::bail!("fixture lost the title input acknowledgment");
        }
        self.render(&typed, lease)?;
        if let (Some(scene), ResidentOutputText::ReaderQuestion { .. }) =
            (&self.question_scene, text)
        {
            // A local setup failure never invokes the answer model. Let the
            // editor save its input independently of that handoff.
            let mut scene = scene.borrow_mut();
            let previous = scene.last().map(String::as_str).unwrap_or_default();
            let saved = scene_with_exchange(previous, &typed);
            scene.push(saved);
        }
        if self.expire_after_question && matches!(text, ResidentOutputText::ReaderQuestion { .. }) {
            // Exhaust the open page's request budget before the refusal
            // comes back, without sleeping or changing the input lease.
            lease.owner.opened_output.as_mut().unwrap().request_deadline = Instant::now();
        }
        anyhow::ensure!(
            !self.fail_after_answer_input || typed != "\nA: Four.\n",
            "fixture lost the answer input acknowledgment"
        );
        if self.edit_at_release
            && (typed.ends_with("Four.\n")
                || (lease.owner.blank_start_requested()
                    && matches!(text, ResidentOutputText::Plain(""))))
        {
            lease.owner.foreground_interrupted = true;
            let closing = lease.current();
            assert!(closing.is_err());
            lease.after_text_release(closing)?;
            assert!(
                lease.current().is_err(),
                "a submitted reply cannot emit more keys"
            );
        }
        Ok(Some(typed))
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum SavedReadback {
    DuringRender,
    DuringRenderThenCleanup,
    FirstScene(FirstSceneSave),
    ConfirmedBeforeLeaving,
    LateQuestion {
        changed_history: bool,
    },
    WithUnsentDraft {
        interrupt: bool,
        marked: bool,
        depart: bool,
    },
    EditedWhileAnswering,
    DraftWhileAnswering,
    DestinationDeleted,
    Exact,
    Edited,
    Missing,
    ReplyOnly,
    StalePending,
    PriorSession,
    ReaderNotice,
    WriterDraft,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum FirstSceneSave {
    Absent,
    BeforeBinding,
    BeforeInput,
}

pub(super) use super::super::super::resident_output::development::EMPTY_FIRST_SCENE;

#[test]
fn installed_reader_accepts_a_blank_scene_saved_on_either_side_of_binding() -> Result<()> {
    for timing in [FirstSceneSave::BeforeBinding, FirstSceneSave::BeforeInput] {
        check_ordinary_submissions(
            [(None, Submission::Reader, false, false, None, None)],
            false,
            Some(SavedReadback::FirstScene(timing)),
        )?;
    }
    Ok(())
}

#[test]
fn installed_reader_binds_and_saves_a_new_page_before_its_scene_exists() -> Result<()> {
    check_ordinary_submissions(
        [(None, Submission::Reader, false, false, None, None)],
        false,
        Some(SavedReadback::FirstScene(FirstSceneSave::Absent)),
    )
}

#[test]
fn installed_reader_opens_from_saved_ink_near_the_top_of_a_notebook() -> Result<()> {
    check_ordinary_submissions(
        [
            NotebookHeading::SavedInk,
            NotebookHeading::Lined,
            NotebookHeading::UnknownPaper,
            NotebookHeading::TextAndInk,
            NotebookHeading::UnsavedOverlay,
            NotebookHeading::SavedLegacyText,
        ]
        .map(|heading| {
            (
                None,
                Submission::Reader,
                false,
                false,
                Some(SubmissionFailure::NotebookHeading(heading)),
                None,
            )
        }),
        false,
        None,
    )
}

#[test]
fn installed_reader_checks_the_stock_assigned_page_before_the_model() -> Result<()> {
    check_ordinary_submissions(
        [
            StockOpening::LaggedTable,
            StockOpening::SavedTable,
            StockOpening::Unobserved,
            StockOpening::Occupied,
            StockOpening::ChangedBacking,
        ]
        .map(|opening| {
            (
                None,
                Submission::Reader,
                false,
                false,
                Some(SubmissionFailure::StockAssignedPage {
                    opening,
                    preceding_pages: 0,
                }),
                None,
            )
        }),
        false,
        None,
    )
}

#[test]
fn installed_reader_appends_after_the_final_page_and_preserves_the_prefix() -> Result<()> {
    check_ordinary_submissions(
        [
            StockOpening::LaggedTable,
            StockOpening::SavedTable,
            StockOpening::ReorderedLivePrefix,
            StockOpening::ChangedSavedPrefix,
        ]
        .map(|opening| {
            (
                None,
                Submission::Reader,
                false,
                false,
                Some(SubmissionFailure::StockAssignedPage {
                    opening,
                    preceding_pages: 2,
                }),
                None,
            )
        }),
        false,
        None,
    )
}

#[test]
fn installed_reader_titles_a_blank_conversation_without_waiting_for_save() -> Result<()> {
    check_ordinary_submissions(
        [
            TitleSave::BeforeAnswer,
            TitleSave::LeaveAfterTitle,
            TitleSave::SaveAfterLeaving,
            TitleSave::DuringAnswer,
            TitleSave::LateFailure,
            TitleSave::NoWatch,
            TitleSave::PartialInput,
            TitleSave::BeforeDispatchFailure,
            TitleSave::ProviderRefused,
            TitleSave::Edited,
        ]
        .map(|timing| {
            (
                None,
                Submission::Reader,
                false,
                matches!(
                    timing,
                    TitleSave::LeaveAfterTitle | TitleSave::SaveAfterLeaving
                ),
                Some(SubmissionFailure::EarlyTitle(timing)),
                None,
            )
        }),
        false,
        Some(SavedReadback::Exact),
    )
}

#[test]
fn installed_reader_reopens_a_verified_conversation_after_an_adapter_update() -> Result<()> {
    check_ordinary_submissions(
        [UpgradeEdit::BeforeBaseline, UpgradeEdit::AfterBaseline].map(|edit| {
            (
                None,
                Submission::Reader,
                true,
                false,
                Some(SubmissionFailure::UpgradedBinding(edit)),
                None,
            )
        }),
        false,
        Some(SavedReadback::Exact),
    )
}

#[test]
fn installed_reader_stock_adjacent_navigation_requires_a_binding_and_waits_for_selection(
) -> Result<()> {
    use SubmissionFailure::{
        BlankStartBeforeText, InsertBeforeInk, InsertBeforeInkLong, InsertBeforeText,
        ReuseLongBinding,
    };
    let swipe_only =
        |reject_after_visit| SubmissionFailure::StockAdjacentPage { reject_after_visit };
    check_ordinary_submissions(
        [
            (None, Submission::Reader, true, swipe_only(false)),
            (None, Submission::Reader, false, swipe_only(false)),
            (None, Submission::Reader, true, swipe_only(true)),
            (None, Submission::Reader, false, InsertBeforeInk),
            (
                None,
                Submission::Reader,
                false,
                InsertBeforeInkLong(remarkable_open_sdk::native_adapter::MAX_EDITOR_ORIGINAL_PAGES),
            ),
            (
                None,
                Submission::Reader,
                false,
                InsertBeforeInkLong(remarkable_open_sdk::native_adapter::MAX_EDITOR_CAPTURE_PAGES),
            ),
            (None, Submission::Reader, true, ReuseLongBinding),
            (None, Submission::Reader, false, InsertBeforeText),
            (None, Submission::Reader, false, BlankStartBeforeText),
            (
                Some(Mode::Writer),
                Submission::CurrentPage,
                false,
                InsertBeforeText,
            ),
        ]
        .map(|(mode, input, reuse, case)| (mode, input, reuse, false, Some(case), None)),
        false,
        None,
    )
}

#[test]
fn installed_reader_reuses_an_unwritten_page_after_saving_an_answer_while_away() -> Result<()> {
    for timing in [
        FirstSceneSave::Absent,
        FirstSceneSave::BeforeBinding,
        FirstSceneSave::BeforeInput,
    ] {
        check_ordinary_submissions(
            [(
                None,
                Submission::Reader,
                false,
                false,
                Some(SubmissionFailure::DepartAfterOpening),
                None,
            )],
            false,
            Some(SavedReadback::FirstScene(timing)),
        )?;
    }
    Ok(())
}

#[test]
fn installed_reader_reuses_the_acknowledged_page_after_interrupted_binding() -> Result<()> {
    check_ordinary_submissions(
        [(false, false), (true, false), (true, true)].map(|(edited, switch_page)| {
            (
                None,
                Submission::Reader,
                false,
                switch_page,
                Some(SubmissionFailure::InterruptBeforeBinding { edited }),
                None,
            )
        }),
        false,
        Some(SavedReadback::FirstScene(FirstSceneSave::Absent)),
    )
}

#[test]
fn installed_reader_includes_an_immediately_saved_answer_without_an_idle_pulse() -> Result<()> {
    check_ordinary_submissions(
        [(None, Submission::Reader, false, false, None, None)],
        false,
        Some(SavedReadback::DuringRender),
    )
}

#[test]
fn installed_reader_discovers_and_removes_a_settled_deleted_conversation() -> Result<()> {
    check_ordinary_submissions(
        [(None, Submission::Reader, false, false, None, None)],
        false,
        Some(SavedReadback::DuringRenderThenCleanup),
    )
}

#[test]
fn installed_reader_leaves_later_submit_current_when_its_answer_is_superseded() -> Result<()> {
    check_ordinary_submissions(
        [false, true].map(|after_commit| {
            (
                None,
                Submission::Reader,
                false,
                false,
                Some(SubmissionFailure::SupersededAnswer { after_commit }),
                None,
            )
        }),
        false,
        Some(SavedReadback::DuringRender),
    )
}

#[test]
fn displayed_reader_question_gets_one_error_reply_and_no_write_after_leaving() -> Result<()> {
    use SubmissionFailure::MissingResearchKey;
    check_ordinary_submissions(
        [
            (
                None,
                Submission::Reader,
                true,
                false,
                Some(MissingResearchKey {
                    has_reference: false,
                }),
                None,
            ),
            (
                None,
                Submission::Reader,
                false,
                false,
                Some(MissingResearchKey {
                    has_reference: true,
                }),
                None,
            ),
            (
                None,
                Submission::Reader,
                false,
                false,
                Some(SubmissionFailure::Provider(1)),
                None,
            ),
            (
                None,
                Submission::Reader,
                false,
                true,
                Some(SubmissionFailure::Provider(1)),
                None,
            ),
            (None, Submission::Reader, true, true, None, None),
        ],
        false,
        Some(SavedReadback::Missing),
    )?;
    check_ordinary_submissions(
        [(None, Submission::Reader, false, true, None, None)],
        false,
        Some(SavedReadback::EditedWhileAnswering),
    )?;
    check_ordinary_submissions(
        [(None, Submission::Reader, false, true, None, None)],
        false,
        Some(SavedReadback::DraftWhileAnswering),
    )?;
    for changed_history in [false, true] {
        check_ordinary_submissions(
            [(None, Submission::Reader, true, true, None, None)],
            false,
            Some(SavedReadback::LateQuestion { changed_history }),
        )?;
    }
    check_ordinary_submissions(
        [
            (None, Submission::Reader, false, true, None, None),
            (
                None,
                Submission::Reader,
                false,
                true,
                Some(SubmissionFailure::Provider(1)),
                None,
            ),
        ],
        false,
        Some(SavedReadback::ConfirmedBeforeLeaving),
    )
}

#[test]
fn installed_reader_keeps_a_long_answer_and_only_explains_a_definite_refusal() -> Result<()> {
    use SubmissionFailure::{AnswerTooLong, AnswerWriteUncertain};

    check_ordinary_submissions(
        [(
            None,
            Submission::Reader,
            false,
            false,
            Some(AnswerTooLong),
            None,
        )],
        false,
        Some(SavedReadback::ReaderNotice),
    )?;
    check_ordinary_submissions(
        [
            (
                None,
                Submission::Reader,
                true,
                false,
                Some(AnswerTooLong),
                None,
            ),
            (
                None,
                Submission::Reader,
                false,
                false,
                Some(AnswerWriteUncertain),
                None,
            ),
        ],
        false,
        Some(SavedReadback::Missing),
    )?;
    check_ordinary_submissions(
        [(
            None,
            Submission::Reader,
            true,
            false,
            Some(SubmissionFailure::LegacyAnswerTooLong),
            None,
        )],
        false,
        None,
    )
}

#[test]
fn deleting_the_conversation_page_keeps_the_answer_off_the_handwritten_source() -> Result<()> {
    check_ordinary_submissions(
        [(None, Submission::Reader, false, true, None, None)],
        false,
        Some(SavedReadback::DestinationDeleted),
    )
}

#[test]
fn installed_reader_followup_distinguishes_exact_and_unconfirmed_saves() -> Result<()> {
    for readback in [
        SavedReadback::Exact,
        SavedReadback::WithUnsentDraft {
            interrupt: false,
            marked: true,
            depart: false,
        },
        SavedReadback::WithUnsentDraft {
            interrupt: true,
            marked: false,
            depart: false,
        },
        SavedReadback::Edited,
        SavedReadback::Missing,
        SavedReadback::ReplyOnly,
        SavedReadback::StalePending,
    ] {
        check_ordinary_submissions(
            [(None, Submission::Reader, false, false, None, None)],
            false,
            Some(readback),
        )?;
    }
    Ok(())
}

#[test]
fn revisited_buddy_page_carries_answer_with_its_actual_delivery_status() -> Result<()> {
    for readback in [
        SavedReadback::Exact,
        SavedReadback::WithUnsentDraft {
            interrupt: false,
            marked: false,
            depart: false,
        },
        SavedReadback::WithUnsentDraft {
            interrupt: false,
            marked: false,
            depart: true,
        },
        SavedReadback::Edited,
        SavedReadback::PriorSession,
    ] {
        check_ordinary_submissions(
            [(None, Submission::Reader, true, false, None, None)],
            false,
            Some(readback),
        )?;
    }
    Ok(())
}

#[test]
fn ordinary_submission_opens_before_provider_and_writes_only_to_the_observed_page() -> Result<()> {
    use SubmissionFailure::{OpeningRefused, Provider, SourceReadback};
    check_ordinary_submissions(
        [
            (None, Submission::Reader, false, false, None, None),
            (
                Some(Mode::Writer),
                Submission::Reader,
                false,
                false,
                None,
                None,
            ),
            (
                Some(Mode::Writer),
                Submission::Reader,
                false,
                false,
                Some(SubmissionFailure::UnclearSelection),
                None,
            ),
            (None, Submission::Reader, true, false, None, None),
            (
                None,
                Submission::Reader,
                false,
                false,
                Some(OpeningRefused),
                None,
            ),
            (
                None,
                Submission::Circled(Circled::MissingOutline),
                false,
                false,
                None,
                None,
            ),
            (None, Submission::Reader, false, true, None, None),
            (
                None,
                Submission::Reader,
                false,
                false,
                Some(Provider(1)),
                None,
            ),
            (
                None,
                Submission::CurrentPage,
                false,
                false,
                Some(Provider(1)),
                None,
            ),
            (
                None,
                Submission::Reader,
                false,
                false,
                Some(SourceReadback(0)),
                None,
            ),
            (
                None,
                Submission::Reader,
                false,
                false,
                None,
                Some(OversizedObservation::NativeRefusal),
            ),
            (
                None,
                Submission::Reader,
                false,
                false,
                None,
                Some(OversizedObservation::FullOrder),
            ),
            (
                None,
                Submission::Reader,
                false,
                false,
                None,
                Some(OversizedObservation::EditorFullOrder),
            ),
        ],
        false,
        None,
    )?;
    check_ordinary_submissions(
        [(None, false), (Some(Mode::Writer), false), (None, true)]
            .map(|(mode, reuse)| (mode, Submission::CurrentPage, reuse, false, None, None)),
        false,
        Some(SavedReadback::WriterDraft),
    )
}

#[test]
fn reader_finishes_the_original_turn_after_departure_at_opening() -> Result<()> {
    check_ordinary_submissions(
        [(Some(Mode::Reader), false), (None, false), (None, true)].map(|(mode, reuse)| {
            (
                mode,
                Submission::Reader,
                reuse,
                false,
                Some(SubmissionFailure::DepartAfterOpening),
                None,
            )
        }),
        false,
        None,
    )
}

#[test]
fn writer_does_not_act_after_departure_at_opening() -> Result<()> {
    check_ordinary_submissions(
        [Some(Mode::Writer), None].map(|mode| {
            (
                mode,
                Submission::CurrentPage,
                false,
                false,
                Some(SubmissionFailure::DepartAfterOpening),
                None,
            )
        }),
        false,
        None,
    )
}

#[test]
fn unclear_reader_input_explains_the_failure_on_the_open_conversation_page() -> Result<()> {
    use SubmissionFailure::{ReadableQuestionWithoutSelection, UnclearSelection, UnclearWebIntent};
    check_ordinary_submissions(
        [ResearchPolicy::Automatic, ResearchPolicy::Disabled].map(|policy| {
            (
                None,
                Submission::Reader,
                false,
                false,
                Some(UnclearWebIntent(policy)),
                None,
            )
        }),
        false,
        Some(SavedReadback::DuringRender),
    )?;
    check_ordinary_submissions(
        [
            (None, false, UnclearSelection),
            (None, false, UnclearWebIntent(ResearchPolicy::Required)),
            (None, false, ReadableQuestionWithoutSelection),
            (None, true, ReadableQuestionWithoutSelection),
            (Some(Mode::Reader), false, ReadableQuestionWithoutSelection),
        ]
        .map(|(mode, reuse, failure)| {
            (mode, Submission::Reader, reuse, false, Some(failure), None)
        }),
        false,
        None,
    )?;
    check_ordinary_submissions(
        [false, true].into_iter().flat_map(|reuse| {
            [
                (None, Submission::Unclear, None),
                (None, Submission::Reader, Some(UnclearSelection)),
                (
                    None,
                    Submission::Reader,
                    Some(SubmissionFailure::Provider(0)),
                ),
                (
                    Some(Mode::Reader),
                    Submission::Reader,
                    Some(SubmissionFailure::Provider(0)),
                ),
                (
                    None,
                    Submission::Reader,
                    Some(SubmissionFailure::Provider(1)),
                ),
                (
                    None,
                    Submission::Reader,
                    Some(SubmissionFailure::InvalidAnswer),
                ),
            ]
            .map(|(mode, submission, failure)| (mode, submission, reuse, false, failure, None))
        }),
        false,
        Some(SavedReadback::ReaderNotice),
    )
}

#[test]
fn installed_writer_keeps_its_preference_during_a_live_save() -> Result<()> {
    check_ordinary_submissions(
        [(None, Submission::CurrentPage, false, false, None, None)],
        true,
        None,
    )
}

type SubmissionCase = (
    Option<Mode>,
    Submission,
    bool,
    bool,
    Option<SubmissionFailure>,
    Option<OversizedObservation>,
);

fn seed_verified_reply(
    ledger: &Ledger,
    conversation: ConversationId,
    document: ConversationId,
    page: ConversationId,
    scene: &str,
    earlier_page: Option<&ReaderFacts>,
) -> Result<()> {
    let HistoricalPageAssociationInspection::HistoricalCandidate(binding) =
        ledger.inspect_page_association(conversation, document, page)?
    else {
        anyhow::bail!("fixture old page binding absent");
    };
    let exchange = ConversationId::new_v4();
    let root = || ledger.expected(Namespace::Conversation, conversation);
    let append = |role, outcome, text: &str| -> Result<Turn> {
        let id = ConversationId::new_v4();
        let mut turn = Turn {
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
            created_ms: 2,
            updated_ms: 2,
            completion: None,
        };
        if let Some(facts) = earlier_page.filter(|_| turn.role == Role::User) {
            // Same notebook page, different ink. A lookup by page alone
            // would give the follow-up this earlier image.
            let old = crate::conversation::resident_capture::tests::capture_for_facts(
                facts.clone(),
                image::RgbaImage::from_pixel(12, 20, image::Rgba([17, 29, 41, 255])),
                true,
            );
            let source = ConversationId::new_v4();
            ledger.prepare_resident_historical(
                ConversationId::new_v4(),
                root()?,
                Turn {
                    outcome: Outcome::Prepared,
                    text: None,
                    ..turn.clone()
                },
                source,
                &old,
            )?;
            turn.sources.push(source);
            ledger.advance(
                ConversationId::new_v4(),
                root()?,
                ledger.expected(Namespace::Conversation, id)?,
                turn,
            )?;
        } else {
            ledger.append(ConversationId::new_v4(), root()?, turn, vec![])?;
        }
        let Record::Turn(turn) = Ledger::decode(
            &ledger
                .store()
                .value(Namespace::Conversation, id)?
                .context("fixture turn absent")?,
        )?
        else {
            anyhow::bail!("fixture turn has the wrong record kind");
        };
        Ok(turn)
    };
    append(Role::User, Outcome::Interpreted, "Earlier question")?;
    let mut answer = append(Role::Assistant, Outcome::Generated, "Earlier answer")?;
    answer.outcome = Outcome::ReconcileRequired;
    let pending = ledger.record_resident_output_pending(
        ConversationId::new_v4(),
        root()?,
        ledger.expected(Namespace::Conversation, answer.id)?,
        answer,
    )?;
    let receipt = binding.receipt();
    ledger.complete_saved_reader_output(
        &pending,
        binding.binding_revision(),
        "old-runtime",
        &receipt.source.capability_revision,
        SourceObservation {
            document,
            page,
            session: "old-runtime".into(),
            visit: "old-visit".into(),
            content_revision: Some(crate::storage::digest(scene.as_bytes())),
            order_revision: None,
            capability_revision: receipt.source.capability_revision.clone(),
            evidence_procedure: "installed-quiet-reused-scene-exact-readback-v1".into(),
        },
        "Earlier answer",
    )?;
    Ok(())
}

fn check_single_reader_return(
    ledger: &Ledger,
    binding: &crate::conversation::HistoricalPageAssociation,
    expected_scene: &str,
) -> Result<()> {
    let returned = ledger
        .unwritten_reader_reply(binding, expected_scene)?
        .context("no retained reply for the unchanged saved page")?;
    assert_eq!(returned.question, QUESTION);
    assert_eq!(returned.answer, "Four.");
    assert_eq!(returned.installed_about.as_deref(), Some("About: 24 / 6"));
    // A lost acknowledgment after dispatch cannot repeat this edit.
    let uncertain = ledger.try_write_reader_return(returned, false, |start| {
        start()?;
        anyhow::bail!("fixture lost editor acknowledgment")
    });
    assert_eq!(
        uncertain
            .err()
            .context("expected uncertain edit")?
            .to_string(),
        "fixture lost editor acknowledgment"
    );
    assert!(ledger
        .unwritten_reader_reply(binding, expected_scene)?
        .is_none());
    Ok(())
}

fn check_ordinary_submissions(
    cases: impl IntoIterator<Item = SubmissionCase>,
    edit_preference: bool,
    saved_readback: Option<SavedReadback>,
) -> Result<()> {
    use SubmissionFailure::{
        BlankStartBeforeText, InsertBeforeInk, InsertBeforeInkLong, InsertBeforeText, Provider,
        ReuseLongBinding, SourceReadback,
    };
    for (only_mode, submission, reuse, switch_page, failure, after_oversized) in cases {
        let reopens_replacement = matches!(
            failure,
            Some(SubmissionFailure::StockAssignedPage {
                opening: StockOpening::DeletedTwice,
                ..
            })
        );
        let confirms_deletion_writes = reopens_replacement
            || matches!(
                failure,
                Some(SubmissionFailure::StockAssignedPage {
                    opening: StockOpening::RestoredDeleted,
                    ..
                })
            );
        let cleanup_settled = saved_readback == Some(SavedReadback::DuringRenderThenCleanup);
        let saved_readback = if confirms_deletion_writes || cleanup_settled {
            Some(SavedReadback::DuringRender)
        } else {
            saved_readback
        };
        let notice_readback = saved_readback == Some(SavedReadback::ReaderNotice);
        let writer_readback = saved_readback == Some(SavedReadback::WriterDraft);
        let late_question = matches!(saved_readback, Some(SavedReadback::LateQuestion { .. }));
        let editing_question = matches!(
            saved_readback,
            Some(SavedReadback::EditedWhileAnswering | SavedReadback::DraftWhileAnswering)
        );
        let depart_before_save = matches!(
            saved_readback,
            Some(SavedReadback::WithUnsentDraft { depart: true, .. })
        );
        let legacy_answer_binding = matches!(failure, Some(SubmissionFailure::LegacyAnswerTooLong));
        let upgraded_binding = match failure {
            Some(SubmissionFailure::UpgradedBinding(edit)) => Some(edit),
            _ if notice_readback && reuse => Some(UpgradeEdit::BeforeBaseline),
            _ => None,
        };
        let title_save = match failure {
            Some(SubmissionFailure::EarlyTitle(timing)) => Some(timing),
            _ => None,
        };
        let leave_after_title = matches!(
            title_save,
            Some(TitleSave::LeaveAfterTitle | TitleSave::SaveAfterLeaving)
        );
        let long_answer = match failure {
            Some(SubmissionFailure::AnswerTooLong) => Some(oversized_reader_answer()),
            Some(SubmissionFailure::LegacyAnswerTooLong) => {
                Some(answer_that_only_fits_without_legacy_markers())
            }
            _ => None,
        };
        let uncertain_answer = matches!(failure, Some(SubmissionFailure::AnswerWriteUncertain));
        let refuse_at = match failure {
            Some(Provider(step)) => Some(step),
            Some(SubmissionFailure::EarlyTitle(TitleSave::ProviderRefused)) => Some(0),
            _ => None,
        };
        let readback_fault = match failure {
            Some(SourceReadback(step)) => Some(step),
            _ => None,
        };
        let unclear_web = match failure {
            Some(SubmissionFailure::UnclearWebIntent(policy)) => Some(policy),
            _ => None,
        };
        let answer_without_web =
            unclear_web.is_some_and(|policy| policy != ResearchPolicy::Required);
        let reader_proposal = match failure {
            Some(SubmissionFailure::UnclearSelection) => Some(r#"{"status":"none"}"#),
            Some(SubmissionFailure::ReadableQuestionWithoutSelection) => {
                Some(READABLE_QUESTION_WITHOUT_SELECTION)
            }
            _ => None,
        };
        let reader_enabled = only_mode != Some(Mode::Writer);
        let writer_enabled = only_mode != Some(Mode::Reader);
        let opening_refused = matches!(failure, Some(SubmissionFailure::OpeningRefused));
        let blank_start = matches!(failure, Some(BlankStartBeforeText));
        let mixed = matches!(
            failure,
            Some(SubmissionFailure::NotebookHeading(
                NotebookHeading::TextAndInk
            ))
        )
        .then(|| crate::retrieval::notebook::saved_render::tests::stock_text_scene(true));
        let original_ink: &[u8] = if blank_start {
            EMPTY_FIRST_SCENE
        } else if let Some(scene) = &mixed {
            scene
        } else {
            include_bytes!("../../../../tests/fixtures/notebook-ink/pens-small.rm")
        };
        let neighbor_scene = match failure {
            // An ordinary page can contain even the exact old heading.
            Some(InsertBeforeText | BlankStartBeforeText) => Some(
                include_bytes!("../../../../tests/fixtures/native-history/tagged-deleted.rm")
                    .as_slice(),
            ),
            // Identical ink on two different page IDs.
            Some(InsertBeforeInk | InsertBeforeInkLong(_)) => Some(original_ink),
            _ => None,
        };
        let insert_before_neighbor = neighbor_scene.is_some();
        let notebook_heading = match failure {
            Some(SubmissionFailure::NotebookHeading(heading)) => Some(heading),
            Some(SubmissionFailure::StockAssignedPage { .. }) => Some(NotebookHeading::SavedInk),
            _ if insert_before_neighbor => Some(NotebookHeading::SavedInk),
            _ => None,
        };
        let reuse_long = matches!(failure, Some(ReuseLongBinding));
        let stock_adjacent = upgraded_binding.is_some()
            || insert_before_neighbor
            || reuse_long
            || matches!(failure, Some(SubmissionFailure::StockAdjacentPage { .. }));
        let reject_stock_neighbor = matches!(
            failure,
            Some(SubmissionFailure::StockAdjacentPage {
                reject_after_visit: true
            })
        );
        let (stock_assigned, preceding_pages) = match failure {
            Some(SubmissionFailure::StockAssignedPage {
                opening,
                preceding_pages,
            }) => (Some(opening), preceding_pages),
            _ => (None, 0),
        };
        let interrupted_binding = matches!(
            failure,
            Some(SubmissionFailure::InterruptBeforeBinding { .. })
        );
        let native_deleted = stock_assigned == Some(StockOpening::NativeDeleted);
        let depart_after_opening = matches!(failure, Some(SubmissionFailure::DepartAfterOpening));
        let resume_unwritten =
            depart_after_opening && matches!(saved_readback, Some(SavedReadback::FirstScene(_)));
        let mode = if opening_refused {
            "reconnect-source-handoff-current-rejected"
        } else if native_deleted || insert_before_neighbor {
            "reconnect-source-handoff-open-first-saved-notebook"
        } else if notebook_heading.is_some() {
            "reconnect-source-handoff-open-first-stock-notebook"
        } else if saved_readback.is_some() {
            "reconnect-source-handoff-open-first-delayed-save"
        } else {
            "reconnect-source-handoff-open-first"
        };
        let base =
            std::env::temp_dir().join(format!("open-before-model-{}", ConversationId::new_v4()));
        let mut raw = serde_json::json!({
            "paths": StorePaths {
                data: base.join("data"),
                cache: base.join("cache"),
                credentials: base.join("credentials"),
            },
            "research_policy": "disabled",
            "product_settings": { "reader_enabled": reader_enabled, "writer_enabled": writer_enabled }
        });
        let missing_key = matches!(failure, Some(SubmissionFailure::MissingResearchKey { .. }));
        if let Some(policy) = unclear_web {
            raw["research_policy"] =
                serde_json::json!((policy != ResearchPolicy::Automatic).then_some(policy));
        }
        if let Some(SubmissionFailure::MissingResearchKey { has_reference }) = failure {
            raw["research_policy"] = "required".into();
            if has_reference {
                raw["model_credential"] = "absent_fixture_key".into();
            }
        }
        std::fs::create_dir(&base)?;
        let config_path = base.join("config.json");
        crate::storage::files::atomic(&config_path, &serde_json::to_vec(&raw)?)?;
        let config = crate::config::Config::load(Some(config_path.clone()))?;
        let native = Fixture::new();
        let document = ConversationId::new_v4();
        let page = ConversationId::new_v4();
        let buddy = ConversationId::new_v4();
        native.declare_source(document, page);
        let mut original_order: Vec<_> = (0..preceding_pages)
            .map(|_| ConversationId::new_v4())
            .chain(std::iter::once(page))
            .collect();
        let long_order = match failure {
            Some(InsertBeforeInkLong(length)) => Some(length),
            Some(ReuseLongBinding) => {
                Some(remarkable_open_sdk::native_adapter::MAX_EDITOR_ORIGINAL_PAGES)
            }
            _ => None,
        };
        if let Some(length) = long_order {
            let midpoint = length / 2;
            original_order = (0..length)
                .map(|index| match index {
                    index if index == midpoint => page,
                    index if index == midpoint + 1 && !reuse_long => buddy,
                    _ => ConversationId::new_v4(),
                })
                .collect();
        } else if native_deleted {
            original_order.push(ConversationId::new_v4());
        }
        let oversized_source = after_oversized.map(|observation| {
            let count = match observation {
                OversizedObservation::EditorFullOrder => {
                    remarkable_open_sdk::native_adapter::MAX_EDITOR_CAPTURE_PAGES + 1
                }
                _ => LEGACY_INSTALLED_CAPTURE_PAGES + 1,
            };
            let order: Vec<_> = (0..count).map(|_| ConversationId::new_v4()).collect();
            let reject = matches!(observation, OversizedObservation::NativeRefusal);
            (
                observation,
                native.temporary_source(ConversationId::new_v4(), &order, reject),
            )
        });
        let document_key = Uuid::parse(&document.to_string()).unwrap();
        let source_key = Uuid::parse(&page.to_string()).unwrap();
        let buddy_key = Uuid::parse(&buddy.to_string()).unwrap();
        let mut source_facts = ReaderFacts::new(
            remarkable_open_sdk::PageKey {
                document: document_key,
                page: source_key,
            },
            // A reused insertion was recorded before its target joined the live order.
            if legacy_answer_binding || (stock_adjacent && !reuse && long_order.is_none()) {
                vec![source_key, buddy_key]
            } else {
                original_order
                    .iter()
                    .map(|id| Uuid::parse(&id.to_string()).unwrap())
                    .collect()
            },
        )
        .unwrap();
        let mut revisited_order = if reuse_long {
            let mut order = original_order.clone();
            let source_index = order.iter().position(|id| *id == page).unwrap();
            order.insert(source_index + 1, buddy);
            order
        } else {
            vec![page, buddy]
        };
        let existing_facts = ReaderFacts::new(
            remarkable_open_sdk::PageKey {
                document: document_key,
                page: buddy_key,
            },
            revisited_order
                .iter()
                .map(|id| Uuid::parse(&id.to_string()).unwrap())
                .collect(),
        )
        .unwrap();
        let ordinary_source_fixture = notebook_heading
            .map(|heading| -> Result<_> {
                use super::super::super::resident_output::development::test_unwritten_notebook_revision;
                use crate::retrieval::notebook::saved_render::render_saved_blank_page_rows;

                let root = base.join("stock-source");
                test_unwritten_notebook_revision(&root, &source_facts)?;
                let ink = original_ink;
                let mut capture = if blank_start {
                    image::RgbaImage::from_pixel(1404, 1872, image::Rgba([255; 4]))
                } else if matches!(heading, NotebookHeading::TextAndInk) {
                    let png = crate::retrieval::notebook::saved_render::render_stock_notebook_page(ink, None, None)?;
                    image::load_from_memory(&png)?.into_rgba8()
                } else {
                    render_saved_blank_page_rows(ink, 1872)?
                };
                if matches!(heading, NotebookHeading::Lined | NotebookHeading::UnknownPaper) {
                    super::super::super::resident_output::development::test_lined_paper(&root, &source_facts)?;
                    if matches!(heading, NotebookHeading::UnknownPaper) {
                        std::fs::write(root.join("templates/templates.json"), br#"{"templates":[]}"#)?;
                    }
                    for row in capture.rows_mut().skip(150).step_by(60) {
                        for pixel in row {
                            if pixel.0 == [255; 4] {
                                *pixel = image::Rgba([190, 190, 190, 255]);
                            }
                        }
                    }
                }
                if !blank_start && matches!(heading, NotebookHeading::SavedInk) {
                    let clipped = render_saved_blank_page_rows(ink, 331)?;
                    assert!(
                        capture.rows().take(331).flatten().eq(clipped.pixels()),
                        "the clipped raster must preserve the full-page pixels and comparison margin"
                    );
                }
                assert_eq!(
                    (110..330).any(|y| (200..1240).any(|x| capture.get_pixel(x, y).0[..3] != [255; 3])),
                    !blank_start
                );
                if matches!(heading, NotebookHeading::UnsavedOverlay) {
                    for y in 145..185 {
                        for x in 850..1000 {
                            capture.put_pixel(x, y, image::Rgba([0, 0, 0, 255]));
                        }
                    }
                }
                let saved = match heading {
                    NotebookHeading::SavedLegacyText => {
                        include_bytes!("../../../../tests/fixtures/native-history/applied.rm")
                            .as_slice()
                    }
                    _ => ink,
                };
                std::fs::write(
                    root.join(document.to_string()).join(format!("{page}.rm")),
                    saved,
                )?;
                let mut png = std::io::Cursor::new(Vec::new());
                image::DynamicImage::ImageRgba8(capture)
                    .write_to(&mut png, image::ImageFormat::Png)?;
                if let Some(neighbor) = neighbor_scene {
                    if matches!(failure, Some(InsertBeforeText)) {
                        let path = root.join(format!("{document}.content"));
                        let mut table: serde_json::Value = serde_json::from_slice(&std::fs::read(&path)?)?;
                        assert_eq!(table["cPages"]["pages"][1]["id"], buddy.to_string());
                        table["cPages"]["pages"][1]["template"]["value"] = serde_json::json!("P Lines medium");
                        std::fs::write(path, serde_json::to_vec(&table)?)?;
                    }
                    std::fs::write(root.join(document.to_string()).join(format!("{buddy}.rm")), neighbor)?;
                }
                native.declare_displayed_writer_png(png.get_ref());
                Ok(root)
            })
            .transpose()?;
        let deletion_case = stock_assigned.filter(|case| {
            matches!(
                case,
                StockOpening::DeletedTwice
                    | StockOpening::LegacyDeleted
                    | StockOpening::RemovedHistory
                    | StockOpening::RestoredDeleted
                    | StockOpening::RestoredMissing
                    | StockOpening::RestoredMoved
                    | StockOpening::RestoredLocalAttempt
                    | StockOpening::MovedPage
                    | StockOpening::NativeDeleted
                    | StockOpening::UnprovenDeletion
                    | StockOpening::UncertainAppend
            )
        });
        let mut earlier_conversations = Vec::new();
        let mut replacement_conversation = None;
        let mut restored_actor = None;
        if let Some(deletion) = deletion_case {
            let root = ordinary_source_fixture
                .as_ref()
                .context("stock fixture missing")?;
            let path = root.join(format!("{document}.content"));
            let mut saved: serde_json::Value = serde_json::from_slice(&std::fs::read(&path)?)?;
            for (index, page) in saved["cPages"]["pages"]
                .as_array_mut()
                .unwrap()
                .iter_mut()
                .enumerate()
            {
                page["idx"] = serde_json::json!({"value": format!("{index:04}")});
            }
            let store = if matches!(
                deletion,
                StockOpening::RestoredDeleted
                    | StockOpening::RestoredMissing
                    | StockOpening::RestoredMoved
                    | StockOpening::RestoredLocalAttempt
            ) {
                let source = base.join("original-profile");
                let original = crate::config::Config {
                    paths: StorePaths {
                        data: source.join("data"),
                        cache: source.join("cache"),
                        credentials: source.join("credentials"),
                    },
                    ..Default::default()
                };
                let store = crate::reader_runtime::ordinary_store(&original, None)
                    .map_err(|report| report.into_ordinary_startup_error())?;
                restored_actor = Some(store.actor_id);
                store
            } else {
                Arc::new(Store::open(config.paths.clone())?)
            };
            let ledger = Ledger::new(store);
            let seed = RecognitionProbe {
                early_source: Some((source_facts.clone(), Rc::new(RefCell::new(None)))),
                ordinary_source_fixture: Some(root.clone()),
                ..RecognitionProbe::default()
            };
            let mut conversation = crate::writer::stage(
                Ledger::binding_id(document, page),
                "source-page-conversation",
            );
            let mut blank = std::io::Cursor::new(Vec::new());
            image::DynamicImage::ImageRgba8(image::RgbaImage::from_pixel(
                1404,
                1872,
                image::Rgba([255; 4]),
            ))
            .write_to(&mut blank, image::ImageFormat::Png)?;
            let mut predecessor = None;
            // Replace twice so both earlier native receipts must match their
            // own conversations before one new insertion beside the neighbor.
            let count = if native_deleted || deletion == StockOpening::DeletedTwice {
                2
            } else {
                1
            };
            for _ in 0..count {
                ledger.create(conversation, ConversationId::new_v4(), 1)?;
                let stock_operation = if native_deleted {
                    None
                } else {
                    Some(crate::device::stock_notebook::fixture_dispatch_claim(
                        &ledger.store().paths.data,
                        StockAppendSource {
                            facts: &source_facts,
                            after_deleted: predecessor,
                            operation: None,
                        },
                    )?)
                };
                if deletion == StockOpening::UncertainAppend {
                    break;
                }
                if deletion == StockOpening::LegacyDeleted {
                    crate::device::stock_notebook::fixture_age_claim(
                        &ledger.store().paths.data,
                        &source_facts,
                    )?;
                }
                let target = ConversationId::new_v4();
                let target_key = Uuid::parse(&target.to_string()).unwrap();
                let insertion = remarkable_open_sdk::native_adapter::InsertAfter {
                    source: source_facts.clone(),
                    target: target_key,
                };
                let target_facts = ReaderFacts::new(
                    remarkable_open_sdk::PageKey {
                        document: document_key,
                        page: target_key,
                    },
                    insertion.expected_after_order(),
                )
                .unwrap();
                if native_deleted {
                    use remarkable_open_sdk::native_adapter::{
                        Command, ConnectionIdentity, Frame, Message,
                    };
                    let request = Frame {
                        scope: ConnectionIdentity {
                            runtime: RuntimeIdentity {
                                boot: operation().0,
                                profile_sha256: [1; 32],
                                adapter_sha256: [2; 32],
                                executable_sha256: [3; 32],
                                pid: 1,
                                start_ticks: 1,
                                activation: operation().0,
                            },
                            connection: operation().0,
                            server_nonce: Some(operation().0),
                        },
                        sequence: 1,
                        operation: operation(),
                        message: Message::Request(Command::InsertAfter(insertion)),
                    };
                    super::super::super::resident_client::seed_insertion(
                        ledger.store(),
                        conversation,
                        &request,
                        Some(Reply::InsertionObserved {
                            target: target_facts.page(),
                            after_order: target_facts.order().to_vec(),
                        }),
                    )?;
                    seed.bind_fixture_page(&ledger, conversation, &target_facts, None, None)?;
                } else if deletion == StockOpening::LegacyDeleted {
                    // A generic acknowledged native binding can coexist with an
                    // uncertain legacy stock claim after the SDK journal is gone.
                    seed.bind_fixture_page(&ledger, conversation, &target_facts, None, None)?;
                } else {
                    seed.bind_fixture_page(
                        &ledger,
                        conversation,
                        &target_facts,
                        None,
                        Some((blank.get_ref(), stock_operation.unwrap())),
                    )?;
                }
                seed_verified_reply(
                    &ledger,
                    conversation,
                    document,
                    target,
                    "Earlier answer",
                    None,
                )?;
                if deletion == StockOpening::RemovedHistory {
                    let HistoricalPageAssociationInspection::HistoricalCandidate(previous) =
                        ledger.inspect_page_association(conversation, document, target)?
                    else {
                        anyhow::bail!("missing conversation before deletion");
                    };
                    ledger.check_render_setup(&previous, Some(previous.root_revision()))?;
                    ledger.delete(
                        conversation,
                        ConversationId::new_v4(),
                        ledger.expected(Namespace::Conversation, conversation)?,
                        Some(ledger.expected(
                            Namespace::Conversation,
                            Ledger::binding_id(document, target),
                        )?),
                    )?;
                    assert!(ledger.check_render_setup(&previous, None).is_err());
                }
                earlier_conversations.push((
                    conversation,
                    target,
                    ledger.expected(Namespace::Conversation, conversation)?,
                ));
                if matches!(
                    deletion,
                    StockOpening::MovedPage | StockOpening::RestoredMoved
                ) {
                    saved["cPages"]["pages"]
                        .as_array_mut()
                        .unwrap()
                        .push(serde_json::json!({
                            "id": target, "idx": {"value":"0"}, "template": {"value":"Blank"}
                        }));
                    original_order.insert(0, target);
                    source_facts =
                        ReaderFacts::new(source_facts.page(), vec![target_key, source_key])
                            .unwrap();
                } else if !matches!(
                    deletion,
                    StockOpening::UnprovenDeletion | StockOpening::RestoredMissing
                ) {
                    // The native editor retained an integer flag for the removed page on 3.29.
                    let deleted = if native_deleted {
                        serde_json::json!(1)
                    } else {
                        serde_json::json!(true)
                    };
                    saved["cPages"]["pages"]
                        .as_array_mut()
                        .unwrap()
                        .push(serde_json::json!({"id":target, "deleted":{"value":deleted}}));
                }
                predecessor = Some(target);
                conversation = replacement_conversation_id(conversation, target);
            }
            std::fs::write(path, serde_json::to_vec(&saved)?)?;
            replacement_conversation = Some(conversation);
            if restored_actor.is_some() {
                let archive = base.join("notebook-data");
                let exported = ledger.store().export_notebook_backup(&archive)?;
                assert_eq!(exported.format, 6);
                assert!(exported.complete_media && !exported.configuration_included);
                drop(ledger);
                drop(Store::open(config.paths.clone())?);
                restore_bound_reader_profile(&config_path, &archive)?;
            }
        }
        let store = if restored_actor.is_some() {
            crate::reader_runtime::ordinary_store(&config, None)
                .map_err(|report| report.into_ordinary_startup_error())?
        } else {
            Arc::new(Store::open(config.paths.clone())?)
        };
        if let Some(author) = restored_actor {
            assert_ne!(store.actor_id, author);
            let (_, old_page, _) = &earlier_conversations[0];
            let binding = store
                .value(
                    Namespace::Conversation,
                    Ledger::binding_id(document, *old_page),
                )?
                .context("format-6 restore omitted the bound source history")?;
            assert_eq!(binding.actor_id, author);
            assert!(!store.paths.data.join("stock-notebook-append").exists());
            assert!(super::super::super::resident_client::attempts(&store)?.is_empty());
            if deletion_case == Some(StockOpening::RestoredLocalAttempt) {
                crate::device::stock_notebook::fixture_dispatch_claim(
                    &store.paths.data,
                    StockAppendSource {
                        facts: &source_facts,
                        after_deleted: None,
                        operation: None,
                    },
                )?;
            }
        }
        let ledger = Ledger::new(store.clone());
        let (mut workflow, events, _notify) =
            workflow_with_store(mode, vec![], Duration::ZERO, &store);
        let reading_progress = upgraded_binding.is_some();
        if matches!(saved_readback, Some(SavedReadback::WithUnsentDraft { .. })) {
            events
                .borrow_mut()
                .extend(["ink available", "local question"]);
        }
        if reading_progress
            || long_order.is_some()
            || matches!(after_oversized, Some(OversizedObservation::EditorFullOrder))
        {
            events.borrow_mut().push("long Reader editor");
        }
        if reading_progress {
            events.borrow_mut().push("progress available");
            if notice_readback {
                events.borrow_mut().push("progress refused");
            } else {
                events.borrow_mut().push("keep progress attached");
            }
        }
        if let Some(timing) = title_save {
            super::super::FULL_RENDER_INSPECTIONS.set(0);
            events.borrow_mut().push("progress available");
            if timing == TitleSave::DuringAnswer {
                events.borrow_mut().push("publish during heading");
            }
            if timing == TitleSave::NoWatch {
                events.borrow_mut().push("progress refused");
            }
        }
        if stock_assigned == Some(StockOpening::Occupied) {
            let root = ordinary_source_fixture
                .as_ref()
                .context("stock fixture missing")?;
            let path = root.join(document.to_string()).join(format!("{buddy}.rm"));
            // Stock saved unrelated ink before this processing path can bind.
            // Leave the page table at its original single-page snapshot.
            std::fs::write(
                path,
                include_bytes!("../../../../tests/fixtures/notebook-ink/pens-small.rm"),
            )?;
        }
        let stock_content_after_append = if let Some(
            opening @ (StockOpening::SavedTable
            | StockOpening::ChangedBacking
            | StockOpening::ChangedSavedPrefix),
        ) = stock_assigned
        {
            let root = ordinary_source_fixture
                .as_ref()
                .context("stock fixture missing")?;
            let path = root.join(format!("{document}.content"));
            let mut content: serde_json::Value = serde_json::from_slice(&std::fs::read(&path)?)?;
            if opening == StockOpening::ChangedBacking {
                content["fileType"] = serde_json::json!("pdf");
            } else {
                content["cPages"]["pages"]
                    .as_array_mut()
                    .unwrap()
                    .push(serde_json::json!({"id": buddy, "template": {"value": "Blank"}}));
                content["cPages"]["lastOpened"] =
                    serde_json::json!({"value": buddy, "timestamp": "1:2"});
                if opening == StockOpening::ChangedSavedPrefix {
                    content["cPages"]["pages"][0]["id"] =
                        serde_json::json!(ConversationId::new_v4());
                }
            }
            Some((path, serde_json::to_vec(&content)?))
        } else {
            None
        };
        let (observed_open_page, switch) = native.opened_page_probe();
        let removed = saved_readback == Some(SavedReadback::DestinationDeleted);
        let observed_removal = switch.with_file_name("observed-source-after-removal");
        let (other_document, other_page) = if removed {
            // Removing Buddy's newly added page leaves only the original handwriting.
            (document, page)
        } else {
            (ConversationId::new_v4(), ConversationId::new_v4())
        };
        let position = native.successor_position();
        if reuse {
            // The binding predates the user's new page at the back of the notebook.
            if saved_readback == Some(SavedReadback::Exact) {
                revisited_order.push(ConversationId::new_v4());
            }
            native.declare_source_order(&revisited_order);
        } else if long_order.is_some() {
            native.declare_source_order(&original_order);
        } else if stock_adjacent {
            native.declare_source_order(&[page, buddy]);
        } else if stock_assigned.is_some() {
            native.declare_source_order(&original_order);
        }
        let case = format!(
            "only mode={only_mode:?}, reuse={reuse}, switch={switch_page}, failure={failure:?}, after oversized={after_oversized:?}, saved readback={saved_readback:?}"
        );
        let runtime = native
            .start_with_store(store.clone(), mode, Duration::from_secs(10))
            .with_context(|| case.clone())?;
        let owner = workflow.resident_source.as_mut().unwrap();
        owner.selection = InstalledReaderSelection::fixture_for_installed_output(
            &base.join("output-profile"),
            runtime.identity(),
        )?;
        owner.session = Some(Box::new(OwnedSession {
            runtime,
            _fixture: native,
            events: events.clone(),
            delivery_fault: false,
            observe_file_change: None,
            writer_slot: None,
            writer_slot_fault: false,
            refinement_slot: None,
        }));
        if depart_after_opening {
            std::fs::write(
                switch.with_file_name("switch-after-observed-target"),
                serde_json::to_vec(&[other_document, other_page])?,
            )?;
            events.borrow_mut().push("depart after observing target");
        }
        if interrupted_binding {
            events
                .borrow_mut()
                .push("interrupt before observing insertion");
        }
        if editing_question
            || (saved_readback == Some(SavedReadback::ConfirmedBeforeLeaving) && failure.is_none())
        {
            owner.editor.enable_shortcut_fixture();
        }
        let submit_during_answer =
            matches!(failure, Some(SubmissionFailure::SupersededAnswer { .. }));
        let followup = match failure {
            Some(SubmissionFailure::SupersededAnswer { after_commit: true }) => "multiply by ×2",
            _ => "double that",
        };
        if let Some(SubmissionFailure::SupersededAnswer { after_commit }) = failure {
            owner.editor.enable_shortcut_fixture();
            owner.editor.scripted_followup = Some(Followup {
                // A control key must leave the first reply alone. The native
                // editor can accept a multiplication sign on the next Return.
                unsupported: Some("multiply by \x1b"),
                text: followup,
                after_commit,
                queued: None,
                document,
                observed_page: observed_open_page.clone(),
                events: events.clone(),
            });
        }
        let was_classified = Rc::new(Cell::new(None));
        let written = Rc::new(RefCell::new(Vec::new()));
        let rendered_pages = Rc::new(RefCell::new(Vec::new()));
        const EARLIER_SCENE: &str =
            "ReMarkableBuddies\n\nQ: Earlier question\n\nA: Earlier answer\n";
        let previous = match (reuse, upgraded_binding) {
            (true, Some(UpgradeEdit::BeforeBaseline)) if !notice_readback => {
                concat!(
                    "ReMarkableBuddies\n\nQ: Earlier question\n\nA: Earlier answer\n",
                    "\nUser's saved annotation\n"
                )
            }
            (true, _) => EARLIER_SCENE,
            (false, _) => "",
        };
        let scene = if blank_start {
            Some(Rc::new(RefCell::new(Vec::new())))
        } else {
            saved_readback.map(|readback| match readback {
                SavedReadback::DuringRender | SavedReadback::FirstScene(_) => written.clone(),
                _ if reuse => Rc::new(RefCell::new(vec![previous.to_owned()])),
                _ => Rc::new(RefCell::new(Vec::new())),
            })
        };
        let source_digest = Rc::new(RefCell::new(None));
        let stock_navigation = stock_adjacent.then(|| Rc::new(RefCell::new(Vec::new())));
        let math_answer = matches!(
            title_save,
            Some(TitleSave::BeforeAnswer | TitleSave::DuringAnswer)
        );
        let invalid_answer = matches!(failure, Some(SubmissionFailure::InvalidAnswer));
        let expected_answer = if invalid_answer {
            "NONE".to_owned()
        } else if math_answer {
            cited_math_answer()
        } else {
            "Four.".to_owned()
        };
        let mut backend = RecognitionProbe {
            conversation: was_classified.clone(),
            confirmed_source: true,
            early_source: Some((source_facts.clone(), source_digest.clone())),
            ordinary_source_fixture,
            stock_notebook_page: stock_assigned.filter(|_| !native_deleted).map(|opening| {
                let observed = (opening != StockOpening::Unobserved).then(|| {
                    let mut order = source_facts.order().to_vec();
                    order.push(buddy_key);
                    if opening == StockOpening::ReorderedLivePrefix {
                        order.swap(0, 1);
                    }
                    order
                });
                StockNotebookProbe {
                    selection: observed_open_page.with_file_name("stock-assigned-page"),
                    target: buddy_key,
                    observed_order: observed,
                }
            }),
            stock_content_after_append,
            stock_navigation: stock_navigation.clone(),
            stock_swipe_events: reuse_long.then(|| events.clone()),
            native_insert_with_swipes: insert_before_neighbor || reuse_long,
            reject_stock_neighbor,
            ordinary_neighbor: native_deleted || insert_before_neighbor,
            unwritten_scene_root: matches!(saved_readback, Some(SavedReadback::FirstScene(_)))
                .then(|| base.join("stock-notebook")),
            first_scene_save: saved_readback.and_then(|readback| match readback {
                SavedReadback::FirstScene(save) => Some(save),
                _ => None,
            }),
            leave_on_recovery_rejection: (interrupted_binding && switch_page)
                .then(|| (switch.clone(), [other_document, other_page])),
            successor: (reuse
                || stock_adjacent
                || resume_unwritten
                || interrupted_binding
                || native_deleted)
                .then(|| SuccessorProbe {
                    position: position.clone(),
                    interrupt_restore: false,
                }),
            rendered_text: Some(written.clone()),
            rendered_pages: (confirms_deletion_writes || insert_before_neighbor)
                .then(|| rendered_pages.clone()),
            title_events: (title_save.is_some() || reuse || resume_unwritten || writer_readback)
                .then(|| events.clone()),
            unavailable_title_watch: Cell::new(title_save == Some(TitleSave::NoWatch)),
            fail_title_input: title_save == Some(TitleSave::PartialInput),
            saved_reader_scene: scene.clone(),
            // Both saved headings and reopened questions work without a key mapping.
            refuse_new_reader_text: (reuse && saved_readback == Some(SavedReadback::Exact))
                || title_save == Some(TitleSave::BeforeAnswer),
            editor_answer: math_answer
                || title_save == Some(TitleSave::LateFailure)
                || writer_readback
                || (reuse && (saved_readback == Some(SavedReadback::Exact) || missing_key))
                || uncertain_answer,
            reader_switch: (leave_after_title
                || late_question
                || notice_readback
                || writer_readback
                || depart_before_save)
                .then(|| switch.clone()),
            native_question_scene: submit_during_answer
                || late_question
                || saved_readback == Some(SavedReadback::ConfirmedBeforeLeaving),
            saved_reader_procedure: match saved_readback {
                Some(
                    SavedReadback::WithUnsentDraft { .. }
                    | SavedReadback::DraftWhileAnswering
                    | SavedReadback::EditedWhileAnswering
                    | SavedReadback::ReaderNotice
                    | SavedReadback::WriterDraft,
                ) => Some(crate::conversation::INSTALLED_SUBMITTED_READBACK),
                _ if blank_start => Some(crate::conversation::INSTALLED_SUBMITTED_READBACK),
                _ => cleanup_settled.then_some("installed-quiet-fresh-scene-exact-readback-v1"),
            },
            fail_after_answer_input: uncertain_answer,
            expire_after_question: refuse_at == Some(1) && !switch_page,
            save_question_on_input: missing_key,
            legacy_answer_binding,
            old_binding_producer: upgraded_binding.is_some(),
            edit_before_reader_input: upgraded_binding == Some(UpgradeEdit::AfterBaseline),
            report_binding_session: saved_readback == Some(SavedReadback::PriorSession),
            ..RecognitionProbe::default()
        };
        let with_history = upgraded_binding.is_some() || (writer_readback && reuse);
        let existing_conversation = if reuse {
            let conversation = ConversationId::new_v4();
            ledger.create(conversation, ConversationId::new_v4(), 1)?;
            // This page already belonged to the conversation before this session started.
            backend.bind_opened_page(&ledger, conversation, &existing_facts, None)?;
            backend.early_source.as_mut().unwrap().0 = ReaderFacts::new(
                source_facts.page(),
                revisited_order
                    .iter()
                    .map(|id| Uuid::parse(&id.to_string()).unwrap())
                    .collect(),
            )
            .unwrap();
            if with_history {
                seed_verified_reply(
                    &ledger,
                    conversation,
                    document,
                    buddy,
                    EARLIER_SCENE,
                    notice_readback.then(|| &backend.early_source.as_ref().unwrap().0),
                )?;
            }
            Some(conversation)
        } else {
            None
        };
        workflow.device = Box::new(
            RefusingBackend::with_resident_releases(
                (0..1
                    + usize::from(after_oversized.is_some() || scene.is_some())
                    + usize::from(resume_unwritten))
                    .map(|_| {
                        let mut input = released(Instant::now());
                        if blank_start {
                            input.gesture = ResidentGesture::BlankStart;
                        }
                        input
                    })
                    .collect(),
            )
            .with_test_output(Box::new(backend)),
        );
        let dispatch =
            Dispatch::local(&config, &ledger)?.with_regional_writer_model("fixture".into());
        // The model skips its routing slot in Reader-only mode. Faults count
        // actual requests, so step zero is recognition in either mode.
        let first_step = usize::from(!writer_enabled);
        let steps = Rc::new(Cell::new(first_step));

        let model = PageFirstModel {
            case: case.clone(),
            title_save,
            writer_readback,
            reading_progress: reading_progress.then(|| events.clone()),
            question_display: scene.clone().map(|scene| QuestionDisplay {
                events: events.clone(),
                writes: written.clone(),
                scene,
                previous: previous.to_owned(),
                readback: saved_readback,
            }),
            inner: SubmissionModel {
                reference: None,
                guidance: None,
                submission,
                last_visible_text: None,
                expect_reopened_history: with_history,
                steps: steps.clone(),
                source: Rc::new(RefCell::new(None)),
                images: vec![],
                text: vec![],
            },
            observed_open_page: observed_open_page.clone(),
            preserved_neighbor: insert_before_neighbor.then_some(buddy),
            switch_notebook: (switch_page && !editing_question).then_some(NotebookSwitch {
                signal: switch.clone(),
                step: usize::from(!writer_enabled)
                    + usize::from(saved_readback.is_some() && !leave_after_title),
                destination: [other_document, other_page],
                confirm_save_first: leave_after_title
                    || saved_readback == Some(SavedReadback::ConfirmedBeforeLeaving),
            }),
            source_digest: source_digest.clone(),
            first: true,
            answer: long_answer
                .clone()
                .unwrap_or_else(|| expected_answer.clone()),
            legacy_answer_binding,
            refuse_at: refuse_at.map(|step| first_step + step),
            submit_during_answer,
            fail_source_readback: readback_fault.map(|step| (store.clone(), step)),
            reader_enabled,
            writer_enabled,
            reader_proposal,
            unclear_web,
            marked_question: matches!(
                saved_readback,
                Some(SavedReadback::WithUnsentDraft { marked: true, .. })
            ),
            fresh_page: !reuse,
            preference_file: edit_preference.then(|| config_path.clone()),
            skip_question_display_while_away: resume_unwritten.then(|| switch.clone()),
            replacement_history: deletion_case.map(|_| false),
            target_geometry: store.source_target_generation()?.is_some(),
        };
        assert!(workflow.wait_for_idle_batch(None, Some(&config))?);
        let mut service = Orchestrator::new(workflow, model, Ledger::new(store.clone()));
        let live = if edit_preference {
            let endpoint = crate::config::personalization::start_live(&config, store.clone())?;
            crate::config::personalization::fixture_save_live(
                &config_path,
                NEXT_WRITER_PREFERENCE,
            )?;
            Some(endpoint)
        } else {
            None
        };
        if let Some((observation, path)) = oversized_source {
            let error = service
                .run_iteration_with_trigger(false, Some(&dispatch), Some(&config))
                .expect_err("the resident profile cannot capture the oversized order");
            let expected = match observation {
                OversizedObservation::NativeRefusal => "Resident source observation refused",
                OversizedObservation::FullOrder => "supports at most 17 pages (observed 18)",
                OversizedObservation::EditorFullOrder => {
                    "supports at most 257 pages (observed 258)"
                }
            };
            assert!(error.to_string().contains(expected), "{error:#}");
            let expected_events: &[&str] = match observation {
                OversizedObservation::EditorFullOrder => &["long Reader editor", "observe"],
                _ => &["observe"],
            };
            assert_eq!(events.borrow().as_slice(), expected_events);
            assert_eq!(steps.get(), 0);
            assert!(!observed_open_page.exists());
            assert!(written.borrow().is_empty());
            assert!(super::super::super::resident_client::attempts(&store)?.is_empty());
            std::fs::remove_file(path)?;
        }
        let derivations = crate::device::screenshot::Screenshot::reader_image_derivations();
        let result = service.run_iteration_with_trigger(
            after_oversized.is_some(),
            Some(&dispatch),
            Some(&config),
        );
        if reading_progress && !notice_readback {
            let events = events.borrow();
            let offer = events
                .iter()
                .position(|e| *e == "progress requested")
                .unwrap();
            assert_eq!(
                events.get(offer + 1),
                Some(&"progress detached"),
                "{case}: {events:?}"
            );
        }
        // The editor case after rejecting an oversized source starts a new
        // one-page notebook. The long ink case inserts in the middle.
        let editor_append = matches!(after_oversized, Some(OversizedObservation::EditorFullOrder));
        if editor_append
            || matches!(
                failure,
                Some(
                    InsertBeforeInk
                        | InsertBeforeInkLong(
                            remarkable_open_sdk::native_adapter::MAX_EDITOR_ORIGINAL_PAGES
                        )
                )
            )
        {
            let events = events.borrow();
            let captured = events.iter().position(|event| *event == "capture").unwrap();
            let inserted = events.iter().position(|event| *event == "insert").unwrap();
            let opening = &events[captured + 1..inserted];
            if editor_append || long_order.is_some() {
                assert!(opening.is_empty(), "{case}: {opening:?}");
            } else {
                assert!(opening.contains(&"reconnect"));
                assert!(opening.contains(&"observe"));
            }
            assert!(!opening.contains(&"editor delivery"));
            let rendering = &events[inserted + 1..];
            assert_eq!(rendering.first(), Some(&"observe"), "{case}");
            assert!(rendering.contains(&"reconnect"));
            assert!(!rendering
                .windows(2)
                .any(|pair| pair == ["editor delivery", "observe"]));
        }
        if long_order == Some(remarkable_open_sdk::native_adapter::MAX_EDITOR_CAPTURE_PAGES) {
            let error = result.expect_err("a full notebook cannot accept another conversation");
            assert!(
                format!("{error:#}").contains("native insertion order bound"),
                "{error:#}"
            );
            assert_eq!(steps.get(), 0);
            assert!(written.borrow().is_empty());
            assert!(super::super::super::resident_client::attempts(&store)?.is_empty());
            drop((service, ledger, store));
            std::fs::remove_dir_all(base)?;
            continue;
        }
        if let Some(
            deletion @ (StockOpening::LegacyDeleted
            | StockOpening::MovedPage
            | StockOpening::UnprovenDeletion
            | StockOpening::UncertainAppend
            | StockOpening::RestoredMoved
            | StockOpening::RestoredMissing
            | StockOpening::RestoredLocalAttempt),
        ) = deletion_case
        {
            let error =
                result.expect_err("unproven stock outcome must not start another conversation");
            let expected = match deletion {
                StockOpening::UncertainAppend => "stock append was already attempted",
                StockOpening::LegacyDeleted => {
                    "historical stock append claim has no matching binding"
                }
                StockOpening::MovedPage | StockOpening::RestoredMoved => {
                    "prior Buddy page may still exist"
                }
                StockOpening::RestoredLocalAttempt => {
                    "local stock append remains unresolved after restore"
                }
                _ => "deletion of the prior Buddy page could not be verified",
            };
            assert!(format!("{error:#}").contains(expected), "{error:#}");
            assert_eq!(steps.get(), 0);
            assert!(!observed_open_page.exists());
            assert!(written.borrow().is_empty());
            let journal = store.paths.data.join("stock-notebook-append");
            if matches!(
                deletion,
                StockOpening::RestoredMoved | StockOpening::RestoredMissing
            ) {
                assert!(!journal.exists());
            } else {
                assert_eq!(std::fs::read_dir(journal)?.count(), 1);
            }
            for (prior, _, revision) in earlier_conversations {
                assert_eq!(ledger.expected(Namespace::Conversation, prior)?, revision);
            }
            drop((live, service, dispatch, ledger, store));
            std::fs::remove_dir_all(base)?;
            continue;
        }
        if let Some(SubmissionFailure::SupersededAnswer { after_commit }) = failure {
            result?;
            assert_eq!(
                steps.get(),
                2,
                "recognition and the original provider request"
            );
            let mut workflow = service.into_workflow();
            assert!(workflow.has_editor_successor());
            assert!(workflow.wait_for_idle_batch(None, Some(&config))?);
            let offer = workflow
                .take_editor_offer()
                .context("Missing draft handoff")?;
            assert!(workflow.take_editor_offer().is_none());
            let visit = offer.armed.observation().clone();
            let next = offer.retained.context("Draft was not committed")?.user;
            next.check_current(&ledger)
                .context("old failure invalidated the later Submit")?;
            let records = ledger.inspect(next.turn().conversation, false)?;
            let turns: Vec<_> = records
                .iter()
                .filter_map(|record| match record {
                    Record::Turn(turn) => Some((&turn.role, turn.text.as_deref())),
                    _ => None,
                })
                .collect();
            let mut expected = vec![(&Role::User, Some(QUESTION))];
            if after_commit {
                expected.push((&Role::Assistant, Some("Four.")));
                assert!(records.iter().any(|record| matches!(record,
                    Record::Turn(turn) if turn.role == Role::Assistant
                        && turn.outcome == Outcome::Generated && turn.completion.is_none()
                )));
            }
            expected.push((&Role::User, Some(followup)));
            assert_eq!(turns, expected);
            assert!(!written.borrow().iter().any(|write| write.contains("A:")));
            let owner = workflow.resident_source.as_mut().unwrap();
            assert!(
                owner.native_reply_identity().is_some(),
                "old request still active"
            );
            assert_eq!(
                events
                    .borrow()
                    .iter()
                    .filter(|e| **e == "draft offered")
                    .count(),
                1
            );
            assert!(events.borrow().contains(&"unsupported draft offered"));
            assert!(!events.borrow().contains(&"session closed after offer"));
            let peer = owner
                .editor
                .pending_draft
                .take()
                .context("Lost draft connection")?;
            let submitted = peer
                .acknowledge(&ledger, offer.draft, next)?
                .context("Draft not cleared")?;
            super::installed_reader_memory::check_submitted_reader(
                &ledger,
                &config,
                submitted,
                visit,
                Some((QUESTION, after_commit.then_some(("Four.", "generated")))),
                None,
                None,
            )?;
            drop((workflow, dispatch, ledger, store));
            std::fs::remove_dir_all(base)?;
            continue;
        }
        if let Some(timing) = title_save {
            let heading = format!("{}\n\n", crate::conversation_layout::CONVERSATION_TITLE);
            let writes = written.borrow();
            assert_eq!(
                events
                    .borrow()
                    .iter()
                    .filter(|event| **event == "progress requested")
                    .count(),
                usize::from(matches!(
                    timing,
                    TitleSave::BeforeAnswer | TitleSave::NoWatch
                )),
                "only the displayed question can offer progress, once"
            );
            if timing != TitleSave::PartialInput {
                assert!(writes.first().unwrap().starts_with(&heading));
                assert_eq!(writes.concat().matches(&heading).count(), 1);
            }
            let attempts = super::super::super::resident_client::attempts(&store)?;
            let [attempt] = attempts.as_slice() else {
                anyhow::bail!("expected exactly one inserted conversation");
            };
            let opened = ConversationId::parse_str(&std::fs::read_to_string(observed_open_page)?)?;
            assert_ne!(opened, page);
            let scene = scene.context("expected a saved Reader scene fixture")?;
            match timing {
                TitleSave::BeforeAnswer | TitleSave::DuringAnswer | TitleSave::NoWatch => {
                    result?;
                    assert_eq!(steps.get(), 2);
                    if timing == TitleSave::BeforeAnswer {
                        assert_eq!(
                            super::super::FULL_RENDER_INSPECTIONS.get(),
                            2,
                            "question and answer"
                        );
                    }
                    if timing != TitleSave::NoWatch {
                        let events = events.borrow();
                        let handoff = events
                            .iter()
                            .position(|e| *e == "recognition dispatched")
                            .unwrap();
                        let next = &events[handoff + 1..];
                        assert!(
                            next.contains(&"opened renderer"),
                            "the reply uses the same opening"
                        );
                        assert_eq!(
                            next.iter().find(|e| matches!(**e, "reconnect" | "observe")),
                            Some(&"reconnect"),
                            "fresh connection after the heading: {events:?}"
                        );
                        // This renderer uses one guarded step per write. If the
                        // title saves late, the question and answer share a step.
                        assert_eq!(
                            events[handoff + 1..]
                                .iter()
                                .filter(|e| **e == "observe")
                                .count(),
                            writes.len() - 1,
                            "one live selection per write after the heading: {events:?}"
                        );
                    }
                    let question = handwritten_question(title_save);
                    assert_eq!(
                        writes.concat(),
                        format!("{heading}About: 24 / 6\nQ: {question}\n\nA: {expected_answer}\n")
                    );
                    scene.borrow_mut().push(writes.concat());
                    let mut workflow = service.into_workflow();
                    workflow
                        .resident_source
                        .as_mut()
                        .unwrap()
                        .progress_idle(workflow.service_health.as_mut().unwrap())?;
                    assert!(ledger.inspect(attempt.conversation, false)?.iter().any(|record| {
                        matches!(record, Record::Turn(turn) if turn.text.as_deref() == Some(expected_answer.as_str())
                            && turn.outcome == Outcome::Completed && turn.completion.is_some())
                    }));
                    drop(workflow);
                }
                TitleSave::LeaveAfterTitle | TitleSave::SaveAfterLeaving => {
                    result.context("the original Reader request did not finish while away")?;
                    assert_eq!(steps.get(), 2, "expected one interpretation and one answer");
                    assert_eq!(writes.as_slice(), [heading.as_str()]);
                    assert_eq!(scene.borrow().as_slice(), [heading.as_str()]);
                    assert_eq!(
                        serde_json::from_slice::<[ConversationId; 2]>(&std::fs::read(&switch)?)?,
                        [other_document, other_page],
                    );
                    let HistoricalPageAssociationInspection::HistoricalCandidate(binding) =
                        ledger.inspect_page_association(attempt.conversation, document, opened)?
                    else {
                        anyhow::bail!("expected the original conversation binding");
                    };
                    // The production lookup checks the question, page, original
                    // capture and revisions as well as the exact title save.
                    let expected_scene = crate::storage::digest(heading.as_bytes());
                    assert!(ledger
                        .unwritten_reader_reply(
                            &binding,
                            &crate::storage::digest(b"changed scene")
                        )?
                        .is_none());
                    check_single_reader_return(&ledger, &binding, &expected_scene)?;
                    drop(service);
                }
                TitleSave::LateFailure => {
                    assert!(result.is_err());
                    assert_eq!(steps.get(), 1);
                    let question = handwritten_question(title_save);
                    let notice = "The response service could not complete this request.";
                    assert_eq!(
                        writes.as_slice(),
                        [heading, format!("Q: {question}\n\nA: {notice}\n")]
                    );
                    drop(service);
                }
                TitleSave::BeforeDispatchFailure | TitleSave::ProviderRefused => {
                    assert!(result.is_err(), "recognition failed");
                    assert_eq!(
                        events.borrow().contains(&"recognition dispatched"),
                        timing == TitleSave::ProviderRefused
                    );
                    assert_eq!(writes.len(), 2);
                    assert!(writes[1].starts_with("A: "));
                    assert!(!writes[1].contains(QUESTION));
                    drop(service);
                }
                TitleSave::PartialInput => {
                    assert_eq!(writes.as_slice(), ["ReMarkable"]);
                    assert_eq!(
                        steps.get(),
                        2,
                        "retain the original model request after uncertain title input"
                    );
                    assert!(ledger.inspect(attempt.conversation, false)?.iter().any(|record| {
                        matches!(record, Record::Turn(turn) if turn.text.as_deref() == Some("Four.")
                            && matches!(turn.outcome, Outcome::AwaitingPage { .. }))
                    }));
                    drop(service);
                }
                TitleSave::Edited => {
                    assert!(
                        result.is_ok()
                            || result.is_err_and(|error| {
                                format!("{error:#}")
                                    .contains("could not confirm the submitted text")
                            })
                    );
                    assert_eq!(writes.as_slice(), [heading]);
                    assert_eq!(
                        scene.borrow().last().map(String::as_str),
                        Some("Independent user edit")
                    );
                    drop(service);
                }
            }
            drop((live, dispatch, ledger, store));
            std::fs::remove_dir_all(base)?;
            continue;
        }
        if upgraded_binding == Some(UpgradeEdit::AfterBaseline) {
            let error = result.expect_err("a scene edit after the prewrite baseline must refuse");
            assert!(
                format!("{error:#}").contains("upgraded Reader scene changed"),
                "{error:#}"
            );
            assert_eq!(steps.get(), 1, "no answer request after an unsafe prewrite");
            assert!(written.borrow().is_empty());
            assert_eq!(
                scene.as_ref().unwrap().borrow().last().map(String::as_str),
                Some("Change during the request"),
            );
            assert!(super::super::super::resident_client::attempts(&store)?.is_empty());
            drop((service, ledger, store));
            std::fs::remove_dir_all(base)?;
            continue;
        }
        if let Some(navigation) = stock_navigation {
            use remarkable_open_sdk::navigation::LogicalDirection::{Next, Previous};
            assert!(!store.paths.data.join("stock-notebook-append").exists());
            assert_eq!(
                super::super::super::resident_client::attempts(&store)?.len(),
                usize::from(insert_before_neighbor),
            );
            let lag_log = position.with_file_name("stock-selection-lagged");
            if !insert_before_neighbor && (!reuse || reject_stock_neighbor) {
                let error = result.expect_err("a rejected successor cannot open a conversation");
                let outcome = if reject_stock_neighbor {
                    assert_eq!(navigation.borrow().as_slice(), &[Next, Previous]);
                    assert_eq!(
                        std::fs::read_to_string(lag_log)?,
                        format!("{page}\n{buddy}\n")
                    );
                    "Unresolved"
                } else {
                    assert!(navigation.borrow().is_empty());
                    assert!(!lag_log.exists());
                    "Unavailable"
                };
                assert!(
                    format!("{error:#}").contains(&format!("Buddy page opening: {outcome}")),
                    "{error:#}"
                );
                assert!(!position.exists(), "the source must remain selected");
                assert_eq!(steps.get(), 0);
                assert!(written.borrow().is_empty());
                drop((service, ledger, store));
                std::fs::remove_dir_all(base)?;
                continue;
            }
            if insert_before_neighbor {
                assert!(
                    navigation.borrow().is_empty(),
                    "do not visit the ordinary neighbor"
                );
                assert!(!lag_log.exists());
            } else {
                assert_eq!(navigation.borrow().as_slice(), &[Next]);
                assert_eq!(std::fs::read_to_string(lag_log)?, format!("{page}\n"));
                assert!(position.exists());
            }
            assert_eq!(result.is_err(), notice_readback, "{case}: {result:#?}");
        }
        if let Some(
            opening @ (StockOpening::Unobserved
            | StockOpening::Occupied
            | StockOpening::ChangedBacking
            | StockOpening::ReorderedLivePrefix
            | StockOpening::ChangedSavedPrefix),
        ) = stock_assigned
        {
            let error = result.expect_err("unsafe stock page must stop before binding");
            assert!(
                match opening {
                    StockOpening::Occupied =>
                        error.is::<crate::device::native_text::PageContainsContent>(),
                    StockOpening::Unobserved | StockOpening::ReorderedLivePrefix =>
                        format!("{error:#}").contains("resident output source/order changed"),
                    StockOpening::ChangedBacking | StockOpening::ChangedSavedPrefix => format!(
                        "{error:#}"
                    )
                    .contains("stock source no longer qualifies as the original Blank notebook"),
                    _ => unreachable!(),
                },
                "{error:#}"
            );
            assert_eq!(steps.get(), 0);
            assert_eq!(
                observed_open_page.exists(),
                opening != StockOpening::Unobserved
            );
            assert!(written.borrow().is_empty());
            assert!(super::super::super::resident_client::attempts(&store)?.is_empty());
            let conversation = was_classified.get().context("source was not classified")?;
            assert!(matches!(
                ledger.inspect_page_association(conversation, document, buddy)?,
                HistoricalPageAssociationInspection::Unresolved(_)
            ));
            drop((service, ledger, store));
            std::fs::remove_dir_all(base)?;
            continue;
        }
        let result = if matches!(
            notebook_heading,
            Some(NotebookHeading::SavedInk | NotebookHeading::Lined | NotebookHeading::TextAndInk)
        ) {
            result.context("saved handwriting should open the conversation before the model")?;
            let path = base
                .join("stock-source")
                .join(document.to_string())
                .join(format!("{page}.rm"));
            assert_eq!(std::fs::read(path)?, original_ink);
            Ok(())
        } else {
            result
        };
        if matches!(
            notebook_heading,
            Some(
                NotebookHeading::UnsavedOverlay
                    | NotebookHeading::UnknownPaper
                    | NotebookHeading::SavedLegacyText
            )
        ) {
            let error = result.expect_err("ambiguous notebook heading must refuse placement");
            assert!(
                format!("{error:#}").contains("Buddy page opening: Unresolved"),
                "{error:#}"
            );
            assert_eq!(steps.get(), 0);
            assert!(!observed_open_page.exists());
            assert!(written.borrow().is_empty());
            assert!(super::super::super::resident_client::attempts(&store)?.is_empty());
            drop((service, ledger, store));
            std::fs::remove_dir_all(base)?;
            continue;
        }
        if let Some(SubmissionFailure::InterruptBeforeBinding { edited }) = failure {
            let interruption = result.expect_err("the first submission was interrupted");
            assert!(
                format!("{interruption:#}")
                    .to_ascii_lowercase()
                    .contains("canceled"),
                "{interruption:#}"
            );
            assert_eq!(steps.get(), 0);
            assert!(written.borrow().is_empty());
            let history = super::super::super::resident_client::attempts(&store)?;
            let [attempt] = history.as_slice() else {
                anyhow::bail!("expected exactly one insertion");
            };
            let Some(Reply::InsertionObserved { target, .. }) = &attempt.reply else {
                anyhow::bail!("the first insertion acknowledgment was not retained");
            };
            let target = ConversationId::from_bytes(*target.page.as_bytes());
            let conversation = attempt.conversation;
            let original_root = ledger.expected(Namespace::Conversation, conversation)?;
            let operation =
                ConversationId::from_bytes(*attempt.request.frame().operation.0.as_bytes());
            let fingerprint = crate::storage::digest(attempt.request.encoded());
            assert!(!matches!(
                ledger.inspect_page_association(conversation, document, target)?,
                HistoricalPageAssociationInspection::HistoricalCandidate(_)
            ));
            std::fs::write(
                observed_open_page.with_file_name("returned-to-insertion-source"),
                [],
            )?;
            let saved = base.join("stock-notebook");
            let target_key = Uuid::parse(&target.to_string()).unwrap();
            let target_facts = ReaderFacts::new(
                remarkable_open_sdk::PageKey {
                    document: document_key,
                    page: target_key,
                },
                vec![source_key, target_key],
            )
            .unwrap();
            super::super::super::resident_output::development::test_unwritten_notebook_revision(
                &saved,
                &target_facts,
            )?;
            let scene_path = saved
                .join(document.to_string())
                .join(format!("{target}.rm"));
            let mut scene = b"reMarkable .lines file, version=6          ".to_vec();
            // One RMv6 PageInfo block with zero saved text or lines.
            scene.extend([25, 0, 0, 0, 0, 0, 1, 10]);
            for index in 1..=5 {
                scene.extend([(index << 4) | 4, 0, 0, 0, 0]);
            }
            if edited {
                scene = include_bytes!("../../../../tests/fixtures/notebook-ink/pens-small.rm")
                    .to_vec();
            }
            std::fs::write(&scene_path, &scene)?;
            let reopened = service.run_iteration_with_trigger(true, Some(&dispatch), Some(&config));
            if edited {
                let blocked =
                    reopened.expect_err("a page with existing edits must not be recovered");
                if switch_page {
                    assert!(
                        format!("{blocked:#}").contains("resident output source/order changed"),
                        "{blocked:#}"
                    );
                } else {
                    assert!(
                        blocked.is::<crate::device::native_text::PageContainsContent>(),
                        "{blocked:#}"
                    );
                }
                assert_eq!(steps.get(), 0);
                assert!(written.borrow().is_empty());
                assert_eq!(std::fs::read(scene_path)?, scene);
                assert_eq!(
                    ledger.expected(Namespace::Conversation, conversation)?,
                    original_root
                );
                assert!(!matches!(
                    ledger.inspect_page_association(conversation, document, target)?,
                    HistoricalPageAssociationInspection::HistoricalCandidate(_)
                ));
                assert_eq!(
                    super::super::super::resident_client::attempts(&store)?.len(),
                    1
                );
                assert_eq!(
                    std::fs::read_to_string(
                        observed_open_page.with_file_name("last-observed-selection")
                    )?,
                    if switch_page { other_page } else { page }.to_string(),
                    "return only while the rejected neighbor is still selected"
                );
                assert_eq!(position.exists(), switch_page);
                drop((service, ledger, store));
                std::fs::remove_dir_all(base)?;
                continue;
            }
            reopened.context("fresh submission could not recover the acknowledged neighbor")?;
            assert_eq!(steps.get(), 2);
            assert_eq!(
                std::fs::read_to_string(&observed_open_page)?,
                target.to_string()
            );
            assert_eq!(
                events
                    .borrow()
                    .iter()
                    .filter(|event| **event == "insert")
                    .count(),
                1
            );
            assert_eq!(
                super::super::super::resident_client::attempts(&store)?.len(),
                1
            );
            assert!(matches!(
                ledger.inspect_page_association(conversation, document, target)?,
                HistoricalPageAssociationInspection::HistoricalCandidate(binding)
                    if binding.receipt().source.page == page
                        && binding.receipt().operation == operation
                        && binding.receipt().request_fingerprint == fingerprint
            ));
            assert_eq!(written.borrow().len(), 2);
            drop((service, ledger, store));
            std::fs::remove_dir_all(base)?;
            continue;
        }
        if depart_after_opening {
            assert!(written.borrow().is_empty());
            assert_eq!(
                serde_json::from_slice::<[ConversationId; 2]>(&std::fs::read(&switch)?)?,
                [other_document, other_page],
            );
            let attempts = super::super::super::resident_client::attempts(&store)?;
            let (conversation, target) = if let Some(conversation) = existing_conversation {
                assert!(attempts.is_empty(), "reuse must not start an insertion");
                assert!(position.exists());
                (conversation, buddy)
            } else {
                let [attempt] = attempts.as_slice() else {
                    anyhow::bail!("expected exactly one insertion");
                };
                let Some(Reply::InsertionObserved { target, .. }) = &attempt.reply else {
                    anyhow::bail!("insertion acknowledgment was not retained");
                };
                (
                    attempt.conversation,
                    ConversationId::from_bytes(*target.page.as_bytes()),
                )
            };
            assert_eq!(
                std::fs::read_to_string(&observed_open_page)?,
                target.to_string()
            );
            assert!(matches!(
                ledger.inspect_page_association(conversation, document, target)?,
                HistoricalPageAssociationInspection::HistoricalCandidate(binding)
                    if binding.receipt().source.page == page
            ));
            assert_eq!(was_classified.get(), Some(conversation));
            assert_eq!(
                events
                    .borrow()
                    .iter()
                    .filter(|&&event| event == "insert")
                    .count(),
                usize::from(!reuse)
            );
            if submission != Submission::Reader {
                let error = result.expect_err("Writer must still require the foreground");
                assert!(
                    format!("{error:#}").contains("Resident source request canceled"),
                    "{error:#}"
                );
                assert_eq!(steps.get(), usize::from(reader_enabled));
                drop((service, ledger, store));
                std::fs::remove_dir_all(base)?;
                continue;
            }
            result.context("the original captured Reader turn did not finish")?;
            assert_eq!(steps.get() - usize::from(!writer_enabled), 2);
            let records = ledger.inspect(conversation, false)?;
            let turns: Vec<_> = records
                .iter()
                .filter_map(|record| match record {
                    Record::Turn(turn) => Some(turn),
                    _ => None,
                })
                .collect();
            let [question, answer] = turns.as_slice() else {
                anyhow::bail!("expected one original question and answer");
            };
            assert_eq!(
                (question.role.clone(), answer.role.clone()),
                (Role::User, Role::Assistant)
            );
            assert_eq!(question.text.as_deref(), Some(QUESTION));
            assert_eq!(answer.text.as_deref(), Some("Four."));
            assert_eq!(question.exchange, answer.exchange);
            assert!(
                matches!(&answer.outcome, Outcome::AwaitingPage { document: saved_doc, page: saved_page, prewrite: None }
                if *saved_doc == document && *saved_page == target)
            );
            let second_evidence = if resume_unwritten {
                let HistoricalPageAssociationInspection::HistoricalCandidate(binding) =
                    ledger.inspect_page_association(conversation, document, target)?
                else {
                    anyhow::bail!("the unwritten page lost its original binding");
                };
                assert!(ledger.first_scene_output_available(&binding)?);
                // Ordinary Local binding has its own operation, distinct from the insertion.
                let insertion = &attempts[0];
                assert!(binding.locally_installed());
                assert_ne!(
                    binding.receipt().operation.as_bytes(),
                    insertion.request.frame().operation.0.as_bytes()
                );
                assert!(super::super::matches_native_binding(
                    binding.receipt(),
                    insertion
                ));
                let scene_path = base
                    .join("stock-notebook")
                    .join(document.to_string())
                    .join(format!("{target}.rm"));
                if saved_readback == Some(SavedReadback::FirstScene(FirstSceneSave::BeforeInput)) {
                    // Stock materializes the blank page while the user is away.
                    std::fs::write(&scene_path, EMPTY_FIRST_SCENE)?;
                }
                std::fs::write(
                    observed_open_page.with_file_name("returned-to-insertion-source"),
                    [],
                )?;
                std::fs::remove_file(&switch)?;
                std::fs::remove_file(&observed_open_page)?;
                steps.set(usize::from(!writer_enabled));
                super::super::REUSED_OPENING_LOOKUPS.set(0);
                super::super::FULL_RENDER_INSPECTIONS.set(0);
                service.run_iteration_with_trigger(true, Some(&dispatch), Some(&config))?;
                assert_eq!(super::super::REUSED_OPENING_LOOKUPS.get(), 1);
                assert_eq!(steps.get() - usize::from(!writer_enabled), 2);
                assert_eq!(
                    std::fs::read_to_string(&observed_open_page)?,
                    target.to_string()
                );
                assert_eq!(
                    super::super::super::resident_client::attempts(&store)?.len(),
                    1
                );
                assert_eq!(
                    written
                        .borrow()
                        .concat()
                        .matches("ReMarkableBuddies\n\n")
                        .count(),
                    1
                );
                assert_eq!(written.borrow().len(), 3, "heading, question and answer");
                assert_eq!(
                    super::super::FULL_RENDER_INSPECTIONS.get(),
                    written.borrow().len(),
                    "one full binding inspection for each write"
                );
                // Same page, but the second answer advanced the conversation.
                ledger.check_render_setup(&binding, None)?;
                assert!(ledger
                    .check_render_setup(&binding, Some(binding.root_revision()))
                    .is_err());
                assert!(!ledger.first_scene_output_available(&binding)?);
                let after = ledger.inspect(conversation, false)?;
                assert!(after
                    .iter()
                    .any(|record| matches!(record, Record::Turn(turn) if turn == *answer)));
                let fact = after
                    .iter()
                    .find_map(|record| match record {
                        Record::RequestEvidence(fact) if fact.request_turn != question.id => {
                            Some(fact)
                        }
                        _ => None,
                    })
                    .context("second handwritten answer evidence missing")?;
                assert_eq!(fact.evidence_version, 2);
                let evidence_ids = (fact.request_turn, fact.operation, question.id, answer.id);
                assert!(after
                    .iter()
                    .any(|record| matches!(record, Record::Turn(turn)
                    if turn.exchange != answer.exchange && turn.outcome == Outcome::Completed
                        && turn.text.as_deref() == Some("Four."))));
                if binding.receipt().persisted_revision
                    == super::super::super::resident_output::development::UNWRITTEN_SCENE
                {
                    if scene_path.exists() {
                        std::fs::remove_file(&scene_path)?;
                    }
                    std::fs::remove_file(&position)?;
                    std::fs::remove_file(&observed_open_page)?;
                    let model_calls = steps.get();
                    let error = service
                        .run_iteration_with_trigger(true, Some(&dispatch), Some(&config))
                        .expect_err("a missing scene after confirmed output must refuse");
                    assert!(
                        format!("{error:#}")
                            .contains("unwritten Reader scene baseline has already closed"),
                        "{error:#}"
                    );
                    assert_eq!(steps.get(), model_calls);
                    assert_eq!(written.borrow().len(), 3);
                }
                Some(evidence_ids)
            } else {
                None
            };
            drop((live, dispatch, service, ledger));
            assert_eq!(Arc::strong_count(&store), 1, "fixture still owns the Store");
            drop(store);
            if let Some((request, operation, prior_question, prior_answer)) = second_evidence {
                let reopened = Ledger::new(Arc::new(Store::open(config.paths.clone())?));
                let records = reopened.inspect(conversation, false)?;
                let original = records
                    .iter()
                    .find_map(|record| match record {
                        Record::RequestEvidence(evidence)
                            if evidence.request_turn == prior_question =>
                        {
                            Some(evidence)
                        }
                        _ => None,
                    })
                    .context("first handwritten answer evidence missing after Store reopened")?;
                assert_eq!(original.evidence_version, 1);
                assert!(serde_json::to_value(original)?
                    .get("bound_history")
                    .is_none());
                let replay = reopened
                    .request_evidence(conversation, request, operation)?
                    .context("second handwritten answer evidence could not reopen")?;
                assert_eq!(replay.record.evidence_version, 2);
                let frame: serde_json::Value = serde_json::from_str(&replay.record.frame_json)?;
                let history = frame["history"]
                    .as_array()
                    .context("frozen answer history absent")?;
                assert_eq!(history.len(), 2);
                assert_eq!(history[0]["id"], serde_json::json!(prior_question));
                assert_eq!(history[1]["id"], serde_json::json!(prior_answer));
                assert_eq!(history[1]["text"], "Four.");
            }
            std::fs::remove_dir_all(base)?;
            continue;
        }
        if opening_refused {
            use remarkable_open_sdk::native_adapter::Rejection;

            let error = result.expect_err("native insertion refusal must end the submission");
            assert!(error.to_string().contains("InsertionRefused"), "{error:#}");
            assert_eq!(steps.get(), 0, "provider was called before opening");
            assert_eq!(
                crate::device::screenshot::Screenshot::reader_image_derivations(),
                derivations,
                "source image recipe was prepared despite refusal"
            );
            assert!(
                source_digest.borrow().is_some(),
                "original source was not acquired"
            );
            assert!(!observed_open_page.exists());
            assert!(!position.exists(), "refused insertion navigated away");
            assert!(
                written.borrow().is_empty(),
                "refused insertion rendered onto a page"
            );

            let attempts = super::super::super::resident_client::attempts(&store)?;
            let [attempt] = attempts.as_slice() else {
                panic!("expected exactly one recorded insertion");
            };
            assert_eq!(
                events
                    .borrow()
                    .iter()
                    .filter(|&&event| event == "insert")
                    .count(),
                1,
                "refused insertion dispatched again"
            );
            assert_eq!(
                attempt.reply,
                Some(Reply::Rejected(Rejection::ExecutorBeforeMutation))
            );
            assert!(matches!(
                &attempt.request.frame().message,
                Message::Request(Command::InsertAfter(insertion)) if insertion.source == source_facts
            ));
            assert!(ledger
                .inspect(attempt.conversation, false)?
                .iter()
                .all(|record| {
                    !matches!(
                        record,
                        Record::Turn(_) | Record::Binding(_) | Record::ResidentCapture(_)
                    )
                }));
            drop(service);
            drop(ledger);
            drop(store);
            std::fs::remove_dir_all(base)?;
            continue;
        }
        if !reuse && saved_readback == Some(SavedReadback::Exact) {
            let performed =
                crate::device::screenshot::Screenshot::reader_image_derivations() - derivations;
            eprintln!("Fresh installed Reader full image derivations: {performed}");
            assert_eq!(
                performed, 1,
                "the answer must reuse the verified images prepared at capture"
            );
        }
        let opened = ConversationId::parse_str(&std::fs::read_to_string(observed_open_page)?)?;
        assert_ne!(opened, page);
        if reuse {
            assert_eq!(opened, buddy);
            assert!(position.exists());
        }
        let conversation = was_classified
            .get()
            .context("source classification absent")?;
        if reuse_long {
            let events = events.borrow();
            let captured = events.iter().position(|event| *event == "capture").unwrap();
            let after_source = &events[captured + 1..];
            let reconnect = after_source
                .iter()
                .position(|event| *event == "reconnect")
                .unwrap();
            let opening = &after_source[..reconnect];
            assert!(!opening.contains(&"capture"));
            assert!(
                opening.starts_with(&["observe", "stock swipe"]),
                "{case}: {opening:?}"
            );
            let HistoricalPageAssociationInspection::HistoricalCandidate(binding) =
                ledger.inspect_page_association(conversation, document, opened)?
            else {
                anyhow::bail!("full notebook lost its existing conversation binding");
            };
            assert_eq!(binding.receipt().expected_order, original_order);
            assert_eq!(binding.receipt().observed_order, revisited_order);
        }
        if let Some(neighbor) = neighbor_scene {
            assert_ne!(opened, buddy);
            let originals = base.join("stock-source").join(document.to_string());
            for (original, expected) in [(page, original_ink), (buddy, neighbor)] {
                let saved = std::fs::read(originals.join(format!("{original}.rm")))?;
                assert_eq!(saved.as_slice(), expected);
            }
            let target = remarkable_open_sdk::PageKey {
                document: document_key,
                page: Uuid::parse(&opened.to_string()).unwrap(),
            };
            assert_eq!(rendered_pages.borrow().as_slice(), &[target]);
            if blank_start {
                let attempts = super::super::super::resident_client::attempts(&store)?;
                assert!(matches!(&attempts[0].reply,
                    Some(Reply::InsertionObserved { target: observed, after_order })
                    if *observed == target && after_order.as_slice() == [source_key, target.page, buddy_key]
                ));
                const FIRST_DRAFT: &str = "What is six times four?";
                let heading = format!("{}\n\n", crate::conversation_layout::CONVERSATION_TITLE);
                assert_eq!(written.borrow().as_slice(), &[heading.as_str()]);
                let scene = scene.as_ref().context("blank title save fixture missing")?;
                assert!(scene.borrow().is_empty());
                let saved = heading.replacen("\n\n", &format!("\n{FIRST_DRAFT}\n"), 1);
                let bytes = staged_question_scene(&saved);
                let root_before = ledger.expected(Namespace::Conversation, conversation)?;

                let mut workflow = service.into_workflow();
                let runtime = workflow
                    .resident_source
                    .as_ref()
                    .and_then(ResidentSourceOwner::native_reply_identity)
                    .context("blank title has no resident editor")?;
                let visit = SourceObservation {
                    document,
                    page: opened,
                    session: runtime_session(&runtime),
                    visit: "fixture-open-page-visit".into(),
                    content_revision: Some(crate::storage::digest(&bytes)),
                    order_revision: None,
                    capability_revision: crate::storage::digest(b"profile"),
                    evidence_procedure: "installed-saved-draft-v1".into(),
                };
                use crate::workflow::orchestrator::stock_reader::StockTypedBaseline;
                assert!(
                    StockTypedBaseline::reopen_native(&ledger, document, opened, || {
                        Ok((visit.clone(), bytes.clone()))
                    })?
                    .is_none()
                );

                scene.borrow_mut().push(saved);
                assert!(workflow.wait_for_idle_batch(None, Some(&config))?);
                // Repeat Blank Start on the same page with no navigation
                // signal. Reuse must schedule a fresh check of the saved edit.
                let owner = workflow.resident_source.as_mut().unwrap();
                assert!(owner.blank_start_requested());
                owner.editor.enable_shortcut_fixture();
                let crate::workflow::AcquiredEvidence::ResidentHistorical(capture) =
                    workflow.acquire_reader_evidence()?
                else {
                    anyhow::bail!("missing resident page");
                };
                let bound = ledger
                    .resident_answer_association(&capture)?
                    .context("missing Blank Start binding")?;
                assert_eq!(bound.receipt().observed_page, opened);
                assert!(matches!(
                    workflow.render_resident_answer(
                        &ledger,
                        conversation,
                        ResidentOutputText::Plain(""),
                        Some(&bound),
                        &mut || anyhow::bail!("reuse must not modify the page"),
                    )?,
                    ResidentOutputOutcome::ReusedWithoutWrite
                ));
                workflow.finish_request()?;
                let owner = workflow.resident_source.as_mut().unwrap();
                assert!(owner.next_visit().is_some());
                assert!(owner.next_visit().is_none());
                assert_eq!(written.borrow().as_slice(), &[heading.as_str()]);
                assert_eq!(rendered_pages.borrow().as_slice(), &[target]);
                assert_eq!(steps.get(), 0);
                assert_eq!(
                    ledger.expected(Namespace::Conversation, conversation)?,
                    root_before
                );
                assert!(ledger
                    .inspect(conversation, false)?
                    .iter()
                    .all(|record| !matches!(record, Record::Turn(_))));

                drop((live, workflow, dispatch, ledger, store));
                let reopened = Ledger::new(Arc::new(Store::open(config.paths.clone())?));
                check_blank_first_submit(&reopened, &visit, &heading, FIRST_DRAFT, &bytes)?;
                drop(reopened);
                std::fs::remove_dir_all(base)?;
                continue;
            }
            let HistoricalPageAssociationInspection::HistoricalCandidate(binding) =
                ledger.inspect_page_association(conversation, document, opened)?
            else {
                anyhow::bail!("newly inserted page has no binding");
            };
            let expected: Vec<_> = source_facts
                .order()
                .iter()
                .map(|id| ConversationId::from_bytes(*id.as_bytes()))
                .collect();
            let mut after = expected.clone();
            let source_index = expected.iter().position(|id| *id == page).unwrap();
            after.insert(source_index + 1, opened);
            assert_eq!(binding.receipt().expected_order, expected);
            assert_eq!(binding.receipt().observed_order, after);
        }
        let records = ledger.inspect(conversation, false)?;
        let stored_answer = if restored_actor.is_some() {
            "About: 24 / 6\nFour."
        } else {
            "Four."
        };
        if with_history {
            assert_eq!(Some(conversation), existing_conversation);
            assert!(records.iter().any(|record| matches!(record, Record::Turn(turn) if turn.outcome == Outcome::Completed && turn.text.as_deref() == Some("Earlier answer"))));
        }
        let write_count = written.borrow().len();
        let saved_refusal = notice_readback && (refuse_at == Some(1) || invalid_answer);
        let staged_question = (!notice_readback || saved_refusal)
            && saved_readback.is_some()
            && submission == Submission::Reader
            && (failure.is_none()
                || answer_without_web
                || confirms_deletion_writes
                || upgraded_binding.is_some()
                || missing_key
                || refuse_at == Some(1)
                || invalid_answer);
        let disabled_reader = submission == Submission::Reader && !reader_enabled;
        let missing_outline = submission.circled() == Some(Circled::MissingOutline);
        let unclear = submission == Submission::Unclear;
        let refuse = failure.is_some()
            && !answer_without_web
            && notebook_heading.is_none()
            && !stock_adjacent
            && upgraded_binding.is_none()
            || disabled_reader
            || missing_outline
            || unclear
            || notice_readback;
        if long_answer.is_some() || uncertain_answer {
            let error = result.expect_err("the complete answer could not be displayed");
            assert_eq!(steps.get(), 2, "one interpretation and one answer");
            let answer = if let Some(answer) = long_answer.as_deref() {
                assert!(error.is::<crate::workflow::resident_output::ReaderTextUnavailable>());
                answer
            } else {
                assert!(error
                    .to_string()
                    .contains("fixture lost the answer input acknowledgment"));
                "Four."
            };
            let answers = records
                .iter()
                .filter_map(|record| match record {
                    Record::Turn(turn)
                        if turn.role == Role::Assistant && turn.text.as_deref() == Some(answer) =>
                    {
                        Some(turn)
                    }
                    _ => None,
                })
                .collect::<Vec<_>>();
            let [generated] = answers.as_slice() else {
                anyhow::bail!("expected one complete saved model answer");
            };
            let reason = if long_answer.is_some() {
                assert_eq!(generated.outcome, Outcome::Failed);
                crate::conversation::AttemptReason::NativeOutputUnavailable
            } else {
                assert_eq!(generated.outcome, Outcome::ReconcileRequired);
                crate::conversation::AttemptReason::DeviceUncertain
            };
            assert!(generated.completion.is_none());
            assert!(records
                .iter()
                .any(|record| matches!(record, Record::OutcomeFact(fact)
                if fact.turn == generated.id && fact.reason == reason)));
            let expected = if long_answer.is_some() {
                let message = crate::conversation_feedback::SAVED_ANSWER_UNDISPLAYABLE;
                let reply_id = crate::conversation_feedback::opened_reply_id(generated.exchange);
                assert!(records
                    .iter()
                    .any(|record| matches!(record, Record::Turn(turn)
                    if turn.id == reply_id && turn.text.as_deref() == Some(message))));
                assert!(!records.iter().any(|record| matches!(record, Record::OutcomeFact(fact)
                    if fact.turn == generated.id && fact.reason == crate::conversation::AttemptReason::OutputPending)));
                if legacy_answer_binding {
                    crate::workflow::resident_output::format_exchange(QUESTION, message)
                } else {
                    format!("\nA: {message}\n")
                }
            } else {
                "\nA: Four.\n".to_owned()
            };
            let writes = written.borrow();
            assert_eq!(write_count, 1 + usize::from(!legacy_answer_binding));
            assert_eq!(
                writes.concat().matches(&format!("Q: {QUESTION}")).count(),
                1
            );
            assert_eq!(writes.last(), Some(&expected));
        } else if switch_page || refuse {
            if refuse {
                assert!(result.is_err(), "{result:?}");
            } else {
                assert!(result.is_ok(), "{case}: {result:?}");
            }
            let (request, message) = match (switch_page, refuse_at) {
                (false, None) if invalid_answer => {
                    use crate::conversation::receiving::answer::AnswerRefusal;
                    assert_eq!(
                        result.as_ref().unwrap_err().downcast_ref::<AnswerRefusal>(),
                        Some(&AnswerRefusal::InvalidOutput)
                    );
                    assert_eq!(steps.get() - first_step, 2, "one reading and one answer");
                    (
                        Some(QUESTION),
                        "The response service could not complete this request.",
                    )
                }
                (false, None) if missing_key => {
                    let error = result.as_ref().unwrap_err();
                    assert!(error.is::<crate::config::researched_reader::ResearchKeyUnavailable>());
                    assert!(!format!("{error:#}").contains("absent_fixture_key"));
                    assert_eq!(steps.get(), 1, "recognition only");
                    (
                        Some(QUESTION),
                        "I couldn't access the web research key. Check the API key in Manager.",
                    )
                }
                (false, None) if unclear || missing_outline => {
                    assert_eq!(steps.get(), 1, "stop after shared routing");
                    if missing_outline {
                        (Some(CIRCLE_NOTE), "No usable source selection was found.")
                    } else {
                        (
                            None,
                            "I'm not sure what you meant. Could you rephrase that?",
                        )
                    }
                }
                (false, None) if disabled_reader => {
                    assert_eq!(steps.get(), 1, "only the shared router may call the model");
                    let request = match failure {
                        Some(SubmissionFailure::UnclearSelection) => None,
                        None => Some(QUESTION),
                        _ => unreachable!(),
                    };
                    (
                        request,
                        "Reader is turned off. Enable it in Manager to ask a reading question.",
                    )
                }
                (false, None) if reader_proposal.is_some() || unclear_web.is_some() => {
                    assert_eq!(
                        steps.get() - usize::from(!writer_enabled),
                        1,
                        "stop after one interpretation"
                    );
                    let message = if matches!(failure, Some(SubmissionFailure::UnclearSelection)) {
                        "No usable source selection was found."
                    } else {
                        "I'm not sure what you meant. Could you rephrase that?"
                    };
                    let request = if matches!(
                        failure,
                        Some(SubmissionFailure::ReadableQuestionWithoutSelection)
                    ) {
                        let user = records
                            .iter()
                            .find_map(|record| match record {
                                Record::Turn(turn)
                                    if turn.role == Role::User
                                        && turn.text.as_deref() == Some("Explain this?") =>
                                {
                                    Some(turn)
                                }
                                _ => None,
                            })
                            .context("Readable question was discarded")?;
                        let [source] = user.sources.as_slice() else {
                            anyhow::bail!("Expected the retained source of the readable question");
                        };
                        let source = ledger.stored_resident_images(*source)?;
                        assert_eq!(
                            source_digest.borrow().as_deref(),
                            Some(crate::storage::digest(&source.original_png).as_str())
                        );
                        assert_eq!(user.outcome, Outcome::Interpreted);
                        assert!(source.evidence.reader_target.is_none());
                        super::installed_reader_memory::check_marked_region(
                            &records,
                            &source.evidence,
                            document,
                            page,
                            true,
                        )?;
                        Some("Explain this?")
                    } else {
                        None
                    };
                    (request, message)
                }
                (false, None) if readback_fault.is_some() => {
                    assert!(format!("{:#}", result.as_ref().unwrap_err())
                        .contains("injected storage interruption"));
                    assert_eq!(
                        records
                            .iter()
                            .filter(|r| matches!(r, Record::Turn(t) if t.role == Role::User))
                            .count(),
                        1,
                        "lost readback duplicated the committed user turn"
                    );
                    assert_eq!(Some(steps.get()), readback_fault.map(|step| step + 1));
                    (None, "This request could not be completed.")
                }
                (true, None) => (Some(QUESTION), "Four."),
                (_, Some(step)) => {
                    assert_eq!(
                        steps.get() - first_step,
                        step,
                        "a declined request must not be retried"
                    );
                    let request = match (submission, step) {
                        (Submission::CurrentPage, 1) => Some(NOTE),
                        (Submission::Reader, 1) => Some(QUESTION),
                        (Submission::Reader, 0) => None,
                        _ => unreachable!(),
                    };
                    (
                        request,
                        "The response service could not complete this request.",
                    )
                }
                _ => unreachable!(),
            };
            let budget = ContextBudget {
                max_text_bytes: 4096,
                max_turns: 12,
                provider_token_limit: Some(4096),
            };
            // Reconstruct the ordinary persisted conversation view after the
            // service returned, including the exact request and one safe reply.
            use crate::conversation_layout::{plan, Geometry, PresentationIdentity};
            let view = ledger.presentation_context(conversation, &budget, |_| Ok(1))?;
            let display = plan(
                PresentationIdentity::Persisted {
                    conversation,
                    document,
                    page: opened,
                },
                &view,
                "",
                Geometry::default(),
            )?;
            let matching: Vec<_> = display
                .exchanges
                .iter()
                .flat_map(|item| &item.turns)
                .filter(|turn| {
                    turn.role == Role::Assistant && turn.text.as_deref() == Some(message)
                })
                .collect();
            let [reply] = matching.as_slice() else {
                anyhow::bail!(
                    "expected one reply to the original question, got {:?}",
                    view.turns
                );
            };
            assert_eq!(
                reply.mode,
                if submission == Submission::CurrentPage || missing_outline {
                    Mode::Writer
                } else {
                    Mode::Reader
                }
            );
            if notice_readback {
                assert_eq!(reply.outcome, Outcome::Failed);
                assert!(reply.completion.is_none());
            }
            assert!(view.turns.iter().any(|turn| turn.exchange == reply.exchange
                && turn.role == Role::User
                && turn.text.as_deref() == request));
            if refuse_at == Some(0)
                || saved_refusal
                || disabled_reader
                || readback_fault.is_some()
                || missing_outline
                || unclear
            {
                let mut users = records.iter().filter_map(|record| match record {
                    Record::Turn(turn)
                        if turn.exchange == reply.exchange && turn.role == Role::User =>
                    {
                        Some(turn)
                    }
                    _ => None,
                });
                let user = users.next().context("routed user turn absent")?;
                assert!(users.next().is_none(), "routing duplicated the user turn");
                if saved_refusal || unclear || refuse_at == Some(0) {
                    assert_eq!(user.outcome, Outcome::Failed);
                }
                let [source] = user.sources.as_slice() else {
                    anyhow::bail!("expected one captured source on the failed routing turn");
                };
                let saved = ledger.stored_resident_images(*source)?;
                assert_eq!(saved.evidence.turn, user.id);
                assert_eq!(saved.evidence.before.document, document);
                assert_eq!(saved.evidence.before.page, page);
                assert_eq!(
                    source_digest.borrow().as_deref(),
                    Some(crate::storage::digest(&saved.original_png).as_str())
                );
            }
            assert!(ledger
                .context(conversation, &budget, |_| Ok(1))?
                .turns
                .iter()
                .all(|turn| turn.id != reply.id
                    && (!saved_refusal || turn.exchange != reply.exchange)));
            let projection = crate::workflow::exchange_history::project(
                &ledger,
                conversation,
                &crate::workflow::exchange_history::PageOwner {
                    document,
                    page: opened,
                    visit: "fixture-redisplay".into(),
                    session: "fixture-redisplay".into(),
                },
                "",
            )?;
            let reopened = projection
                .exchanges
                .iter()
                .find(|exchange| exchange.id == reply.exchange)
                .context("original exchange absent from redisplay")?;
            assert_eq!(
                reopened
                    .turns
                    .iter()
                    .filter(|turn| turn.text == message)
                    .count(),
                1
            );
            assert!(reopened
                .turns
                .iter()
                .any(|turn| turn.text == request.unwrap_or_default()));
            if switch_page && refuse {
                assert_eq!(reply.outcome, Outcome::Failed);
                let other_owner = crate::workflow::exchange_history::PageOwner {
                    document: other_document,
                    page: other_page,
                    visit: "fixture-other-notebook".into(),
                    session: "fixture-redisplay".into(),
                };
                let error = crate::workflow::exchange_history::project(
                    &ledger,
                    conversation,
                    &other_owner,
                    "",
                )
                .err()
                .context("the other notebook exposed the original exchange")?;
                assert_eq!(error.to_string(), "presentation binding unavailable");
            } else if switch_page {
                assert_eq!(steps.get() - usize::from(!writer_enabled), 2);
                if removed {
                    assert!(
                        observed_removal.is_file(),
                        "Buddy did not observe the deletion"
                    );
                    assert_eq!(
                        events
                            .borrow()
                            .iter()
                            .filter(|&&event| event == "insert")
                            .count(),
                        1
                    );
                }
                let Outcome::AwaitingPage {
                    document: saved_document,
                    page: saved_page,
                    prewrite,
                } = &reply.outcome
                else {
                    anyhow::bail!("expected an undelivered Reader reply");
                };
                assert_eq!((*saved_document, *saved_page), (document, opened));
                if saved_readback == Some(SavedReadback::ConfirmedBeforeLeaving) {
                    let proof = prewrite.as_ref().context("saved question scene absent")?;
                    let question = view
                        .turns
                        .iter()
                        .find(|turn| turn.exchange == reply.exchange && turn.role == Role::User)
                        .context("original Reader question absent")?;
                    let association =
                        ledger.inspect_page_association(conversation, document, opened)?;
                    let crate::conversation::HistoricalPageAssociationInspection::HistoricalCandidate(binding) = association else {
                        anyhow::bail!("original binding absent");
                    };
                    let question_head = store
                        .value(Namespace::Conversation, question.id)?
                        .context("original question revision absent")?;
                    assert_eq!(proof.question, question.id);
                    assert_eq!(proof.question_revision, question_head.revision_id);
                    assert_eq!(proof.binding_revision, binding.binding_revision());
                    let scene = scene.as_ref().context("question scene fixture absent")?;
                    assert_eq!(
                        proof.scene_sha256,
                        crate::storage::digest(&staged_question_scene(
                            scene.borrow().last().unwrap()
                        ))
                    );
                } else if saved_readback.is_none() || editing_question || late_question {
                    assert!(prewrite.is_none());
                }
                assert!(records
                    .iter()
                    .all(|record| !matches!(record, Record::Turn(turn)
                    if turn.role == Role::Assistant && turn.exchange == reply.exchange
                    && (turn.id != reply.id || turn.completion.is_some()))));
                let other = plan(
                    PresentationIdentity::Persisted {
                        conversation,
                        document: other_document,
                        page: other_page,
                    },
                    &view,
                    "",
                    Geometry::default(),
                )?;
                assert!(other
                    .exchanges
                    .iter()
                    .flat_map(|exchange| &exchange.turns)
                    .all(|turn| turn.id != reply.id));
                if saved_readback == Some(SavedReadback::EditedWhileAnswering) {
                    assert_eq!(
                        scene.as_ref().unwrap().borrow().last().unwrap(),
                        "My new page text"
                    );
                }
                if saved_readback == Some(SavedReadback::Missing) {
                    super::installed_reader_memory::check_typed_reader_on_bound_page(
                        &ledger,
                        &config,
                        conversation,
                        document,
                        opened,
                        (QUESTION, Some((message, "awaiting-page"))),
                        None,
                    )?;
                }
            }
            let show_feedback = refuse && !switch_page;
            assert_eq!(
                write_count,
                usize::from(staged_question) + usize::from(show_feedback),
                "{case}"
            );
            if show_feedback && staged_question {
                assert_eq!(written.borrow()[1], format!("\nA: {message}\n"));
            } else if show_feedback {
                let mut expected = request.map_or_else(
                    || format!("A: {message}\n"),
                    |request| crate::workflow::resident_output::format_exchange(request, message),
                );
                if notice_readback && !reuse {
                    expected.insert_str(0, "ReMarkableBuddies\n\n");
                }
                assert_eq!(written.borrow().as_slice(), &[expected]);
            }
        } else {
            result.with_context(|| case.clone())?;
            assert_eq!(
                write_count,
                1 + usize::from(staged_question || (writer_readback && !reuse))
            );
            if submission == Submission::Reader {
                assert_eq!(steps.get() - usize::from(!writer_enabled), 2);
            }
            assert!(written.borrow().last().unwrap().contains(
                if submission == Submission::Reader {
                    "Four."
                } else {
                    "Page note"
                }
            ));
            if staged_question {
                let prepared = crate::conversation::evidence::LAST_CONTEXT_REQUEST.get();
                assert!(
                    records.iter().any(|record| matches!(record,
                    Record::RequestEvidence(evidence) if Some(evidence.request_turn) == prepared)),
                    "the displayed request must then complete context preparation"
                );
                assert_eq!(written.borrow()[1], "\nA: Four.\n");
                let display = written.borrow().concat();
                assert_eq!(display.matches(&format!("Q: {QUESTION}")).count(), 1);
                assert_eq!(
                    display.matches("ReMarkableBuddies\n\n").count(),
                    usize::from(!reuse)
                );
            }
            assert!(records
                .iter()
                .any(|record| matches!(record, Record::ResidentCapture(capture)
                if capture.before.document == document && capture.before.page == page
                    && source_digest.borrow().as_deref() == Some(capture.original_png.sha256.as_str()))));
        }
        let attempts = super::super::super::resident_client::attempts(&store)?;
        let expected_resident_insertions =
            usize::from(!reuse && (stock_assigned.is_none() || native_deleted));
        let earlier_insertions = if native_deleted {
            earlier_conversations.len()
        } else {
            0
        };
        if let Some(replacement) = replacement_conversation {
            assert_eq!(conversation, replacement);
            if !native_deleted {
                assert_eq!(opened, buddy);
            }
            if restored_actor.is_some() {
                let presented = written.borrow().concat();
                assert_eq!(presented.matches("About: 24 / 6\n").count(), 1);
                assert!(records.iter().any(|record| matches!(record,
                    Record::Turn(turn) if turn.role == Role::Assistant
                        && turn.text.as_deref() == Some(stored_answer)
                        && turn.outcome == Outcome::Completed
                )));
            }
            if confirms_deletion_writes {
                let target = remarkable_open_sdk::PageKey {
                    document: document_key,
                    page: buddy_key,
                };
                assert_eq!(*rendered_pages.borrow(), [target, target]);
            }
            assert_eq!(
                steps.get(),
                2,
                "recognition and answer for the fresh question"
            );
            if native_deleted {
                assert!(!store.paths.data.join("stock-notebook-append").exists());
            } else {
                assert_eq!(
                    std::fs::read_dir(store.paths.data.join("stock-notebook-append"))?.count(),
                    if restored_actor.is_some() {
                        1
                    } else {
                        earlier_conversations.len() + 1
                    },
                );
            }
            for (prior, prior_page, revision) in earlier_conversations {
                assert_ne!(prior, conversation);
                assert_ne!(prior_page, opened);
                assert_eq!(ledger.expected(Namespace::Conversation, prior)?, revision);
                if deletion_case == Some(StockOpening::RemovedHistory) {
                    assert!(ledger.inspect(prior, false).is_err());
                } else {
                    assert!(ledger.inspect(prior, false)?.iter().any(
                        |record| matches!(record, Record::Turn(turn) if turn.text.as_deref() == Some("Earlier answer"))
                    ));
                }
            }
        }
        assert_eq!(
            attempts.len(),
            expected_resident_insertions + earlier_insertions
        );
        assert_eq!(
            events
                .borrow()
                .iter()
                .filter(|event| **event == "insert")
                .count(),
            expected_resident_insertions
        );
        if let Some(opening @ (StockOpening::LaggedTable | StockOpening::SavedTable)) =
            stock_assigned
        {
            assert_eq!(opened, buddy);
            let table = base
                .join("stock-source")
                .join(format!("{document}.content"));
            let HistoricalPageAssociationInspection::HistoricalCandidate(binding) =
                ledger.inspect_page_association(conversation, document, opened)?
            else {
                anyhow::bail!("the live stock opening lost its binding");
            };
            assert_eq!(binding.receipt().expected_order, original_order);
            let appended_order: Vec<_> = original_order
                .iter()
                .copied()
                .chain(std::iter::once(buddy))
                .collect();
            assert_eq!(binding.receipt().observed_order, appended_order);
            let saved: serde_json::Value = serde_json::from_slice(&std::fs::read(table)?)?;
            let saved_order = saved["cPages"]["pages"]
                .as_array()
                .context("fixture page table missing")?;
            let expected_saved = if opening == StockOpening::SavedTable {
                &appended_order
            } else {
                &original_order
            };
            assert!(saved_order
                .iter()
                .map(|page| page["id"].as_str().unwrap())
                .eq(expected_saved.iter().map(ToString::to_string)));
            assert_eq!(
                binding.receipt().persisted_revision,
                super::super::super::resident_output::development::UNWRITTEN_SCENE,
            );
        }
        if let Some(attempt) = attempts.last() {
            assert_eq!(attempt.conversation, conversation);
            assert!(
                matches!(attempt.reply, Some(Reply::InsertionObserved { target, .. })
                if target.page.as_bytes() == opened.as_bytes())
            );
        }
        let mut workflow = service.into_workflow();
        let displayed_page = || scene_with_exchange(previous, &written.borrow().concat());
        if let Some(SavedReadback::LateQuestion { changed_history }) = saved_readback {
            let owner = workflow.resident_source.as_mut().unwrap();
            let scene = scene.as_ref().unwrap();
            assert_eq!(
                serde_json::from_slice::<[ConversationId; 2]>(&std::fs::read(&switch)?)?,
                [other_document, other_page],
            );
            assert_eq!(scene.borrow().as_slice(), [EARLIER_SCENE]);
            owner.check_late_question_save();
            assert_eq!(ledger.inspect(conversation, false)?, records);

            let exact = displayed_page();
            let edited = exact.replace("Earlier answer", "Changed answer");
            let seal = |text: &str| crate::storage::digest(&staged_question_scene(text));
            let (expected_scene, changed_scene) = (seal(&exact), seal(&edited));
            assert_ne!(expected_scene, changed_scene);
            scene
                .borrow_mut()
                .push(if changed_history { edited } else { exact });
            owner.check_late_question_save();
            assert_eq!(written.borrow().len(), 1, "no input in the other notebook");
            assert_eq!(steps.get(), 2, "no model replay");
            let HistoricalPageAssociationInspection::HistoricalCandidate(binding) =
                ledger.inspect_page_association(conversation, document, opened)?
            else {
                anyhow::bail!("lost the original binding after leaving");
            };
            assert!(ledger
                .unwritten_reader_reply(&binding, &changed_scene)?
                .is_none());
            if changed_history {
                assert_eq!(ledger.inspect(conversation, false)?, records);
            } else {
                check_single_reader_return(&ledger, &binding, &expected_scene)?;
            }
        }
        if editing_question {
            let owner = workflow.resident_source.as_ref().unwrap();
            let armed = owner.editor.question_fixture();
            if saved_readback == Some(SavedReadback::DraftWhileAnswering) {
                use crate::workflow::orchestrator::stock_reader::StockTypedBaseline;
                let armed = armed.context("Return lost after typing during the answer")?;
                let live = armed.observation().clone();
                let raw = staged_question_scene(scene.as_ref().unwrap().borrow().last().unwrap());
                let input = armed.subscription()?;
                assert_eq!(format!("{}{}", input.before, input.after), displayed_page());
                assert_eq!(ledger.inspect(conversation, false)?, records);
                let (again, bytes) =
                    StockTypedBaseline::reopen_native(&ledger, document, opened, || {
                        Ok((live.clone(), raw))
                    })?
                    .context("Saved draft lost on reopen")?;
                let (_, draft) = again
                    .clone()
                    .saved_draft(&bytes)?
                    .context("Missing draft")?;
                assert_eq!(draft, "double that");
                let submitted = again.retain_live(&ledger, ConversationId::new_v4(), &draft)?;
                assert_eq!(submitted.turn().text.as_deref(), Some("double that"));
            } else {
                assert!(armed.is_none(), "changed history cannot arm Return");
            }
        }
        let mut return_editor = None;
        if switch_page && saved_readback == Some(SavedReadback::ConfirmedBeforeLeaving) && !refuse {
            let owner = workflow.resident_source.as_mut().unwrap();
            // A saved unchanged question can also match an empty draft.
            // No navigation notification is needed to check the retained reply.
            return_editor = Some(
                owner
                    .next_visit()
                    .context("empty input blocked the answer")?,
            );
            assert!(owner.next_visit().is_none());
        }
        if switch_page && refuse && saved_readback == Some(SavedReadback::ConfirmedBeforeLeaving) {
            let owner = workflow.resident_source.as_mut().unwrap();
            let current = owner
                .native_reply_identity()
                .context("no returning editor")?;
            let armed =
                crate::workflow::orchestrator::stock_reader::revisit::check_returned_question(
                    &ledger,
                    &current,
                    &mut owner.editor.notices,
                    &base.join("return-to-question"),
                    (document, page, opened),
                    &displayed_page(),
                    true,
                )?;
            let subscription = armed.subscription()?;
            assert_eq!(subscription.page.page.to_string(), opened.to_string());
            assert_eq!(ledger.inspect(conversation, false)?, records);
            assert_eq!(steps.get(), 1);
        }
        if notice_readback || writer_readback {
            use crate::workflow::orchestrator::stock_reader::StockTypedBaseline;

            let owner = workflow.resident_source.as_mut().unwrap();
            assert!(
                owner.reader_save.is_some(),
                "retained reply has no save witness"
            );
            owner.progress_idle(workflow.service_health.as_mut().unwrap())?;
            assert!(owner.reader_save.is_some(), "the reply has not saved yet");
            let current = owner
                .native_reply_identity()
                .context("no retained Reader session")?;
            let title = crate::conversation_layout::CONVERSATION_TITLE;
            let saved = displayed_page();
            let body = saved
                .strip_prefix(&format!("{title}\n"))
                .context("no saved Buddy title")?;
            let draft = if writer_readback {
                "Actually I meant summary, not note."
            } else if long_answer.is_some() {
                "Shorten that.\n\n"
            } else if saved_refusal {
                "Please solve the circled expression.\n\n"
            } else {
                "I meant 24/6\n\n"
            };
            let native_text = format!("{title}\n{draft}{body}");
            let bytes = staged_question_scene(&native_text);
            if !reuse {
                // Leaving flushes the reply and unsent draft together.
                std::fs::write(&switch, serde_json::to_vec(&[other_document, other_page])?)?;
            }
            scene
                .as_ref()
                .context("no retained reply scene fixture")?
                .borrow_mut()
                .push(native_text);
            owner.progress_idle(workflow.service_health.as_mut().unwrap())?;
            assert!(
                owner.reader_save.is_none(),
                "the exact reply did not settle"
            );

            let visit = SourceObservation {
                document,
                page: opened,
                session: runtime_session(&current),
                visit: "fixture-return-to-reply".into(),
                content_revision: Some(crate::storage::digest(&bytes)),
                order_revision: None,
                capability_revision: crate::storage::digest(b"profile"),
                evidence_procedure: "installed-saved-draft-v1".into(),
            };
            let (armed, scene) =
                StockTypedBaseline::reopen_native(&ledger, document, opened, || {
                    Ok((visit.clone(), bytes))
                })?
                .context("saved reply did not arm the draft")?;
            let binding = armed.subscription()?;
            assert_eq!(binding.before + &binding.after, saved);
            assert_eq!(
                armed.clone().saved_draft(&scene)?,
                Some((visit.clone(), draft.to_owned()))
            );
            assert_eq!(written.borrow().len(), write_count);
            assert_eq!(ledger.inspect(conversation, false)?, records);
            if writer_readback {
                let submitted = armed.retain_live(&ledger, ConversationId::new_v4(), draft)?;
                assert_eq!(submitted.turn().text.as_deref(), Some(draft));
                check_explicit_writer_correction(&ledger, &config, submitted, visit)?;
            } else {
                let capture = records
                    .iter()
                    .find_map(|record| match record {
                        Record::ResidentCapture(capture)
                            if capture.before.page == page
                                && source_digest.borrow().as_deref()
                                    == Some(capture.original_png.sha256.as_str()) =>
                        {
                            Some(capture)
                        }
                        _ => None,
                    })
                    .context("missing original page after a Reader notice")?;
                if reuse {
                    assert!(
                        records.iter().any(|record| matches!(
                            record,
                            Record::ResidentCapture(old)
                                if old.before.page == page
                                    && old.original_png.sha256 != capture.original_png.sha256
                        )),
                        "expected two different captures of this page"
                    );
                }
                let mut images = Vec::new();
                for bytes in ledger.stored_resident_images(capture.id)?.images {
                    let encoded = STANDARD.encode(bytes);
                    if !images.contains(&encoded) {
                        images.push(encoded);
                    }
                }
                assert!(!images.is_empty());
                let submitted = armed.retain_live(&ledger, ConversationId::new_v4(), draft)?;
                let prior = long_answer
                    .as_deref()
                    .map(|answer| (QUESTION, Some((answer, "generated"))));
                if prior.is_some() {
                    let HistoricalPageAssociationInspection::HistoricalCandidate(page) =
                        ledger.inspect_page_association(conversation, document, opened)?
                    else {
                        anyhow::bail!("missing saved-answer page");
                    };
                    let prior_turns = |before| {
                        ledger.reader_prior_context(
                            ledger.inspect(conversation, false)?,
                            None,
                            before,
                            Some(&page),
                            &ContextBudget {
                                max_text_bytes: QUESTION.len(),
                                max_turns: 6,
                                provider_token_limit: Some(4096),
                            },
                            |_| Ok(1),
                        )
                    };
                    // The output failure alone cannot supply an answer. Once the
                    // matching notice exists, the full answer must fit the budget.
                    let end = submitted.turn().sequence;
                    let without_notice = prior_turns(end.checked_sub(1))?;
                    assert_eq!(without_notice.turns.len(), 1);
                    assert_eq!(without_notice.turns[0].text.as_deref(), Some(QUESTION));
                    assert!(matches!(prior_turns(Some(end)), Err(error)
                        if error.is::<crate::conversation::ContextRefusal>()));
                }
                super::installed_reader_memory::check_submitted_reader(
                    &ledger,
                    &config,
                    submitted,
                    visit,
                    prior.or_else(|| {
                        reuse.then_some(("Earlier question", Some(("Earlier answer", "completed"))))
                    }),
                    Some(&images),
                    None,
                )?;
                if let Some(answer) = long_answer.as_deref() {
                    let original = records
                        .iter()
                        .find(|record| {
                            matches!(record,
                                Record::Turn(turn) if turn.text.as_deref() == Some(answer)
                                    && turn.outcome == Outcome::Failed && turn.completion.is_none()
                            )
                        })
                        .context("expected the retained undelivered answer")?;
                    assert!(ledger.inspect(conversation, false)?.contains(original));
                    assert_eq!(written.borrow().len(), write_count);
                    assert_eq!(steps.get(), 2, "no recognition or answer replay");
                }
            }
        }
        if let (Some(scene), Some(readback)) = (
            scene,
            saved_readback.filter(|_| !switch_page && !refuse && !writer_readback),
        ) {
            let mut early_subscription = None;
            let mut answer = records
                .iter()
                .find_map(|record| match record {
                    Record::Turn(turn)
                        if turn.role == Role::Assistant
                            && (upgraded_binding.is_none()
                                || turn.text.as_deref() == Some("Four.")) =>
                    {
                        Some(turn.clone())
                    }
                    _ => None,
                })
                .context("Expected the Reader answer")?;
            assert_eq!(answer.text.as_deref(), Some(stored_answer));
            if matches!(
                readback,
                SavedReadback::DuringRender | SavedReadback::FirstScene(_)
            ) {
                assert_eq!(answer.outcome, Outcome::Completed);
                if cleanup_settled {
                    let completion = answer
                        .completion
                        .as_ref()
                        .context("settled Reader cleanup case has no saved answer evidence")?;
                    assert_eq!(completion.observation.document, document);
                    assert_eq!(completion.observation.page, opened);
                } else {
                    assert!(answer.completion.is_some());
                }
                assert!(workflow
                    .resident_source
                    .as_ref()
                    .unwrap()
                    .reader_save
                    .is_none());
                if let SavedReadback::FirstScene(timing) = readback {
                    let HistoricalPageAssociationInspection::HistoricalCandidate(binding) =
                        ledger.inspect_page_association(conversation, document, opened)?
                    else {
                        anyhow::bail!("the initial scene was not bound");
                    };
                    let expected = if timing == FirstSceneSave::BeforeBinding {
                        crate::storage::digest(EMPTY_FIRST_SCENE)
                    } else {
                        super::super::super::resident_output::development::UNWRITTEN_SCENE
                            .to_owned()
                    };
                    assert_eq!(binding.receipt().persisted_revision, expected);
                }
            } else {
                assert_eq!(answer.outcome, Outcome::ReconcileRequired);
                assert!(answer.completion.is_none());
                // First return to idle with no saved scene, then deliver the
                // delayed save through the ordinary request wait.
                workflow
                    .resident_source
                    .as_mut()
                    .unwrap()
                    .progress_idle(workflow.service_health.as_mut().unwrap())?;
                assert!(workflow
                    .resident_source
                    .as_ref()
                    .unwrap()
                    .reader_save
                    .is_some());
                match readback {
                    SavedReadback::Exact
                    | SavedReadback::StalePending
                    | SavedReadback::PriorSession => {
                        scene.borrow_mut().push(displayed_page());
                    }
                    SavedReadback::WithUnsentDraft { .. } => {
                        let save = workflow
                            .resident_source
                            .as_mut()
                            .unwrap()
                            .reader_save
                            .as_mut()
                            .unwrap();
                        early_subscription = Some(
                            save.early_subscription()
                                .context("Submit was unavailable before save")?,
                        );
                        assert!(save.early_subscription().is_none());
                        let complete = displayed_page();
                        let heading =
                            format!("{}\n\n", crate::conversation_layout::CONVERSATION_TITLE);
                        let body = complete
                            .strip_prefix(&heading)
                            .context("fixture reply omitted its heading")?;
                        let (partial, history) = body
                            .split_once("Four.\n")
                            .context("fixture reply omitted its answer")?;
                        let title = crate::conversation_layout::CONVERSATION_TITLE;
                        // A partial insertion on a reused page still has the old history.
                        let partial_save = if reuse {
                            format!("{heading}{partial}Fo{history}")
                        } else {
                            format!("{title}\n{UNSENT_READER_DRAFT}\n{partial}Fo")
                        };
                        if depart_before_save {
                            // The original page can flush after the last key and the visit changes.
                            std::fs::write(
                                &switch,
                                serde_json::to_vec(&[other_document, other_page])?,
                            )?;
                        }
                        scene.borrow_mut().push(partial_save);
                        workflow
                            .resident_source
                            .as_mut()
                            .unwrap()
                            .progress_idle(workflow.service_health.as_mut().unwrap())?;
                        assert!(workflow
                            .resident_source
                            .as_ref()
                            .unwrap()
                            .reader_save
                            .is_some());
                        scene
                            .borrow_mut()
                            .push(format!("{title}\n{UNSENT_READER_DRAFT}\n{body}"));
                    }
                    SavedReadback::Edited => {
                        let saved = if reuse {
                            displayed_page().replace("Earlier answer", "Changed")
                        } else {
                            written.borrow().concat().replace("Four.", "Five.")
                        };
                        scene.borrow_mut().push(saved);
                    }
                    SavedReadback::Missing => {} // Only the earlier question was saved.
                    SavedReadback::ReplyOnly => {
                        scene.borrow_mut().push(scene_with_exchange(
                            previous,
                            written.borrow().last().unwrap(),
                        ));
                    }
                    SavedReadback::DuringRender
                    | SavedReadback::DuringRenderThenCleanup
                    | SavedReadback::FirstScene(_)
                    | SavedReadback::ConfirmedBeforeLeaving
                    | SavedReadback::LateQuestion { .. }
                    | SavedReadback::EditedWhileAnswering
                    | SavedReadback::DraftWhileAnswering
                    | SavedReadback::DestinationDeleted
                    | SavedReadback::ReaderNotice
                    | SavedReadback::WriterDraft => {
                        unreachable!()
                    }
                }
                if readback == SavedReadback::StalePending {
                    let turn = ledger.expected(Namespace::Conversation, answer.id)?;
                    answer.updated_ms += 1;
                    ledger.record_attempt_outcome(
                        ConversationId::new_v4(),
                        ledger.expected(Namespace::Conversation, conversation)?,
                        turn,
                        answer,
                        crate::conversation::AttemptReason::SubmittedUnverified,
                    )?;
                }
                if reuse && matches!(readback, SavedReadback::WithUnsentDraft { .. }) {
                    let owner = workflow.resident_source.as_mut().unwrap();
                    owner.editor.enable_history_fixture(
                        early_subscription.clone().context("Missing early offer")?,
                    );
                    owner.progress_idle(workflow.service_health.as_mut().unwrap())?;
                    assert!(
                        owner.reader_save.is_none(),
                        "the original page did not settle"
                    );
                    assert_eq!(
                        owner.editor.has_fixture_binding(),
                        !depart_before_save,
                        "the draft boundary may arm only on the original visit"
                    );
                } else {
                    assert!(workflow.wait_for_idle_batch(None, Some(&config))?);
                    workflow.finish_request()?;
                }
            }
            if upgraded_binding == Some(UpgradeEdit::BeforeBaseline) {
                assert!(scene
                    .borrow()
                    .last()
                    .unwrap()
                    .ends_with(scene_edges(previous).1));
                assert_eq!(Some(conversation), existing_conversation);
                assert!(ledger.inspect(conversation, false)?.iter().any(|record| {
                    matches!(record, Record::Turn(turn) if turn.text.as_deref() == Some("Four.")
                        && turn.outcome == Outcome::Completed
                        && turn.completion.is_some())
                }));
                drop((live, workflow, dispatch, ledger, store));
                std::fs::remove_dir_all(base)?;
                continue;
            }
            let complete = matches!(
                readback,
                SavedReadback::DuringRender
                    | SavedReadback::FirstScene(_)
                    | SavedReadback::Exact
                    | SavedReadback::WithUnsentDraft { .. }
            );
            if let SavedReadback::WithUnsentDraft {
                interrupt, marked, ..
            } = readback
            {
                use crate::workflow::orchestrator::stock_reader::StockTypedBaseline;

                assert_eq!(events.borrow().contains(&"ink inspected"), marked, "{case}");
                // No new touch gesture or retained source capture is needed for a reply.
                let idle = workflow.resident_source.as_ref().unwrap();
                assert!(idle.input.is_none() && idle.captured_source.is_none());
                assert!(idle.native_reply_identity().is_some());

                // End the original service lifetime before simulating restart.
                drop((live, workflow, dispatch, ledger, store));
                let reopened = Ledger::new(Arc::new(Store::open(config.paths.clone())?));
                let bytes = staged_question_scene(scene.borrow().last().unwrap());
                let raw_digest = crate::storage::digest(&bytes);
                let records = reopened.inspect(conversation, false)?;
                let capture = records
                    .iter()
                    .find_map(|record| match record {
                        Record::ResidentCapture(capture) => Some(capture),
                        _ => None,
                    })
                    .context("reopened source absent")?;
                super::installed_reader_memory::check_marked_region(
                    &records, capture, document, page, marked,
                )?;
                let current = records
                    .iter()
                    .find_map(|record| match record {
                        Record::Turn(turn)
                            if turn.role == Role::Assistant
                                && turn.outcome == Outcome::Completed
                                && turn.text.as_deref() == Some(stored_answer) =>
                        {
                            turn.completion.as_ref().map(|receipt| &receipt.observation)
                        }
                        _ => None,
                    })
                    .context("ordinary answer did not settle with the unsent draft present")?;
                assert_eq!((current.document, current.page), (document, opened));
                assert_eq!(
                    current.content_revision.as_deref(),
                    Some(raw_digest.as_str())
                );
                assert_eq!(
                    current.evidence_procedure,
                    crate::conversation::INSTALLED_SUBMITTED_READBACK
                );
                assert!(!records.iter().any(|record| matches!(record, Record::Turn(turn)
                    if turn.text.as_deref().is_some_and(|text| text.contains(UNSENT_READER_DRAFT.trim())))));
                let mut visit = current.clone();
                visit.visit = "reopened-editor".into();
                visit.evidence_procedure = "installed-saved-draft-v1".into();
                let (unbound_document, unbound_page) = if depart_before_save {
                    (other_document, other_page)
                } else {
                    (visit.document, ConversationId::new_v4())
                };
                assert!(StockTypedBaseline::reopen_native(
                    &reopened,
                    unbound_document,
                    unbound_page,
                    || panic!("an unbound page must not be read"),
                )?
                .is_none());
                let (resumed, saved) = StockTypedBaseline::reopen_native(
                    &reopened,
                    visit.document,
                    visit.page,
                    || Ok((visit.clone(), bytes.clone())),
                )?
                .context("verified visit was not restored")?;
                let binding = resumed.subscription()?;
                assert!(early_subscription.as_ref() == Some(&binding));
                assert_eq!(
                    binding.page.document.to_string(),
                    visit.document.to_string()
                );
                assert_eq!(binding.page.page.to_string(), visit.page.to_string());
                assert_eq!(
                    binding.before,
                    format!("{}\n", crate::conversation_layout::CONVERSATION_TITLE)
                );
                assert!(binding.after.starts_with('\n'));
                let displayed = displayed_page();
                assert_eq!(format!("{}{}", binding.before, binding.after), displayed);
                assert_eq!(resumed.observation(), &visit);
                assert_eq!(
                    resumed.clone().saved_draft(&saved)?,
                    Some((visit.clone(), UNSENT_READER_DRAFT.to_owned())),
                );
                let (old, new) = if reuse {
                    ("Earlier answer", "Changed")
                } else {
                    ("Four.", "Five.")
                };
                let changed =
                    staged_question_scene(&scene.borrow().last().unwrap().replace(old, new));
                assert_ne!(changed, bytes);
                let mut stale = visit.clone();
                stale.content_revision = Some(crate::storage::digest(&changed));
                assert!(StockTypedBaseline::reopen_native(
                    &reopened,
                    stale.document,
                    stale.page,
                    || Ok((stale.clone(), changed.clone())),
                )?
                .is_none());
                let operation = ConversationId::new_v4();
                assert!(StockTypedBaseline::submit_native(
                    &reopened,
                    operation,
                    &visit,
                    || Ok((stale.clone(), changed.clone())),
                    |_, _| panic!("a changed edit must not be cleared"),
                )
                .is_err());

                let original = staged_question_scene(&displayed);
                let (reopened, submitted, after) = if interrupt {
                    use crate::workflow::resident_client::{attempts, submit_draft};
                    use remarkable_open_sdk::native_adapter::{Command, Message, Reply};

                    assert!(submit_draft(
                        &reopened,
                        binding,
                        operation,
                        UNSENT_READER_DRAFT,
                        true,
                        |id, text| resumed.retain_live(&reopened, id, text),
                    )?
                    .is_none());
                    drop(reopened);
                    let reopened = Ledger::new(Arc::new(Store::open(config.paths.clone())?));
                    // A focus change alone can preserve the draft. The page
                    // and visit may still be the ones that submitted it.
                    let (same_visit, current) = StockTypedBaseline::reopen_native(
                        &reopened,
                        visit.document,
                        visit.page,
                        || Ok((visit.clone(), bytes.clone())),
                    )?
                    .context("Could not resume on the same page after Submit")?;
                    assert!(same_visit.already_retained(UNSENT_READER_DRAFT));
                    assert!(same_visit.saved_draft(&current)?.is_none());
                    let mut next_visit = visit.clone();
                    next_visit.visit = "next-editor".into();
                    let (listener, saved) = StockTypedBaseline::reopen_native(
                        &reopened,
                        visit.document,
                        visit.page,
                        || Ok((next_visit.clone(), bytes.clone())),
                    )?
                    .context("Could not listen after interrupted Submit")?;
                    assert!(listener.clone().saved_draft(&saved)?.is_none());
                    assert!(listener
                        .retain_live(&reopened, ConversationId::new_v4(), UNSENT_READER_DRAFT)
                        .is_err());
                    assert!(StockTypedBaseline::reopen_native(
                        &reopened,
                        visit.document,
                        visit.page,
                        || Ok((stale.clone(), changed.clone())),
                    )?
                    .is_none());
                    let next = ConversationId::new_v4();
                    let replacement = submit_draft(
                        &reopened,
                        listener.subscription()?,
                        next,
                        "Actually, triple that.",
                        false,
                        |id, text| listener.retain_live(&reopened, id, text),
                    )?
                    .context("Replacement clear unconfirmed")?;
                    assert_eq!(
                        replacement.turn().text.as_deref(),
                        Some("Actually, triple that.")
                    );
                    let journal = attempts(reopened.store())?;
                    let clears: Vec<_> = journal
                        .iter()
                        .filter(|entry| {
                            entry.conversation == conversation
                                && matches!(
                                    entry.request.frame().message,
                                    Message::Request(Command::AcknowledgeDraft { .. })
                                )
                        })
                        .map(|entry| {
                            (
                                ConversationId::from_bytes(
                                    *entry.request.frame().operation.0.as_bytes(),
                                ),
                                entry.reply.as_ref(),
                            )
                        })
                        .collect();
                    assert_eq!(
                        clears,
                        [(operation, None), (next, Some(&Reply::DraftCleared))]
                    );
                    assert_eq!(
                        reopened
                            .inspect(conversation, false)?
                            .iter()
                            .filter(|r| matches!(r, Record::Turn(t) if t.exchange == operation))
                            .count(),
                        1
                    );
                    next_visit.content_revision = Some(crate::storage::digest(&original));
                    (reopened, replacement, next_visit)
                } else {
                    let cleared = Cell::new(false);
                    let (submitted, after, cleared_scene) = StockTypedBaseline::submit_native(
                        &reopened,
                        operation,
                        &visit,
                        || {
                            if !cleared.get() {
                                return Ok((visit.clone(), bytes.clone()));
                            }
                            let mut after = visit.clone();
                            after.content_revision = Some(crate::storage::digest(&original));
                            Ok((after, original.clone()))
                        },
                        |expected, draft| {
                            assert_eq!(expected, &visit);
                            assert_eq!(draft, UNSENT_READER_DRAFT);
                            let user = crate::writer::stage(operation, "composer-user");
                            assert!(reopened.inspect(conversation, false)?.iter().any(
                                |r| matches!(r, Record::Turn(t) if t.id == user && t.text.as_deref() == Some(draft))
                            ));
                            assert!(!cleared.replace(true));
                            Ok(())
                        },
                    )?;
                    assert_eq!(cleared_scene, original);
                    assert!(StockTypedBaseline::submit_native(
                        &reopened,
                        ConversationId::new_v4(),
                        &visit,
                        || Ok((visit.clone(), bytes.clone())),
                        |_, _| panic!("a replay must not clear anything"),
                    )
                    .is_err());
                    (reopened, submitted, after)
                };
                super::installed_reader_memory::check_submitted_reader(
                    &reopened,
                    &config,
                    submitted,
                    after,
                    Some((QUESTION, Some(("Four.", "completed")))),
                    None,
                    None,
                )?;
                drop(reopened);
                std::fs::remove_dir_all(base)?;
                continue;
            }
            if !reuse && readback == SavedReadback::Exact {
                let capture = records
                    .iter()
                    .find_map(|record| match record {
                        Record::ResidentCapture(capture) => Some(capture),
                        _ => None,
                    })
                    .context("missing original Reader question image")?;
                let saved = scene.borrow();
                let saved = saved.last().context("missing saved Reader exchange")?;
                check_explicit_question_correction(&ledger, &config, opened, capture, saved)?;
            } else if !cleanup_settled && !confirms_deletion_writes {
                super::installed_reader_memory::check_typed_reader_on_bound_page(
                    &ledger,
                    &config,
                    conversation,
                    document,
                    opened,
                    (
                        QUESTION,
                        Some((
                            "Four.",
                            if complete {
                                "completed"
                            } else {
                                "reconcile-required"
                            },
                        )),
                    ),
                    None,
                )?;
            }
            assert!(ledger.inspect(conversation, false)?.iter().any(|record| {
                matches!(record, Record::Turn(turn) if turn.text.as_deref() == Some(stored_answer)
                    && (turn.outcome == Outcome::Completed) == complete)
            }));
        }
        drop((live, workflow, dispatch, ledger, store));
        if cleanup_settled {
            crate::conversation_maintenance::tests::assert_installed_orphan_cleanup(
                config.paths.clone(),
                conversation,
                document,
                page,
                opened,
                crate::conversation_maintenance::tests::InstalledCleanupCase::Settled,
            )?;
        }
        if reopens_replacement {
            check_reopened_replacement(&config, conversation, document, page, opened)?;
        }
        if saved_readback == Some(SavedReadback::ConfirmedBeforeLeaving) {
            let reopened = Ledger::new(Arc::new(Store::open(config.paths.clone())?));
            let saved = reopened.inspect(conversation, false)?;
            if refuse {
                assert_eq!(
                    saved, records,
                    "returning must preserve the failed exchange"
                );
            } else {
                assert!(saved.iter().any(|record| matches!(record, Record::Turn(turn)
                    if matches!(turn.outcome, Outcome::AwaitingPage { prewrite: Some(_), .. })
                    && turn.text.as_deref() == Some("Four.")
                    && records.iter().any(|original| matches!(original, Record::Turn(old) if old == turn)))));
                crate::workflow::orchestrator::stock_reader::revisit::check_returned_question(
                    &reopened,
                    &return_editor.context("missing pending visit")?,
                    &mut Default::default(),
                    &base.join("return-to-question"),
                    (document, page, opened),
                    &displayed_page(),
                    false,
                )?;
                assert_eq!(steps.get(), 2, "no second recognition or answer call");
            }
        }
        std::fs::remove_dir_all(base)?;
    }
    Ok(())
}

fn check_blank_first_submit(
    ledger: &Ledger,
    visit: &SourceObservation,
    heading: &str,
    draft: &str,
    bytes: &[u8],
) -> Result<()> {
    use crate::workflow::orchestrator::stock_reader::StockTypedBaseline;

    let reopen = |current: &SourceObservation, scene: &[u8]| {
        StockTypedBaseline::reopen_native(ledger, visit.document, visit.page, || {
            Ok((current.clone(), scene.to_vec()))
        })
    };
    let changed = staged_question_scene(&format!("Changed title\n\n{draft}"));
    let mut stale = visit.clone();
    stale.content_revision = Some(crate::storage::digest(&changed));
    assert!(reopen(&stale, &changed)?.is_none());
    let mut moved = visit.clone();
    moved.page = ConversationId::new_v4();
    assert!(reopen(&moved, bytes).is_err());

    let (baseline, scene) = reopen(visit, bytes)?.context("saved blank title did not arm")?;
    let binding = baseline.subscription()?;
    assert_eq!(
        binding.page.document.to_string(),
        visit.document.to_string()
    );
    assert_eq!(binding.page.page.to_string(), visit.page.to_string());
    assert_eq!(binding.before, heading.strip_suffix('\n').unwrap());
    assert_eq!(binding.after, "\n");
    let (source, recovered) = baseline
        .clone()
        .saved_draft(&scene)?
        .context("missing first draft")?;
    assert_eq!(&source, visit);
    assert_eq!(recovered, draft);

    // The live editor retains an explicit Submit before asking for a clear.
    let submitted = baseline.retain_live(ledger, ConversationId::new_v4(), &recovered)?;
    submitted.check_current(ledger)?;
    assert_eq!(submitted.turn().text.as_deref(), Some(draft));
    assert!(baseline
        .retain_live(ledger, ConversationId::new_v4(), draft)
        .is_err());
    let records = ledger.inspect(submitted.turn().conversation, false)?;
    let turns: Vec<_> = records
        .iter()
        .filter_map(|record| match record {
            Record::Turn(turn) => Some(turn),
            _ => None,
        })
        .collect();
    assert_eq!(turns, [submitted.turn()]);

    // The editor saved the question before generation was canceled.
    let mut canceled = submitted.turn().clone();
    let conversation = canceled.conversation;
    let HistoricalPageAssociationInspection::HistoricalCandidate(bound) =
        ledger.inspect_page_association(conversation, visit.document, visit.page)?
    else {
        anyhow::bail!("missing Blank Start binding");
    };
    let question = crate::workflow::resident_output::format_question(draft);
    let saved = staged_question_scene(&format!("{heading}{question}"));
    let page = crate::device::native_text::read(&saved)?;
    let mut shown = visit.clone();
    shown.content_revision = Some(crate::storage::digest(&saved));
    let (root, user) = submitted.heads();
    canceled.outcome = Outcome::Canceled;
    let receipt = ledger.record_attempt_outcome(
        crate::writer::stage(canceled.exchange, "reader-failure"),
        root,
        user,
        canceled,
        crate::conversation::AttemptReason::Canceled,
    )?;
    assert!(reopen(&shown, &saved)?.is_none());
    assert!(StockTypedBaseline::remember_native_reply(
        ledger,
        shown,
        bound.binding_revision(),
        receipt.historical.applied_root_revision,
        page,
    ));

    let next = "What is ten plus two?";
    let revisit = |history: &str| {
        let bytes = staged_question_scene(&format!("{}{next}\n{history}", binding.before));
        let mut current = visit.clone();
        current.visit = "reopened-editor".into();
        current.content_revision = Some(crate::storage::digest(&bytes));
        reopen(&current, &bytes)
    };
    assert!(revisit(&question.replace(draft, "Changed question"))?.is_none());
    let (resumed, scene) = revisit(&question)?.context("canceled question did not rearm")?;
    let (_, recovered) = resumed
        .clone()
        .saved_draft(&scene)?
        .context("missing new draft")?;
    assert_eq!(recovered, next);
    let fresh = resumed.retain_live(ledger, ConversationId::new_v4(), &recovered)?;
    fresh.check_current(ledger)?;
    let history =
        Ledger::source_page_history(&ledger.inspect(conversation, false)?, bound.receipt())?;
    assert_eq!(history.turns.as_slice(), std::slice::from_ref(fresh.turn()));
    Ok(())
}

fn check_reopened_replacement(
    config: &crate::config::Config,
    conversation: ConversationId,
    document: ConversationId,
    source_page: ConversationId,
    target: ConversationId,
) -> Result<()> {
    let mode = "reconnect-source-handoff-open-first-saved-notebook";
    let store = Arc::new(Store::open(config.paths.clone())?);
    let ledger = Ledger::new(store.clone());
    let before = ledger.expected(
        Namespace::Conversation,
        Ledger::binding_id(document, target),
    )?;
    let claims = std::fs::read_dir(store.paths.data.join("stock-notebook-append"))?.count();
    let fixture = Fixture::new();
    fixture.declare_source(document, source_page);
    fixture.declare_source_order(&[source_page, target]);
    let ink = include_bytes!("../../../../tests/fixtures/notebook-ink/pens-small.rm");
    let pixels = crate::retrieval::notebook::saved_render::render_saved_blank_page_rows(ink, 1872)?;
    let mut png = std::io::Cursor::new(Vec::new());
    image::DynamicImage::ImageRgba8(pixels).write_to(&mut png, image::ImageFormat::Png)?;
    fixture.declare_displayed_writer_png(png.get_ref());
    let position = fixture.successor_position();
    let (observed, _) = fixture.opened_page_probe();
    let runtime = fixture.start_with_store(store.clone(), mode, Duration::from_secs(10))?;
    let (mut workflow, events, _notify) = workflow_with_store(mode, vec![], Duration::ZERO, &store);
    let owner = workflow.resident_source.as_mut().unwrap();
    owner.selection = InstalledReaderSelection::fixture_for_installed_output(
        &store.paths.data.with_file_name("reopened-output-profile"),
        runtime.identity(),
    )?;
    owner.session = Some(Box::new(OwnedSession {
        runtime,
        _fixture: fixture,
        events: events.clone(),
        delivery_fault: false,
        observe_file_change: None,
        writer_slot: None,
        writer_slot_fault: false,
        refinement_slot: None,
    }));
    let source = ReaderFacts::new(
        remarkable_open_sdk::PageKey {
            document: Uuid::parse(&document.to_string()).unwrap(),
            page: Uuid::parse(&source_page.to_string()).unwrap(),
        },
        [source_page, target]
            .map(|page| Uuid::parse(&page.to_string()).unwrap())
            .to_vec(),
    )
    .unwrap();
    let digest = Rc::new(RefCell::new(None));
    let selected = Rc::new(Cell::new(None));
    let swipes = Rc::new(RefCell::new(Vec::new()));
    let backend = RecognitionProbe {
        conversation: selected.clone(),
        early_source: Some((source, digest.clone())),
        successor: Some(SuccessorProbe {
            position,
            interrupt_restore: false,
        }),
        stock_navigation: Some(swipes.clone()),
        rendered_text: Some(Rc::new(RefCell::new(Vec::new()))),
        ..RecognitionProbe::default()
    };
    workflow.device = Box::new(
        RefusingBackend::with_resident_releases(vec![released(Instant::now())])
            .with_test_output(Box::new(backend)),
    );
    let steps = Rc::new(Cell::new(0));
    let model = PageFirstModel {
        case: "cold reopened replacement".into(),
        writer_readback: false,
        reading_progress: None,
        inner: SubmissionModel {
            reference: None,
            guidance: None,
            submission: Submission::Reader,
            last_visible_text: None,
            expect_reopened_history: false,
            steps: steps.clone(),
            source: Rc::new(RefCell::new(None)),
            images: vec![],
            text: vec![],
        },
        title_save: None,
        question_display: None,
        observed_open_page: observed.clone(),
        preserved_neighbor: None,
        switch_notebook: None,
        source_digest: digest,
        first: true,
        answer: "Four.".into(),
        legacy_answer_binding: false,
        refuse_at: None,
        submit_during_answer: false,
        fail_source_readback: None,
        reader_enabled: true,
        writer_enabled: true,
        reader_proposal: None,
        unclear_web: None,
        marked_question: false,
        fresh_page: false,
        preference_file: None,
        skip_question_display_while_away: None,
        replacement_history: Some(true),
        target_geometry: store.source_target_generation()?.is_some(),
    };
    let dispatch = Dispatch::local(config, &ledger)?.with_regional_writer_model("fixture".into());
    assert!(workflow.wait_for_idle_batch(None, Some(config))?);
    let mut service = Orchestrator::new(workflow, model, Ledger::new(store.clone()));
    service.run_iteration_with_trigger(false, Some(&dispatch), Some(config))?;
    assert_eq!(steps.get(), 2);
    assert_eq!(selected.get(), Some(conversation));
    assert_eq!(
        std::fs::read_to_string(observed).context("read the observed reopened replacement page")?,
        target.to_string()
    );
    assert_eq!(&*swipes.borrow(), &[LogicalDirection::Next]);
    assert_eq!(
        std::fs::read_dir(store.paths.data.join("stock-notebook-append"))
            .context("read retained stock claims after reopening the replacement")?
            .count(),
        claims
    );
    assert_eq!(
        ledger.expected(
            Namespace::Conversation,
            Ledger::binding_id(document, target)
        )?,
        before
    );
    let records = ledger.inspect(conversation, false)?;
    let source_turns: std::collections::BTreeSet<_> = records
        .iter()
        .filter_map(|record| match record {
            Record::ResidentCapture(capture)
                if capture.before.document == document && capture.before.page == source_page =>
            {
                Some(capture.turn)
            }
            _ => None,
        })
        .collect();
    assert_eq!(
        source_turns.len(),
        2,
        "two distinct requests captured the original handwritten page"
    );
    assert_eq!(
        records
            .iter()
            .filter(|record| matches!(record, Record::Turn(turn) if turn.role == Role::User))
            .count(),
        2,
        "the second hold appended an exchange to the replacement conversation",
    );
    // A clarification can refer to either question even when only the
    // most recent image is attached.
    let HistoricalPageAssociationInspection::HistoricalCandidate(binding) =
        ledger.inspect_page_association(conversation, document, target)?
    else {
        anyhow::bail!("replacement conversation lost its binding");
    };
    let history = ledger.reader_prior_context(
        ledger.inspect(conversation, false)?,
        None,
        None,
        Some(&binding),
        &ContextBudget {
            max_text_bytes: 16 * 1024,
            max_turns: 64,
            provider_token_limit: Some(16 * 1024),
        },
        |turns| Ok(turns.len()),
    )?;
    assert_eq!(history.handwritten, source_turns);
    assert!(
        history.resident_captures.is_empty(),
        "Writer history must stay text-only"
    );
    assert!(super::super::super::resident_client::attempts(&store)?.is_empty());
    Ok(())
}

fn check_explicit_writer_correction(
    ledger: &Ledger,
    config: &crate::config::Config,
    submitted: crate::conversation::SubmittedUser,
    visit: SourceObservation,
) -> Result<()> {
    use crate::conversation::receiving::{corrected_request, original_handwriting};
    use crate::workflow::conversation_dispatch::handwriting::followup::confirmed_question;

    let conversation = submitted.turn().conversation;
    let records = ledger.inspect(conversation, false)?;
    let question = records
        .iter()
        .find_map(|record| match record {
            Record::Turn(turn)
                if turn.role == Role::User
                    && turn.mode == Mode::Writer
                    && turn.outcome == Outcome::Interpreted
                    && turn.text.as_deref() == Some(NOTE) =>
            {
                Some(turn)
            }
            _ => None,
        })
        .context("missing interpreted Writer request")?;
    assert_eq!(question.id, crate::writer::stage(question.exchange, "user"));
    let capture = original_handwriting(question, &records)?;
    let capture_owner = crate::writer::stage(question.exchange, "source-capture");
    assert_eq!(capture.turn, capture_owner);
    assert_ne!(capture.turn, question.id);
    assert_eq!(
        capture.id,
        crate::writer::stage(question.exchange, "source-evidence")
    );
    let mut missing_sibling = records.clone();
    missing_sibling.retain(|r| !matches!(r, Record::Turn(turn) if turn.id == capture_owner));
    assert!(original_handwriting(question, &missing_sibling).is_err());

    let corrected = "Make a summary from this page.";
    assert_eq!(
        corrected_request(question, submitted.turn(), "note", "summary")?,
        corrected
    );
    let (scope, confirmation) =
        confirmed_question(ledger, &submitted, &visit, question.id, "note", "summary")?;
    assert_eq!(confirmation.image.turn, question.id);
    assert_eq!(confirmation.image.source, capture.id);
    assert_eq!(confirmation.corrected_text, corrected);

    let mut config = config.clone();
    config.handwriting.enabled = true;
    config.handwriting.profile = Some(ConversationId::new_v4());
    let mut dispatch = Dispatch::local(&config, ledger)?;
    let result = dispatch
        .prepare_handwriting_confirmation(ledger, &confirmation, &scope, &mut || Ok(visit.clone()))?
        .execute(ledger, &mut || Ok(visit.clone()))?;
    assert_eq!(result.report.status, crate::handwriting::Status::Complete);
    let [fact] = result.report.facts.as_slice() else {
        anyhow::bail!("expected one explicitly confirmed Writer sample");
    };
    let saved = fact.value.as_ref().context("missing Writer correction")?;
    assert_eq!(saved.original_text.as_deref(), Some(NOTE));
    assert_eq!(saved.corrected_text, corrected);
    assert_eq!(saved.sample, capture.original_png);
    assert_eq!(
        saved.provenance.source,
        Some([conversation, question.id, capture.id])
    );
    Ok(())
}

fn check_explicit_question_correction(
    ledger: &Ledger,
    config: &crate::config::Config,
    buddy: ConversationId,
    capture: &crate::conversation::ResidentCaptureHistory,
    saved: &str,
) -> Result<()> {
    use crate::workflow::conversation_dispatch::{
        handwriting::{followup::confirmed_question, ConfirmIntent, ImagePart, ImageRef},
        RequestScope,
    };
    use crate::workflow::orchestrator::stock_reader::StockTypedBaseline;
    let mut config = config.clone();
    config.handwriting.enabled = true;
    config.handwriting.profile = Some(ConversationId::new_v4());
    let mut dispatch = Dispatch::local(&config, ledger)?;
    let conversation = capture.conversation;
    let crate::conversation::HistoricalPageAssociationInspection::HistoricalCandidate(binding) =
        ledger.inspect_page_association(conversation, capture.before.document, buddy)?
    else {
        anyhow::bail!("expected the existing conversation page");
    };
    let records = ledger.inspect(conversation, false)?;
    let question = records
        .iter()
        .find_map(|record| match record {
            Record::Turn(turn) if turn.id == capture.turn && turn.role == Role::User => Some(turn),
            _ => None,
        })
        .context("missing captured Reader question")?;
    let visit = records
        .iter()
        .find_map(|record| match record {
            Record::Turn(turn)
                if turn.exchange == question.exchange
                    && turn.role == Role::Assistant
                    && turn.mode == Mode::Reader
                    && turn.outcome == Outcome::Completed =>
            {
                turn.completion
                    .as_ref()
                    .map(|completion| completion.observation.clone())
            }
            _ => None,
        })
        .context("missing confirmed Reader answer save")?;
    // The Exact fixture seals its saved text before encoding a native scene.
    assert_eq!(
        visit.content_revision,
        Some(crate::storage::digest(saved.as_bytes()))
    );
    let bytes = staged_question_scene(saved);
    let baseline = StockTypedBaseline::native_arm(
        ledger,
        visit.clone(),
        binding.binding_revision(),
        binding.root_revision(),
        crate::device::native_text::read(&bytes)?,
    )?;
    assert!(capture.owns_reader_question(question));
    let operation = ConversationId::new_v4();
    let message = "Actually I meant that, not this.";
    let submitted = baseline.retain_live(ledger, operation, message)?;
    let prior =
        Ledger::source_page_history(&ledger.inspect(conversation, false)?, binding.receipt())?;
    let prompt = prior
        .reader_history_prompt()?
        .context("prior exchange absent")?;
    let (_, history) = prompt
        .split_once("PRIOR_CONVERSATION: ")
        .context("history missing")?;
    let turns: Vec<serde_json::Value> = serde_json::from_str(history)?;
    let [original, answer, clarification] = turns.as_slice() else {
        anyhow::bail!("expected the original exchange and one correction");
    };
    assert_eq!(original["text"], QUESTION);
    assert_eq!(original["input"], "handwriting");
    assert!(answer.get("input").is_none());
    assert_eq!(clarification["text"], message);
    assert!(clarification.get("input").is_none());
    let mut inherited = submitted.turn().clone();
    inherited.sources.push(capture.id);
    assert!(!capture.owns_reader_question(&inherited));
    let confirm =
        |turn, old: &str, new: &str| confirmed_question(ledger, &submitted, &visit, turn, old, new);
    assert!(confirm(submitted.turn().id, "this", "that").is_err());
    assert!(confirm(question.id, "this", "unmentioned").is_err());
    assert!(confirm(question.id, "this", "this").is_err());
    assert!(confirm(question.id, "t", "that").is_err());
    let (scope, confirmation) = confirm(question.id, "this", "that")?;
    let corrected_text = "What's that?";
    assert_eq!(scope.conversation, conversation);
    assert_ne!(scope.operation, operation);
    assert_eq!(scope.root, submitted.heads().0);
    assert_eq!(scope.source, visit);
    assert_eq!(confirmation.corrected_text, corrected_text);
    let revision = |namespace, id| -> Result<ConversationId> {
        Ok(ledger
            .store()
            .value(namespace, id)?
            .context("expected a single current value")?
            .revision_id)
    };
    let image = confirmation.image.clone();
    assert_eq!(image.source, capture.id);
    assert_eq!(image.turn, capture.turn);
    assert_eq!(image.revision, revision(Namespace::Source, capture.id)?);
    assert_eq!(
        image.turn_revision,
        revision(Namespace::Conversation, capture.turn)?
    );
    assert!(
        matches!(image.part, ImagePart::ResidentOriginal { binding_revision }
        if binding_revision == binding.binding_revision())
    );
    assert_eq!(image.page, 1);
    assert!(confirmation.normalized_source.is_none());
    let intent = |image| ConfirmIntent {
        image,
        corrected_text: corrected_text.into(),
        normalized_source: None,
    };
    for invalid in [
        ImageRef {
            part: ImagePart::ResidentOriginal {
                binding_revision: ConversationId::new_v4(),
            },
            ..image.clone()
        },
        ImageRef {
            page: 2,
            ..image.clone()
        },
        ImageRef {
            part: ImagePart::ImageUse(0),
            ..image.clone()
        },
        ImageRef {
            revision: ConversationId::new_v4(),
            ..image.clone()
        },
    ] {
        assert!(dispatch
            .prepare_handwriting_confirmation(ledger, &intent(invalid), &scope, &mut || Ok(
                visit.clone()
            ))
            .is_err());
    }
    let unrelated = RequestScope {
        conversation,
        operation: ConversationId::new_v4(),
        root: scope.root.clone(),
        source: SourceObservation {
            page: ConversationId::new_v4(),
            ..visit.clone()
        },
    };
    assert!(dispatch
        .prepare_handwriting_confirmation(ledger, &intent(image.clone()), &unrelated, &mut || Ok(
            unrelated.source.clone()
        ))
        .is_err());
    assert!(ledger
        .store()
        .snapshot_revisions_matching(&[Namespace::Handwriting], 8, |_| true)?
        .is_empty());

    let data = &ledger.store().paths.data;
    let generation: ConversationId = crate::storage::files::json(&data.join("CURRENT"), 128)?;
    let overview = &capture.images[0].media.sha256;
    assert_ne!(overview, &capture.original_png.sha256);
    let object = data
        .join("generations")
        .join(generation.to_string())
        .join("objects")
        .join(overview);
    let held = object.with_extension("held-for-test");
    std::fs::rename(&object, &held)?;
    let result = dispatch
        .prepare_handwriting_confirmation(ledger, &confirmation, &scope, &mut || Ok(visit.clone()))
        .and_then(|prepared| prepared.execute(ledger, &mut || Ok(visit.clone())));
    std::fs::rename(held, object)?;
    let result = result?;
    assert_eq!(result.report.status, crate::handwriting::Status::Complete);
    let [fact] = result.report.facts.as_slice() else {
        anyhow::bail!("expected one explicitly confirmed sample");
    };
    let saved = fact.value.as_ref().context("missing correction")?;
    assert_eq!(saved.original_text.as_deref(), Some(QUESTION));
    assert_eq!(saved.corrected_text, corrected_text);
    assert_eq!(saved.sample, capture.original_png);
    assert_eq!(
        saved.provenance.source,
        Some([conversation, capture.turn, capture.id])
    );
    assert_eq!(
        revision(Namespace::Conversation, image.turn)?,
        image.turn_revision
    );
    assert_eq!(revision(Namespace::Source, image.source)?, image.revision);
    drop(result);

    let next = RequestScope {
        operation: ConversationId::new_v4(),
        ..scope
    };
    let pending =
        dispatch.prepare_handwriting_confirmation(ledger, &intent(image), &next, &mut || {
            Ok(visit.clone())
        })?;
    // Another ordinary writer republishes the binding after admission while
    // the final live page observation still matches. The correction cannot land.
    let raced = pending.execute(ledger, &mut || {
        let mut binding = ledger
            .store()
            .value(
                Namespace::Conversation,
                Ledger::binding_id(visit.document, buddy),
            )?
            .context("binding missing before concurrent update")?;
        binding.parents = [binding.revision_id].into_iter().collect();
        binding.revision_id = ConversationId::new_v4();
        binding.operation_id = ConversationId::new_v4();
        ledger.store().commit(vec![binding], Default::default())?;
        Ok(visit.clone())
    })?;
    assert_eq!(raced.report.status, crate::handwriting::Status::Conflict);
    assert_eq!(
        ledger
            .store()
            .snapshot_revisions_matching(&[Namespace::Handwriting], 8, |_| true)?
            .len(),
        1
    );
    super::installed_reader_memory::check_submitted_reader(
        ledger,
        &config,
        submitted,
        visit,
        Some((QUESTION, Some(("Four.", "completed")))),
        None,
        Some(question.id),
    )
}
