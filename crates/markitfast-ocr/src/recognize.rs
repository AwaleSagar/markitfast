// Ported from Datalab's `indra-ocr` 1.3.1 (`rec_preproc.py`, `pipeline.py`, `vocab.py`).
//
// Copyright (c) Datalab
//
// Licensed under the Apache License, Version 2.0 (the "License");
// you may not use this file except in compliance with the License.
// You may obtain a copy of the License at
//
//     http://www.apache.org/licenses/LICENSE-2.0
//
// Unless required by applicable law or agreed to in writing, software
// distributed under the License is distributed on an "AS IS" BASIS,
// WITHOUT WARRANTIES OR CONDITIONS OF ANY KIND, either express or implied.
// See the License for the specific language governing permissions and
// limitations under the License.

//! Text line cropping, width batching, and CTC recognition (`rec.onnx`).
//!
//! Ports Indra Tiny's line preprocessing (`rec_preproc.py`) and greedy CTC
//! recognition (`pipeline.py` `OrtOCR.recognize`) on top of
//! [`crate::model::ModelRunner::run_rec`], which uses the Phase 0 fast path
//! (`lengths` + compact `_35a` + `map.json`, never requesting `ids` or
//! `logits`).

use std::sync::OnceLock;

use crate::detect::LineBox;
use crate::model::{ModelRunner, REC_INPUT_HEIGHT, meta_json};
use crate::raster::{Gray, MAX_IMAGE_DIM};
use crate::{Error, Result};

/// Base text-line band height in pixels (`meta.json` `rec_height`).
pub const LINE_HEIGHT: usize = 32;

/// Number of vertical bands in the recognizer's tall context window (`meta.json` `rec_window`).
pub const REC_WINDOW: usize = 3;

/// Vertical padding fraction of line height on top and bottom for a window-1 crop.
pub const PAD_Y: f64 = 0.2;

/// Horizontal padding fraction of line height on left and right.
pub const PAD_X: f64 = 0.3;

/// Batch widths are padded to a multiple of this timestep stride.
pub const WIDTH_MULTIPLE: usize = 8;

/// Minimum padded batch width in pixels so pooling layers never collapse to zero columns.
pub const MIN_BATCH_WIDTH: usize = 32;

/// Maximum resized width of a single line crop in pixels.
pub const MAX_CROP_WIDTH: usize = 4096;

/// Default maximum number of lines per recognition batch.
pub const DEFAULT_MAX_BATCH: usize = 16;

/// Maximum width ratio between the widest and narrowest line in one width batch.
const BATCH_MAX_RATIO: f64 = 1.3;

/// Floor width used when comparing widths for batching so short lines stay grouped.
const BATCH_MIN_WIDTH: usize = 64;

/// Maximum `batch_size * width` pixel columns per batch to bound peak memory.
const BATCH_MAX_AREA: usize = 16 * 640;

/// Minimum mean CTC peak probability required to emit recognized text.
pub const MIN_CONF: f32 = 0.5;

static INDRA_VOCAB: OnceLock<std::result::Result<Vocab, String>> = OnceLock::new();

/// Token vocabulary for the line recognizer.
///
/// Class `0` is the CTC blank; class `id` (`1..=chars.len()`) maps to
/// `chars[id - 1]`.
#[derive(Debug, Clone)]
pub struct Vocab {
    chars: Vec<String>,
    space_id: Option<i32>,
    has_commands: bool,
}

impl Vocab {
    /// Return the embedded Indra Tiny vocabulary parsed from `meta.json`.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Model`] if the embedded `meta.json` or its `vocab`
    /// field fails to parse.
    pub fn indra_tiny() -> Result<&'static Self> {
        let parsed = INDRA_VOCAB.get_or_init(|| {
            let meta: serde_json::Value = serde_json::from_str(meta_json())
                .map_err(|err| format!("failed to parse embedded meta.json: {err}"))?;
            let vocab_str = meta
                .get("vocab")
                .and_then(serde_json::Value::as_str)
                .ok_or_else(|| "embedded meta.json missing string field `vocab`".to_string())?;
            Self::from_json(vocab_str).map_err(|err| err.to_string())
        });
        match parsed {
            Ok(vocab) => Ok(vocab),
            Err(msg) => Err(Error::Model(msg.clone())),
        }
    }

    /// Parse a vocabulary from Indra's `{"blank": 0, "chars": [...]}` JSON string.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Model`] if the JSON is invalid or uses a non-zero blank ID.
    pub fn from_json(json: &str) -> Result<Self> {
        let value: serde_json::Value = serde_json::from_str(json)
            .map_err(|err| Error::Model(format!("failed to parse vocab json: {err}")))?;
        let blank = value
            .get("blank")
            .and_then(serde_json::Value::as_i64)
            .unwrap_or(0);
        if blank != 0 {
            return Err(Error::Model(format!(
                "only blank=0 vocabularies are supported, got {blank}"
            )));
        }
        let arr = value
            .get("chars")
            .and_then(serde_json::Value::as_array)
            .ok_or_else(|| Error::Model("vocab json missing `chars` array".to_string()))?;
        let mut chars = Vec::with_capacity(arr.len());
        for entry in arr {
            let s = entry.as_str().ok_or_else(|| {
                Error::Model("vocab `chars` contains non-string entry".to_string())
            })?;
            chars.push(s.to_string());
        }
        let space_id = chars
            .iter()
            .position(|c| c == " ")
            .and_then(|idx| i32::try_from(idx + 1).ok());
        let has_commands = chars.iter().any(|c| c.chars().count() > 1);
        Ok(Self {
            chars,
            space_id,
            has_commands,
        })
    }

    /// All vocabulary tokens in 1-based class order (`chars[id - 1]`).
    #[must_use]
    pub fn chars(&self) -> &[String] {
        &self.chars
    }

    /// Look up the token string for a 1-based vocabulary ID.
    #[must_use]
    pub fn token(&self, id: i32) -> Option<&str> {
        if id <= 0 {
            return None;
        }
        let idx = usize::try_from(id - 1).ok()?;
        self.chars.get(idx).map(String::as_str)
    }

    /// Return the 1-based vocabulary ID for the ASCII space token `" "`, if present.
    #[must_use]
    pub fn space_id(&self) -> Option<i32> {
        self.space_id
    }

    /// Decode a sequence of 1-based CTC token IDs into text, matching `Vocab.decode`.
    #[must_use]
    pub fn decode(&self, ids: &[i32]) -> String {
        let mut toks: Vec<&str> = Vec::with_capacity(ids.len());
        for &id in ids {
            if let Some(tok) = self.token(id) {
                toks.push(tok);
            }
        }
        if !self.has_commands {
            let mut out = String::with_capacity(toks.iter().map(|s| s.len()).sum());
            for tok in toks {
                out.push_str(tok);
            }
            return out;
        }
        let mut out = String::with_capacity(toks.iter().map(|s| s.len()).sum());
        for (k, &tok) in toks.iter().enumerate() {
            out.push_str(tok);
            let next = toks.get(k + 1).copied().unwrap_or("");
            if is_alpha_latex_command(tok) && starts_with_alpha(next) {
                out.push(' ');
            }
        }
        out
    }
}

fn is_alpha_latex_command(tok: &str) -> bool {
    let mut chars = tok.chars();
    let Some('\\') = chars.next() else {
        return false;
    };
    let mut count = 0usize;
    for ch in chars {
        if !ch.is_alphabetic() {
            return false;
        }
        count += 1;
    }
    count > 1
}

fn starts_with_alpha(tok: &str) -> bool {
    tok.chars().next().is_some_and(char::is_alphabetic)
}

/// A single recognized CTC token and its horizontal position in page pixels.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Token {
    /// 1-based vocabulary token ID.
    pub id: i32,
    /// Horizontal center of the CTC peak mapped back to page x coordinates.
    pub x: f32,
}

/// Recognition output for a single detected text line.
#[derive(Debug, Clone, PartialEq)]
pub struct RecognizedLine {
    /// Bounding box `[x0, y0, x1, y1]` in page pixels.
    pub box_coords: [f32; 4],
    /// Decoded line text (empty when `conf < options.min_conf`).
    pub text: String,
    /// Mean CTC peak probability across kept non-blank steps (`0.0` when empty).
    pub conf: f32,
    /// Kept CTC tokens with their page x positions (empty when `conf < options.min_conf`).
    pub tokens: Vec<Token>,
}

/// Configuration for [`recognize_boxes`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct RecognizeOptions {
    /// Maximum number of lines processed in a single width batch.
    pub max_batch: usize,
    /// Confidence threshold below which a line's text and tokens are cleared.
    pub min_conf: f32,
}

impl Default for RecognizeOptions {
    fn default() -> Self {
        Self {
            max_batch: DEFAULT_MAX_BATCH,
            min_conf: MIN_CONF,
        }
    }
}

/// Resized float32 ink map (`0.0` = paper, `1.0` = ink) for one cropped line.
#[derive(Debug, Clone, PartialEq)]
pub struct LineCrop {
    /// Width of the resized crop in pixels.
    pub width: usize,
    /// Height of the resized crop in pixels (`LINE_HEIGHT * window`).
    pub height: usize,
    /// Contiguous row-major `[height, width]` float32 ink values in `[0.0, 1.0]`.
    pub data: Vec<f32>,
}

/// Decide whether a line box contains light text on a dark background.
///
/// Mirrors `rec_preproc.is_dark_line`: computes the 2nd, 50th, and 98th
/// percentiles of the uint8 pixels inside the box via a 256-bin histogram and
/// checks `hi - med > 2 * (med - lo) + 8`.
#[must_use]
pub fn is_dark_line(gray: &Gray, box_coords: [f32; 4]) -> bool {
    if !box_coords.iter().all(|v| v.is_finite()) {
        return false;
    }
    let h = isize::try_from(gray.height()).unwrap_or(isize::MAX);
    let w = isize::try_from(gray.width()).unwrap_or(isize::MAX);

    let y0 = trunc_f64_to_isize(f64::from(box_coords[1])).clamp(0, h);
    let y1 = trunc_f64_to_isize(f64::from(box_coords[3]))
        .saturating_add(1)
        .clamp(0, h);
    let x0 = trunc_f64_to_isize(f64::from(box_coords[0])).clamp(0, w);
    let x1 = trunc_f64_to_isize(f64::from(box_coords[2]))
        .saturating_add(1)
        .clamp(0, w);

    if y1 <= y0 || x1 <= x0 {
        return false;
    }
    let uy0 = usize::try_from(y0).unwrap_or(0);
    let uy1 = usize::try_from(y1).unwrap_or(0);
    let ux0 = usize::try_from(x0).unwrap_or(0);
    let ux1 = usize::try_from(x1).unwrap_or(0);

    let mut hist = [0usize; 256];
    let mut count = 0usize;
    for y in uy0..uy1 {
        if let Some(row) = gray.row(y)
            && let Some(slice) = row.get(ux0..ux1)
        {
            for &px in slice {
                if let Some(bin) = hist.get_mut(usize::from(px)) {
                    *bin += 1;
                    count += 1;
                }
            }
        }
    }
    if count == 0 {
        return false;
    }

    let mut cum = [0usize; 256];
    let mut acc = 0usize;
    for (dst, &c) in cum.iter_mut().zip(hist.iter()) {
        acc += c;
        *dst = acc;
    }

    let lo = histogram_percentile(&cum, count, 0.02);
    let med = histogram_percentile(&cum, count, 0.5);
    let hi = histogram_percentile(&cum, count, 0.98);
    (hi - med) > 2.0 * (med - lo) + 8.0
}

fn histogram_percentile(cum: &[usize; 256], n: usize, q: f64) -> f64 {
    let x = q * ((n.saturating_sub(1)) as f64);
    let i_f = x.floor();
    let g = x - i_f;
    let i = clamp_nonneg_f64_to_usize(i_f).min(n.saturating_sub(1));
    let i_next = (i + 1).min(n.saturating_sub(1));
    let lo = cum.partition_point(|&c| c <= i) as f64;
    let hi = cum.partition_point(|&c| c <= i_next) as f64;
    let d = hi - lo;
    if g >= 0.5 {
        hi - d * (1.0 - g)
    } else {
        lo + d * g
    }
}

/// Crop one text line from `gray` and resize it to `height * window` pixels tall.
///
/// Mirrors `rec_preproc.crop_line`: expands the box by [`PAD_Y`] / [`PAD_X`]
/// (adjusted for `window`), pads outside the page with paper (`255` or `0` for
/// light-on-dark lines), resizes with `INTER_AREA` when shrinking vertically or
/// `INTER_LINEAR` otherwise, and converts to a float32 ink map (`1.0` = ink).
///
/// # Errors
///
/// Returns [`Error::InvalidInput`] if `box_coords` has non-finite values or
/// `height == 0` / `window == 0`, or [`Error::LimitExceeded`] if crop
/// dimensions exceed raster limits.
pub fn crop_line(
    gray: &Gray,
    box_coords: [f32; 4],
    height: usize,
    window: usize,
    dark: Option<bool>,
) -> Result<LineCrop> {
    if height == 0 || window == 0 {
        return Err(Error::InvalidInput(format!(
            "crop_line height ({height}) and window ({window}) must be non-zero"
        )));
    }
    if !box_coords.iter().all(|v| v.is_finite()) {
        return Err(Error::InvalidInput(
            "line box contains non-finite coordinates".to_string(),
        ));
    }

    let target_h = height.checked_mul(window).ok_or(Error::LimitExceeded {
        what: "crop target height",
        actual: usize::MAX,
        limit: MAX_IMAGE_DIM,
    })?;
    let pad_y = ((window as f64) * (1.0 + 2.0 * PAD_Y) - 1.0) / 2.0;

    let x0 = f64::from(box_coords[0]);
    let y0 = f64::from(box_coords[1]);
    let x1 = f64::from(box_coords[2]);
    let y1 = f64::from(box_coords[3]);
    let h = (y1 - y0).max(1.0);

    let big_x0 = x0 - PAD_X * h;
    let big_x1 = x1 + PAD_X * h;
    let big_y0 = y0 - pad_y * h;
    let big_y1 = y1 + pad_y * h;

    let ix0 = floor_f64_to_isize(big_x0)?;
    let iy0 = floor_f64_to_isize(big_y0)?;
    let ix1_raw = ceil_f64_to_isize(big_x1)?;
    let iy1_raw = ceil_f64_to_isize(big_y1)?;

    let cw_isize = ix1_raw.saturating_sub(ix0).max(1);
    let ch_isize = iy1_raw.saturating_sub(iy0).max(1);
    let cw = usize::try_from(cw_isize).unwrap_or(1);
    let ch = usize::try_from(ch_isize).unwrap_or(1);

    let ix1 = ix0.checked_add(cw_isize).ok_or(Error::LimitExceeded {
        what: "crop width",
        actual: usize::MAX,
        limit: MAX_IMAGE_DIM,
    })?;
    let iy1 = iy0.checked_add(ch_isize).ok_or(Error::LimitExceeded {
        what: "crop height",
        actual: usize::MAX,
        limit: MAX_IMAGE_DIM,
    })?;

    let is_dark = dark.unwrap_or_else(|| is_dark_line(gray, box_coords));
    let fill = if is_dark { 0_u8 } else { 255_u8 };
    let crop = gray.crop_padded(ix0, iy0, ix1, iy1, fill)?;

    let out_w = py_round_usize((cw as f64) * (target_h as f64) / (ch as f64))
        .clamp(WIDTH_MULTIPLE, MAX_CROP_WIDTH);
    let resized = if ch > target_h {
        crop.resize_area(out_w, target_h)?
    } else {
        crop.resize_linear(out_w, target_h)?
    };

    let mut data = Vec::with_capacity(resized.len());
    if is_dark {
        for &px in resized.as_slice() {
            data.push(f32::from(px) / 255.0);
        }
    } else {
        for &px in resized.as_slice() {
            data.push(1.0 - f32::from(px) / 255.0);
        }
    }

    Ok(LineCrop {
        width: out_w,
        height: target_h,
        data,
    })
}

/// Compute the window-1 (`LINE_HEIGHT`) resized width for a line box without
/// materializing the window-1 crop.
///
/// Matches `crops[j].shape[1]` in `pipeline.py` `OrtOCR.recognize`, which is
/// used for width bucketing and mapping CTC timesteps back to page x.
fn window1_crop_width(box_coords: [f32; 4]) -> usize {
    let x0 = f64::from(box_coords[0]);
    let y0 = f64::from(box_coords[1]);
    let x1 = f64::from(box_coords[2]);
    let y1 = f64::from(box_coords[3]);
    let h = (y1 - y0).max(1.0);

    let ix0 = (x0 - PAD_X * h).floor();
    let ix1 = (x1 + PAD_X * h).ceil();
    let iy0 = (y0 - PAD_Y * h).floor();
    let iy1 = (y1 + PAD_Y * h).ceil();

    let cw = (ix1 - ix0).max(1.0);
    let ch = (iy1 - iy0).max(1.0);
    py_round_usize(cw * (LINE_HEIGHT as f64) / ch).clamp(WIDTH_MULTIPLE, MAX_CROP_WIDTH)
}

/// Group line indices into batches of similar width, narrowest first.
///
/// Mirrors `rec_preproc.width_batches`: closes a batch at `max_batch` lines,
/// when the next line exceeds `1.3x` the batch's first line width (with a
/// 64 px floor), or when `(batch_len + 1) * max(w, 64)` exceeds `16 * 640`
/// (`64 * 640` in Python, which peaks above 1 GB).
#[must_use]
pub fn width_batches(widths: &[usize], max_batch: usize) -> Vec<Vec<usize>> {
    let limit = max_batch.max(1);
    let mut order: Vec<usize> = (0..widths.len()).collect();
    order.sort_by_key(|&i| widths.get(i).copied().unwrap_or(0));

    let mut batches: Vec<Vec<usize>> = Vec::new();
    for idx in order {
        let w = widths.get(idx).copied().unwrap_or(0).max(BATCH_MIN_WIDTH);
        let can_append = if let Some(last) = batches.last() {
            let first_idx = last.first().copied().unwrap_or(idx);
            let first_w = widths
                .get(first_idx)
                .copied()
                .unwrap_or(0)
                .max(BATCH_MIN_WIDTH);
            last.len() < limit
                && (w as f64) <= BATCH_MAX_RATIO * (first_w as f64)
                && (last.len() + 1).saturating_mul(w) <= BATCH_MAX_AREA
        } else {
            false
        };
        if can_append {
            if let Some(last) = batches.last_mut() {
                last.push(idx);
            }
        } else {
            batches.push(vec![idx]);
        }
    }
    batches
}

/// Recognize text for detected [`LineBox`] regions on `gray`.
///
/// Thin wrapper around [`recognize_boxes`] that extracts `[x0, y0, x1, y1]`
/// from each [`LineBox`]. If `cancel` is provided, it is polled before each
/// width batch; returning `true` aborts recognition with [`Error::Cancelled`].
///
/// # Errors
///
/// Returns an error if cropping fails, model inference fails, `options.max_batch`
/// is zero, or `cancel` returns `true`.
pub fn recognize(
    runner: &ModelRunner,
    gray: &Gray,
    boxes: &[LineBox],
    options: &RecognizeOptions,
    cancel: Option<&mut dyn FnMut() -> bool>,
) -> Result<Vec<RecognizedLine>> {
    let coords: Vec<[f32; 4]> = boxes.iter().map(LineBox::coords).collect();
    recognize_boxes(runner, gray, &coords, options, cancel)
}

/// Recognize text for a slice of bounding boxes `[x0, y0, x1, y1]` on `gray`.
///
/// Uses Indra Tiny's 96 px (`32 * 3`) tall context window, width-bucketed
/// batching, and [`ModelRunner::run_rec`] (`_35a` + `lengths` + `map.json`).
/// If `cancel` is provided, it is polled before each width batch; returning
/// `true` aborts recognition early with an error.
///
/// # Errors
///
/// Returns an error if cropping fails, model inference fails, `options.max_batch`
/// is zero, or `cancel` returns `true`.
pub fn recognize_boxes(
    runner: &ModelRunner,
    gray: &Gray,
    boxes: &[[f32; 4]],
    options: &RecognizeOptions,
    mut cancel: Option<&mut dyn FnMut() -> bool>,
) -> Result<Vec<RecognizedLine>> {
    if options.max_batch == 0 {
        return Err(Error::InvalidInput(
            "recognize max_batch must be at least 1".to_string(),
        ));
    }
    if boxes.is_empty() {
        return Ok(Vec::new());
    }

    let vocab = Vocab::indra_tiny()?;
    let line_widths: Vec<usize> = boxes.iter().map(|&b| window1_crop_width(b)).collect();
    let batches = width_batches(&line_widths, options.max_batch);
    let mut results: Vec<RecognizedLine> = boxes
        .iter()
        .map(|&box_coords| RecognizedLine {
            box_coords,
            text: String::new(),
            conf: 0.0,
            tokens: Vec::new(),
        })
        .collect();

    for batch_indices in batches {
        if let Some(check_cancel) = cancel.as_deref_mut()
            && check_cancel()
        {
            return Err(Error::Cancelled);
        }

        let batch_len = batch_indices.len();
        // Crop one batch at a time: a dense page has thousands of lines, and a
        // crop takes up to 1.5 MB.
        let mut crops = Vec::with_capacity(batch_len);
        let mut max_w = MIN_BATCH_WIDTH;
        for &j in &batch_indices {
            let box_coords = boxes.get(j).copied().ok_or_else(|| {
                Error::InvalidInput(format!("batch index {j} out of range for lines"))
            })?;
            let dark = is_dark_line(gray, box_coords);
            let crop = crop_line(gray, box_coords, LINE_HEIGHT, REC_WINDOW, Some(dark))?;
            if crop.height != REC_INPUT_HEIGHT {
                return Err(Error::InvalidInput(format!(
                    "expected crop height {REC_INPUT_HEIGHT}, got {}",
                    crop.height
                )));
            }
            max_w = max_w.max(crop.width);
            crops.push(crop);
        }
        let wm = max_w.div_ceil(WIDTH_MULTIPLE) * WIDTH_MULTIPLE;

        let buf_len = batch_len
            .checked_mul(REC_INPUT_HEIGHT)
            .and_then(|v| v.checked_mul(wm))
            .ok_or(Error::LimitExceeded {
                what: "rec batch buffer",
                actual: usize::MAX,
                limit: 64 * 1024 * 1024,
            })?;
        let mut input = vec![0.0_f32; buf_len];
        let mut widths_i32 = Vec::with_capacity(batch_len);

        for (k, crop) in crops.iter().enumerate() {
            let w_i32 = i32::try_from(crop.width).map_err(|_| Error::LimitExceeded {
                what: "rec crop width",
                actual: crop.width,
                limit: MAX_CROP_WIDTH,
            })?;
            widths_i32.push(w_i32);

            for r in 0..REC_INPUT_HEIGHT {
                let src_start = r * crop.width;
                let dst_start = (k * REC_INPUT_HEIGHT + r) * wm;
                if let Some(src_row) = crop.data.get(src_start..src_start + crop.width)
                    && let Some(dst_row) = input.get_mut(dst_start..dst_start + crop.width)
                {
                    dst_row.copy_from_slice(src_row);
                }
            }
        }

        let rec_out = runner.run_rec(&input, batch_len, wm, &widths_i32)?;
        let steps = rec_out.steps;
        let stride = (wm as f64) / (steps.max(1) as f64);

        for (k, &j) in batch_indices.iter().enumerate() {
            let raw_len = rec_out.lengths.get(k).copied().unwrap_or(0);
            let valid_len = usize::try_from(raw_len).unwrap_or(0).min(steps);
            let row_offset = k * steps;

            let mut kept_ids = Vec::new();
            let mut kept_steps = Vec::new();
            let mut prob_sum = 0.0_f64;
            let mut prev_id = -1_i32;

            for t in 0..valid_len {
                let id = rec_out.ids.get(row_offset + t).copied().unwrap_or(0);
                if id != 0 && id != prev_id {
                    kept_ids.push(id);
                    kept_steps.push(t);
                    let prob = rec_out
                        .peak_probs
                        .get(row_offset + t)
                        .copied()
                        .unwrap_or(0.0);
                    prob_sum += f64::from(prob);
                }
                prev_id = id;
            }

            #[expect(
                clippy::cast_possible_truncation,
                reason = "mean probability in [0.0, 1.0] fits cleanly in f32"
            )]
            let conf = if kept_ids.is_empty() {
                0.0_f32
            } else {
                (prob_sum / (kept_ids.len() as f64)) as f32
            };

            let box_coords = boxes.get(j).copied().unwrap_or([0.0; 4]);
            let line_w = line_widths.get(j).copied().unwrap_or(WIDTH_MULTIPLE).max(1);

            let x0 = f64::from(box_coords[0]);
            let y0 = f64::from(box_coords[1]);
            let x1 = f64::from(box_coords[2]);
            let y1 = f64::from(box_coords[3]);
            let h = (y1 - y0).max(1.0);
            let ix0 = (x0 - PAD_X * h).floor();
            let cw = ((x1 + PAD_X * h).ceil() - ix0).max(1.0);
            let scale_x = cw / (line_w as f64);

            if let Some(slot) = results.get_mut(j) {
                slot.conf = conf;
                if conf >= options.min_conf {
                    slot.text = vocab.decode(&kept_ids);
                    slot.tokens = kept_ids
                        .into_iter()
                        .zip(kept_steps)
                        .map(|(id, t)| {
                            #[expect(
                                clippy::cast_possible_truncation,
                                reason = "page x coordinates are bounded by image width and fit in f32"
                            )]
                            let x = (ix0 + ((t as f64) + 0.5) * stride * scale_x) as f32;
                            Token { id, x }
                        })
                        .collect();
                }
            }
        }
    }

    Ok(results)
}

#[expect(
    clippy::cast_possible_truncation,
    reason = "value is clamped to [isize::MIN, isize::MAX] before truncating"
)]
fn trunc_f64_to_isize(v: f64) -> isize {
    let t = v.trunc();
    if t <= isize::MIN as f64 {
        isize::MIN
    } else if t >= isize::MAX as f64 {
        isize::MAX
    } else {
        t as isize
    }
}

#[expect(
    clippy::cast_possible_truncation,
    reason = "non-negative value is clamped to MAX_IMAGE_DIM * 2 before cast"
)]
fn clamp_nonneg_f64_to_usize(v: f64) -> usize {
    if !v.is_finite() || v <= 0.0 {
        0
    } else if v >= (usize::MAX as f64) {
        usize::MAX
    } else {
        v as usize
    }
}

#[expect(
    clippy::cast_possible_truncation,
    reason = "rounded value is clamped to [0, MAX_CROP_WIDTH] before cast"
)]
fn py_round_usize(v: f64) -> usize {
    if !v.is_finite() || v <= 0.0 {
        0
    } else {
        v.round_ties_even().min(MAX_CROP_WIDTH as f64) as usize
    }
}

#[expect(
    clippy::cast_possible_truncation,
    reason = "bounded coordinate fits in i32/isize"
)]
fn floor_f64_to_isize(v: f64) -> Result<isize> {
    let f = v.floor();
    let bound = (MAX_IMAGE_DIM as f64) * 4.0;
    if !f.is_finite() || f < -bound || f > bound {
        return Err(Error::LimitExceeded {
            what: "crop coordinate",
            actual: usize::MAX,
            limit: MAX_IMAGE_DIM,
        });
    }
    Ok(f as isize)
}

#[expect(
    clippy::cast_possible_truncation,
    reason = "bounded coordinate fits in i32/isize"
)]
fn ceil_f64_to_isize(v: f64) -> Result<isize> {
    let c = v.ceil();
    let bound = (MAX_IMAGE_DIM as f64) * 4.0;
    if !c.is_finite() || c < -bound || c > bound {
        return Err(Error::LimitExceeded {
            what: "crop coordinate",
            actual: usize::MAX,
            limit: MAX_IMAGE_DIM,
        });
    }
    Ok(c as isize)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn vocab_loads_and_decodes_commands() {
        let vocab = Vocab::indra_tiny().unwrap();
        assert!(!vocab.chars().is_empty());
        assert_eq!(vocab.space_id(), Some(1));
        assert_eq!(vocab.token(1), Some(" "));
        assert_eq!(vocab.token(0), None);

        // Verify LaTeX command spacing rule: `\alpha` + `x` -> `\alpha x`.
        let small =
            Vocab::from_json(r#"{"blank": 0, "chars": [" ", "\\alpha", "x", "2"]}"#).unwrap();
        assert_eq!(small.decode(&[2, 3]), "\\alpha x");
        assert_eq!(small.decode(&[2, 4]), "\\alpha2");
        assert_eq!(small.decode(&[0, 3, 1, 4]), "x 2");
    }

    #[test]
    fn dark_line_detection_distinguishes_polarities() {
        // Dark text on white paper -> false
        let mut light_bg = Gray::filled(80, 24, 245).unwrap();
        for y in 6..18 {
            let row = light_bg.row_mut(y).unwrap();
            for px in &mut row[10..20] {
                *px = 20;
            }
        }
        assert!(!is_dark_line(&light_bg, [0.0, 0.0, 79.0, 23.0]));

        // White text on dark banner -> true
        let mut dark_bg = Gray::filled(80, 24, 20).unwrap();
        for y in 6..18 {
            let row = dark_bg.row_mut(y).unwrap();
            for px in &mut row[10..20] {
                *px = 240;
            }
        }
        assert!(is_dark_line(&dark_bg, [0.0, 0.0, 79.0, 23.0]));
    }

    #[test]
    fn width_batches_groups_similar_widths_and_respects_area() {
        let widths = [300, 40, 48, 320, 900, 60];
        let batches = width_batches(&widths, 64);
        assert_eq!(batches, vec![vec![1, 2, 5], vec![0, 3], vec![4]]);

        // Area cap: at most two lines of width 4096 per batch (2 * 4096 <= 10,240).
        let wide = vec![4096; 20];
        let wide_batches = width_batches(&wide, 64);
        assert_eq!(wide_batches.len(), 10);
        assert!(wide_batches.iter().all(|batch| batch.len() == 2));
    }
}
