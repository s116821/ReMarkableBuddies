//! Bounded rendering for saved notebook pages admitted by the source owner.
use super::{OrderedNotebookImages, PatternedPaper, MAX_ORDERED_NOTEBOOK_PAGES};
use crate::storage::Uuid;
use anyhow::{bail, ensure, Context, Result};
use remarkable_rm::{
    blocks::iter_blocks,
    primitives::Reader,
    scene::{
        items::{read_scene_item, ItemEnvelope, ItemType},
        line::read_line,
        tree::{read_scene_tree_block, read_tree_node_block},
    },
    BackgroundImage, BlockType, CrdtId, Layer, Line, Page, Pen, PenColor, RenderOptions,
    DEFAULT_HEIGHT, DEFAULT_WIDTH,
};
use std::{
    cmp::Reverse,
    collections::{BTreeMap, BTreeSet},
};

const MAX_SCENE_BYTES: usize = 256 * 1024;
const MAX_BLOCKS: usize = 512;
const MAX_POINTS: usize = 8_192;
const MAX_HEIGHT: u32 = DEFAULT_HEIGHT * 3 / 2;
const MAX_PNG: usize = 2 * 1024 * 1024;
const MAX_RETAINED_PNG_BYTES: usize = 8 * 1024 * 1024;
const EDGE_MARGIN: f32 = 24.0;
mod paper;
#[cfg(feature = "installed-resident-output")]
mod stock_text;
#[cfg(all(target_os = "linux", feature = "installed-resident-output"))]
pub(crate) use stock_text::text_scene_strokes;

/// Borrowed bytes from the same pinned read used for the saved-source revision.
pub(crate) struct SavedPage<'a> {
    pub id: Uuid,
    pub scene: &'a [u8],
    pub paper: SavedPaper<'a>,
}

pub(crate) enum SavedPaper<'a> {
    BuiltInBlank,
    NativePattern,
    Graphics {
        svg: Option<&'a [u8]>,
        png: Option<&'a [u8]>,
    },
}

/// The installed editor has already rendered the paper, text and ink together.
#[cfg(all(target_os = "linux", feature = "installed-resident-output"))]
pub(crate) fn has_saved_handwriting(bytes: &[u8]) -> Result<bool> {
    if let Some(strokes) = text_scene_strokes(bytes)? {
        return Ok(strokes > 0);
    }
    let (scene, _) = saved_scene(bytes)?;
    Ok(scene.layers.iter().any(|layer| !layer.lines.is_empty()))
}

#[cfg(feature = "installed-resident-output")]
pub(crate) fn render_saved_blank_page_rows(bytes: &[u8], rows: u32) -> Result<image::RgbaImage> {
    let (scene, height) = saved_scene(bytes)?;
    ensure!(
        height == DEFAULT_HEIGHT,
        "saved scene extends outside the portrait page"
    );
    ensure!((1..=height).contains(&rows), "invalid saved scene viewport");
    let png = remarkable_rm::render_page(
        &scene,
        RenderOptions {
            width: DEFAULT_WIDTH,
            height: rows,
        },
    )?;
    ensure!(png.len() <= MAX_PNG, "saved notebook PNG budget exceeded");
    Ok(image::load_from_memory(&png)?.into_rgba8())
}

#[cfg(all(test, feature = "installed-resident-output"))]
pub(crate) fn render_stock_notebook_page(
    bytes: &[u8],
    svg: Option<&[u8]>,
    png: Option<&[u8]>,
) -> Result<Vec<u8>> {
    render_stock_reader_page(bytes, svg, png, true)
}

#[cfg(feature = "installed-resident-output")]
pub(crate) fn render_stock_reader_page(
    bytes: &[u8],
    svg: Option<&[u8]>,
    png: Option<&[u8]>,
    default_text_layout: bool,
) -> Result<Vec<u8>> {
    let (scene, height) = match stock_text::scene(bytes, default_text_layout)? {
        Some(scene) => (scene, DEFAULT_HEIGHT),
        None => saved_scene(bytes)?,
    };
    render_portrait(&scene, height, svg, png)
}

/// The RM1 observer pins the complete Blank notebook geometry before and
/// after this call. Text and mixed scenes still require an explicit size.
#[cfg(feature = "development-rm1-observation")]
pub(crate) fn render_rm1_observation(bytes: &[u8], default_text_layout: bool) -> Result<Vec<u8>> {
    let (scene, height) = match stock_text::scene(bytes, default_text_layout)? {
        Some(scene) => (scene, DEFAULT_HEIGHT),
        None => rm1_ink_scene(bytes)?,
    };
    render_portrait(&scene, height, None, None)
}

#[cfg(feature = "installed-resident-output")]
fn render_portrait(
    scene: &Page,
    height: u32,
    svg: Option<&[u8]>,
    png: Option<&[u8]>,
) -> Result<Vec<u8>> {
    ensure!(
        height == DEFAULT_HEIGHT,
        "saved scene extends outside the portrait page"
    );
    let paper = if svg.is_some() || png.is_some() {
        paper::background(svg, png, height)?
    } else {
        None
    };
    let image = remarkable_rm::render_page_with_background(
        scene,
        RenderOptions {
            width: DEFAULT_WIDTH,
            height,
        },
        paper.as_ref(),
    )?;
    ensure!(image.len() <= MAX_PNG, "saved notebook PNG budget exceeded");
    Ok(image)
}

/// Compose a matching-aspect PDF page in the measured portrait viewport.
#[cfg(feature = "stock-pdf-qualification")]
pub(crate) fn render_stock_pdf_page(
    pdf: &[u8],
    count: usize,
    index: usize,
    scene: &[u8],
) -> Result<Vec<u8>> {
    use hayro::{
        hayro_interpret::{util::TransformExt, InterpreterSettings},
        hayro_syntax::{page::Rotation, Pdf},
        kurbo::Affine,
        vello_cpu::{
            color::palette::css::WHITE, Pixmap, RasterizerSettings, RenderContext, Resources,
            TargetInit,
        },
        RenderCache, RenderSettings,
    };

    let (scene, height) = saved_scene(scene)?;
    ensure!(
        height == DEFAULT_HEIGHT,
        "Saved PDF ink exceeds the portrait page"
    );
    let pdf = Pdf::new(pdf.to_vec()).map_err(|_| anyhow::anyhow!("Unreadable original PDF"))?;
    ensure!(
        pdf.pages().len() == count,
        "Original PDF page count changed"
    );
    let page = pdf
        .pages()
        .get(index)
        .context("Original PDF page is missing")?;
    let media = page.media_box();
    let crop = page.crop_box();
    let (width_pt, height_pt) = (crop.width(), crop.height());
    let (width_px, height_px) = (f64::from(DEFAULT_WIDTH), f64::from(height));
    let scale = width_px / width_pt;
    // Hayro parses each box coordinate as f32. Allow only that rounding,
    // amounting to less than a thousandth of a viewport pixel.
    let aspect_error = (height_pt * scale - height_px).abs();
    ensure!(
        matches!(page.rotation(), Rotation::None)
            && !page.raw().contains_key(b"UserUnit")
            && [media.x0, media.y0, media.x1, media.y1] == [0.0, 0.0, width_pt, height_pt]
            && crop.x0 == 0.0
            && crop.y0 == 0.0
            && width_pt.is_finite()
            && height_pt.is_finite()
            && width_pt > 0.0
            && height_pt > 0.0
            && aspect_error <= height_px * f64::from(f32::EPSILON),
        "Unsupported stock PDF page geometry"
    );
    // Hayro's convenience renderer truncates the scaled floating-point size.
    // Set the integer target directly so rounding cannot drop a row or column.
    let viewport = (u16::try_from(DEFAULT_WIDTH)?, u16::try_from(height)?);
    let mut context = RenderContext::new(viewport.0, viewport.1);
    let transform = Affine::scale(scale) * page.initial_transform(true).to_kurbo();
    hayro::render_into(
        page,
        &RenderCache::new(),
        &InterpreterSettings::default(),
        &RenderSettings::default(),
        &mut context,
        transform,
    );
    context.flush();
    let mut raster = Pixmap::new(context.width(), context.height());
    context.render_with(
        &mut raster,
        &mut Resources::default(),
        RasterizerSettings {
            target_init: TargetInit::Clear(WHITE),
            ..Default::default()
        },
    );
    ensure!(
        (raster.width(), raster.height()) == viewport,
        "Stock PDF raster dimensions differ from the ink viewport"
    );
    let paper = BackgroundImage {
        width: DEFAULT_WIDTH,
        height,
        rgba: raster.data_as_u8_slice().to_vec(),
    };
    let image = remarkable_rm::render_page_with_background(
        &scene,
        RenderOptions {
            width: DEFAULT_WIDTH,
            height,
        },
        Some(&paper),
    )?;
    ensure!(image.len() <= MAX_PNG, "Saved PDF PNG budget exceeded");
    Ok(image)
}

#[derive(Default)]
pub(crate) struct NotebookRaster {
    originals: Vec<(Uuid, Vec<u8>)>,
    patterned_paper: BTreeMap<Uuid, PatternedPaper>,
    retained_png_bytes: usize,
}

impl NotebookRaster {
    pub(crate) fn push(
        &mut self,
        page: SavedPage<'_>,
        progress: &mut dyn FnMut() -> Result<()>,
    ) -> Result<()> {
        ensure!(
            self.originals.len() < MAX_ORDERED_NOTEBOOK_PAGES
                && !page.id.is_nil()
                && self.originals.iter().all(|(id, _)| *id != page.id),
            "unsupported saved notebook page count or identity"
        );
        progress()?;
        let (scene, height) = saved_scene(page.scene)?;
        let patterned = match page.paper {
            SavedPaper::BuiltInBlank => false,
            SavedPaper::NativePattern => {
                ensure!(
                    height == DEFAULT_HEIGHT,
                    "patterned saved paper cannot extend beyond its native canvas"
                );
                true
            }
            SavedPaper::Graphics { svg, png } => paper::is_patterned(svg, png, height)?,
        };
        progress()?;

        // Keep white strokes visible while leaving all template pixels out of OCR.
        let needs_contrast = patterned
            && scene
                .layers
                .iter()
                .flat_map(|layer| &layer.lines)
                .any(|line| match line.color_rgba {
                    Some([red, green, blue, alpha]) => [red, green, blue] == [255; 3] && alpha != 0,
                    None => line.color == PenColor::White,
                });
        let matte = needs_contrast.then(|| BackgroundImage {
            width: 1,
            height: 1,
            rgba: vec![224, 224, 224, 255],
        });
        let png = remarkable_rm::render_page_with_background(
            &scene,
            RenderOptions {
                width: DEFAULT_WIDTH,
                height,
            },
            matte.as_ref(),
        )
        .context("saved scene rasterization refused")?;
        ensure!(
            png.len() <= MAX_PNG && self.retained_png_bytes + png.len() <= MAX_RETAINED_PNG_BYTES,
            "saved notebook PNG budget exceeded"
        );
        progress()?;
        self.retained_png_bytes += png.len();
        if patterned {
            let empty = scene.text.is_none()
                && scene
                    .layers
                    .iter()
                    .all(|layer| layer.lines.is_empty() && layer.glyphs.is_empty());
            self.patterned_paper.insert(
                page.id,
                if empty {
                    PatternedPaper::PaperOnly
                } else {
                    PatternedPaper::Ink
                },
            );
        }
        self.originals.push((page.id, png));
        Ok(())
    }

    pub(crate) fn images<T>(
        &self,
        document: Uuid,
        order: &[Uuid],
        buddy_pages: &BTreeSet<Uuid>,
        use_images: impl FnOnce(&OrderedNotebookImages<'_>) -> Result<T>,
    ) -> Result<T> {
        let originals: Vec<_> = self
            .originals
            .iter()
            .map(|(page, png)| (*page, png.as_slice()))
            .collect();
        use_images(&OrderedNotebookImages {
            document,
            order,
            originals: &originals,
            buddy_pages,
            patterned_paper: &self.patterned_paper,
        })
    }
}

fn saved_scene(bytes: &[u8]) -> Result<(Page, u32)> {
    saved_scene_with_geometry(bytes, portrait_scene_info)
}

/// Assemble the flat, fully accounted scene once, in the tablet's paint order.
fn saved_scene_with_geometry(
    bytes: &[u8],
    mut geometry: impl FnMut(&mut Reader<'_>) -> Result<()>,
) -> Result<(Page, u32)> {
    ensure!(
        bytes.len() <= MAX_SCENE_BYTES,
        "saved scene exceeds byte budget"
    );
    let mut trees = BTreeSet::new();
    let mut nodes = BTreeMap::new();
    let mut layers = BTreeSet::new();
    let mut item_ids = BTreeSet::new();
    let mut groups = Vec::new();
    let mut lines: BTreeMap<_, Vec<_>> = BTreeMap::new();
    let mut points = 0;
    let mut has_size = false;
    let mut bottom = DEFAULT_HEIGHT as f32;

    for (index, block) in iter_blocks(bytes)?.enumerate() {
        ensure!(index < MAX_BLOCKS, "saved scene exceeds block budget");
        let block = block?;
        let version = block.header.current_version;
        let kind = block.header.kind().context("unknown saved scene record")?;
        let mut body = block.body;
        match (kind, version) {
            (BlockType::MigrationInfo | BlockType::AuthorIds | BlockType::PageInfo, 1) => continue,
            (BlockType::SceneTree, 1) => {
                let tree = read_scene_tree_block(&mut body)?;
                ensure!(
                    tree.parent_id == CrdtId::ROOT && trees.insert(tree.tree_id),
                    "nested or ambiguous saved scene tree"
                );
            }
            (BlockType::TreeNode, 1 | 2) => {
                let node = read_tree_node_block(&mut body)?;
                ensure!(
                    node.anchor.is_none()
                        && node.visible.value
                        && nodes.insert(node.node_id, node.label.value).is_none(),
                    "unsupported saved scene layer"
                );
            }
            (BlockType::SceneGroupItem, 1) => {
                let group = read_scene_item(&mut body, ItemType::Group, |value| {
                    let id = value.read_id(2)?;
                    strict_value_end(value)?;
                    Ok(id)
                })?;
                ensure!(
                    group.parent_id == CrdtId::ROOT
                        && group.deleted_length == 0
                        && item_ids.insert(group.item_id)
                        && group.value.is_some_and(|id| {
                            id != CrdtId::ROOT && id != CrdtId::SENTINEL && layers.insert(id)
                        }),
                    "unsupported saved scene group"
                );
                groups.push(group);
            }
            (BlockType::SceneLineItem, 2) => {
                let stroke = read_scene_item(&mut body, ItemType::Line, |value| {
                    let line = read_line(value, version)?;
                    strict_value_end(value)?;
                    Ok(line)
                })?;
                let siblings = lines.entry(stroke.parent_id).or_default();
                if let Some(line) = &stroke.value {
                    ensure!(
                        stroke.deleted_length == 0 && item_ids.insert(stroke.item_id),
                        "ambiguous saved stroke"
                    );
                    points += line.points.len();
                    ensure!(points <= MAX_POINTS, "saved scene exceeds point budget");
                    siblings.push(stroke);
                } else {
                    add_deleted_stroke_slots(stroke, siblings, &mut item_ids)?;
                }
            }
            (BlockType::SceneInfo, 1) => {
                ensure!(!has_size, "ambiguous saved scene geometry");
                geometry(&mut body)?;
                has_size = true;
            }
            _ => bail!("saved scene record or version is outside the supported profile"),
        }
        ensure!(
            item_ids.len() <= MAX_BLOCKS,
            "saved scene exceeds item budget"
        );
        ensure!(body.is_eof(), "uninterpreted saved scene data");
    }
    nodes.remove(&CrdtId::ROOT);
    ensure!(
        has_size
            && !layers.is_empty()
            && layers == trees
            && nodes.keys().eq(layers.iter())
            && lines.keys().all(|id| layers.contains(id))
            && !item_ids.contains(&CrdtId::SENTINEL)
            && !item_ids.contains(&CrdtId::ROOT),
        "saved scene layer accounting is incomplete"
    );
    let mut ordered_layers = Vec::with_capacity(layers.len());
    for id in paint_order(groups)? {
        let strokes = lines.remove(&id).unwrap_or_default();
        let deleted: BTreeSet<_> = strokes
            .iter()
            .filter(|item| item.value.is_none())
            .map(|item| item.item_id)
            .collect();
        let strokes = paint_order(strokes)?;
        for line in &strokes {
            bottom = bottom.max(ink_bottom(line, Some(&deleted))?);
        }
        ordered_layers.push(Layer {
            node_id: id,
            name: nodes.remove(&id).context("missing saved layer")?,
            visible: true,
            lines: strokes,
            glyphs: Vec::new(),
        });
    }
    Ok((
        Page {
            layers: ordered_layers,
            text: None,
            paper_size: Some((DEFAULT_WIDTH, DEFAULT_HEIGHT)),
        },
        bottom.ceil() as u32,
    ))
}

// A deleted run still occupies consecutive sequence IDs. Later edits can
// reference any of them as a neighbour, even though none contributes ink.
fn add_deleted_stroke_slots(
    run: ItemEnvelope<Line>,
    strokes: &mut Vec<ItemEnvelope<Line>>,
    item_ids: &mut BTreeSet<CrdtId>,
) -> Result<()> {
    ensure!(
        run.deleted_length > 0
            && run.deleted_length as usize <= MAX_BLOCKS.saturating_sub(item_ids.len()),
        "invalid or excessive saved stroke deletion"
    );
    let mut left = run.left_id;
    for offset in 0..run.deleted_length {
        let id = CrdtId {
            author: run.item_id.author,
            seq: run
                .item_id
                .seq
                .checked_add(u64::from(offset))
                .context("invalid saved deletion range")?,
        };
        ensure!(item_ids.insert(id), "overlapping saved stroke IDs");
        strokes.push(ItemEnvelope {
            parent_id: run.parent_id,
            item_id: id,
            left_id: left,
            right_id: if offset + 1 == run.deleted_length {
                run.right_id
            } else {
                CrdtId::SENTINEL
            },
            deleted_length: 1,
            value: None,
        });
        left = id;
    }
    Ok(())
}

fn portrait_scene_info(body: &mut Reader<'_>) -> Result<()> {
    body.read_lww_id(1)?;
    ensure!(
        body.read_lww_bool(2)?.value && body.read_lww_bool(3)?.value,
        "saved paper or scene is hidden"
    );
    portrait_size(body)
}

#[cfg(feature = "development-rm1-observation")]
fn rm1_ink_scene(bytes: &[u8]) -> Result<(Page, u32)> {
    let mut inferred = false;
    let (page, height) = saved_scene_with_geometry(bytes, |body| {
        inferred = rm1_ink_uses_metadata(body)?;
        Ok(())
    })?;
    ensure!(
        !inferred || page.layers.iter().any(|layer| !layer.lines.is_empty()),
        "RM1 paper inference requires surviving ink"
    );
    Ok((page, height))
}

#[cfg(feature = "development-rm1-observation")]
fn rm1_ink_uses_metadata(body: &mut Reader<'_>) -> Result<bool> {
    // Imported v1 SceneInfo can end after three complete LWW fields.
    // Check their inner bounds too, so an oversized flag cannot swallow
    // a contradictory or truncated size field.
    let mut selection = body.read_subblock(1)?;
    selection.read_id(1)?;
    selection.read_id(2)?;
    ensure!(selection.is_eof(), "unexpected saved selection data");
    for index in [2, 3] {
        let mut flag = body.read_subblock(index)?;
        flag.read_id(1)?;
        ensure!(
            flag.read_byte(2)? == 1 && flag.is_eof(),
            "unsupported saved visibility"
        );
    }
    if body.is_eof() {
        return Ok(true);
    }
    portrait_size(body)?;
    Ok(false)
}

fn portrait_size(body: &mut Reader<'_>) -> Result<()> {
    let mut size = body.read_subblock(5)?;
    ensure!(
        size.read_u32()? == DEFAULT_WIDTH && size.read_u32()? == DEFAULT_HEIGHT && size.is_eof(),
        "unsupported saved scene paper size"
    );
    if !body.is_eof() {
        check_portrait_layout(body)?;
    }
    Ok(())
}

// Stock RM2 pages can include a zero rectangle, two copies of the paper size
// and an enabled flag after SceneInfo's integer paper size. Validate the
// captured layout values independently of their last-writer timestamps.
fn check_portrait_layout(body: &mut Reader<'_>) -> Result<()> {
    fn stored_value<'a>(body: &mut Reader<'a>, index: u32) -> Result<Reader<'a>> {
        let mut field = body.read_subblock(index)?;
        field.read_id(1)?;
        let value = field.read_subblock(2)?;
        ensure!(field.is_eof(), "uninterpreted saved layout field");
        Ok(value)
    }

    let mut rectangle = stored_value(body, 6)?;
    for _ in 0..4 {
        ensure!(
            rectangle.read_f64()? == 0.0,
            "unsupported saved layout rectangle"
        );
    }
    ensure!(rectangle.is_eof(), "uninterpreted saved layout rectangle");
    for mut size in [body.read_subblock(7)?, stored_value(body, 8)?] {
        ensure!(
            size.read_f64()? == f64::from(DEFAULT_WIDTH)
                && size.read_f64()? == f64::from(DEFAULT_HEIGHT)
                && size.is_eof(),
            "unsupported saved layout dimensions"
        );
    }
    let mut flag = stored_value(body, 9)?;
    ensure!(
        flag.read_u8()? == 1 && flag.is_eof(),
        "unsupported saved layout flag"
    );
    Ok(())
}

// Sibling links determine paint order. For simultaneous inserts, rmscene's
// tablet rule is higher author first, then lower sequence number. The pinned
// renderer's generic assembler breaks drawing ties in ascending author order.
fn paint_order<T>(mut items: Vec<ItemEnvelope<T>>) -> Result<Vec<T>> {
    let indices: BTreeMap<_, _> = items
        .iter()
        .enumerate()
        .map(|(i, item)| (item.item_id, i))
        .collect();
    let priority = |id: CrdtId, index| (Reverse(id.author), id.seq, index);
    let mut pending = vec![0_usize; items.len()];
    let mut next = vec![Vec::new(); items.len()];
    for (i, item) in items.iter().enumerate() {
        for (other, is_left) in [(item.left_id, true), (item.right_id, false)] {
            if other == CrdtId::SENTINEL {
                continue;
            }
            let &j = indices
                .get(&other)
                .context("missing saved paint neighbour")?;
            let (before, after) = if is_left { (j, i) } else { (i, j) };
            next[before].push(after);
            pending[after] += 1;
        }
    }
    let mut ready: BTreeSet<_> = (0..items.len())
        .filter(|&i| pending[i] == 0)
        .map(|i| priority(items[i].item_id, i))
        .collect();
    let mut values = Vec::with_capacity(items.len());
    while let Some((_, _, i)) = ready.pop_first() {
        if let Some(value) = items[i].value.take() {
            values.push(value);
        }
        for &j in &next[i] {
            pending[j] -= 1;
            if pending[j] == 0 {
                ready.insert(priority(items[j].item_id, j));
            }
        }
    }
    ensure!(
        pending.iter().all(|&degree| degree == 0),
        "cyclic saved paint order"
    );
    Ok(values)
}

fn strict_value_end(value: &Reader<'_>) -> Result<(), remarkable_rm::ParseError> {
    if value.is_eof() {
        Ok(())
    } else {
        Err(remarkable_rm::ParseError::InvalidBlock(
            "uninterpreted saved drawable data",
        ))
    }
}

fn ink_bottom(line: &Line, deleted: Option<&BTreeSet<CrdtId>>) -> Result<f32> {
    // A split solid ballpoint segment keeps its final points and widths.
    // A moved segment names the erased original in the same layer.
    let edited_ballpoint = line.tool == Pen::BallpointV2
        && line.starting_length.is_finite()
        && line.starting_length >= 0.0
        && deleted.is_some_and(|ids| line.move_id.is_none_or(|id| ids.contains(&id)));
    ensure!(
        (0.5..=12.0).contains(&line.thickness_scale)
            && ((line.starting_length == 0.0 && line.move_id.is_none()) || edited_ballpoint)
            && !line.points.is_empty(),
        "saved stroke is outside the supported ink profile"
    );
    // Bound the painted extent before allocating the canvas. The renderer
    // applies the recorded pressure, speed, tilt, colour and blending.
    let widest = f32::from(line.points.iter().map(|p| p.width).max().unwrap_or(0)) / 4.0;
    let scale = line.thickness_scale as f32;
    let diameter = match line.tool {
        Pen::FinelinerV1 | Pen::FinelinerV2 => 1.8 * scale,
        Pen::BallpointV1 | Pen::BallpointV2 => widest + 1.5,
        Pen::PencilV1 | Pen::PencilV2 => 10.0 * scale,
        Pen::MechanicalPencilV1 | Pen::MechanicalPencilV2 => scale * scale,
        Pen::PaintbrushV1 | Pen::PaintbrushV2 | Pen::Calligraphy => 2.0 * widest,
        Pen::MarkerV1 | Pen::MarkerV2 | Pen::HighlighterV1 | Pen::HighlighterV2 | Pen::Shader => {
            widest
        }
        Pen::Eraser | Pen::EraserAreaSelect => bail!("saved scene contains an unapplied eraser"),
    };
    let radius = if matches!(line.tool, Pen::HighlighterV1 | Pen::HighlighterV2) {
        diameter * std::f32::consts::FRAC_1_SQRT_2 // square cap at any angle
    } else {
        diameter * 0.5
    };
    let margin = (radius + 1.0).ceil().max(EDGE_MARGIN);
    let half_width = DEFAULT_WIDTH as f32 / 2.0;
    let mut bottom = 0.0_f32;
    for point in &line.points {
        ensure!(
            point.x.is_finite()
                && point.y.is_finite()
                && point.x.abs() <= half_width - margin
                && (margin..=MAX_HEIGHT as f32 - margin).contains(&point.y),
            "saved ink exceeds the supported full canvas"
        );
        bottom = bottom.max(point.y + margin);
    }
    Ok(bottom)
}

#[cfg(test)]
pub(crate) mod tests;
