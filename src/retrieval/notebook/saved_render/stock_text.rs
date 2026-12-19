//! Admit only saved stock text that the pinned portrait renderer can draw in full.
use super::{
    ink_bottom, portrait_scene_info, strict_value_end, MAX_BLOCKS, MAX_PNG, MAX_POINTS,
    MAX_SCENE_BYTES,
};
use anyhow::{bail, ensure, Context, Result};
use remarkable_rm::{
    blocks::iter_blocks,
    primitives::Reader,
    scene::{
        items::{read_scene_item, ItemType},
        line::read_line,
        text::{read_root_text_block, ParagraphStyle, RootText, TextContent},
        text_layout::TextLayout,
        tree::{read_scene_tree_block, read_tree_node_block},
    },
    BlockType, CrdtId, Page, RenderOptions, DEFAULT_HEIGHT, DEFAULT_WIDTH,
};
use std::collections::{BTreeMap, BTreeSet};

const MAX_TEXT_ITEMS: u64 = 1_024;
const MAX_TEXT_BYTES: usize = 8_192;

fn text_root(bytes: &[u8]) -> Result<Option<RootText>> {
    ensure!(
        bytes.len() <= MAX_SCENE_BYTES,
        "saved scene exceeds byte budget"
    );
    let mut root = None;
    for (i, block) in iter_blocks(bytes)?.enumerate() {
        ensure!(i < MAX_BLOCKS, "saved scene exceeds block budget");
        let mut block = block?;
        if block.header.kind() == Some(BlockType::RootText) {
            ensure!(
                block.header.current_version == 1 && root.is_none(),
                "unsupported saved text root"
            );
            root = Some(read_text(&mut block.body)?);
        }
    }
    Ok(root)
}

/// Count live strokes in a supported text scene. A preserved neighbor may
/// have none. A handwritten source must have ink as well as the text root.
/// Neither route needs to lay out a second raster of the captured page.
#[cfg(target_os = "linux")]
pub(crate) fn text_scene_strokes(bytes: &[u8]) -> Result<Option<usize>> {
    let Some(root) = text_root(bytes)? else {
        return Ok(None);
    };
    account_for_drawables(bytes, &root.layout()?).map(Some)
}

pub(super) fn scene(bytes: &[u8], default_layout: bool) -> Result<Option<Page>> {
    let Some(root) = text_root(bytes)? else {
        return Ok(None);
    };
    ensure!(default_layout, "unsupported stock document text settings");
    let layout = root.layout()?;
    check_text_extent(&root, &layout)?;
    let live_lines = account_for_drawables(bytes, &layout)?;
    let page = remarkable_rm::parse_page(bytes)?;
    let lines = page.layers.iter().flat_map(|layer| &layer.lines);
    ensure!(
        page.paper_size == Some((DEFAULT_WIDTH, DEFAULT_HEIGHT))
            && page.text.is_some()
            && lines.clone().count() == live_lines,
        "mixed notebook scene has unrendered content"
    );
    for line in lines {
        ensure!(
            ink_bottom(line, None)? <= DEFAULT_HEIGHT as f32,
            "saved scene extends outside the portrait page"
        );
    }
    Ok(Some(page))
}

fn read_text(body: &mut Reader<'_>) -> Result<RootText> {
    // Bound declared counts before the upstream parser allocates from them.
    let mut check = body.clone();
    ensure!(
        check.read_id(1)? == CrdtId::SENTINEL,
        "unsupported saved text root"
    );
    let mut content = check.read_subblock(2)?;
    for i in [1, 2] {
        let mut section = content.read_subblock(i)?;
        let mut values = section.read_subblock(1)?;
        let count = values.read_varuint()?;
        ensure!(
            count <= MAX_TEXT_ITEMS && count <= values.remaining() as u64 && section.is_eof(),
            "saved text exceeds item budget"
        );
    }
    ensure!(content.is_eof(), "unsupported saved text content");
    let text = read_root_text_block(body)?;
    // Later stock scenes repeat the text width in an LWW field. Only equal
    // widths can use the pinned renderer's single width assumption.
    if !body.is_eof() {
        let mut field = body.read_subblock(5)?;
        let mut width = field.read_subblock(1)?;
        width.read_id(1)?;
        ensure!(
            width.read_float(2)? == text.width && width.is_eof() && field.is_eof(),
            "unsupported saved text width override"
        );
    }
    ensure!(body.is_eof(), "unsupported saved text layout field");
    let mut bytes = 0;
    for item in &text.items {
        if let Some(TextContent::String(value)) = &item.content {
            bytes += value.len();
            ensure!(
                bytes <= MAX_TEXT_BYTES
                    && value
                        .chars()
                        .all(|c| { matches!(c, '\n' | ' '..='~' | '\u{a0}'..='\u{ff}') }),
                "saved text exceeds the supported glyph or byte budget"
            );
        }
    }
    Ok(text)
}

fn check_text_extent(text: &RootText, layout: &TextLayout) -> Result<()> {
    let half = f64::from(DEFAULT_WIDTH) / 2.0;
    let right = text.pos_x + f64::from(text.width);
    ensure!(
        text.pos_x.is_finite()
            && text.pos_y.is_finite()
            && text.width.is_finite()
            && text.width > 0.0
            && text.pos_x >= -half
            && right <= half
            && (0.0..=DEFAULT_HEIGHT as f32).contains(&layout.bottom)
            && layout.paragraphs.iter().all(|paragraph| {
                paragraph.baseline
                    >= if paragraph.style == ParagraphStyle::Heading {
                        48.0
                    } else {
                        24.0
                    }
            }),
        "saved text extends outside the portrait page"
    );
    // The pinned renderer paints one line per saved paragraph. A wider
    // text-only raster at the same scale reveals glyphs that would otherwise
    // be clipped silently. It is a bounds check, not a second input image.
    let (width, height) = (DEFAULT_WIDTH * 2, DEFAULT_HEIGHT + 64);
    let probe = Page {
        layers: Vec::new(),
        text: Some(text.clone()),
        paper_size: Some((width, height)),
    };
    let png = remarkable_rm::render_page(&probe, RenderOptions { width, height })?;
    ensure!(png.len() <= MAX_PNG, "saved text PNG budget exceeded");
    let pixels = image::load_from_memory_with_format(&png, image::ImageFormat::Png)?.to_luma8();
    let left_edge = DEFAULT_WIDTH / 2;
    let right_edge = right + f64::from(width) / 2.0;
    for (x, y, _) in pixels
        .enumerate_pixels()
        .filter(|(_, _, pixel)| pixel[0] != 255)
    {
        ensure!(
            x >= left_edge && f64::from(x) < right_edge && y < DEFAULT_HEIGHT,
            "saved text needs wrapping or extends outside the portrait page"
        );
    }
    Ok(())
}

fn account_for_drawables(bytes: &[u8], layout: &TextLayout) -> Result<usize> {
    let mut paper = false;
    let mut nodes = BTreeSet::new();
    let mut parents = BTreeMap::new();
    let mut items = BTreeSet::new();
    let mut stroke_parents = BTreeSet::new();
    let mut lines = 0;
    let mut points = 0;
    for block in iter_blocks(bytes)? {
        let block = block?;
        let mut body = block.body;
        let kind = block.header.kind().context("unknown mixed scene record")?;
        match (kind, block.header.current_version) {
            (BlockType::MigrationInfo | BlockType::AuthorIds | BlockType::PageInfo, 1)
            | (BlockType::RootText, 1) => continue,
            (BlockType::SceneInfo, 1) => {
                ensure!(!paper, "ambiguous saved scene geometry");
                portrait_scene_info(&mut body)?;
                paper = true;
            }
            (BlockType::SceneTree, 1) => {
                read_scene_tree_block(&mut body)?;
            }
            (BlockType::TreeNode, 1 | 2) => {
                let node = read_tree_node_block(&mut body)?;
                ensure!(
                    node.visible.value && nodes.insert(node.node_id),
                    "unsupported mixed scene layer"
                );
                if let Some(anchor) = node.anchor {
                    ensure!(
                        anchor.anchor_type.value == 2
                            && anchor.anchor_origin_x.value.is_finite()
                            && anchor.anchor_threshold.value.is_finite()
                            && layout.anchors.contains_key(&anchor.anchor_id.value),
                        "unsupported saved ink anchor"
                    );
                }
            }
            (BlockType::SceneGroupItem, 1) => {
                let group = read_scene_item(&mut body, ItemType::Group, |value| {
                    let id = value.read_id(2)?;
                    strict_value_end(value)?;
                    Ok(id)
                })?;
                let child = group.value.context("missing saved scene group")?;
                ensure!(
                    group.deleted_length == 0
                        && items.insert(group.item_id)
                        && child != CrdtId::ROOT
                        && child != CrdtId::SENTINEL
                        && parents.insert(child, group.parent_id).is_none(),
                    "ambiguous mixed scene group"
                );
            }
            (BlockType::SceneLineItem, 2) => {
                let stroke = read_scene_item(&mut body, ItemType::Line, |value| {
                    let line = read_line(value, 2)?;
                    strict_value_end(value)?;
                    Ok(line)
                })?;
                ensure!(items.insert(stroke.item_id), "ambiguous saved stroke");
                if let Some(line) = stroke.value {
                    ensure!(
                        stroke.deleted_length == 0,
                        "ambiguous saved stroke deletion"
                    );
                    points += line.points.len();
                    ensure!(points <= MAX_POINTS, "saved scene exceeds point budget");
                    stroke_parents.insert(stroke.parent_id);
                    lines += 1;
                } else {
                    ensure!(stroke.deleted_length > 0, "missing saved stroke");
                }
            }
            _ => bail!("mixed scene record or version is outside the supported profile"),
        }
        ensure!(body.is_eof(), "uninterpreted mixed scene data");
    }
    nodes.remove(&CrdtId::ROOT);
    ensure!(
        paper
            && nodes.iter().eq(parents.keys())
            && stroke_parents.iter().all(|parent| nodes.contains(parent))
            && !items.contains(&CrdtId::ROOT)
            && !items.contains(&CrdtId::SENTINEL),
        "mixed scene layer accounting is incomplete"
    );
    for &node in &nodes {
        let mut parent = node;
        for _ in 0..=nodes.len() {
            if parent == CrdtId::ROOT {
                break;
            }
            parent = *parents.get(&parent).context("orphaned mixed scene layer")?;
        }
        ensure!(parent == CrdtId::ROOT, "cyclic mixed scene layers");
    }
    Ok(lines)
}
