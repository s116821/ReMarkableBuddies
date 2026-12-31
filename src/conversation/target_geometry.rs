//! Exact historical-original-mask-v1. Geometry is correspondence, never a native lease.
use anyhow::{ensure, Context, Result};
use image::{
    codecs::png::{CompressionType, FilterType, PngEncoder},
    ImageEncoder,
};
use serde::{Deserialize, Serialize};
use std::{collections::BTreeSet, io::Cursor};

pub const SCALE: u32 = 1_000_000;
pub const MAX_PNG_BYTES: usize = 8 * 1024 * 1024;
pub const MAX_PIXELS: u64 = 8_000_000;
pub const RECIPE: &str = "historical-original-mask-v1:image0.25.10/png0.18.1:rgb8-fast-nofilter";
pub type Point = [u32; 2];

#[cfg(test)]
thread_local! {
    static MASK_DERIVATIONS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Geometry {
    pub components: Vec<Vec<Point>>,
}
fn cross(a: [i128; 2], b: [i128; 2], c: [i128; 2]) -> Result<i128> {
    (b[0] - a[0])
        .checked_mul(c[1] - a[1])
        .and_then(|left| {
            (b[1] - a[1])
                .checked_mul(c[0] - a[0])
                .and_then(|right| left.checked_sub(right))
        })
        .context("target geometry arithmetic overflow")
}
fn point(p: Point) -> [i128; 2] {
    [i128::from(p[0]), i128::from(p[1])]
}
fn on_segment(a: [i128; 2], b: [i128; 2], p: [i128; 2]) -> Result<bool> {
    Ok(cross(a, b, p)? == 0 && (0..2).all(|i| p[i] >= a[i].min(b[i]) && p[i] <= a[i].max(b[i])))
}
fn intersect(a: Point, b: Point, c: Point, d: Point) -> Result<bool> {
    let (a, b, c, d) = (point(a), point(b), point(c), point(d));
    let (ab_c, ab_d, cd_a, cd_b) = (
        cross(a, b, c)?,
        cross(a, b, d)?,
        cross(c, d, a)?,
        cross(c, d, b)?,
    );
    Ok((ab_c.signum() != ab_d.signum()
        && cd_a.signum() != cd_b.signum()
        && ab_c != 0
        && ab_d != 0
        && cd_a != 0
        && cd_b != 0)
        || on_segment(a, b, c)?
        || on_segment(a, b, d)?
        || on_segment(c, d, a)?
        || on_segment(c, d, b)?)
}
fn edges(polygon: &[Point]) -> impl Iterator<Item = (Point, Point)> + '_ {
    polygon
        .iter()
        .copied()
        .zip(polygon.iter().copied().cycle().skip(1))
}

fn contains(polygon: &[Point], p: Point, include_edge: bool) -> Result<bool> {
    let mut inside = false;
    for (a, b) in edges(polygon) {
        if on_segment(point(a), point(b), point(p))? {
            return Ok(include_edge);
        }
        if (a[1] > p[1]) != (b[1] > p[1])
            && (cross(point(a), point(b), point(p))? > 0) == (b[1] > a[1])
        {
            inside = !inside;
        }
    }
    Ok(inside)
}

impl Geometry {
    #[cfg(test)]
    pub(crate) fn mask_derivations_for_test() -> usize {
        MASK_DERIVATIONS.with(std::cell::Cell::get)
    }

    pub fn canonicalize(mut self) -> Result<Self> {
        ensure!(
            !self.components.is_empty() && self.components.len() <= 8,
            "target component bound"
        );
        let total = self.components.iter().try_fold(0usize, |n, p| {
            n.checked_add(p.len()).context("target vertex overflow")
        })?;
        ensure!(total <= 512, "target vertex bound");
        for polygon in &mut self.components {
            ensure!((3..=64).contains(&polygon.len()), "target polygon size");
            ensure!(
                polygon.iter().all(|p| p[0] <= SCALE && p[1] <= SCALE),
                "target coordinate outside frame"
            );
            ensure!(
                polygon.iter().collect::<BTreeSet<_>>().len() == polygon.len(),
                "repeated target vertex"
            );
            let mut area = 0i128;
            for i in 0..polygon.len() {
                let a = point(polygon[i]);
                let b = point(polygon[(i + 1) % polygon.len()]);
                area = area
                    .checked_add(cross([0, 0], a, b)?)
                    .context("target area overflow")?;
                // Adjacent collinear reversal/overlap is not a simple polygon.
                let c = point(polygon[(i + 2) % polygon.len()]);
                ensure!(
                    !(cross(a, b, c)? == 0 && (on_segment(a, b, c)? || on_segment(b, c, a)?)),
                    "overlapping target edges"
                );
                for j in (i + 1)..polygon.len() {
                    if j == i + 1 || (i == 0 && j == polygon.len() - 1) {
                        continue;
                    }
                    ensure!(
                        !intersect(
                            polygon[i],
                            polygon[(i + 1) % polygon.len()],
                            polygon[j],
                            polygon[(j + 1) % polygon.len()]
                        )?,
                        "self-intersecting target polygon"
                    );
                }
            }
            ensure!(area != 0, "zero target area");
            if area < 0 {
                polygon.reverse();
            }
            let start = polygon
                .iter()
                .enumerate()
                .min_by_key(|(_, p)| **p)
                .unwrap()
                .0;
            polygon.rotate_left(start);
        }
        self.components.sort();
        ensure!(
            self.components.windows(2).all(|w| w[0] != w[1]),
            "duplicate target component"
        );
        Ok(self)
    }
    pub fn validate(&self) -> Result<()> {
        ensure!(
            self.clone().canonicalize()? == *self,
            "target geometry is not canonical"
        );
        Ok(())
    }
    // Keep the original pixel test as an independent reference for the row renderer.
    #[cfg(test)]
    fn includes(&self, x: u32, y: u32, width: u32, height: u32) -> Result<bool> {
        let p = [
            i128::from(2 * u64::from(x) + 1) * i128::from(SCALE),
            i128::from(2 * u64::from(y) + 1) * i128::from(SCALE),
        ];
        for polygon in &self.components {
            let mut inside = false;
            for i in 0..polygon.len() {
                let scaled = |v: Point| {
                    [
                        2 * i128::from(v[0]) * i128::from(width),
                        2 * i128::from(v[1]) * i128::from(height),
                    ]
                };
                let a = scaled(polygon[i]);
                let b = scaled(polygon[(i + 1) % polygon.len()]);
                if on_segment(a, b, p)? {
                    return Ok(true);
                }
                if (a[1] > p[1]) != (b[1] > p[1]) {
                    let side = cross(a, b, p)?;
                    if (side > 0) == (b[1] > a[1]) {
                        inside = !inside;
                    }
                }
            }
            if inside {
                return Ok(true);
            }
        }
        Ok(false)
    }

    /// Fill the union on one row of a validated frame. Intersect edges with the
    /// row's pixel centers once, instead of walking every edge at every pixel.
    fn fill_row(&self, y: u32, height: u32, row: &mut [bool], crossings: &mut Vec<(usize, usize)>) {
        let q = i128::from(SCALE);
        let py = (2 * i128::from(y) + 1) * q;
        let width = row.len() as i128;
        let scale = |[x, y]: Point| {
            (
                2 * i128::from(x) * width,
                2 * i128::from(y) * i128::from(height),
            )
        };
        // For x = n/d, return the first center >= x and the first > x.
        // A center exactly on the edge belongs to the mask. Coordinates are
        // nonnegative and bounded by 2 * SCALE * MAX_PIXELS, so even products
        // of two scaled coordinates fit in i128.
        let columns = |n: i128, d: i128| {
            let shifted = n + q * d;
            let step = 2 * q * d;
            (((shifted - 1) / step) as usize, (shifted / step) as usize)
        };
        row.fill(false);
        for polygon in &self.components {
            crossings.clear();
            let mut previous = scale(polygon[polygon.len() - 1]);
            for &vertex in polygon {
                let next = scale(vertex);
                let ((ax, ay), (bx, by)) = if previous.1 <= next.1 {
                    (previous, next)
                } else {
                    (next, previous)
                };
                previous = next;
                if py < ay || py > by {
                    continue;
                }
                if py == by {
                    // The half-open crossing rule skips the bottom endpoint
                    // and horizontal edges. Include their boundaries explicitly.
                    let left = if ay == by { ax.min(bx) } else { bx };
                    let right = if ay == by { ax.max(bx) } else { bx };
                    row[columns(left, 1).0..columns(right, 1).1].fill(true);
                } else {
                    crossings.push(columns(ax * (by - py) + bx * (py - ay), by - ay));
                }
            }
            crossings.sort_unstable();
            for [left, right] in crossings.as_chunks::<2>().0 {
                row[left.0..right.1].fill(true);
            }
        }
    }

    /// Trim only a separate request crossing the edge of one new subject.
    /// Splits, holes and uncertain centers leave the supplied outline alone.
    pub(crate) fn without_question(
        &self,
        subject: Point,
        [left, top]: Point,
        [right, bottom]: Point,
    ) -> Option<Self> {
        use i_overlay::{
            core::{fill_rule::FillRule, overlay::Overlay, overlay_rule::OverlayRule},
            i_float::int::point::IntPoint,
        };
        let [outline] = self.components.as_slice() else {
            return None;
        };
        let question = [left.midpoint(right), top.midpoint(bottom)];
        if ((left..=right).contains(&subject[0]) && (top..=bottom).contains(&subject[1]))
            || !contains(outline, subject, false).ok()?
            || contains(outline, question, true).ok()?
        {
            return None;
        }
        // The candidate and the box are already bounded to 0..=SCALE.
        let xy = |[x, y]: Point| IntPoint::new(x as i32, y as i32);
        let original: Vec<_> = outline.iter().copied().map(xy).collect();
        let request = [[left, top], [right, top], [right, bottom], [left, bottom]].map(xy);
        let mut overlay = Overlay::from_subj_and_clip(original.as_slice(), request.as_slice());
        // A disjoint or merely touching box must not simplify collinear vertices.
        if overlay
            .overlay(OverlayRule::Intersect, FillRule::EvenOdd)
            .is_empty()
        {
            return None;
        }
        let difference = overlay.overlay(OverlayRule::Difference, FillRule::EvenOdd);
        let [shape] = difference.as_slice() else {
            return None;
        };
        let [boundary] = shape.as_slice() else {
            return None;
        };
        let remaining: Vec<_> = boundary.iter().map(|p| [p.x as u32, p.y as u32]).collect();
        if !contains(&remaining, subject, false).ok()? {
            return None;
        }
        Self {
            components: vec![remaining],
        }
        .canonicalize()
        .ok()
    }

    #[cfg(all(target_os = "linux", feature = "installed-resident-output"))]
    pub(crate) fn overlaps(&self, other: &Self) -> Result<bool> {
        self.validate()?;
        other.validate()?;
        for left in &self.components {
            for right in &other.components {
                for (a, b) in edges(left) {
                    for (c, d) in edges(right) {
                        if intersect(a, b, c, d)? {
                            return Ok(true);
                        }
                    }
                }
                if contains(left, right[0], true)? || contains(right, left[0], true)? {
                    return Ok(true);
                }
            }
        }
        Ok(false)
    }

    pub fn mask_png(
        &self,
        original: &[u8],
        dimensions: [u32; 2],
        progress: &mut dyn FnMut() -> Result<()>,
    ) -> Result<Vec<u8>> {
        self.render_mask(original, dimensions, progress, false)
            .map(|(png, _)| png)
    }

    pub(crate) fn mask_with_coverage(
        &self,
        original: &[u8],
        dimensions: [u32; 2],
        progress: &mut dyn FnMut() -> Result<()>,
    ) -> Result<(Vec<u8>, String)> {
        let (png, coverage) = self.render_mask(original, dimensions, progress, true)?;
        Ok((png, coverage.context("exact raster coverage absent")?))
    }

    fn render_mask(
        &self,
        original: &[u8],
        dimensions: [u32; 2],
        progress: &mut dyn FnMut() -> Result<()>,
        record_coverage: bool,
    ) -> Result<(Vec<u8>, Option<String>)> {
        #[cfg(test)]
        MASK_DERIVATIONS.with(|count| count.set(count.get() + 1));
        self.validate()?;
        progress()?;
        let [width, height] = dimensions;
        ensure!(
            width > 0
                && height > 0
                && u64::from(width)
                    .checked_mul(u64::from(height))
                    .is_some_and(|n| n <= MAX_PIXELS),
            "target original pixel bound"
        );
        ensure!(
            !original.is_empty() && original.len() <= MAX_PNG_BYTES,
            "target original encoded bound"
        );
        let actual =
            image::ImageReader::with_format(Cursor::new(original), image::ImageFormat::Png)
                .into_dimensions()?;
        ensure!(actual == (width, height), "target original frame differs");
        let mut reader =
            image::ImageReader::with_format(Cursor::new(original), image::ImageFormat::Png);
        let mut limits = image::Limits::default();
        limits.max_image_width = Some(width);
        limits.max_image_height = Some(height);
        limits.max_alloc = Some(MAX_PIXELS * 16);
        reader.limits(limits);
        let source = reader.decode()?.into_rgba8();
        let pixels = usize::try_from(u64::from(width) * u64::from(height))?;
        let capacity = pixels.checked_mul(3).context("target canvas overflow")?;
        let mut rgb = Vec::with_capacity(capacity);
        // One bit per pixel, in row-major order. White selected pixels must
        // count toward coverage even though the rendered PNG is also white.
        let mut coverage = record_coverage.then(|| vec![0u8; pixels.div_ceil(8)]);
        let mut row = vec![false; width as usize];
        let mut crossings = Vec::new();
        for (y, pixels) in source.rows().enumerate() {
            self.fill_row(y as u32, height, &mut row, &mut crossings);
            for (x, pixel) in pixels.enumerate() {
                let offset = y * row.len() + x;
                if offset % 4096 == 0 {
                    progress()?;
                }
                if !row[x] {
                    rgb.extend_from_slice(&[255, 255, 255]);
                    continue;
                }
                if let Some(bits) = &mut coverage {
                    bits[offset / 8] |= 1 << (offset % 8);
                }
                let alpha = u32::from(pixel[3]);
                for channel in &pixel.0[..3] {
                    rgb.push(
                        ((u32::from(*channel) * alpha + 255 * (255 - alpha) + 127) / 255) as u8,
                    );
                }
            }
        }
        progress()?;
        let mut output = Vec::new();
        PngEncoder::new_with_quality(&mut output, CompressionType::Fast, FilterType::NoFilter)
            .write_image(&rgb, width, height, image::ExtendedColorType::Rgb8)?;
        ensure!(output.len() <= MAX_PNG_BYTES, "target mask encoded bound");
        let coverage = coverage
            .map(|bits| {
                ensure!(
                    bits.iter().any(|&byte| byte != 0),
                    "region covers no source pixel"
                );
                Ok::<_, anyhow::Error>(crate::storage::digest(&bits))
            })
            .transpose()?;
        Ok((output, coverage))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn rectangle() -> Geometry {
        Geometry {
            components: vec![vec![[0, 0], [500_000, 0], [500_000, SCALE], [0, SCALE]]],
        }
        .canonicalize()
        .unwrap()
    }
    #[test]
    fn canonical_orientation_and_origin() {
        let a = rectangle();
        let mut b = a.clone();
        b.components[0].reverse();
        b.components[0].rotate_left(2);
        assert_eq!(b.canonicalize().unwrap(), a);
    }
    #[test]
    fn invalid_topology_refuses() {
        for points in [
            vec![[0, 0], [SCALE, SCALE], [0, SCALE], [SCALE, 0]],
            vec![[0, 0], [1, 1], [2, 2]],
            vec![[0, 0], [0, 0], [1, 1]],
            vec![[0, 0], [SCALE + 1, 0], [0, SCALE]],
        ] {
            assert!(Geometry {
                components: vec![points]
            }
            .canonicalize()
            .is_err());
        }
    }
    #[test]
    fn center_boundary_and_union_are_exact() {
        let g = rectangle();
        assert!(g.includes(0, 0, 2, 2).unwrap());
        assert!(!g.includes(1, 0, 2, 2).unwrap());
        assert!(g.includes(0, 0, 1, 1).unwrap());
        let mut union = g.clone();
        union.components.push(vec![
            [500_000, 0],
            [SCALE, 0],
            [SCALE, SCALE],
            [500_000, SCALE],
        ]);
        let union = union.canonicalize().unwrap();
        assert!(union.includes(1, 0, 2, 2).unwrap());

        // An inward notch, a flat edge through pixel centers, and a second
        // component overlapping the first. Also exercise subpixel crossings.
        let mut notched = Geometry {
            components: vec![vec![
                [0, 0],
                [SCALE, 0],
                [SCALE, 750_000],
                [750_000, 750_000],
                [500_000, 250_000],
                [250_000, 750_000],
                [0, 750_000],
            ]],
        };
        let single = notched.clone();
        notched.components.push(vec![
            [125_000, 125_000],
            [875_001, 625_000],
            [375_000, 875_000],
        ]);
        let mut crossings = Vec::new();
        for shape in [g, union, single, notched.canonicalize().unwrap()] {
            for (width, height) in [(1, 1), (1, 8), (8, 1), (8, 8), (10, 10), (37, 41)] {
                let mut row = vec![false; width as usize];
                for y in 0..height {
                    shape.fill_row(y, height, &mut row, &mut crossings);
                    for x in 0..width {
                        assert_eq!(
                            row[x as usize],
                            shape.includes(x, y, width, height).unwrap(),
                            "{shape:?} at ({x},{y}) in {width}x{height}"
                        );
                    }
                }
            }
        }
    }
    #[test]
    fn coverage_distinguishes_white_pixels_and_ignores_subpixel_vertices() -> Result<()> {
        let source = image::RgbImage::from_pixel(2, 1, image::Rgb([255; 3]));
        let mut original = Vec::new();
        PngEncoder::new(&mut original).write_image(
            source.as_raw(),
            2,
            1,
            image::ExtendedColorType::Rgb8,
        )?;
        let shape = |left, right| Geometry {
            components: vec![vec![[left, 0], [right, 0], [right, SCALE], [left, SCALE]]],
        };
        let masked =
            |region: Geometry| region.mask_with_coverage(&original, [2, 1], &mut || Ok(()));
        let (left_png, left_coverage) = masked(shape(0, 500_000))?;
        let (subpixel_png, subpixel_coverage) = masked(shape(1, 500_000))?;
        let (right_png, right_coverage) = masked(shape(500_000, SCALE))?;
        assert_eq!(left_png, subpixel_png);
        assert_eq!(left_coverage, subpixel_coverage);
        assert_eq!(left_png, right_png);
        assert_ne!(left_coverage, right_coverage);
        Ok(())
    }

    #[test]
    fn mask_preserves_canvas_and_alpha_and_is_deterministic() {
        let source =
            image::RgbaImage::from_raw(2, 1, vec![0, 20, 40, 128, 10, 30, 50, 255]).unwrap();
        let mut original = Vec::new();
        PngEncoder::new(&mut original)
            .write_image(source.as_raw(), 2, 1, image::ExtendedColorType::Rgba8)
            .unwrap();
        let g = rectangle();
        let a = g.mask_png(&original, [2, 1], &mut || Ok(())).unwrap();
        let b = g.mask_png(&original, [2, 1], &mut || Ok(())).unwrap();
        assert_eq!(a, b);
        let decoded = image::load_from_memory(&a).unwrap().into_rgb8();
        assert_eq!(decoded.dimensions(), (2, 1));
        assert_eq!(decoded.as_raw(), &[127, 137, 147, 255, 255, 255]);
        assert!(g.mask_png(&original, [1, 2], &mut || Ok(())).is_err());
        assert!(g
            .mask_png(&original, [2, 1], &mut || anyhow::bail!("cancel"))
            .is_err());
    }
}

#[cfg(test)]
mod portable_vector {
    use super::*;
    use base64::Engine as _;
    #[test]
    fn source_target_mask_portable_rgb_alpha_vector() {
        let vector: serde_json::Value = serde_json::from_str(include_str!(
            "../../tests/fixtures/source_target_mask_v1.json"
        ))
        .unwrap();
        assert_eq!(vector["recipe"], RECIPE);
        let input = base64::engine::general_purpose::STANDARD
            .decode(vector["input_png"].as_str().unwrap())
            .unwrap();
        let expected = base64::engine::general_purpose::STANDARD
            .decode(vector["output_png"].as_str().unwrap())
            .unwrap();
        let geometry: Geometry = serde_json::from_value(vector["geometry"].clone()).unwrap();
        let dimensions: [u32; 2] = serde_json::from_value(vector["dimensions"].clone()).unwrap();
        let output = geometry
            .mask_png(&input, dimensions, &mut || Ok(()))
            .unwrap();
        assert_eq!(output, expected);
        assert_eq!(
            crate::storage::digest(&output),
            vector["sha256"].as_str().unwrap()
        );
        let decoded = image::load_from_memory(&output).unwrap();
        assert_eq!(decoded.color(), image::ColorType::Rgb8);
        let rgb: Vec<u8> = serde_json::from_value(vector["rgb"].clone()).unwrap();
        assert_eq!(decoded.to_rgb8().as_raw(), &rgb);
    }
}
