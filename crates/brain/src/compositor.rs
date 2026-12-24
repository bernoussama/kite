//! Screen frame compositing for vision models: a clean scaled JPEG and, when the
//! user drew ink, a second JPEG with numbered, high-contrast stroke overlays.

use image::ExtendedColorType;
use image::codecs::jpeg::JpegEncoder;
use kite_core::annotation::Stroke;
use kite_core::screen_graph::Frame;
use serde::{Deserialize, Serialize};

#[derive(Debug, thiserror::Error)]
pub enum CompositorError {
    #[error("frame has no pixels")]
    EmptyFrame,
    #[error("JPEG encode failed: {0}")]
    Jpeg(#[from] image::ImageError),
}

/// Metadata describing one ink stroke for the model and the loop.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct StrokeMeta {
    /// Zero-based index; the badge drawn on the annotated image is `#1, #2, ...`.
    pub index: usize,
    /// Normalised `[x0, y0, x1, y1]` bounding box.
    pub bbox: [f64; 4],
    pub points: usize,
    pub t0: u64,
    pub t1: u64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct JpegImage {
    pub bytes: Vec<u8>,
    pub width: u32,
    pub height: u32,
}

/// Both images of one observation plus stroke metadata.
#[derive(Clone, Debug, PartialEq)]
pub struct Composed {
    pub clean_jpeg: Vec<u8>,
    pub width: u32,
    pub height: u32,
    pub annotated_jpeg: Option<Vec<u8>>,
    pub strokes: Vec<StrokeMeta>,
}

/// Metadata for every stroke, in input order.
pub fn stroke_meta(strokes: &[Stroke]) -> Vec<StrokeMeta> {
    strokes
        .iter()
        .enumerate()
        .map(|(index, stroke)| {
            let mut min_x = f64::INFINITY;
            let mut min_y = f64::INFINITY;
            let mut max_x = f64::NEG_INFINITY;
            let mut max_y = f64::NEG_INFINITY;
            let mut count = 0usize;
            for pt in stroke.points() {
                let (x, y) = (pt.x(), pt.y());
                min_x = min_x.min(x);
                min_y = min_y.min(y);
                max_x = max_x.max(x);
                max_y = max_y.max(y);
                count += 1;
            }
            let bbox = if count == 0 {
                [0.0; 4]
            } else {
                [min_x, min_y, max_x, max_y]
            };
            StrokeMeta {
                index,
                bbox,
                points: count,
                t0: stroke.t0,
                t1: stroke.t1,
            }
        })
        .collect()
}

/// Encode a frame scaled down to at most `max_width` pixels wide, preserving aspect.
pub fn encode_clean(frame: &Frame, max_width: u32) -> Result<JpegImage, CompositorError> {
    if frame.width() == 0 || frame.height() == 0 {
        return Err(CompositorError::EmptyFrame);
    }
    let (width, height) = target_size(frame.width(), frame.height(), max_width);
    let rgb = scale_rgb(frame, width, height);
    let bytes = encode_jpeg(&rgb, width, height)?;
    Ok(JpegImage {
        bytes,
        width,
        height,
    })
}

/// Encode the clean JPEG and, when `strokes` is non-empty, the annotated JPEG.
pub fn compose(
    frame: &Frame,
    strokes: &[Stroke],
    max_width: u32,
) -> Result<Composed, CompositorError> {
    if frame.width() == 0 || frame.height() == 0 {
        return Err(CompositorError::EmptyFrame);
    }
    let (width, height) = target_size(frame.width(), frame.height(), max_width);
    let clean_rgb = scale_rgb(frame, width, height);
    let clean_jpeg = encode_jpeg(&clean_rgb, width, height)?;
    let meta = stroke_meta(strokes);
    if strokes.is_empty() {
        return Ok(Composed {
            clean_jpeg,
            width,
            height,
            annotated_jpeg: None,
            strokes: meta,
        });
    }

    let mut annotated = clean_rgb;
    for (i, stroke) in strokes.iter().enumerate() {
        draw_stroke(&mut annotated, width, height, stroke, i, &meta[i]);
    }
    let annotated_jpeg = Some(encode_jpeg(&annotated, width, height)?);
    Ok(Composed {
        clean_jpeg,
        width,
        height,
        annotated_jpeg,
        strokes: meta,
    })
}

pub fn target_size(source_width: u32, source_height: u32, max_width: u32) -> (u32, u32) {
    let max_width = max_width.max(1);
    let width = source_width.clamp(1, max_width);
    if source_width == 0 || source_height == 0 {
        return (width.max(1), 1);
    }
    let scaled = (u64::from(source_height) * u64::from(width) + u64::from(source_width) / 2)
        / u64::from(source_width);
    let height = scaled.clamp(1, u64::from(source_height).max(1)) as u32;
    (width, height)
}

fn scale_rgb(frame: &Frame, width: u32, height: u32) -> Vec<u8> {
    let sw = frame.width() as usize;
    let sh = frame.height() as usize;
    let src = frame.rgb();
    if sw == width as usize && sh == height as usize {
        return src.to_vec();
    }
    let tw = width as usize;
    let th = height as usize;
    let mut out = vec![0u8; tw * th * 3];
    for y in 0..th {
        let fy = if th > 1 {
            y as f64 * (sh.saturating_sub(1)) as f64 / (th - 1) as f64
        } else {
            0.0
        };
        let y0 = fy.floor() as usize;
        let y1 = (y0 + 1).min(sh - 1);
        let wy = fy - y0 as f64;
        for x in 0..tw {
            let fx = if tw > 1 {
                x as f64 * (sw.saturating_sub(1)) as f64 / (tw - 1) as f64
            } else {
                0.0
            };
            let x0 = fx.floor() as usize;
            let x1 = (x0 + 1).min(sw - 1);
            let wx = fx - x0 as f64;
            let dst = (y * tw + x) * 3;
            for c in 0..3 {
                let p00 = f64::from(src[(y0 * sw + x0) * 3 + c]);
                let p10 = f64::from(src[(y0 * sw + x1) * 3 + c]);
                let p01 = f64::from(src[(y1 * sw + x0) * 3 + c]);
                let p11 = f64::from(src[(y1 * sw + x1) * 3 + c]);
                let top = p00 * (1.0 - wx) + p10 * wx;
                let bottom = p01 * (1.0 - wx) + p11 * wx;
                let value = top * (1.0 - wy) + bottom * wy;
                out[dst + c] = value.round().clamp(0.0, 255.0) as u8;
            }
        }
    }
    out
}

fn encode_jpeg(rgb: &[u8], width: u32, height: u32) -> Result<Vec<u8>, CompositorError> {
    let mut bytes = Vec::new();
    let mut encoder = JpegEncoder::new_with_quality(&mut bytes, 84);
    encoder.encode(rgb, width, height, ExtendedColorType::Rgb8)?;
    Ok(bytes)
}

const PALETTE: [[u8; 3]; 6] = [
    [255, 214, 0],
    [0, 230, 255],
    [255, 80, 200],
    [120, 255, 120],
    [255, 140, 40],
    [170, 140, 255],
];
const OUTLINE: [u8; 3] = [12, 12, 18];
const BADGE_BG: [u8; 3] = [12, 12, 18];
const BADGE_FG: [u8; 3] = [255, 255, 255];

fn draw_stroke(
    rgb: &mut [u8],
    width: u32,
    height: u32,
    stroke: &Stroke,
    index: usize,
    meta: &StrokeMeta,
) {
    let color = PALETTE[index % PALETTE.len()];
    let points: Vec<(i32, i32)> = stroke
        .points()
        .map(|pt| {
            let x = (pt.x() * f64::from(width.saturating_sub(1))).round() as i32;
            let y = (pt.y() * f64::from(height.saturating_sub(1))).round() as i32;
            (x, y)
        })
        .collect();
    if points.is_empty() {
        return;
    }
    // High-contrast dark outline first, then the bright stroke on top.
    for &radius in &[5i32, 3i32] {
        let paint = if radius == 5 { OUTLINE } else { color };
        if let [first] = points.as_slice() {
            draw_disc(rgb, width, height, *first, radius, paint);
            continue;
        }
        for pair in points.windows(2) {
            draw_line(rgb, width, height, pair[0], pair[1], radius, paint);
        }
    }
    let label = format!("#{}", index + 1);
    draw_badge(rgb, width, height, points[0], &label, meta, color);
}

#[allow(clippy::too_many_arguments)]
fn draw_badge(
    rgb: &mut [u8],
    width: u32,
    height: u32,
    at: (i32, i32),
    label: &str,
    meta: &StrokeMeta,
    accent: [u8; 3],
) {
    let scale = 2i32;
    let glyph_w = 5 * scale;
    let gap = scale;
    let chars: Vec<char> = label.chars().collect();
    let text_w = chars.len() as i32 * glyph_w + (chars.len() as i32 - 1).max(0) * gap;
    let text_h = 7 * scale;
    let pad = 4i32;
    let box_w = text_w + pad * 2;
    let box_h = text_h + pad * 2;
    let max_x = (width as i32 - box_w - 2).max(2);
    let max_y = (height as i32 - box_h - 2).max(2);
    // Prefer above-right of the first ink point, flipping below and clamping on-screen.
    let preferred_y = if at.1 - box_h - 8 >= 2 {
        at.1 - box_h - 8
    } else {
        at.1 + 8
    };
    let (x, y) = if meta.points == 0 {
        (2, 2)
    } else {
        ((at.0 + 8).clamp(2, max_x), preferred_y.clamp(2, max_y))
    };
    fill_rect(rgb, width, height, x, y, box_w, box_h, BADGE_BG);
    outline_rect(rgb, width, height, x, y, box_w, box_h, accent);
    let mut cursor_x = x + pad;
    for ch in chars {
        if let Some(rows) = glyph(ch) {
            for (row, bits) in rows.iter().enumerate() {
                for col in 0..5 {
                    if bits & (1 << (4 - col)) != 0 {
                        fill_rect(
                            rgb,
                            width,
                            height,
                            cursor_x + col * scale,
                            y + pad + row as i32 * scale,
                            scale,
                            scale,
                            BADGE_FG,
                        );
                    }
                }
            }
        }
        cursor_x += glyph_w + gap;
    }
}

/// A 5x7 bitmap glyph, one byte per row (bit 4 is the leftmost pixel).
pub fn glyph(ch: char) -> Option<[u8; 7]> {
    let rows: [u8; 7] = match ch {
        '#' => [
            0b01010, 0b01010, 0b11111, 0b01010, 0b11111, 0b01010, 0b01010,
        ],
        '0' => [
            0b01110, 0b10001, 0b10011, 0b10101, 0b11001, 0b10001, 0b01110,
        ],
        '1' => [
            0b00100, 0b01100, 0b00100, 0b00100, 0b00100, 0b00100, 0b01110,
        ],
        '2' => [
            0b01110, 0b10001, 0b00001, 0b00010, 0b00100, 0b01000, 0b11111,
        ],
        '3' => [
            0b11110, 0b00001, 0b00001, 0b01110, 0b00001, 0b00001, 0b11110,
        ],
        '4' => [
            0b00010, 0b00110, 0b01010, 0b10010, 0b11111, 0b00010, 0b00010,
        ],
        '5' => [
            0b11111, 0b10000, 0b11110, 0b00001, 0b00001, 0b10001, 0b01110,
        ],
        '6' => [
            0b00110, 0b01000, 0b10000, 0b11110, 0b10001, 0b10001, 0b01110,
        ],
        '7' => [
            0b11111, 0b00001, 0b00010, 0b00100, 0b01000, 0b01000, 0b01000,
        ],
        '8' => [
            0b01110, 0b10001, 0b10001, 0b01110, 0b10001, 0b10001, 0b01110,
        ],
        '9' => [
            0b01110, 0b10001, 0b10001, 0b01111, 0b00001, 0b00010, 0b01100,
        ],
        _ => return None,
    };
    Some(rows)
}

fn draw_line(
    rgb: &mut [u8],
    width: u32,
    height: u32,
    from: (i32, i32),
    to: (i32, i32),
    radius: i32,
    color: [u8; 3],
) {
    let (mut x0, mut y0) = from;
    let (x1, y1) = to;
    let dx = (x1 - x0).abs();
    let sx = if x0 < x1 { 1 } else { -1 };
    let dy = -(y1 - y0).abs();
    let sy = if y0 < y1 { 1 } else { -1 };
    let mut err = dx + dy;
    // Bound the walk even if a corrupt coordinate produced an extreme delta.
    let mut steps = (dx.max(-dy) + 1).min(4096);
    loop {
        draw_disc(rgb, width, height, (x0, y0), radius, color);
        if (x0 == x1 && y0 == y1) || steps == 0 {
            break;
        }
        steps -= 1;
        let e2 = 2 * err;
        if e2 >= dy {
            err += dy;
            x0 += sx;
        }
        if e2 <= dx {
            err += dx;
            y0 += sy;
        }
    }
}

fn draw_disc(
    rgb: &mut [u8],
    width: u32,
    height: u32,
    (cx, cy): (i32, i32),
    radius: i32,
    color: [u8; 3],
) {
    for dy in -radius..=radius {
        for dx in -radius..=radius {
            if dx * dx + dy * dy <= radius * radius {
                set_pixel(rgb, width, height, cx + dx, cy + dy, color);
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn fill_rect(
    rgb: &mut [u8],
    width: u32,
    height: u32,
    x: i32,
    y: i32,
    w: i32,
    h: i32,
    color: [u8; 3],
) {
    for yy in y..y + h {
        for xx in x..x + w {
            set_pixel(rgb, width, height, xx, yy, color);
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn outline_rect(
    rgb: &mut [u8],
    width: u32,
    height: u32,
    x: i32,
    y: i32,
    w: i32,
    h: i32,
    color: [u8; 3],
) {
    for xx in x..x + w {
        set_pixel(rgb, width, height, xx, y, color);
        set_pixel(rgb, width, height, xx, y + h - 1, color);
    }
    for yy in y..y + h {
        set_pixel(rgb, width, height, x, yy, color);
        set_pixel(rgb, width, height, x + w - 1, yy, color);
    }
}

fn set_pixel(rgb: &mut [u8], width: u32, height: u32, x: i32, y: i32, color: [u8; 3]) {
    if x < 0 || y < 0 || x >= width as i32 || y >= height as i32 {
        return;
    }
    let at = (y as usize * width as usize + x as usize) * 3;
    rgb[at..at + 3].copy_from_slice(&color);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn stroke(points: &[(i32, i32)], t0: u64, t1: u64) -> Stroke {
        let mut pts = Vec::new();
        for &(x, y) in points {
            pts.extend_from_slice(&[x, y, 0]);
        }
        Stroke {
            t0,
            t1,
            fw: 200,
            fh: 100,
            pts,
            extra: Default::default(),
        }
    }

    fn frame(w: u32, h: u32) -> Frame {
        let mut rgb = vec![0u8; (w * h * 3) as usize];
        for y in 0..h {
            for x in 0..w {
                let at = ((y * w + x) * 3) as usize;
                rgb[at] = (x * 255 / w.max(1)) as u8;
                rgb[at + 1] = (y * 255 / h.max(1)) as u8;
                rgb[at + 2] = 90;
            }
        }
        Frame::new(w, h, rgb).unwrap()
    }

    fn decode(bytes: &[u8]) -> image::RgbImage {
        image::load_from_memory_with_format(bytes, image::ImageFormat::Jpeg)
            .unwrap()
            .to_rgb8()
    }

    #[test]
    fn clean_image_scales_to_max_width_preserving_aspect() {
        let f = frame(400, 200);
        let clean = encode_clean(&f, 100).unwrap();
        assert_eq!((clean.width, clean.height), (100, 50));
        let decoded = decode(&clean.bytes);
        assert_eq!(decoded.dimensions(), (100, 50));
        let unchanged = encode_clean(&f, 1000).unwrap();
        assert_eq!((unchanged.width, unchanged.height), (400, 200));
    }

    #[test]
    fn stroke_meta_has_normalized_bbox_points_and_time() {
        let strokes = vec![
            stroke(&[(1000, 2000), (9000, 8000)], 100, 250),
            stroke(&[(5000, 5000)], 300, 300),
        ];
        let meta = stroke_meta(&strokes);
        assert_eq!(meta.len(), 2);
        assert_eq!(meta[0].index, 0);
        assert_eq!(meta[0].points, 2);
        for (got, want) in meta[0].bbox.iter().zip([0.1, 0.2, 0.9, 0.8]) {
            assert!((got - want).abs() < 1e-9, "{:?}", meta[0].bbox);
        }
        assert_eq!((meta[0].t0, meta[0].t1), (100, 250));
        assert_eq!(meta[1].bbox, [0.5, 0.5, 0.5, 0.5]);
        assert_eq!(meta[1].index, 1);
    }

    #[test]
    fn annotated_image_draws_strokes_and_badges() {
        let f = frame(220, 120);
        let strokes = vec![stroke(&[(1500, 2000), (8000, 2000), (8000, 8000)], 10, 90)];
        let composed = compose(&f, &strokes, 220).unwrap();
        assert!(composed.annotated_jpeg.is_some());
        assert_eq!(composed.strokes.len(), 1);

        let clean = decode(&composed.clean_jpeg);
        let annotated = decode(composed.annotated_jpeg.as_ref().unwrap());
        assert_eq!(annotated.dimensions(), clean.dimensions());
        let (w, h) = annotated.dimensions();

        // Stroke pixels along y ~ 0.2*h differ strongly from the clean image.
        let y = (0.2 * f64::from(h - 1)).round() as u32;
        let x = (0.5 * f64::from(w - 1)).round() as u32;
        let around = |img: &image::RgbImage| {
            let mut diff = 0f64;
            for dy in y.saturating_sub(5)..(y + 6).min(h) {
                for dx in x.saturating_sub(5)..(x + 6).min(w) {
                    let a = img.get_pixel(dx, dy).0;
                    let b = clean.get_pixel(dx, dy).0;
                    diff += (0..3).map(|c| f64::from(a[c].abs_diff(b[c]))).sum::<f64>();
                }
            }
            diff
        };
        assert!(around(&annotated) > around(&clean) + 1000.0);

        // Badge #1 is drawn near the stroke start: there are bright or dark badge
        // pixels far from the clean gradient there, and the glyphs exist.
        assert!(glyph('#').is_some());
        assert!(glyph('1').is_some());
        let mut bright = 0;
        let mut dark = 0;
        for yy in 0..h {
            for xx in 0..w {
                let p = annotated.get_pixel(xx, yy).0;
                if p[0] > 235 && p[1] > 235 && p[2] > 235 {
                    bright += 1;
                }
                if p[0] < 35 && p[1] < 35 && p[2] < 35 && clean.get_pixel(xx, yy).0[2] > 60 {
                    dark += 1;
                }
            }
        }
        assert!(bright > 20, "badge text not visible: {bright}");
        assert!(dark > 50, "badge background not visible: {dark}");
    }

    #[test]
    fn empty_strokes_only_produce_clean_image() {
        let f = frame(100, 100);
        let composed = compose(&f, &[], 50).unwrap();
        assert!(composed.annotated_jpeg.is_none());
        assert!(composed.strokes.is_empty());
        assert_eq!((composed.width, composed.height), (50, 50));
    }
}
