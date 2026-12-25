// Copyright 2025-2026 Datalab (Indra OCR)
// Ported from `indra_ocr` 1.3.1 (`det_post.py`, `pipeline.py`), licensed under
// the Apache License, Version 2.0 (the "License"); you may not use this file
// except in compliance with the License. You may obtain a copy of the License at
// http://www.apache.org/licenses/LICENSE-2.0

//! Text-line and picture detection using the embedded Indra Tiny `det.onnx` model.
//!
//! Ports Indra OCR 1.3.1's `det_post.py` and `OrtOCR.detect` / `_detect_tiled`
//! / `picture_boxes` from `pipeline.py`:
//! - Resizes the grayscale page to `long_side` (default 1024 px) and pads to a
//!   multiple of 32 with white (`0.0` ink).
//! - Decodes the 1/2-resolution core logit and top/bottom distance maps via
//!   4-connected components.
//! - Optionally runs an adaptive higher-resolution pass (up to 2048 px) when
//!   median line height is below 9 input pixels, and a tiled pass for large
//!   pages (> 4096 px) whose lines are still small after the adaptive pass.
//! - Extracts picture regions when the detector produces a 4th channel.

use crate::error::{Error, Result};
use crate::model::{DetOutput, ModelRunner};
use crate::raster::{Connectivity, Gray, check_dimensions};

/// Default detector input long side in pixels (from Indra Tiny `meta.json`).
pub const DEFAULT_LONG_SIDE: usize = 1024;

/// Default core probability threshold for connected-component extraction.
pub const DEFAULT_THRESH: f32 = 0.5;

/// Default minimum connected-component area in half-resolution pixels.
pub const DEFAULT_MIN_AREA: usize = 2;

/// Output stride of `det.onnx` relative to its padded input tensor.
pub const OUT_STRIDE: usize = 2;

/// Required spatial divisibility of `det.onnx` input tensors.
pub const INPUT_MULTIPLE: usize = 32;

/// Horizontal core shrink as a fraction of line height on each side.
const CORE_X_SHRINK: f32 = 0.15;

/// Median line height (input px) below which a second adaptive pass runs.
const ADAPTIVE_MIN_H: f32 = 9.0;

/// Target median line height (input px) for the adaptive pass.
const ADAPTIVE_TARGET_H: f32 = 12.0;

/// Maximum input long side (px) for the adaptive pass.
const ADAPTIVE_MAX_SIDE: usize = 2048;

/// Minimum page long side (px) before tiled detection is considered.
const TILE_MIN_SIDE: usize = 4096;

/// Scale factor applied to each tile crop in tiled detection.
const TILE_SCALE: f64 = 0.75;

/// Detector input side per tile (px).
const TILE_SIZE: usize = 1024;

/// Overlap shared by neighbouring tiles in detector input pixels.
const TILE_OVERLAP: usize = 128;

/// Minimum whole-page core probability for a tile to be evaluated.
const TILE_REGION_P: f32 = 0.15;

/// Minimum picture-channel probability for picture region extraction.
const PICTURE_MIN: f32 = 0.5;

/// Minimum fraction of page area for a detected picture region.
const PICTURE_MIN_AREA: f64 = 0.004;

/// A detected text-line bounding box in page pixel coordinates.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct LineBox {
    /// Left edge in page pixels.
    pub x0: f32,
    /// Top edge in page pixels.
    pub y0: f32,
    /// Right edge in page pixels.
    pub x1: f32,
    /// Bottom edge in page pixels.
    pub y1: f32,
    /// Mean core probability score in `[0.0, 1.0]`.
    pub score: f32,
}

impl LineBox {
    /// Width of the box in pixels (`(x1 - x0).max(0.0)`).
    #[must_use]
    pub fn width(&self) -> f32 {
        (self.x1 - self.x0).max(0.0)
    }

    /// Height of the box in pixels (`(y1 - y0).max(0.0)`).
    #[must_use]
    pub fn height(&self) -> f32 {
        (self.y1 - self.y0).max(0.0)
    }

    /// Bounding-box coordinates as `[x0, y0, x1, y1]`.
    #[must_use]
    pub fn coords(&self) -> [f32; 4] {
        [self.x0, self.y0, self.x1, self.y1]
    }
}

/// A detected picture region in page pixel coordinates.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PictureBox {
    /// Left edge in page pixels.
    pub x0: f32,
    /// Top edge in page pixels.
    pub y0: f32,
    /// Right edge in page pixels.
    pub x1: f32,
    /// Bottom edge in page pixels.
    pub y1: f32,
}

impl PictureBox {
    /// Bounding-box coordinates as `[x0, y0, x1, y1]`.
    #[must_use]
    pub fn coords(&self) -> [f32; 4] {
        [self.x0, self.y0, self.x1, self.y1]
    }
}

/// Configuration for text-line detection.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct DetectOptions {
    /// Target long side in pixels for the initial detection pass (default: `1024`).
    pub long_side: usize,
    /// Whether to run a higher-resolution pass when median line height is small (default: `true`).
    pub adaptive: bool,
    /// Core probability threshold in `(0.0, 1.0)` (default: `0.5`).
    pub thresh: f32,
    /// Minimum connected-component area in half-resolution pixels (default: `2`).
    pub min_area: usize,
    /// Fractional horizontal expansion per side in units of line height (default: `0.0`).
    pub grow_x: f32,
    /// Fractional vertical expansion per side in units of line height (default: `0.0`).
    pub grow_y: f32,
}

impl Default for DetectOptions {
    fn default() -> Self {
        Self {
            long_side: DEFAULT_LONG_SIDE,
            adaptive: true,
            thresh: DEFAULT_THRESH,
            min_area: DEFAULT_MIN_AREA,
            grow_x: 0.0,
            grow_y: 0.0,
        }
    }
}

/// Output of text-line and picture detection on a page.
#[derive(Debug, Clone, PartialEq)]
pub struct DetectResult {
    /// Detected text-line boxes in page pixel coordinates.
    pub lines: Vec<LineBox>,
    /// Detected picture regions in page pixel coordinates (empty when the
    /// detector model has no picture channel).
    pub pictures: Vec<PictureBox>,
}

/// Prepared detector input tensor (`[1, 1, padded_height, padded_width]`).
#[derive(Debug, Clone)]
pub struct DetInput {
    /// Padded height in pixels (multiple of [`INPUT_MULTIPLE`]).
    pub height: usize,
    /// Padded width in pixels (multiple of [`INPUT_MULTIPLE`]).
    pub width: usize,
    /// Scale factor from page pixels to detector input pixels.
    pub scale: f64,
    /// Contiguous row-major float32 ink map (`0.0` = white, `1.0` = black).
    pub data: Vec<f32>,
}

/// Resize a grayscale page so its long side is `long_side` and pad to a
/// multiple of [`INPUT_MULTIPLE`] with white (`0.0` ink).
///
/// Matches `det_post.page_to_input` in Indra OCR 1.3.1.
///
/// # Errors
///
/// Returns [`Error::InvalidInput`] if `long_side` is zero, or an error if the
/// resized or padded dimensions exceed safe image limits.
pub fn page_to_input(gray: &Gray, long_side: usize) -> Result<DetInput> {
    if long_side == 0 {
        return Err(Error::InvalidInput(
            "detector long_side must be at least 1".to_string(),
        ));
    }

    let h = gray.height();
    let w = gray.width();
    let max_side = h.max(w);
    let scale = (long_side as f64) / (max_side as f64);

    let nh = round_to_min_one((h as f64) * scale);
    let nw = round_to_min_one((w as f64) * scale);

    let resized_owned;
    let src: &Gray = if nh != h || nw != w {
        resized_owned = if scale < 1.0 {
            gray.resize_area(nw, nh)?
        } else {
            gray.resize_linear(nw, nh)?
        };
        &resized_owned
    } else {
        gray
    };

    let ph = nh.div_ceil(INPUT_MULTIPLE).saturating_mul(INPUT_MULTIPLE);
    let pw = nw.div_ceil(INPUT_MULTIPLE).saturating_mul(INPUT_MULTIPLE);
    let total = check_dimensions(pw, ph)?;

    let mut data = vec![0.0_f32; total];
    for y in 0..nh {
        let src_row = src
            .row(y)
            .ok_or_else(|| Error::InvalidInput(format!("resized image missing row {y} of {nh}")))?;
        let dst_start = y
            .checked_mul(pw)
            .ok_or_else(|| Error::InvalidInput("detector buffer offset overflow".to_string()))?;
        let dst_row = data
            .get_mut(dst_start..dst_start + nw)
            .ok_or_else(|| Error::InvalidInput("detector buffer row out of bounds".to_string()))?;
        for (dst_px, &src_px) in dst_row.iter_mut().zip(src_row.iter()) {
            *dst_px = 1.0 - f32::from(src_px) / 255.0;
        }
    }

    Ok(DetInput {
        height: ph,
        width: pw,
        scale,
        data,
    })
}

/// Decode a detector output tensor (`[channels, h, w]`) into line boxes in
/// detector input pixels.
///
/// Matches `det_post.decode` in Indra OCR 1.3.1.
///
/// # Errors
///
/// Returns [`Error::InvalidShape`] if `out` has fewer than 3 channels or its
/// buffer length does not match `channels * height * width`.
pub fn decode_det_output(
    out: &DetOutput,
    thresh: f32,
    min_area: usize,
    grow_x: f32,
    grow_y: f32,
) -> Result<Vec<LineBox>> {
    if out.channels < 3 {
        return Err(Error::InvalidShape {
            model: "det",
            output: "out",
            detail: format!("expected at least 3 channels, got {}", out.channels),
        });
    }
    let h = out.height;
    let w = out.width;
    let plane = check_dimensions(w, h)?;
    let expected = plane
        .checked_mul(out.channels)
        .ok_or_else(|| Error::InvalidShape {
            model: "det",
            output: "out",
            detail: "detector output size overflow".to_string(),
        })?;
    if out.data.len() != expected {
        return Err(Error::InvalidShape {
            model: "det",
            output: "out",
            detail: format!(
                "buffer length {} does not match [{}x{}x{}] ({expected})",
                out.data.len(),
                out.channels,
                h,
                w
            ),
        });
    }

    let ch0 = out.data.get(0..plane).ok_or_else(|| Error::InvalidShape {
        model: "det",
        output: "out",
        detail: "missing channel 0".to_string(),
    })?;
    let ch1 = out
        .data
        .get(plane..plane * 2)
        .ok_or_else(|| Error::InvalidShape {
            model: "det",
            output: "out",
            detail: "missing channel 1".to_string(),
        })?;
    let ch2 = out
        .data
        .get(plane * 2..plane * 3)
        .ok_or_else(|| Error::InvalidShape {
            model: "det",
            output: "out",
            detail: "missing channel 2".to_string(),
        })?;

    let mut probs = Vec::with_capacity(plane);
    let mut mask = Vec::with_capacity(plane);
    for &logit in ch0 {
        let p = sigmoid(logit);
        probs.push(p);
        mask.push(u8::from(p > thresh));
    }

    let mask_gray = Gray::new(w, h, mask)?;
    let cc = mask_gray.connected_components(Connectivity::Four)?;
    if cc.num_labels <= 1 {
        return Ok(Vec::new());
    }

    let n = cc.num_labels;
    let mut sum_top = vec![0.0_f64; n];
    let mut sum_bot = vec![0.0_f64; n];
    let mut sum_score = vec![0.0_f64; n];
    let mut counts = vec![0_u64; n];

    let stride_f = OUT_STRIDE as f32;
    for y in 0..h {
        let ys = (y as f32 + 0.5) * stride_f;
        let row_offset = y * w;
        for x in 0..w {
            let idx = row_offset + x;
            let raw_label = cc.labels.get(idx).copied().unwrap_or(0);
            let Ok(label) = usize::try_from(raw_label) else {
                continue;
            };
            if label == 0 || label >= n {
                continue;
            }
            let d_top = ch1.get(idx).copied().unwrap_or(0.0);
            let d_bot = ch2.get(idx).copied().unwrap_or(0.0);
            let sc = probs.get(idx).copied().unwrap_or(0.0);

            if let Some(slot) = sum_top.get_mut(label) {
                *slot += f64::from(ys - d_top);
            }
            if let Some(slot) = sum_bot.get_mut(label) {
                *slot += f64::from(ys + d_bot);
            }
            if let Some(slot) = sum_score.get_mut(label) {
                *slot += f64::from(sc);
            }
            if let Some(slot) = counts.get_mut(label) {
                *slot += 1;
            }
        }
    }

    let mut boxes = Vec::new();
    for label in 1..n {
        let Some(stat) = cc.stats.get(label) else {
            continue;
        };
        if stat.area < min_area {
            continue;
        }
        let cnt = counts.get(label).copied().unwrap_or(0);
        if cnt == 0 {
            continue;
        }
        let cnt_f = cnt as f64;
        let y0 = f64_to_f32(sum_top.get(label).copied().unwrap_or(0.0) / cnt_f);
        let y1 = f64_to_f32(sum_bot.get(label).copied().unwrap_or(0.0) / cnt_f);
        let score = f64_to_f32(sum_score.get(label).copied().unwrap_or(0.0) / cnt_f);

        let lh = (y1 - y0).max(1.0);
        let ex = (CORE_X_SHRINK * lh).min(0.5 * lh);
        let x0 = (stat.left * OUT_STRIDE) as f32 - ex;
        let x1 = ((stat.left + stat.width) * OUT_STRIDE) as f32 + ex;

        boxes.push(LineBox {
            x0: x0 - grow_x * lh,
            y0: y0 - grow_y * lh,
            x1: x1 + grow_x * lh,
            y1: y1 + grow_y * lh,
            score,
        });
    }

    Ok(boxes)
}

/// Extract picture regions from `det.onnx`'s optional 4th channel.
///
/// Matches `pipeline.picture_boxes` in Indra OCR 1.3.1.
///
/// # Errors
///
/// Returns an error if `logit.len() != height * width` or dimensions exceed
/// safe image limits.
pub fn extract_picture_boxes(
    logit: &[f32],
    height: usize,
    width: usize,
    scale: f64,
    page_w: usize,
    page_h: usize,
) -> Result<Vec<PictureBox>> {
    let plane = check_dimensions(width, height)?;
    if logit.len() != plane {
        return Err(Error::InvalidInput(format!(
            "picture logit length {} does not match {width}x{height} ({plane})",
            logit.len()
        )));
    }
    if scale <= 0.0 {
        return Err(Error::InvalidInput(format!(
            "scale must be positive, got {scale}"
        )));
    }

    let thresh_logit = (PICTURE_MIN / (1.0 - PICTURE_MIN)).ln();
    let mask: Vec<u8> = logit.iter().map(|&v| u8::from(v > thresh_logit)).collect();
    let mask_gray = Gray::new(width, height, mask)?;
    let cc = mask_gray.connected_components(Connectivity::Eight)?;

    let factor = (OUT_STRIDE as f64) / scale;
    let page_w_f = page_w as f64;
    let page_h_f = page_h as f64;
    let min_area = PICTURE_MIN_AREA * page_w_f * page_h_f;

    let mut out = Vec::new();
    for stat in cc.stats.iter().skip(1) {
        let x0 = (stat.left as f64) * factor;
        let y0 = (stat.top as f64) * factor;
        let x1 = (((stat.left + stat.width) as f64) * factor).min(page_w_f);
        let y1 = (((stat.top + stat.height) as f64) * factor).min(page_h_f);
        if (x1 - x0) * (y1 - y0) >= min_area {
            out.push(PictureBox {
                x0: f64_to_f32(x0),
                y0: f64_to_f32(y0),
                x1: f64_to_f32(x1),
                y1: f64_to_f32(y1),
            });
        }
    }
    Ok(out)
}

/// Detect text lines and picture regions on a grayscale page using default
/// [`DetectOptions`] and no cancellation callback.
///
/// # Errors
///
/// Returns an error if model execution or image preprocessing fails.
pub fn detect(runner: &ModelRunner, gray: &Gray) -> Result<DetectResult> {
    detect_with_options(runner, gray, &DetectOptions::default(), None)
}

/// Detect text lines and picture regions on a grayscale page with custom
/// [`DetectOptions`] and an optional cancellation callback.
///
/// The `cancel` callback (if provided) is polled before each detector pass and
/// before each tile in tiled mode; returning `true` aborts detection cleanly.
///
/// # Errors
///
/// Returns an error if options are invalid, detection is cancelled, or model
/// inference fails.
pub fn detect_with_options(
    runner: &ModelRunner,
    gray: &Gray,
    options: &DetectOptions,
    mut cancel: Option<&mut dyn FnMut() -> bool>,
) -> Result<DetectResult> {
    if options.long_side == 0 {
        return Err(Error::InvalidInput(
            "DetectOptions.long_side must be at least 1".to_string(),
        ));
    }

    check_cancelled(&mut cancel)?;
    let (mut boxes, mut det_out, mut scale) = detect_at(runner, gray, options.long_side, options)?;

    if options.adaptive && boxes.len() >= 8 {
        let med_h = median_height(&boxes);
        if med_h < ADAPTIVE_MIN_H {
            let scaled = (options.long_side as f64) * f64::from(ADAPTIVE_TARGET_H)
                / f64::from(med_h.max(1.0));
            let clamped = scaled.min(ADAPTIVE_MAX_SIDE as f64);
            let ls = (nonneg_f64_to_usize(clamped) / INPUT_MULTIPLE) * INPUT_MULTIPLE;
            if ls > options.long_side {
                check_cancelled(&mut cancel)?;
                let (b2, o2, s2) = detect_at(runner, gray, ls, options)?;
                boxes = b2;
                det_out = o2;
                scale = s2;
            }
        }
    }

    let pictures = if det_out.channels > 3 {
        let plane = det_out.height * det_out.width;
        if let Some(pic_logit) = det_out.data.get(plane * 3..plane * 4) {
            extract_picture_boxes(
                pic_logit,
                det_out.height,
                det_out.width,
                scale,
                gray.width(),
                gray.height(),
            )?
        } else {
            Vec::new()
        }
    } else {
        Vec::new()
    };

    let page_w = gray.width();
    let page_h = gray.height();

    if page_w.max(page_h) > TILE_MIN_SIDE
        && boxes.len() >= 8
        && median_height(&boxes) < ADAPTIVE_MIN_H
    {
        let tiled = detect_tiled(runner, gray, &det_out, scale, options, &mut cancel)?;
        return Ok(DetectResult {
            lines: tiled,
            pictures,
        });
    }

    let w_f = page_w as f32;
    let h_f = page_h as f32;
    let scale_f = f64_to_f32(scale);
    for b in &mut boxes {
        b.x0 = (b.x0 / scale_f).clamp(0.0, w_f);
        b.y0 = (b.y0 / scale_f).clamp(0.0, h_f);
        b.x1 = (b.x1 / scale_f).clamp(0.0, w_f);
        b.y1 = (b.y1 / scale_f).clamp(0.0, h_f);
    }

    Ok(DetectResult {
        lines: boxes,
        pictures,
    })
}

fn detect_at(
    runner: &ModelRunner,
    gray: &Gray,
    long_side: usize,
    options: &DetectOptions,
) -> Result<(Vec<LineBox>, DetOutput, f64)> {
    let input = page_to_input(gray, long_side)?;
    let det_out = runner.run_det(&input.data, input.height, input.width)?;
    let boxes = decode_det_output(
        &det_out,
        options.thresh,
        options.min_area,
        options.grow_x,
        options.grow_y,
    )?;
    Ok((boxes, det_out, input.scale))
}

struct TiledEntry {
    tile: (usize, usize),
    bbox: LineBox,
    edge: bool,
}

fn detect_tiled(
    runner: &ModelRunner,
    gray: &Gray,
    whole_out: &DetOutput,
    whole_scale: f64,
    options: &DetectOptions,
    cancel: &mut Option<&mut dyn FnMut() -> bool>,
) -> Result<Vec<LineBox>> {
    let region_h = whole_out.height;
    let region_w = whole_out.width;
    let plane = check_dimensions(region_w, region_h)?;
    let ch0 = whole_out
        .data
        .get(0..plane)
        .ok_or_else(|| Error::InvalidShape {
            model: "det",
            output: "out",
            detail: "missing channel 0 for tiled region mask".to_string(),
        })?;

    let region_thresh = (TILE_REGION_P / (1.0 - TILE_REGION_P)).ln();
    let raw_mask: Vec<u8> = ch0.iter().map(|&v| u8::from(v > region_thresh)).collect();
    let region = Gray::new(region_w, region_h, raw_mask)?.dilate(5, 5)?;

    let h = gray.height();
    let w = gray.width();
    let k = TILE_SCALE;
    let step = TILE_SIZE - TILE_OVERLAP;
    let span = (TILE_SIZE as f64) / k;
    let sh = nonneg_f64_to_usize(((h as f64) * k).ceil());
    let sw = nonneg_f64_to_usize(((w as f64) * k).ceil());

    let y_limit = sh.saturating_sub(TILE_OVERLAP).max(1);
    let x_limit = sw.saturating_sub(TILE_OVERLAP).max(1);

    let mut found: Vec<TiledEntry> = Vec::new();

    let mut ty = 0;
    while ty < y_limit {
        let mut tx = 0;
        while tx < x_limit {
            check_cancelled(cancel)?;

            let py0 = (ty as f64) / k;
            let px0 = (tx as f64) / k;
            let py1 = (py0 + span).min(h as f64);
            let px1 = (px0 + span).min(w as f64);

            let ry0 = nonneg_f64_to_usize(py0 * whole_scale / (OUT_STRIDE as f64)).min(region_h);
            let ry1 = nonneg_f64_to_usize((py1 * whole_scale / (OUT_STRIDE as f64)).ceil())
                .saturating_add(1)
                .min(region_h);
            let rx0 = nonneg_f64_to_usize(px0 * whole_scale / (OUT_STRIDE as f64)).min(region_w);
            let rx1 = nonneg_f64_to_usize((px1 * whole_scale / (OUT_STRIDE as f64)).ceil())
                .saturating_add(1)
                .min(region_w);

            if !region_has_any(&region, rx0, ry0, rx1, ry1) {
                tx += step;
                continue;
            }

            let crop_x0 = nonneg_f64_to_usize(px0).min(w.saturating_sub(1));
            let crop_y0 = nonneg_f64_to_usize(py0).min(h.saturating_sub(1));
            let crop_x1 = nonneg_f64_to_usize(px1.ceil()).min(w).max(crop_x0 + 1);
            let crop_y1 = nonneg_f64_to_usize(py1.ceil()).min(h).max(crop_y0 + 1);
            let crop = gray.crop(crop_x0, crop_y0, crop_x1, crop_y1)?;

            let crop_long = round_to_min_one((crop.width().max(crop.height()) as f64) * k);
            let (tile_boxes, _, cs) = detect_at(runner, &crop, crop_long, options)?;

            let margin = (TILE_OVERLAP as f64) / 2.0 / k;
            let cx0 = if tx > 0 { px0 + margin } else { px0 - 1e9 };
            let cy0 = if ty > 0 { py0 + margin } else { py0 - 1e9 };
            let cx1 = if tx + step < sw.saturating_sub(TILE_OVERLAP) {
                px1 - margin
            } else {
                px1 + 1e9
            };
            let cy1 = if ty + step < sh.saturating_sub(TILE_OVERLAP) {
                py1 - margin
            } else {
                py1 + 1e9
            };

            for raw in tile_boxes {
                let bx0 = f64::from(raw.x0) / cs + px0;
                let by0 = f64::from(raw.y0) / cs + py0;
                let bx1 = f64::from(raw.x1) / cs + px0;
                let by1 = f64::from(raw.y1) / cs + py0;
                let cx = 0.5 * (bx0 + bx1);
                let cy = 0.5 * (by0 + by1);
                if cx < cx0 || cx >= cx1 || cy < cy0 || cy >= cy1 {
                    continue;
                }
                let lh = by1 - by0;
                let edge = bx0 < cx0 + lh || bx1 > cx1 - lh || by0 < cy0 + lh || by1 > cy1 - lh;
                found.push(TiledEntry {
                    tile: (ty, tx),
                    bbox: LineBox {
                        x0: f64_to_f32(bx0),
                        y0: f64_to_f32(by0),
                        x1: f64_to_f32(bx1),
                        y1: f64_to_f32(by1),
                        score: raw.score,
                    },
                    edge,
                });
            }

            tx += step;
        }
        ty += step;
    }

    if found.is_empty() {
        return Ok(Vec::new());
    }

    let edge_indices: Vec<usize> = found
        .iter()
        .enumerate()
        .filter_map(|(i, e)| e.edge.then_some(i))
        .collect();
    let mut alive = vec![true; found.len()];

    for &a in &edge_indices {
        if !alive.get(a).copied().unwrap_or(false) {
            continue;
        }
        for &c in &edge_indices {
            if c == a || !alive.get(c).copied().unwrap_or(false) {
                continue;
            }
            let (Some(entry_a), Some(entry_c)) = (found.get(a), found.get(c)) else {
                continue;
            };
            if entry_c.tile == entry_a.tile {
                continue;
            }
            let ba = entry_a.bbox;
            let bc = entry_c.bbox;
            let hgt = (ba.y1 - ba.y0).min(bc.y1 - bc.y0);
            let vov = ba.y1.min(bc.y1) - ba.y0.max(bc.y0);
            let gap = ba.x0.max(bc.x0) - ba.x1.min(bc.x1);
            if hgt > 0.0 && vov > 0.5 * hgt && gap < hgt {
                let merged = LineBox {
                    x0: ba.x0.min(bc.x0),
                    y0: ba.y0.min(bc.y0),
                    x1: ba.x1.max(bc.x1),
                    y1: ba.y1.max(bc.y1),
                    score: ba.score.max(bc.score),
                };
                if let Some(slot) = found.get_mut(a) {
                    slot.bbox = merged;
                }
                if let Some(flag) = alive.get_mut(c) {
                    *flag = false;
                }
            }
        }
    }

    let w_f = w as f32;
    let h_f = h as f32;
    let mut out = Vec::new();
    for (entry, &ok) in found.iter().zip(alive.iter()) {
        if ok {
            out.push(LineBox {
                x0: entry.bbox.x0.clamp(0.0, w_f),
                y0: entry.bbox.y0.clamp(0.0, h_f),
                x1: entry.bbox.x1.clamp(0.0, w_f),
                y1: entry.bbox.y1.clamp(0.0, h_f),
                score: entry.bbox.score,
            });
        }
    }

    Ok(out)
}

fn region_has_any(region: &Gray, rx0: usize, ry0: usize, rx1: usize, ry1: usize) -> bool {
    for y in ry0..ry1 {
        let Some(row) = region.row(y) else {
            continue;
        };
        let Some(slice) = row.get(rx0..rx1) else {
            continue;
        };
        if slice.iter().any(|&v| v != 0) {
            return true;
        }
    }
    false
}

fn check_cancelled(cancel: &mut Option<&mut dyn FnMut() -> bool>) -> Result<()> {
    if let Some(cb) = cancel.as_deref_mut()
        && cb()
    {
        return Err(Error::Cancelled);
    }
    Ok(())
}

fn median_height(boxes: &[LineBox]) -> f32 {
    if boxes.is_empty() {
        return 0.0;
    }
    let mut heights: Vec<f32> = boxes.iter().map(|b| b.y1 - b.y0).collect();
    heights.sort_by(f32::total_cmp);
    let mid = heights.len() / 2;
    if heights.len() % 2 == 1 {
        heights.get(mid).copied().unwrap_or(0.0)
    } else {
        let lo = heights.get(mid.saturating_sub(1)).copied().unwrap_or(0.0);
        let hi = heights.get(mid).copied().unwrap_or(0.0);
        0.5 * (lo + hi)
    }
}

#[inline]
fn sigmoid(x: f32) -> f32 {
    1.0 / (1.0 + (-x).exp())
}

#[inline]
fn round_to_min_one(val: f64) -> usize {
    nonneg_f64_to_usize(val.round_ties_even()).max(1)
}

#[inline]
#[expect(
    clippy::cast_possible_truncation,
    reason = "clamped to non-negative finite range within image dimensions"
)]
fn nonneg_f64_to_usize(val: f64) -> usize {
    if !val.is_finite() || val <= 0.0 {
        0
    } else {
        val as usize
    }
}

#[inline]
#[expect(
    clippy::cast_possible_truncation,
    reason = "intentional f64 to f32 narrowing for pixel coordinates and scores"
)]
fn f64_to_f32(val: f64) -> f32 {
    val as f32
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn page_to_input_scales_and_pads_to_multiple_of_32() {
        let gray = Gray::filled(800, 1200, 255).unwrap();
        let input = page_to_input(&gray, 1024).unwrap();
        assert_eq!(input.height, 1024);
        assert_eq!(input.width, 704); // round(800 * 1024 / 1200) = 683 -> ceil32 = 704
        assert_eq!(input.data.len(), 1024 * 704);
        assert!(input.data.iter().all(|&v| v == 0.0));
    }

    #[test]
    fn page_to_input_rejects_zero_long_side() {
        let gray = Gray::filled(32, 32, 255).unwrap();
        assert!(page_to_input(&gray, 0).is_err());
    }

    #[test]
    fn decode_det_output_extracts_synthetic_box() {
        let h = 16;
        let w = 32;
        let plane = h * w;
        let mut data = vec![-10.0_f32; 3 * plane];
        // Place a 2x8 core band at rows 5..7, cols 4..12 with top/bot dist = 6.0.
        for r in 5..7 {
            for c in 4..12 {
                let idx = r * w + c;
                data[idx] = 5.0; // sigmoid(5.0) > 0.99
                data[plane + idx] = 6.0;
                data[2 * plane + idx] = 6.0;
            }
        }
        let det_out = DetOutput {
            channels: 3,
            height: h,
            width: w,
            data,
        };
        let boxes =
            decode_det_output(&det_out, DEFAULT_THRESH, DEFAULT_MIN_AREA, 0.0, 0.0).unwrap();
        assert_eq!(boxes.len(), 1);
        let b = boxes[0];
        // ys mean over rows 5, 6 -> (5.5 + 6.5)/2 * 2 = 12.0; top=6.0, bot=18.0, lh=12.0
        assert!((b.y0 - 6.0).abs() < 1e-4, "y0={}", b.y0);
        assert!((b.y1 - 18.0).abs() < 1e-4, "y1={}", b.y1);
        // x0 = 4*2 - 0.15*12 = 6.2, x1 = 12*2 + 0.15*12 = 25.8
        assert!((b.x0 - 6.2).abs() < 1e-4, "x0={}", b.x0);
        assert!((b.x1 - 25.8).abs() < 1e-4, "x1={}", b.x1);
        assert!(b.score > 0.99);
    }

    #[test]
    fn decode_det_output_filters_small_components() {
        let h = 8;
        let w = 8;
        let plane = h * w;
        let mut data = vec![-10.0_f32; 3 * plane];
        data[3 * w + 3] = 5.0; // single pixel: area 1 < min_area 2
        let det_out = DetOutput {
            channels: 3,
            height: h,
            width: w,
            data,
        };
        let boxes =
            decode_det_output(&det_out, DEFAULT_THRESH, DEFAULT_MIN_AREA, 0.0, 0.0).unwrap();
        assert!(boxes.is_empty());
    }

    #[test]
    fn extract_picture_boxes_respects_min_area() {
        let h = 50;
        let w = 50;
        let mut logit = vec![-5.0_f32; h * w];
        // Large block: 10x10 at half-res (scale 1.0 -> 20x20 = 400 px out of 10000 = 4% >= 0.4%)
        for r in 5..15 {
            for c in 5..15 {
                logit[r * w + c] = 3.0;
            }
        }
        // Tiny block: 1x1 -> 2x2 = 4 px < 40 px
        logit[40 * w + 40] = 3.0;

        let pics = extract_picture_boxes(&logit, h, w, 1.0, 100, 100).unwrap();
        assert_eq!(pics.len(), 1);
        assert!((pics[0].x0 - 10.0).abs() < 1e-4);
        assert!((pics[0].y0 - 10.0).abs() < 1e-4);
        assert!((pics[0].x1 - 30.0).abs() < 1e-4);
        assert!((pics[0].y1 - 30.0).abs() < 1e-4);
    }

    #[test]
    fn cancel_callback_aborts_before_inference() {
        let runner = ModelRunner::new();
        let gray = Gray::filled(64, 64, 255).unwrap();
        let mut called = 0;
        let mut cancel = || {
            called += 1;
            true
        };
        let res = detect_with_options(&runner, &gray, &DetectOptions::default(), Some(&mut cancel));
        assert!(matches!(res, Err(Error::Cancelled)));
        assert_eq!(called, 1);
    }
}
