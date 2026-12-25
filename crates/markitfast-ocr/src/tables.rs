// Ported from Datalab's `indra-ocr` 1.3.1 (`table_rel.py`, `table_verify.py`, `order_post.py`, `layout_post.py`).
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

//! Table structure recognition (`tsr_split.onnx`, `tsr_rel.onnx`) and
//! false-table verification (`table_verify.json`).
//!
//! Ports Indra Tiny's word-relation table parser (`table_rel.py`) and logistic
//! false-table classifier (`table_verify.py`). A table block's recognized lines
//! are split into words, described by 33 geometric/ruling features plus 8
//! separator-map features from `tsr_split.onnx`, and clustered into cells, rows,
//! columns, and spanning cells from `tsr_rel.onnx`'s pairwise logits.

use std::collections::{BTreeMap, HashMap};
use std::sync::OnceLock;

use crate::model::{ModelRunner, ORDER_NUM_CLASSES, TSR_REL_FEAT_DIM, table_verify_json};
use crate::raster::Gray;
use crate::recognize::{RecognizedLine, Vocab};
use crate::{Error, Result};

/// Number of base word features (26 word/border features + 7 horizontal-rule features).
pub const N_FEAT_BASE: usize = 33;

/// Number of separator-map features appended from `tsr_split.onnx`.
pub const N_SPLIT: usize = 8;

/// Total number of per-word features fed to `tsr_rel.onnx` (`N_FEAT_BASE + N_SPLIT`).
pub const N_FEAT: usize = N_FEAT_BASE + N_SPLIT;

/// Word-ID hash bucket count from Indra Tiny's `tsr_rel.onnx` metadata (`n_vocab`).
pub const TSR_REL_VOCAB_SIZE: usize = 4096;

/// Target text line height in pixels for `tsr_split.onnx`.
const SPLIT_TEXT_PX: f64 = 12.0;

/// Maximum side length of the resized crop fed to `tsr_split.onnx`.
const SPLIT_MAX_SIDE: f64 = 1024.0;

/// Most words given to the table model, whose memory grows with their square.
/// Larger tables are laid out from their line positions instead.
const MAX_TABLE_WORDS: usize = 1200;

/// Pad `tsr_split.onnx` inputs to a multiple of this many pixels.
const SPLIT_PAD_TO: usize = 32;

/// Downsampling stride of `tsr_split.onnx` output maps relative to its input.
const SPLIT_STRIDE: usize = 2;

const SAME_CELL: usize = 0;
const SAME_ROW: usize = 1;
const SAME_COL: usize = 2;
const TAG_HEAD: usize = 0;
const TAG_OUT: usize = 1;

static OCR_VERIFIER: OnceLock<std::result::Result<TableVerifier, String>> = OnceLock::new();
static LAYER_VERIFIER: OnceLock<std::result::Result<Option<TableVerifier>, String>> =
    OnceLock::new();

/// Strategy for determining multi-column and multi-row cell spans in [`decode_table`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ColSpanMode {
    /// Geometric overlap: a cell spans every row/column band it covers by > 50%.
    Geo,
    /// Relational column spans (contiguous positive mean `same_col` logits),
    /// geometric row spans.
    Rel,
    /// Relational column spans and relational row spans (Indra Tiny default from `meta.json`).
    #[default]
    Rel2,
}

/// Configuration for [`read_table`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct TableOptions {
    /// Mirror horizontally before feature extraction for right-to-left pages.
    pub mirror: bool,
    /// Span decoding mode (`Rel2` matches Indra Tiny `meta.json`).
    pub col_spans: ColSpanMode,
}

/// A single word extracted from a table block's [`RecognizedLine`] tokens.
#[derive(Debug, Clone, PartialEq)]
pub struct TableWord {
    /// Word bounding box `[x0, y0, x1, y1]` in page pixels.
    pub box_coords: [f32; 4],
    /// Decoded word text (trimmed).
    pub text: String,
    /// Index of the source line within the table block.
    pub line: usize,
    /// Zero-based word index within its line.
    pub pos: usize,
    /// Total number of words in its line.
    pub line_words: usize,
}

/// Output probability maps from `tsr_split.onnx` for one table region.
#[derive(Debug, Clone, PartialEq)]
pub struct SplitMaps {
    /// Map height (`ceil(resized_h / 2)`).
    pub height: usize,
    /// Map width (`ceil(resized_w / 2)`).
    pub width: usize,
    /// Row-separator probability map `[height * width]`.
    pub row_sep: Vec<f32>,
    /// Column-separator probability map `[height * width]`.
    pub col_sep: Vec<f32>,
    /// Header probability map `[height * width]`.
    pub header: Vec<f32>,
    /// Scale factor from page pixels to map pixels (`s / 2.0`).
    pub scale: f32,
    /// Crop origin `(x0, y0)` in page pixels.
    pub origin: [f32; 2],
}

/// A single decoded cell in a [`TableResult`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TableCell {
    /// Zero-based top row index.
    pub row: usize,
    /// Zero-based leftmost column index.
    pub col: usize,
    /// Number of rows spanned (`>= 1`).
    pub rowspan: usize,
    /// Number of columns spanned (`>= 1`).
    pub colspan: usize,
    /// Whether this cell belongs to the table header (`row < num_header_rows`).
    pub is_header: bool,
    /// Joined cell text with trailing leader dots stripped.
    pub text: String,
    /// Indices into the input word list belonging to this cell.
    pub word_indices: Vec<usize>,
}

/// Decoded table structure and rendered HTML produced by [`read_table`] or [`decode_table`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TableResult {
    /// Total number of rows in the table grid.
    pub num_rows: usize,
    /// Total number of columns in the table grid.
    pub num_cols: usize,
    /// Number of leading header rows (`<th>`).
    pub num_header_rows: usize,
    /// Non-empty occupied cells sorted by `(row, col)`.
    pub cells: Vec<TableCell>,
    /// Text of words tagged as outside the table (emitted before `<table>` in [`Self::html`]).
    pub outside_text: String,
    /// Rendered HTML table (matching Indra's `table_html` format).
    pub html: String,
}

/// A single cell parsed from an HTML `<table>` string.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedHtmlCell {
    /// Zero-based row index.
    pub row: usize,
    /// Zero-based column index (accounting for prior rowspans and colspans).
    pub col: usize,
    /// Row span (`>= 1`).
    pub rowspan: usize,
    /// Column span (`>= 1`).
    pub colspan: usize,
    /// Whether the cell used `<th>` rather than `<td>`.
    pub is_header: bool,
    /// Unescaped, trimmed text inside the cell.
    pub text: String,
}

/// Split recognized table lines into individual [`TableWord`]s at space tokens.
///
/// Mirrors `table_rel.words_of`.
#[must_use]
pub fn words_of(lines: &[RecognizedLine], vocab: &Vocab) -> Vec<TableWord> {
    let space_id = vocab.space_id();
    let mut out = Vec::new();

    for (li, line) in lines.iter().enumerate() {
        let bx = line.box_coords;
        let h = f64::from(bx[3] - bx[1]).max(1.0);
        let mut runs: Vec<Vec<(i32, f32)>> = Vec::new();
        let mut cur: Vec<(i32, f32)> = Vec::new();

        for tk in &line.tokens {
            if space_id.is_some_and(|sp| tk.id == sp) {
                if !cur.is_empty() {
                    runs.push(std::mem::take(&mut cur));
                }
            } else {
                cur.push((tk.id, tk.x));
            }
        }
        if !cur.is_empty() {
            runs.push(cur);
        }

        let mut line_words = Vec::new();
        for run in runs {
            let ids: Vec<i32> = run.iter().map(|&(id, _)| id).collect();
            let text = vocab.decode(&ids).trim().to_string();
            if text.is_empty() {
                continue;
            }
            let mut min_x = f64::INFINITY;
            let mut max_x = f64::NEG_INFINITY;
            for &(_, x) in &run {
                let xf = f64::from(x);
                if xf < min_x {
                    min_x = xf;
                }
                if xf > max_x {
                    max_x = xf;
                }
            }
            let mut x0 = f64::from(bx[0]).max(min_x - 0.35 * h);
            let mut x1 = f64::from(bx[2]).min(max_x + 0.35 * h);
            if x1 <= x0 {
                x0 = min_x - 0.3 * h;
                x1 = max_x + 0.3 * h;
            }
            #[expect(
                clippy::cast_possible_truncation,
                reason = "word coordinates are page pixel coordinates fitting in f32"
            )]
            let wbox = [x0 as f32, bx[1], x1 as f32, bx[3]];
            line_words.push(TableWord {
                box_coords: wbox,
                text,
                line: li,
                pos: 0,
                line_words: 0,
            });
        }

        let n_words = line_words.len();
        for (k, w) in line_words.iter_mut().enumerate() {
            w.pos = k;
            w.line_words = n_words;
        }
        out.extend(line_words);
    }

    out
}

/// Compute hashed word IDs in `[1, n_vocab)` for `tsr_rel.onnx`'s `wid` input.
///
/// Mirrors `table_rel.word_ids`: NFKC-normalizes and lowercases each word,
/// replaces digits with `'0'`, returns `0` if any letter is non-Latin, and
/// otherwise returns `crc32(utf8) % (n_vocab - 1) + 1`.
#[must_use]
pub fn word_ids(texts: &[&str], n_vocab: usize) -> Vec<i32> {
    let mut out = vec![0_i32; texts.len()];
    if n_vocab <= 1 {
        return out;
    }
    let buckets = u32::try_from(n_vocab - 1).unwrap_or(u32::MAX);

    for (dst, &raw) in out.iter_mut().zip(texts.iter()) {
        let norm = nfkc_compat(raw).to_lowercase();
        let mut s = String::with_capacity(norm.len());
        let mut non_latin = false;
        for ch in norm.chars() {
            if ch.is_alphabetic() && !is_latin_letter(ch) {
                non_latin = true;
                break;
            }
            if is_unicode_digit(ch) {
                s.push('0');
            } else {
                s.push(ch);
            }
        }
        if non_latin {
            continue;
        }
        let hash = crc32_ieee(s.as_bytes());
        let id = (hash % buckets) + 1;
        *dst = i32::try_from(id).unwrap_or(0);
    }
    out
}

/// Compute the `[N, N_FEAT_BASE]` (33-column) float32 word feature matrix.
///
/// Mirrors `table_rel.word_features`.
#[must_use]
pub fn word_features(words: &[TableWord], gray: &Gray, bbox: [f32; 4]) -> Vec<f32> {
    let n = words.len();
    let mut f = vec![0.0_f32; n * N_FEAT_BASE];
    if n == 0 {
        return f;
    }

    let mut heights_raw = Vec::with_capacity(n);
    let mut hs = Vec::with_capacity(n);
    for w in words {
        let dh = w.box_coords[3] - w.box_coords[1];
        heights_raw.push(dh);
        hs.push(dh.max(1.0));
    }
    let hm_raw = median_f32(&heights_raw);
    let hm = if hm_raw.abs() < 1e-6 { 1.0 } else { hm_raw };

    let tx0 = bbox[0];
    let ty0 = bbox[1];
    let tx1 = bbox[2];
    let ty1 = bbox[3];
    let tw = (tx1 - tx0).max(1.0);
    let th = (ty1 - ty0).max(1.0);

    let mut by_line: BTreeMap<usize, Vec<usize>> = BTreeMap::new();
    for (i, w) in words.iter().enumerate() {
        by_line.entry(w.line).or_default().push(i);
        let Some(row) = f.get_mut(i * N_FEAT_BASE..(i + 1) * N_FEAT_BASE) else {
            continue;
        };
        let x0 = w.box_coords[0];
        let y0 = w.box_coords[1];
        let x1 = w.box_coords[2];
        let y1 = w.box_coords[3];
        let h = hs.get(i).copied().unwrap_or(1.0);

        set_f32(row, 0, (x0 - tx0) / tw);
        set_f32(row, 1, (y0 - ty0) / th);
        set_f32(row, 2, (x1 - tx0) / tw);
        set_f32(row, 3, (y1 - ty0) / th);
        set_f32(row, 4, (x0 - tx0) / hm / 50.0);
        set_f32(row, 5, (y0 - ty0) / hm / 50.0);
        set_f32(row, 6, (x1 - x0) / hm / 20.0);
        set_f32(row, 7, h / hm);

        let char_len = w.text.chars().count();
        set_f32(row, 8, (char_len as f32).ln_1p() / 4.0);

        let tf = text_class_features(&w.text);
        set_f32(row, 9, tf[0]);
        set_f32(row, 10, tf[1]);
        set_f32(row, 11, tf[2]);
        set_f32(row, 12, tf[3]);
        set_f32(row, 13, tf[4]);
        set_f32(row, 25, tf[5]);

        let first_digit = w.text.chars().next().is_some_and(is_unicode_digit);
        set_f32(row, 14, if first_digit { 1.0 } else { 0.0 });
        set_f32(row, 15, if w.text.ends_with(':') { 1.0 } else { 0.0 });
        let denom = w.line_words.saturating_sub(1).max(1) as f32;
        set_f32(row, 16, (w.pos as f32) / denom);
        set_f32(row, 17, if w.pos == 0 { 1.0 } else { 0.0 });
        set_f32(row, 18, if w.pos + 1 == w.line_words { 1.0 } else { 0.0 });
    }

    for line in by_line.values() {
        for (k, &i) in line.iter().enumerate() {
            let h = hs.get(i).copied().unwrap_or(1.0);
            let bx = words.get(i).map_or([0.0; 4], |w| w.box_coords);
            let left_gap = if k > 0 {
                let prev_idx = line.get(k - 1).copied().unwrap_or(i);
                let prev_x1 = words.get(prev_idx).map_or(bx[0], |w| w.box_coords[2]);
                ((bx[0] - prev_x1) / h).min(10.0) / 10.0
            } else {
                1.0
            };
            let right_gap = if k + 1 < line.len() {
                let next_idx = line.get(k + 1).copied().unwrap_or(i);
                let next_x0 = words.get(next_idx).map_or(bx[2], |w| w.box_coords[0]);
                ((next_x0 - bx[2]) / h).min(10.0) / 10.0
            } else {
                1.0
            };
            if let Some(slot) = f.get_mut(i * N_FEAT_BASE + 19) {
                *slot = left_gap;
            }
            if let Some(slot) = f.get_mut(i * N_FEAT_BASE + 20) {
                *slot = right_gap;
            }
        }
    }

    // Ink strips and horizontal rules in the table crop.
    let img_h = gray.height();
    let img_w = gray.width();
    let margin = hs.iter().copied().fold(0.0_f32, f32::max);
    let ox = trunc_clamp_usize(f64::from(tx0 - margin), img_w);
    let oy = trunc_clamp_usize(f64::from(ty0 - margin), img_h);
    let ex = ceil_clamp_usize(f64::from(tx1 + margin), img_w);
    let ey = ceil_clamp_usize(f64::from(ty1 + margin), img_h);

    if ex > ox && ey > oy {
        let rw = ex - ox;
        let rh = ey - oy;
        let mut ink_data = Vec::with_capacity(rw * rh);
        for y in oy..ey {
            if let Some(row) = gray.row(y)
                && let Some(slice) = row.get(ox..ex)
            {
                for &px in slice {
                    ink_data.push(u8::from(px < 128));
                }
            }
        }
        if let Ok(ink_gray) = Gray::new(rw, rh, ink_data)
            && let Ok(ii) = ink_gray.integral()
        {
            let ox_f = ox as f32;
            let oy_f = oy as f32;

            let strip = |a0: f32, b0: f32, a1: f32, b1: f32| -> f32 {
                let c0 = floor_clamp_usize(f64::from(a0 - ox_f), rw);
                let r0 = floor_clamp_usize(f64::from(b0 - oy_f), rh);
                let c1 = ceil_clamp_usize(f64::from(a1 - ox_f), rw);
                let r1 = ceil_clamp_usize(f64::from(b1 - oy_f), rh);
                if c1 <= c0 || r1 <= r0 {
                    return 0.0;
                }
                let area = (c1 - c0) * (r1 - r0);
                let tot = ii.sum_rect(c0, r0, c1, r1);
                (tot as f32) / (area.max(1) as f32)
            };

            for (i, w) in words.iter().enumerate() {
                let x0 = w.box_coords[0];
                let y0 = w.box_coords[1];
                let x1 = w.box_coords[2];
                let y1 = w.box_coords[3];
                let h = hs.get(i).copied().unwrap_or(1.0);
                let base = i * N_FEAT_BASE;

                if let Some(row) = f.get_mut(base..base + N_FEAT_BASE) {
                    set_f32(row, 21, strip(x0, y0 - 0.45 * h, x1, y0 - 0.1 * h));
                    set_f32(row, 22, strip(x0, y1 + 0.1 * h, x1, y1 + 0.45 * h));
                    set_f32(row, 23, strip(x0 - 0.5 * h, y0, x0 - 0.1 * h, y1));
                    set_f32(row, 24, strip(x1 + 0.1 * h, y0, x1 + 0.5 * h, y1));
                    set_f32(row, 32, 1.0);

                    // Below (k = 0) and above (k = 1) horizontal rules.
                    let bands = [(y1 + 0.05 * h, y1 + 0.8 * h), (y0 - 0.8 * h, y0 - 0.05 * h)];
                    for (k, (lo, hi)) in bands.into_iter().enumerate() {
                        if let Some((rl, rr)) =
                            find_horizontal_rule(&ink_gray, ox, oy, x0, x1, lo, hi)
                        {
                            set_f32(row, 26 + 3 * k, 1.0);
                            set_f32(row, 27 + 3 * k, ((x0 - rl) / tw).min(1.0));
                            set_f32(row, 28 + 3 * k, ((rr - x1) / tw).min(1.0));
                        }
                    }
                }
            }
        }
    }

    f
}

/// Run `tsr_split.onnx` on the table crop around `bbox` to produce row/column
/// separator and header probability maps.
///
/// Mirrors `table_rel.split_maps`. Returns `Ok(None)` if the crop is empty or
/// smaller than 16 px after scaling.
///
/// # Errors
///
/// Returns an error if resizing or model inference fails.
pub fn split_maps(
    runner: &ModelRunner,
    gray: &Gray,
    bbox: [f32; 4],
    line_h: f32,
) -> Result<Option<SplitMaps>> {
    let img_h = gray.height();
    let img_w = gray.width();
    let m = 1.5 * f64::from(line_h);

    let x0 = trunc_clamp_usize(f64::from(bbox[0]) - m, img_w);
    let y0 = trunc_clamp_usize(f64::from(bbox[1]) - m, img_h);
    let x1 = ceil_clamp_usize(f64::from(bbox[2]) + m, img_w);
    let y1 = ceil_clamp_usize(f64::from(bbox[3]) + m, img_h);

    if x1 <= x0 || y1 <= y0 {
        return Ok(None);
    }

    let crop = gray.crop(x0, y0, x1, y1)?;
    let ch = crop.height();
    let cw = crop.width();
    let max_side = ch.max(cw) as f64;

    let mut s = SPLIT_TEXT_PX / f64::from(line_h).max(1.0);
    if max_side * s > SPLIT_MAX_SIDE {
        s = SPLIT_MAX_SIDE / max_side;
    }

    let nh = py_round_usize((ch as f64) * s).max(1);
    let nw = py_round_usize((cw as f64) * s).max(1);
    if nh.min(nw) < 16 {
        return Ok(None);
    }

    let small = if s < 1.0 {
        crop.resize_area(nw, nh)?
    } else {
        crop.resize_linear(nw, nh)?
    };

    let ph = nh.div_ceil(SPLIT_PAD_TO) * SPLIT_PAD_TO;
    let pw = nw.div_ceil(SPLIT_PAD_TO) * SPLIT_PAD_TO;
    let mut x = vec![0.0_f32; ph * pw];
    for r in 0..nh {
        if let Some(src_row) = small.row(r)
            && let Some(dst_row) = x.get_mut(r * pw..r * pw + nw)
        {
            for (dst, &px) in dst_row.iter_mut().zip(src_row.iter()) {
                *dst = 1.0 - f32::from(px) / 255.0;
            }
        }
    }

    let out = runner.run_tsr_split(&x, ph, pw)?;
    let vh = nh.div_ceil(SPLIT_STRIDE).min(out.height);
    let vw = nw.div_ceil(SPLIT_STRIDE).min(out.width);
    let plane_in = out.height * out.width;
    let plane_out = vh * vw;

    let mut row_sep = vec![0.0_f32; plane_out];
    let mut col_sep = vec![0.0_f32; plane_out];
    let mut header = vec![0.0_f32; plane_out];

    let dsts = [&mut row_sep, &mut col_sep, &mut header];
    for (ch_idx, dst_plane) in dsts.into_iter().enumerate() {
        let ch_off = ch_idx * plane_in;
        for r in 0..vh {
            let src_start = ch_off + r * out.width;
            let dst_start = r * vw;
            if let Some(src_row) = out.data.get(src_start..src_start + vw)
                && let Some(dst_row) = dst_plane.get_mut(dst_start..dst_start + vw)
            {
                for (dst, &logit) in dst_row.iter_mut().zip(src_row.iter()) {
                    *dst = sigmoid_f32(logit);
                }
            }
        }
    }

    #[expect(
        clippy::cast_possible_truncation,
        reason = "scale and crop origin fit cleanly in f32"
    )]
    let scale = (s / (SPLIT_STRIDE as f64)) as f32;

    Ok(Some(SplitMaps {
        height: vh,
        width: vw,
        row_sep,
        col_sep,
        header,
        scale,
        origin: [x0 as f32, y0 as f32],
    }))
}

/// Compute the `[N, N_SPLIT]` (8-column) separator features from [`SplitMaps`].
///
/// Mirrors `table_rel.split_features`. Returns all zeros when `maps` is `None`.
#[must_use]
pub fn split_features(boxes: &[[f32; 4]], maps: Option<&SplitMaps>) -> Vec<f32> {
    let n = boxes.len();
    let mut f = vec![0.0_f32; n * N_SPLIT];
    let Some(maps) = maps else {
        return f;
    };
    if n == 0 || maps.height == 0 || maps.width == 0 {
        return f;
    }

    let s = maps.scale;
    let ox = maps.origin[0];
    let oy = maps.origin[1];

    let mut x0 = Vec::with_capacity(n);
    let mut x1 = Vec::with_capacity(n);
    let mut y0 = Vec::with_capacity(n);
    let mut y1 = Vec::with_capacity(n);
    let mut h = Vec::with_capacity(n);

    for bx in boxes {
        let mx0 = (bx[0] - ox) * s;
        let mx1 = (bx[2] - ox) * s;
        let my0 = (bx[1] - oy) * s;
        let my1 = (bx[3] - oy) * s;
        x0.push(mx0);
        x1.push(mx1);
        y0.push(my0);
        y1.push(my1);
        h.push((my1 - my0).max(1.0));
    }

    // Transpose col_sep from [H, W] to [W, H] so band_max queries column strips identically to Python's `pc.T`.
    let pc_t = transpose_f32(&maps.col_sep, maps.height, maps.width);

    let r_cs = row_prefix_sums(&maps.row_sep, maps.height, maps.width);
    let c_cs = row_prefix_sums(&pc_t, maps.width, maps.height);
    let h_cs = row_prefix_sums(&maps.header, maps.height, maps.width);

    for i in 0..n {
        let bx0 = x0.get(i).copied().unwrap_or(0.0);
        let bx1 = x1.get(i).copied().unwrap_or(0.0);
        let by0 = y0.get(i).copied().unwrap_or(0.0);
        let by1 = y1.get(i).copied().unwrap_or(0.0);
        let bh = h.get(i).copied().unwrap_or(1.0);

        let base = i * N_SPLIT;
        if let Some(row) = f.get_mut(base..base + N_SPLIT) {
            set_f32(
                row,
                0,
                band_max(
                    &r_cs,
                    maps.height,
                    maps.width,
                    by1 - 0.1 * bh,
                    by1 + 0.8 * bh,
                    bx0,
                    bx1,
                ),
            );
            set_f32(
                row,
                1,
                band_max(
                    &r_cs,
                    maps.height,
                    maps.width,
                    by0 - 0.8 * bh,
                    by0 + 0.1 * bh,
                    bx0,
                    bx1,
                ),
            );
            set_f32(
                row,
                2,
                band_max(
                    &c_cs,
                    maps.width,
                    maps.height,
                    bx0 - 2.0 * bh,
                    bx0 + 0.1 * bh,
                    by0,
                    by1,
                ),
            );
            set_f32(
                row,
                3,
                band_max(
                    &c_cs,
                    maps.width,
                    maps.height,
                    bx1 - 0.1 * bh,
                    bx1 + 2.0 * bh,
                    by0,
                    by1,
                ),
            );
            set_f32(
                row,
                4,
                band_max(
                    &r_cs,
                    maps.height,
                    maps.width,
                    by0 + 0.3 * bh,
                    by1 - 0.3 * bh,
                    bx0,
                    bx1,
                ),
            );
            set_f32(
                row,
                5,
                band_max(
                    &c_cs,
                    maps.width,
                    maps.height,
                    bx0 + 0.2 * bh,
                    bx1 - 0.2 * bh,
                    by0,
                    by1,
                ),
            );
            set_f32(
                row,
                6,
                band_max(&h_cs, maps.height, maps.width, by0, by1, bx0, bx1),
            );
            set_f32(row, 7, 1.0);
        }
    }

    f
}

/// Normalize word boxes `[N, 4]` into median line heights relative to the top-left corner.
///
/// Mirrors `table_rel.norm_boxes`.
#[must_use]
pub fn norm_boxes(boxes: &[[f32; 4]]) -> Vec<f32> {
    let n = boxes.len();
    if n == 0 {
        return Vec::new();
    }
    let heights: Vec<f32> = boxes.iter().map(|b| b[3] - b[1]).collect();
    let hm = median_f32(&heights).max(1.0);
    let min_x = boxes.iter().map(|b| b[0]).fold(f32::INFINITY, f32::min);
    let min_y = boxes.iter().map(|b| b[1]).fold(f32::INFINITY, f32::min);

    let mut out = Vec::with_capacity(n * 4);
    for b in boxes {
        out.push((b[0] - min_x) / hm);
        out.push((b[1] - min_y) / hm);
        out.push((b[2] - min_x) / hm);
        out.push((b[3] - min_y) / hm);
    }
    out
}

/// Decode `tsr_rel.onnx` logits (`pair` `[3, N, N]`, `tags` `[N, 2]`) into a
/// structured [`TableResult`] with cells, spans, header count, and HTML.
///
/// Mirrors `table_rel.decode` + `table_rel.table_html`. Returns `None` if fewer
/// than 2 words remain inside the table or if the decoded grid has `< 2` rows
/// and `< 2` columns.
#[must_use]
pub fn decode_table(
    pair: &[f32],
    tags: &[f32],
    boxes: &[[f32; 4]],
    col_spans: ColSpanMode,
    words: &[TableWord],
) -> Option<TableResult> {
    let n = boxes.len();
    if n == 0 || words.len() != n || pair.len() < 3 * n * n || tags.len() < 2 * n {
        return None;
    }

    let mut outside = Vec::new();
    let mut keep = Vec::new();
    for i in 0..n {
        let out_logit = tags.get(i * 2 + TAG_OUT).copied().unwrap_or(0.0);
        if out_logit > 0.0 {
            outside.push(i);
        } else {
            keep.push(i);
        }
    }
    if keep.len() < 2 {
        return None;
    }

    // Cluster kept words into cells using SAME_CELL logits.
    let kn = keep.len();
    let mut cell_sub = vec![0.0_f32; kn * kn];
    for (ri, &wi) in keep.iter().enumerate() {
        for (ci, &wj) in keep.iter().enumerate() {
            let v = pair
                .get(SAME_CELL * n * n + wi * n + wj)
                .copied()
                .unwrap_or(0.0);
            if let Some(slot) = cell_sub.get_mut(ri * kn + ci) {
                *slot = v;
            }
        }
    }
    let cells: Vec<Vec<usize>> = cluster_sparse(&cell_sub, kn)
        .into_iter()
        .map(|g| {
            g.into_iter()
                .filter_map(|k| keep.get(k).copied())
                .collect::<Vec<_>>()
        })
        .collect();
    let m = cells.len();
    if m == 0 {
        return None;
    }

    // Cell bounding boxes.
    let mut cb = Vec::with_capacity(m);
    for cell in &cells {
        let mut x0 = f32::INFINITY;
        let mut y0 = f32::INFINITY;
        let mut x1 = f32::NEG_INFINITY;
        let mut y1 = f32::NEG_INFINITY;
        for &wi in cell {
            if let Some(b) = boxes.get(wi) {
                x0 = x0.min(b[0]);
                y0 = y0.min(b[1]);
                x1 = x1.max(b[2]);
                y1 = y1.max(b[3]);
            }
        }
        cb.push([x0, y0, x1, y1]);
    }

    // Cluster cells into rows and columns.
    let same_row_plane = pair.get(SAME_ROW * n * n..(SAME_ROW + 1) * n * n)?;
    let same_col_plane = pair.get(SAME_COL * n * n..(SAME_COL + 1) * n * n)?;
    let row_ml = mean_logit(same_row_plane, n, &cells);
    let col_ml = mean_logit(same_col_plane, n, &cells);

    let mut rows = cluster_sparse(&row_ml, m);
    rows.sort_by(|a, b| {
        let ma = median_group_center(&cb, a, true);
        let mb = median_group_center(&cb, b, true);
        ma.total_cmp(&mb)
    });

    let mut cols = cluster_sparse(&col_ml, m);
    cols.sort_by(|a, b| {
        let ma = median_group_center(&cb, a, false);
        let mb = median_group_center(&cb, b, false);
        ma.total_cmp(&mb)
    });

    let n_rows = rows.len();
    let n_cols = cols.len();
    if n_rows < 2 && n_cols < 2 {
        return None;
    }

    let rband: Vec<(f32, f32)> = rows
        .iter()
        .map(|g| {
            let y0s: Vec<f32> = g.iter().filter_map(|&c| cb.get(c).map(|b| b[1])).collect();
            let y1s: Vec<f32> = g.iter().filter_map(|&c| cb.get(c).map(|b| b[3])).collect();
            (median_f32(&y0s), median_f32(&y1s))
        })
        .collect();
    let cband: Vec<(f32, f32)> = cols
        .iter()
        .map(|g| {
            let x0s: Vec<f32> = g.iter().filter_map(|&c| cb.get(c).map(|b| b[0])).collect();
            let x1s: Vec<f32> = g.iter().filter_map(|&c| cb.get(c).map(|b| b[2])).collect();
            (median_f32(&x0s), median_f32(&x1s))
        })
        .collect();

    let mut row_of = vec![0usize; m];
    for (r, g) in rows.iter().enumerate() {
        for &c in g {
            if let Some(slot) = row_of.get_mut(c) {
                *slot = r;
            }
        }
    }
    let mut col_of = vec![0usize; m];
    for (k, g) in cols.iter().enumerate() {
        for &c in g {
            if let Some(slot) = col_of.get_mut(c) {
                *slot = k;
            }
        }
    }

    let pc = match col_spans {
        ColSpanMode::Rel | ColSpanMode::Rel2 => Some(positive_group_matrix(&col_ml, m, &cols)),
        ColSpanMode::Geo => None,
    };
    let pr = match col_spans {
        ColSpanMode::Rel2 => Some(positive_group_matrix(&row_ml, m, &rows)),
        ColSpanMode::Geo | ColSpanMode::Rel => None,
    };

    let mut spans: Vec<(usize, usize, usize, usize, Vec<usize>)> = Vec::with_capacity(m);
    for c in 0..m {
        let own_r = row_of.get(c).copied().unwrap_or(0);
        let own_c = col_of.get(c).copied().unwrap_or(0);
        let cell_box = cb.get(c).copied().unwrap_or([0.0; 4]);

        let (r0, r1) = if let Some(ref pr_mat) = pr {
            rel_span(pr_mat, c, n_rows, own_r)
        } else {
            geo_span(cell_box[1], cell_box[3], &rband, own_r)
        };
        let (c0, c1) = if let Some(ref pc_mat) = pc {
            rel_span(pc_mat, c, n_cols, own_c)
        } else {
            geo_span(cell_box[0], cell_box[2], &cband, own_c)
        };
        let ws = cells.get(c).cloned().unwrap_or_default();
        spans.push((r0, r1, c0, c1, ws));
    }

    // Header row detection.
    let mut head = vec![0.0_f64; n_rows];
    for &(r0, _, _, _, ref ws) in &spans {
        if !ws.is_empty() {
            let sum: f64 = ws
                .iter()
                .map(|&wi| f64::from(tags.get(wi * 2 + TAG_HEAD).copied().unwrap_or(0.0)))
                .sum();
            let mean = sum / (ws.len() as f64);
            if let Some(slot) = head.get_mut(r0)
                && mean > *slot
            {
                *slot = mean;
            }
        }
    }
    let mut n_head = 0usize;
    while n_head + 1 < n_rows && head.get(n_head).copied().unwrap_or(0.0) > 0.0 {
        n_head += 1;
    }

    // Body section-row expansion (lone non-first-column alphabetic cell in a >= 3-column table).
    let mut in_row: Vec<Vec<usize>> = vec![Vec::new(); n_rows];
    for (k, &(r0, r1, _, _, _)) in spans.iter().enumerate() {
        for r in r0..=r1 {
            if let Some(list) = in_row.get_mut(r) {
                list.push(k);
            }
        }
    }
    for (r, ks) in in_row.iter().enumerate() {
        if r < n_head || ks.len() != 1 || n_cols < 3 {
            continue;
        }
        let k = ks.first().copied().unwrap_or(0);
        if let Some(entry) = spans.get_mut(k) {
            let (r0, r1, c0, _, ref ws) = *entry;
            let has_alpha = ws.iter().any(|&wi| {
                words
                    .get(wi)
                    .is_some_and(|w| w.text.chars().any(char::is_alphabetic))
            });
            if r0 == r1 && c0 > 0 && has_alpha {
                entry.2 = 0;
                entry.3 = n_cols - 1;
            }
        }
    }

    // Build occupancy grid & resolve overlapping spans (exact mirror of table_rel.table_html).
    let mut occ = vec![-1_i32; n_rows * n_cols];
    struct AnchorCell {
        pos: (usize, usize),
        span: (usize, usize),
        words: Vec<usize>,
    }
    let mut anchors: HashMap<usize, AnchorCell> = HashMap::new();

    for (k, (r0, mut r1, c0, mut c1, ws)) in spans.into_iter().enumerate() {
        let mut overlaps = false;
        for r in r0..=r1 {
            for c in c0..=c1 {
                if occ.get(r * n_cols + c).copied().unwrap_or(-1) >= 0 {
                    overlaps = true;
                    break;
                }
            }
            if overlaps {
                break;
            }
        }
        if overlaps {
            r1 = r0;
            c1 = c0;
            let existing = occ.get(r0 * n_cols + c0).copied().unwrap_or(-1);
            if existing >= 0 {
                if let Ok(k0) = usize::try_from(existing)
                    && let Some(anchor) = anchors.get_mut(&k0)
                {
                    anchor.words.extend(ws);
                }
                continue;
            }
        }
        let k_i32 = i32::try_from(k).unwrap_or(i32::MAX);
        for r in r0..=r1 {
            for c in c0..=c1 {
                if let Some(slot) = occ.get_mut(r * n_cols + c) {
                    *slot = k_i32;
                }
            }
        }
        anchors.insert(
            k,
            AnchorCell {
                pos: (r0, c0),
                span: (r1 - r0 + 1, c1 - c0 + 1),
                words: ws,
            },
        );
    }

    let mut by_slot: HashMap<(usize, usize), AnchorCell> = HashMap::with_capacity(anchors.len());
    for (_, anchor) in anchors {
        by_slot.insert(anchor.pos, anchor);
    }

    let mut out_cells = Vec::new();
    let mut html_lines = Vec::with_capacity(n_rows + 2);
    html_lines.push("<table>".to_string());

    for r in 0..n_rows {
        let is_header = r < n_head;
        let tag = if is_header { "th" } else { "td" };
        let mut row_html = String::from("<tr>");
        for c in 0..n_cols {
            if let Some(anchor) = by_slot.get(&(r, c)) {
                let (rs, cs) = anchor.span;
                let ws = &anchor.words;
                let text = join_cell_words(ws, words);
                let escaped = escape_html_text(&text);
                row_html.push('<');
                row_html.push_str(tag);
                if rs > 1 {
                    row_html.push_str(&format!(" rowspan=\"{rs}\""));
                }
                if cs > 1 {
                    row_html.push_str(&format!(" colspan=\"{cs}\""));
                }
                row_html.push('>');
                row_html.push_str(&escaped);
                row_html.push_str("</");
                row_html.push_str(tag);
                row_html.push('>');

                out_cells.push(TableCell {
                    row: r,
                    col: c,
                    rowspan: rs,
                    colspan: cs,
                    is_header,
                    text,
                    word_indices: ws.clone(),
                });
            } else if occ.get(r * n_cols + c).copied().unwrap_or(-1) < 0 {
                row_html.push('<');
                row_html.push_str(tag);
                row_html.push_str("></");
                row_html.push_str(tag);
                row_html.push('>');
            }
        }
        row_html.push_str("</tr>");
        html_lines.push(row_html);
    }
    html_lines.push("</table>".to_string());

    let outside_text = if outside.is_empty() {
        String::new()
    } else {
        join_cell_words(&outside, words)
    };
    let table_body = html_lines.join("\n");
    let html = if outside_text.is_empty() {
        table_body
    } else {
        format!("{outside_text}\n\n{table_body}")
    };

    Some(TableResult {
        num_rows: n_rows,
        num_cols: n_cols,
        num_header_rows: n_head,
        cells: out_cells,
        outside_text,
        html,
    })
}

/// Run the full table-structure pipeline (`tsr_split.onnx` + `tsr_rel.onnx`) on
/// one table block's recognized lines.
///
/// Mirrors `table_rel.read_table`. Returns `Ok(None)` if fewer than 2 words are
/// present or the decoded structure is degenerate (`< 2` rows and `< 2` cols).
///
/// # Errors
///
/// Returns [`Error::Cancelled`] if `cancel` returns `true`, or propagates any
/// raster or model inference error.
pub fn read_table(
    runner: &ModelRunner,
    gray: &Gray,
    lines: &[RecognizedLine],
    options: &TableOptions,
    mut cancel: Option<&mut dyn FnMut() -> bool>,
) -> Result<Option<TableResult>> {
    if let Some(check) = cancel.as_deref_mut()
        && check()
    {
        return Err(Error::Cancelled);
    }

    let vocab = Vocab::indra_tiny()?;
    let mut words = words_of(lines, vocab);
    if words.len() < 2 || words.len() > MAX_TABLE_WORDS {
        return Ok(None);
    }

    let mirrored_gray;
    let work_gray = if options.mirror {
        mirrored_gray = flip_horizontal(gray)?;
        let img_w = gray.width() as f32;
        for w in &mut words {
            let [x0, y0, x1, y1] = w.box_coords;
            w.box_coords = [img_w - x1, y0, img_w - x0, y1];
        }
        words.sort_by(|a, b| {
            a.line
                .cmp(&b.line)
                .then_with(|| a.box_coords[0].total_cmp(&b.box_coords[0]))
        });
        let mut by_line: BTreeMap<usize, Vec<usize>> = BTreeMap::new();
        for (idx, w) in words.iter().enumerate() {
            by_line.entry(w.line).or_default().push(idx);
        }
        for idxs in by_line.values() {
            let total = idxs.len();
            for (k, &idx) in idxs.iter().enumerate() {
                if let Some(w) = words.get_mut(idx) {
                    w.pos = k;
                    w.line_words = total;
                }
            }
        }
        &mirrored_gray
    } else {
        gray
    };

    let boxes: Vec<[f32; 4]> = words.iter().map(|w| w.box_coords).collect();
    let mut tx0 = f32::INFINITY;
    let mut ty0 = f32::INFINITY;
    let mut tx1 = f32::NEG_INFINITY;
    let mut ty1 = f32::NEG_INFINITY;
    for b in &boxes {
        tx0 = tx0.min(b[0]);
        ty0 = ty0.min(b[1]);
        tx1 = tx1.max(b[2]);
        ty1 = ty1.max(b[3]);
    }
    let bbox = [tx0, ty0, tx1, ty1];

    let base_feat = word_features(&words, work_gray, bbox);
    let heights: Vec<f32> = boxes.iter().map(|b| b[3] - b[1]).collect();
    let line_h = median_f32(&heights);

    if let Some(check) = cancel.as_deref_mut()
        && check()
    {
        return Err(Error::Cancelled);
    }

    let maps = split_maps(runner, work_gray, bbox, line_h)?;
    let s_feat = split_features(&boxes, maps.as_ref());

    let n = words.len();
    let mut feat = Vec::with_capacity(n * TSR_REL_FEAT_DIM);
    for i in 0..n {
        if let Some(base_row) = base_feat.get(i * N_FEAT_BASE..(i + 1) * N_FEAT_BASE) {
            feat.extend_from_slice(base_row);
        }
        if let Some(split_row) = s_feat.get(i * N_SPLIT..(i + 1) * N_SPLIT) {
            feat.extend_from_slice(split_row);
        }
    }

    let nboxes = norm_boxes(&boxes);
    let text_refs: Vec<&str> = words.iter().map(|w| w.text.as_str()).collect();
    let wids = word_ids(&text_refs, TSR_REL_VOCAB_SIZE);

    if let Some(check) = cancel
        && check()
    {
        return Err(Error::Cancelled);
    }

    let rel_out = runner.run_tsr_rel(&feat, &nboxes, &wids, n)?;
    Ok(decode_table(
        &rel_out.pair_logits,
        &rel_out.tag_logits,
        &boxes,
        options.col_spans,
        &words,
    ))
}

/// Assemble a geometric HTML table from cell boxes and texts (fallback when
/// `tsr_rel.onnx` returns `None`).
///
/// Mirrors `layout_post.table_html`.
#[must_use]
pub fn geometric_table_html(boxes: &[[f32; 4]], texts: &[&str]) -> String {
    if boxes.is_empty() || boxes.len() != texts.len() {
        return String::new();
    }
    let rows = group_rows_by_cy(boxes);
    let min_x = boxes.iter().map(|b| b[0]).fold(f32::INFINITY, f32::min);
    let max_x = boxes.iter().map(|b| b[2]).fold(f32::NEG_INFINITY, f32::max);
    let span_x = max_x - min_x;
    let max_row_len = rows.iter().map(Vec::len).max().unwrap_or(0);

    if rows.len() > 2
        && rows.first().is_some_and(|r| r.len() == 1)
        && max_row_len > 1
        && let Some(&title_idx) = rows.first().and_then(|r| r.first())
        && let Some(tb) = boxes.get(title_idx)
        && (tb[2] - tb[0]) > 0.6 * span_x
    {
        let keep_boxes: Vec<[f32; 4]> = boxes
            .iter()
            .enumerate()
            .filter(|&(k, _)| k != title_idx)
            .map(|(_, &b)| b)
            .collect();
        let keep_texts: Vec<&str> = texts
            .iter()
            .enumerate()
            .filter(|&(k, _)| k != title_idx)
            .map(|(_, &t)| t)
            .collect();
        let title = texts.get(title_idx).copied().unwrap_or("");
        return format!(
            "{title}\n\n{}",
            geometric_table_html(&keep_boxes, &keep_texts)
        );
    }

    let width = max_row_len.max(1);
    let mut bands = Vec::with_capacity(width);
    {
        let full: Vec<&Vec<usize>> = rows.iter().filter(|r| r.len() == width).collect();
        for c in 0..width {
            let x0s: Vec<f32> = full
                .iter()
                .filter_map(|r| r.get(c).and_then(|&idx| boxes.get(idx)).map(|b| b[0]))
                .collect();
            let x1s: Vec<f32> = full
                .iter()
                .filter_map(|r| r.get(c).and_then(|&idx| boxes.get(idx)).map(|b| b[2]))
                .collect();
            bands.push((median_f32(&x0s), median_f32(&x1s)));
        }
    }
    let rows = merge_wrapped_rows(rows, boxes);

    let mut edges = Vec::with_capacity(width + 1);
    edges.push(f32::NEG_INFINITY);
    for c in 0..width.saturating_sub(1) {
        let b_cur = bands.get(c).copied().unwrap_or((0.0, 0.0));
        let b_nxt = bands.get(c + 1).copied().unwrap_or((0.0, 0.0));
        edges.push((b_cur.1 + b_nxt.0) * 0.5);
    }
    edges.push(f32::INFINITY);

    let mut out = Vec::with_capacity(rows.len() + 2);
    out.push("<table>".to_string());
    for (ri, r) in rows.iter().enumerate() {
        let tag = if ri == 0 && rows.len() > 1 {
            "th"
        } else {
            "td"
        };
        let mut sorted_r = r.clone();
        sorted_r.sort_by(|&a, &b| {
            let ba = boxes.get(a).copied().unwrap_or([0.0; 4]);
            let bb = boxes.get(b).copied().unwrap_or([0.0; 4]);
            ba[1]
                .total_cmp(&bb[1])
                .then_with(|| ba[0].total_cmp(&bb[0]))
        });

        let mut cells: HashMap<usize, (usize, String)> = HashMap::new();
        for k in sorted_r {
            let bx = boxes.get(k).copied().unwrap_or([0.0; 4]);
            let x0 = bx[0];
            let x1 = bx[2];
            let first = edges.partition_point(|&e| e <= x0).saturating_sub(1);
            let last = edges.partition_point(|&e| e <= x1).saturating_sub(1);
            let lo = first.min(width - 1);
            let hi = last.min(width - 1);

            let mut span = Vec::new();
            for c in lo..=hi {
                let (b0, b1) = bands.get(c).copied().unwrap_or((0.0, 0.0));
                if x1.min(b1) - x0.max(b0) > 0.5 * (b1 - b0) {
                    span.push(c);
                }
            }
            if span.is_empty() {
                span.push(lo);
            }
            let c0 = span.first().copied().unwrap_or(0);
            let text_k = texts.get(k).copied().unwrap_or("");
            match cells.get_mut(&c0) {
                Some((prev_span, prev_text)) => {
                    *prev_span = (*prev_span).max(span.len());
                    prev_text.push(' ');
                    prev_text.push_str(text_k);
                }
                None => {
                    cells.insert(c0, (span.len(), text_k.to_string()));
                }
            }
        }

        let mut row_html = String::from("<tr>");
        let mut c = 0usize;
        while c < width {
            if let Some((span_len, text)) = cells.get(&c) {
                row_html.push('<');
                row_html.push_str(tag);
                if *span_len > 1 {
                    row_html.push_str(&format!(" colspan=\"{span_len}\""));
                }
                row_html.push('>');
                row_html.push_str(&escape_html_text(text));
                row_html.push_str("</");
                row_html.push_str(tag);
                row_html.push('>');
                c += *span_len;
            } else {
                row_html.push('<');
                row_html.push_str(tag);
                row_html.push_str("></");
                row_html.push_str(tag);
                row_html.push('>');
                c += 1;
            }
        }
        row_html.push_str("</tr>");
        out.push(row_html);
    }
    out.push("</table>".to_string());
    out.join("\n")
}

/// Parse an HTML `<table>` into rows of cell strings (expanding `colspan` with
/// empty trailing strings, matching `table_verify.parse_table`).
#[must_use]
pub fn parse_html_table(html: &str) -> Vec<Vec<String>> {
    let mut rows = Vec::new();
    let mut rest = html;

    while let Some(tr_start) = find_tag_start(rest, "tr") {
        let after_open = &rest[tr_start..];
        let Some(gt) = after_open.find('>') else {
            break;
        };
        let body_start = &after_open[gt + 1..];
        let Some(tr_end) = find_closing_tag(body_start, "tr") else {
            break;
        };
        let row_body = &body_start[..tr_end];
        rest = &body_start[tr_end + 5..];

        let mut cells = Vec::new();
        let mut cell_rest = row_body;
        while let Some((cell_pos, is_th)) = find_next_cell_tag(cell_rest) {
            let after_cell = &cell_rest[cell_pos..];
            let Some(c_gt) = after_cell.find('>') else {
                break;
            };
            let attrs = &after_cell[3..c_gt];
            let inner_start = &after_cell[c_gt + 1..];
            let close_name = if is_th { "th" } else { "td" };
            let Some(c_end) = find_closing_tag(inner_start, close_name) else {
                break;
            };
            let inner = &inner_start[..c_end];
            cell_rest = &inner_start[c_end + 5..];

            let span = parse_attr_usize(attrs, "colspan").unwrap_or(1).max(1);
            let txt = unescape_html(&strip_html_tags(inner)).trim().to_string();
            cells.push(txt);
            for _ in 1..span {
                cells.push(String::new());
            }
        }
        rows.push(cells);
    }

    rows
}

/// Parse an HTML `<table>` into positioned [`ParsedHtmlCell`]s with exact
/// `(row, col, rowspan, colspan, is_header, text)` coordinates.
#[must_use]
pub fn parse_html_cells(html: &str) -> Vec<ParsedHtmlCell> {
    let mut out = Vec::new();
    let mut occupied: HashMap<(usize, usize), bool> = HashMap::new();
    let mut rest = html;
    let mut row_idx = 0usize;

    while let Some(tr_start) = find_tag_start(rest, "tr") {
        let after_open = &rest[tr_start..];
        let Some(gt) = after_open.find('>') else {
            break;
        };
        let body_start = &after_open[gt + 1..];
        let Some(tr_end) = find_closing_tag(body_start, "tr") else {
            break;
        };
        let row_body = &body_start[..tr_end];
        rest = &body_start[tr_end + 5..];

        let mut col_idx = 0usize;
        let mut cell_rest = row_body;
        while let Some((cell_pos, is_th)) = find_next_cell_tag(cell_rest) {
            let after_cell = &cell_rest[cell_pos..];
            let Some(c_gt) = after_cell.find('>') else {
                break;
            };
            let attrs = &after_cell[3..c_gt];
            let inner_start = &after_cell[c_gt + 1..];
            let close_name = if is_th { "th" } else { "td" };
            let Some(c_end) = find_closing_tag(inner_start, close_name) else {
                break;
            };
            let inner = &inner_start[..c_end];
            cell_rest = &inner_start[c_end + 5..];

            while occupied.contains_key(&(row_idx, col_idx)) {
                col_idx += 1;
            }
            let rowspan = parse_attr_usize(attrs, "rowspan").unwrap_or(1).max(1);
            let colspan = parse_attr_usize(attrs, "colspan").unwrap_or(1).max(1);
            let text = unescape_html(&strip_html_tags(inner)).trim().to_string();

            for dr in 0..rowspan {
                for dc in 0..colspan {
                    occupied.insert((row_idx + dr, col_idx + dc), true);
                }
            }
            out.push(ParsedHtmlCell {
                row: row_idx,
                col: col_idx,
                rowspan,
                colspan,
                is_header: is_th,
                text,
            });
            col_idx += colspan;
        }
        row_idx += 1;
    }

    out
}

/// Inputs describing one candidate `Table` block for [`TableVerifier::is_false_table`].
#[derive(Debug, Clone, Copy)]
pub struct VerifyBlockInput<'a> {
    /// Line indices belonging to this `Table` block (indexing into `all_boxes`,
    /// `all_texts`, and `all_class_logits`).
    pub block_line_indices: &'a [usize],
    /// Bounding boxes `[x0, y0, x1, y1]` for all lines on the page.
    pub all_boxes: &'a [[f32; 4]],
    /// Recognized text strings for all lines on the page.
    pub all_texts: &'a [&'a str],
    /// Flattened `[N, 10]` class logits from `order.onnx` for all lines on the page.
    pub all_class_logits: &'a [f32],
    /// Rendered HTML table string for this block.
    pub html_table: &'a str,
    /// Total number of `Table` blocks detected on the page.
    pub num_table_blocks: usize,
    /// Whether `order.onnx`'s table heads passed plausibility (always `false` when `table_heads` is off).
    pub heads_ok: bool,
    /// Whether `html_table` came from `tsr_rel.onnx` (`true`) or geometric fallback (`false`).
    pub from_tsr: bool,
}

/// Logistic false-table classifier loaded from `table_verify.json`.
///
/// Mirrors `table_verify.TableVerifier`.
#[derive(Debug, Clone)]
pub struct TableVerifier {
    features: Vec<String>,
    mean: Vec<f64>,
    scale: Vec<f64>,
    weights: Vec<f64>,
    bias: f64,
    threshold: f64,
}

impl TableVerifier {
    /// Return the embedded OCR-page verifier from `table_verify.json`.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Model`] if the embedded JSON fails to parse.
    pub fn indra_tiny() -> Result<&'static Self> {
        let parsed = OCR_VERIFIER
            .get_or_init(|| Self::from_json(table_verify_json()).map_err(|err| err.to_string()));
        match parsed {
            Ok(v) => Ok(v),
            Err(msg) => Err(Error::Model(msg.clone())),
        }
    }

    /// Return the optional embedded PDF text-layer verifier from `table_verify.json`.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Model`] if the embedded JSON fails to parse.
    pub fn indra_tiny_layer() -> Result<Option<&'static Self>> {
        let parsed = LAYER_VERIFIER.get_or_init(|| {
            let root: serde_json::Value = serde_json::from_str(table_verify_json())
                .map_err(|err| format!("failed to parse embedded table_verify.json: {err}"))?;
            match root.get("layer") {
                Some(layer_val) => Self::from_value(layer_val)
                    .map(Some)
                    .map_err(|err| err.to_string()),
                None => Ok(None),
            }
        });
        match parsed {
            Ok(v) => Ok(v.as_ref()),
            Err(msg) => Err(Error::Model(msg.clone())),
        }
    }

    /// Parse a [`TableVerifier`] from a `table_verify.json` string.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Model`] if the JSON is malformed or missing required fields.
    pub fn from_json(json: &str) -> Result<Self> {
        let root: serde_json::Value = serde_json::from_str(json)
            .map_err(|err| Error::Model(format!("failed to parse table_verify json: {err}")))?;
        Self::from_value(&root)
    }

    fn from_value(val: &serde_json::Value) -> Result<Self> {
        let features: Vec<String> = val
            .get("features")
            .and_then(serde_json::Value::as_array)
            .ok_or_else(|| Error::Model("table_verify missing `features` array".to_string()))?
            .iter()
            .map(|v| {
                v.as_str().map(ToOwned::to_owned).ok_or_else(|| {
                    Error::Model("table_verify feature name is not a string".to_string())
                })
            })
            .collect::<Result<_>>()?;

        let mean = parse_f64_array(val, "mean", features.len())?;
        let scale = parse_f64_array(val, "scale", features.len())?;
        let weights = parse_f64_array(val, "weights", features.len())?;
        let bias = val
            .get("bias")
            .and_then(serde_json::Value::as_f64)
            .ok_or_else(|| Error::Model("table_verify missing `bias`".to_string()))?;
        let threshold = val
            .get("threshold")
            .and_then(serde_json::Value::as_f64)
            .ok_or_else(|| Error::Model("table_verify missing `threshold`".to_string()))?;

        Ok(Self {
            features,
            mean,
            scale,
            weights,
            bias,
            threshold,
        })
    }

    /// Decision threshold on `P(false table)`.
    #[must_use]
    pub fn threshold(&self) -> f64 {
        self.threshold
    }

    /// Evaluate the probability that a feature map represents a false table.
    #[must_use]
    pub fn p_false(&self, feats: &HashMap<String, f64>) -> f64 {
        let mut z = self.bias;
        for (i, name) in self.features.iter().enumerate() {
            let raw = feats.get(name).copied().unwrap_or(0.0);
            let clean = if raw.is_finite() { raw } else { 0.0 };
            let m = self.mean.get(i).copied().unwrap_or(0.0);
            let s = self.scale.get(i).copied().unwrap_or(1.0);
            let w = self.weights.get(i).copied().unwrap_or(0.0);
            z += ((clean - m) / s) * w;
        }
        let clamped = z.clamp(-50.0, 50.0);
        1.0 / (1.0 + (-clamped).exp())
    }

    /// Decide whether a `Table` block is a false table (`P(false) >= threshold`).
    ///
    /// Uses Indra's 4-corner linear shortcut so [`ruling_coverage`] is only
    /// computed when horizontal/vertical ruling lines can change the decision.
    #[must_use]
    pub fn is_false_table(&self, input: &VerifyBlockInput<'_>, gray: Option<&Gray>) -> bool {
        if input.block_line_indices.is_empty() || input.all_boxes.is_empty() {
            return false;
        }
        let mut feats = build_block_features(input, gray, false);

        // Check all 4 corners of (rule_h, rule_v) in {0, 1} x {0, 1}.
        let mut all_true = true;
        let mut all_false = true;
        for rh in [0.0_f64, 1.0_f64] {
            for rv in [0.0_f64, 1.0_f64] {
                feats.insert("rule_h".to_string(), rh);
                feats.insert("rule_v".to_string(), rv);
                let pred = self.p_false(&feats) >= self.threshold;
                all_true &= pred;
                all_false &= !pred;
            }
        }
        if all_true {
            return true;
        }
        if all_false {
            return false;
        }

        let bbox = block_bbox(input.block_line_indices, input.all_boxes);
        let (rh, rv) = gray.map_or((0.0, 0.0), |g| ruling_coverage(g, bbox));
        feats.insert("rule_h".to_string(), rh);
        feats.insert("rule_v".to_string(), rv);
        self.p_false(&feats) >= self.threshold
    }
}

/// Share of a block's height (width) covered by long horizontal (vertical) dark strokes.
///
/// Mirrors `table_verify.ruling`.
#[must_use]
pub fn ruling_coverage(gray: &Gray, bbox: [f32; 4]) -> (f64, f64) {
    let img_h = gray.height();
    let img_w = gray.width();
    let x0 = trunc_clamp_usize(f64::from(bbox[0] - 4.0).max(0.0), img_w);
    let y0 = trunc_clamp_usize(f64::from(bbox[1] - 4.0).max(0.0), img_h);
    let x1 = trunc_clamp_usize(f64::from(bbox[2] + 4.0).min(img_w as f64), img_w);
    let y1 = trunc_clamp_usize(f64::from(bbox[3] + 4.0).min(img_h as f64), img_h);

    if x1 <= x0 || y1 <= y0 {
        return (0.0, 0.0);
    }
    let cw = x1 - x0;
    let ch = y1 - y0;
    if cw < 4 || ch < 4 {
        return (0.0, 0.0);
    }

    let mut hist = [0usize; 256];
    let mut total = 0usize;
    let mut crop = Vec::with_capacity(cw * ch);
    for y in y0..y1 {
        if let Some(row) = gray.row(y)
            && let Some(slice) = row.get(x0..x1)
        {
            for &px in slice {
                crop.push(px);
                if let Some(bin) = hist.get_mut(usize::from(px)) {
                    *bin += 1;
                    total += 1;
                }
            }
        }
    }
    if total == 0 {
        return (0.0, 0.0);
    }

    let med_u8 = median_from_hist(&hist, total);
    let thresh_i32 = (i32::from(med_u8) - 30).clamp(0, 160);
    let thresh = u8::try_from(thresh_i32).unwrap_or(0);

    let ink: Vec<bool> = crop.iter().map(|&px| px < thresh).collect();
    let h_len = (cw / 3).max(8);
    let v_len = (ch / 3).max(8);

    let h_hits = any_run_rows(&ink, ch, cw, h_len);
    let mut ink_t = vec![false; cw * ch];
    for r in 0..ch {
        for c in 0..cw {
            let val = ink.get(r * cw + c).copied().unwrap_or(false);
            if let Some(slot) = ink_t.get_mut(c * ch + r) {
                *slot = val;
            }
        }
    }
    let v_hits = any_run_rows(&ink_t, cw, ch, v_len);

    let h_mean = (h_hits as f64) / (ch as f64);
    let v_mean = (v_hits as f64) / (cw as f64);
    (h_mean, v_mean)
}

// ---------------------------------------------------------------------------
// Internal helpers
// ---------------------------------------------------------------------------

fn block_bbox(indices: &[usize], all_boxes: &[[f32; 4]]) -> [f32; 4] {
    let mut x0 = f32::INFINITY;
    let mut y0 = f32::INFINITY;
    let mut x1 = f32::NEG_INFINITY;
    let mut y1 = f32::NEG_INFINITY;
    for &i in indices {
        if let Some(b) = all_boxes.get(i) {
            x0 = x0.min(b[0]);
            y0 = y0.min(b[1]);
            x1 = x1.max(b[2]);
            y1 = y1.max(b[3]);
        }
    }
    if !x0.is_finite() {
        return [0.0; 4];
    }
    [x0, y0, x1, y1]
}

fn build_block_features(
    input: &VerifyBlockInput<'_>,
    gray: Option<&Gray>,
    with_ruling: bool,
) -> HashMap<String, f64> {
    let mut f = HashMap::with_capacity(48);
    let blk = input.block_line_indices;
    let blk_boxes: Vec<[f32; 4]> = blk
        .iter()
        .filter_map(|&i| input.all_boxes.get(i).copied())
        .collect();
    if blk_boxes.is_empty() {
        return f;
    }

    let page_h_px = gray.map_or_else(
        || f64::from(input.all_boxes.iter().map(|b| b[3]).fold(0.0_f32, f32::max)),
        |g| g.height() as f64,
    );
    let page_w_px = gray.map_or_else(
        || f64::from(input.all_boxes.iter().map(|b| b[2]).fold(0.0_f32, f32::max)),
        |g| g.width() as f64,
    );

    let bb = block_bbox(blk, input.all_boxes);
    let hts: Vec<f64> = blk_boxes.iter().map(|b| f64::from(b[3] - b[1])).collect();
    let all_hts: Vec<f64> = input
        .all_boxes
        .iter()
        .map(|b| f64::from(b[3] - b[1]))
        .collect();
    let page_h = {
        let m = median_f64(&all_hts);
        if m == 0.0 { 1.0 } else { m }
    };

    let rows = parse_html_table(input.html_table);
    let ncol: Vec<f64> = if rows.is_empty() {
        vec![0.0]
    } else {
        rows.iter().map(|r| r.len() as f64).collect()
    };
    let maxc = rows.iter().map(Vec::len).max().unwrap_or(0);
    let cells: Vec<&str> = rows
        .iter()
        .flat_map(|r| r.iter().map(String::as_str))
        .collect();
    let full: Vec<&str> = cells.iter().copied().filter(|c| !c.is_empty()).collect();

    let lt: Vec<&str> = blk
        .iter()
        .map(|&i| input.all_texts.get(i).copied().unwrap_or("").trim())
        .collect();
    let alltxt = lt.join(" ");

    let kv = if maxc == 2 && !rows.is_empty() {
        let count = rows
            .iter()
            .filter(|r| {
                if r.len() != 2 {
                    return false;
                }
                let c0 = r.first().map_or("", String::as_str);
                let c1 = r.get(1).map_or("", String::as_str);
                !c0.is_empty()
                    && !c1.is_empty()
                    && (c0.ends_with(':') || (c0.chars().count() <= 40 && !is_numeric_cell(c0)))
            })
            .count();
        (count as f64) / (rows.len() as f64)
    } else {
        0.0
    };

    // Sum class logits over the block and apply softmax.
    let mut z = [0.0_f64; ORDER_NUM_CLASSES];
    for &i in blk {
        let start = i * ORDER_NUM_CLASSES;
        if let Some(row) = input.all_class_logits.get(start..start + ORDER_NUM_CLASSES) {
            for (dst, &val) in z.iter_mut().zip(row.iter()) {
                *dst += f64::from(val);
            }
        }
    }
    let z_max = z.iter().copied().fold(f64::NEG_INFINITY, f64::max);
    let mut p_sum = 0.0_f64;
    let mut p = [0.0_f64; ORDER_NUM_CLASSES];
    for (dst, &val) in p.iter_mut().zip(z.iter()) {
        let e = (val - z_max).exp();
        *dst = e;
        p_sum += e;
    }
    if p_sum > 0.0 {
        for dst in &mut p {
            *dst /= p_sum;
        }
    }

    let (hr, vr) = if with_ruling {
        gray.map_or((0.0, 0.0), |g| ruling_coverage(g, bb))
    } else {
        (0.0, 0.0)
    };

    let words_cell_mean = if full.is_empty() {
        0.0
    } else {
        let sum: usize = full.iter().map(|c| c.split_whitespace().count()).sum();
        (sum as f64) / (full.len() as f64)
    };
    let num_cells_count = full.iter().filter(|&&c| is_numeric_cell(c)).count();
    let math_tok_count = count_math_tokens(&alltxt);
    let alltxt_words = alltxt.split_whitespace().count().max(1);
    let whole_math_count = lt.iter().filter(|&&t| is_whole_math(t)).count();
    let sent_end_count = lt.iter().filter(|&&t| ends_with_sentence_punct(t)).count();
    let chars_line_mean = if lt.is_empty() {
        0.0
    } else {
        let sum: usize = lt.iter().map(|t| t.chars().count()).sum();
        (sum as f64) / (lt.len() as f64)
    };

    f.insert("lines".to_string(), (blk.len() as f64).ln_1p());
    f.insert("rows".to_string(), (rows.len() as f64).ln_1p());
    f.insert("cols".to_string(), median_f64(&ncol).ln_1p());
    f.insert("maxcols".to_string(), (maxc as f64).ln_1p());
    f.insert("cells".to_string(), (cells.len() as f64).ln_1p());
    f.insert(
        "rows_le3".to_string(),
        if rows.len() <= 3 { 1.0 } else { 0.0 },
    );
    f.insert("cols_2".to_string(), if maxc == 2 { 1.0 } else { 0.0 });
    f.insert(
        "fill".to_string(),
        (full.len() as f64) / ((rows.len() * maxc).max(1) as f64),
    );
    f.insert("words_cell".to_string(), words_cell_mean.ln_1p());
    f.insert(
        "num_cells".to_string(),
        (num_cells_count as f64) / (full.len().max(1) as f64),
    );
    f.insert("kv2".to_string(), kv);
    f.insert(
        "math_tok".to_string(),
        (math_tok_count as f64) / (alltxt_words as f64),
    );
    f.insert(
        "whole_math".to_string(),
        (whole_math_count as f64) / (lt.len().max(1) as f64),
    );
    f.insert(
        "sent_end".to_string(),
        (sent_end_count as f64) / (lt.len().max(1) as f64),
    );
    f.insert("chars_line".to_string(), chars_line_mean.ln_1p());
    f.insert(
        "lh_cv".to_string(),
        std_f64(&hts) / mean_f64(&hts).max(1e-6),
    );
    f.insert("lh_rel".to_string(), median_f64(&hts) / page_h);
    f.insert(
        "area".to_string(),
        (f64::from(bb[2] - bb[0]) * f64::from(bb[3] - bb[1])) / (page_w_px * page_h_px).max(1.0),
    );
    f.insert(
        "width".to_string(),
        f64::from(bb[2] - bb[0]) / page_w_px.max(1.0),
    );
    f.insert(
        "tables_page".to_string(),
        (input.num_table_blocks as f64).ln_1p(),
    );
    f.insert("rule_h".to_string(), hr);
    f.insert("rule_v".to_string(), vr);
    f.insert(
        "heads_ok".to_string(),
        if input.heads_ok { 1.0 } else { 0.0 },
    );
    f.insert("tsr".to_string(), if input.from_tsr { 1.0 } else { 0.0 });

    for (k, &val) in p.iter().enumerate() {
        f.insert(format!("cls_{k}"), val);
    }

    add_alignment_features(&blk_boxes, &mut f);
    f
}

fn add_alignment_features(boxes: &[[f32; 4]], out: &mut HashMap<String, f64>) {
    let n = boxes.len();
    let hts: Vec<f64> = boxes.iter().map(|b| f64::from(b[3] - b[1])).collect();
    let h = {
        let m = median_f64(&hts);
        if m == 0.0 { 1.0 } else { m }
    };

    let mut order: Vec<usize> = (0..n).collect();
    order.sort_by(|&a, &b| {
        let ca = boxes
            .get(a)
            .map_or(0.0, |bx| f64::from(bx[1] + bx[3]) * 0.5);
        let cb = boxes
            .get(b)
            .map_or(0.0, |bx| f64::from(bx[1] + bx[3]) * 0.5);
        ca.total_cmp(&cb)
    });

    let mut rows: Vec<Vec<usize>> = Vec::new();
    for i in order {
        let cy = boxes
            .get(i)
            .map_or(0.0, |bx| f64::from(bx[1] + bx[3]) * 0.5);
        let fits_last = if let Some(last) = rows.last() {
            let mean_cy: f64 = last
                .iter()
                .map(|&j| {
                    boxes
                        .get(j)
                        .map_or(0.0, |bx| f64::from(bx[1] + bx[3]) * 0.5)
                })
                .sum::<f64>()
                / (last.len().max(1) as f64);
            (cy - mean_cy).abs() < 0.5 * h
        } else {
            false
        };
        if fits_last {
            if let Some(last) = rows.last_mut() {
                last.push(i);
            }
        } else {
            rows.push(vec![i]);
        }
    }

    let mut gaps = Vec::new();
    for r in &rows {
        let mut xs = r.clone();
        xs.sort_by(|&a, &b| {
            let xa = boxes.get(a).map_or(0.0_f32, |bx| bx[0]);
            let xb = boxes.get(b).map_or(0.0_f32, |bx| bx[0]);
            xa.total_cmp(&xb)
        });
        for pair in xs.windows(2) {
            if let [j, k] = *pair
                && let (Some(bj), Some(bk)) = (boxes.get(j), boxes.get(k))
            {
                gaps.push(f64::from(bk[0] - bj[2]) / h);
            }
        }
    }

    let count_edges = |vals: &[f64]| -> usize {
        if vals.is_empty() {
            return 0;
        }
        let mut s = vals.to_vec();
        s.sort_by(f64::total_cmp);
        let jumps = s
            .windows(2)
            .filter(|w| {
                w.get(1)
                    .zip(w.first())
                    .is_some_and(|(b, a)| b - a > 0.5 * h)
            })
            .count();
        1 + jumps
    };

    let lefts: Vec<f64> = boxes.iter().map(|b| f64::from(b[0])).collect();
    let rights: Vec<f64> = boxes.iter().map(|b| f64::from(b[2])).collect();
    let widths: Vec<f64> = boxes.iter().map(|b| f64::from(b[2] - b[0])).collect();
    let min_x0 = lefts.iter().copied().fold(f64::INFINITY, f64::min);
    let max_x1 = rights.iter().copied().fold(f64::NEG_INFINITY, f64::max);
    let span = max_x1 - min_x0;
    let wide_count = widths.iter().filter(|&&w| w > 0.6 * span).count();
    let multi_rows = rows.iter().filter(|r| r.len() >= 2).count();

    let g_gap = if gaps.is_empty() {
        0.0
    } else {
        median_f64(&gaps).max(0.0).ln_1p()
    };
    let g_gap_cv = if gaps.len() > 1 {
        let abs_mean = gaps.iter().map(|v| v.abs()).sum::<f64>() / (gaps.len() as f64);
        std_f64(&gaps) / abs_mean.max(1e-6)
    } else {
        0.0
    };

    out.insert("g_rows".to_string(), (rows.len() as f64).ln_1p());
    out.insert(
        "g_lines_row".to_string(),
        (n as f64) / (rows.len().max(1) as f64),
    );
    out.insert(
        "g_multi_rows".to_string(),
        (multi_rows as f64) / (rows.len().max(1) as f64),
    );
    out.insert("g_gap".to_string(), g_gap);
    out.insert("g_gap_cv".to_string(), g_gap_cv);
    out.insert(
        "g_left_edges".to_string(),
        (count_edges(&lefts) as f64) / (n.max(1) as f64),
    );
    out.insert(
        "g_right_edges".to_string(),
        (count_edges(&rights) as f64) / (n.max(1) as f64),
    );
    out.insert(
        "g_width_cv".to_string(),
        std_f64(&widths) / mean_f64(&widths).max(1e-6),
    );
    out.insert(
        "g_wide_lines".to_string(),
        (wide_count as f64) / (n.max(1) as f64),
    );
}

fn any_run_rows(ink: &[bool], h: usize, w: usize, length: usize) -> usize {
    let a = length / 2;
    let b = length.saturating_sub(1).saturating_sub(a);
    let mut hits = 0usize;

    for r in 0..h {
        let Some(row) = ink.get(r * w..(r + 1) * w) else {
            continue;
        };
        if row.iter().all(|&v| v) {
            hits += 1;
            continue;
        }
        if b < w && row.get(..b + 1).is_some_and(|s| s.iter().all(|&v| v)) {
            hits += 1;
            continue;
        }
        if a < w
            && row
                .get(w.saturating_sub(a + 1)..)
                .is_some_and(|s| s.iter().all(|&v| v))
        {
            hits += 1;
            continue;
        }
        if length <= w {
            let mut run = 0usize;
            let mut found = false;
            for &px in row {
                if px {
                    run += 1;
                    if run >= length {
                        found = true;
                        break;
                    }
                } else {
                    run = 0;
                }
            }
            if found {
                hits += 1;
            }
        }
    }
    hits
}

fn find_horizontal_rule(
    ink: &Gray,
    ox: usize,
    oy: usize,
    x0: f32,
    x1: f32,
    y0: f32,
    y1: f32,
) -> Option<(f32, f32)> {
    let rh = ink.height();
    let rw = ink.width();
    let r0 = trunc_sub_clamp(f64::from(y0), oy, rh);
    let r1 = ceil_sub_clamp(f64::from(y1), oy, rh);
    let c0 = trunc_sub_clamp(f64::from(x0), ox, rw);
    let c1 = ceil_sub_clamp(f64::from(x1), ox, rw);

    if r1 <= r0 || c1.saturating_sub(c0) < 2 {
        return None;
    }

    let span_w = (c1 - c0) as f64;
    let mut best_j = 0usize;
    let mut best_cover = -1.0_f64;
    for j in 0..(r1 - r0) {
        if let Some(row) = ink.row(r0 + j)
            && let Some(slice) = row.get(c0..c1)
        {
            let ones: usize = slice.iter().filter(|&&v| v != 0).count();
            let cover = (ones as f64) / span_w;
            if cover > best_cover {
                best_cover = cover;
                best_j = j;
            }
        }
    }
    if best_cover < 0.7 {
        return None;
    }

    let band_r0 = (r0 + best_j).saturating_sub(1);
    let band_r1 = (r0 + best_j + 2).min(rh);
    let mut band = vec![0_u8; rw];
    for ry in band_r0..band_r1 {
        if let Some(row) = ink.row(ry) {
            for (dst, &px) in band.iter_mut().zip(row.iter()) {
                if px > *dst {
                    *dst = px;
                }
            }
        }
    }

    let mid = (c0 + c1) / 2;
    if band.get(mid).copied().unwrap_or(0) == 0 {
        return None;
    }

    let mut a = 0usize;
    for col in (0..mid).rev() {
        if band.get(col).copied().unwrap_or(0) == 0 {
            a = col + 1;
            break;
        }
    }
    let mut b = rw;
    for col in (mid + 1)..rw {
        if band.get(col).copied().unwrap_or(0) == 0 {
            b = col;
            break;
        }
    }
    Some(((a + ox) as f32, (b + ox) as f32))
}

fn flip_horizontal(gray: &Gray) -> Result<Gray> {
    let w = gray.width();
    let h = gray.height();
    let mut data = Vec::with_capacity(w * h);
    for y in 0..h {
        if let Some(row) = gray.row(y) {
            for &px in row.iter().rev() {
                data.push(px);
            }
        }
    }
    Gray::new(w, h, data)
}

fn transpose_f32(src: &[f32], h: usize, w: usize) -> Vec<f32> {
    let mut out = vec![0.0_f32; h * w];
    for r in 0..h {
        for c in 0..w {
            if let Some(&val) = src.get(r * w + c)
                && let Some(dst) = out.get_mut(c * h + r)
            {
                *dst = val;
            }
        }
    }
    out
}

fn row_prefix_sums(mat: &[f32], h: usize, w: usize) -> Vec<f32> {
    let stride = w + 1;
    let mut cs = vec![0.0_f32; h * stride];
    for r in 0..h {
        let mut acc = 0.0_f32;
        for c in 0..w {
            acc += mat.get(r * w + c).copied().unwrap_or(0.0);
            if let Some(dst) = cs.get_mut(r * stride + c + 1) {
                *dst = acc;
            }
        }
    }
    cs
}

fn band_max(cs: &[f32], h: usize, w: usize, a: f32, b: f32, lo: f32, hi: f32) -> f32 {
    const K: usize = 8;
    let stride = w + 1;
    let c0 = floor_clamp_usize(f64::from(lo), w);
    let mut c1 = ceil_clamp_usize(f64::from(hi), w);
    c1 = c1.max((c0 + 1).min(w));
    if c1 <= c0 {
        return 0.0;
    }
    let denom = (c1 - c0) as f32;
    let mut best = 0.0_f32;
    for ki in 0..K {
        let t = ((ki as f32) + 0.5) / (K as f32);
        let rf = (a + (b - a) * t).floor();
        if !rf.is_finite() || rf < 0.0 || rf >= (h as f32) {
            continue;
        }
        #[expect(
            clippy::cast_possible_truncation,
            clippy::cast_sign_loss,
            reason = "rf is checked to be in [0, h)"
        )]
        let r = rf as usize;
        let v1 = cs.get(r * stride + c1).copied().unwrap_or(0.0);
        let v0 = cs.get(r * stride + c0).copied().unwrap_or(0.0);
        let mean = (v1 - v0) / denom;
        if mean > best {
            best = mean;
        }
    }
    best
}

fn cluster_sparse(logits: &[f32], n: usize) -> Vec<Vec<usize>> {
    if n == 0 {
        return Vec::new();
    }
    let mut parent: Vec<usize> = (0..n).collect();
    for i in 0..n {
        for j in (i + 1)..n {
            if logits.get(i * n + j).copied().unwrap_or(0.0) > 0.0 {
                let ri = uf_find(&mut parent, i);
                let rj = uf_find(&mut parent, j);
                if ri != rj {
                    let lo = ri.min(rj);
                    let hi = ri.max(rj);
                    if let Some(slot) = parent.get_mut(hi) {
                        *slot = lo;
                    }
                }
            }
        }
    }

    let mut comps: BTreeMap<usize, Vec<usize>> = BTreeMap::new();
    for i in 0..n {
        let root = uf_find(&mut parent, i);
        comps.entry(root).or_default().push(i);
    }

    let mut out = Vec::new();
    for members in comps.into_values() {
        if members.len() <= 2 {
            out.push(members);
            continue;
        }
        let k = members.len();
        let mut sub = vec![0.0_f64; k * k];
        for (ri, &mi) in members.iter().enumerate() {
            for (ci, &mj) in members.iter().enumerate() {
                let v = f64::from(logits.get(mi * n + mj).copied().unwrap_or(0.0));
                if let Some(slot) = sub.get_mut(ri * k + ci) {
                    *slot = v;
                }
            }
        }
        for grp in average_linkage_cluster(&sub, k) {
            out.push(
                grp.into_iter()
                    .filter_map(|idx| members.get(idx).copied())
                    .collect(),
            );
        }
    }
    out
}

fn uf_find(parent: &mut [usize], mut x: usize) -> usize {
    while let Some(&p) = parent.get(x) {
        if p == x {
            break;
        }
        x = p;
    }
    x
}

/// Exact average-linkage clustering on an `n x n` logit matrix, matching
/// `order_post._cluster`.
fn average_linkage_cluster(logits: &[f64], n: usize) -> Vec<Vec<usize>> {
    if n == 0 {
        return Vec::new();
    }
    let mut s = logits.to_vec();
    for i in 0..n {
        if let Some(slot) = s.get_mut(i * n + i) {
            *slot = 0.0;
        }
    }
    let mut size = vec![1.0_f64; n];
    let mut alive = vec![true; n];
    let mut members: Vec<Vec<usize>> = (0..n).map(|i| vec![i]).collect();

    let mut m = s.clone();
    for i in 0..n {
        if let Some(slot) = m.get_mut(i * n + i) {
            *slot = f64::NEG_INFINITY;
        }
    }

    let mut best = vec![0usize; n];
    let mut best_v = vec![f64::NEG_INFINITY; n];
    for i in 0..n {
        let (bi, bv) = row_argmax_f64(&m, n, i);
        if let Some(slot) = best.get_mut(i) {
            *slot = bi;
        }
        if let Some(slot) = best_v.get_mut(i) {
            *slot = bv;
        }
    }

    for _ in 0..n.saturating_sub(1) {
        let mut a = 0usize;
        let mut max_v = f64::NEG_INFINITY;
        for (i, &v) in best_v.iter().enumerate() {
            if v > max_v {
                max_v = v;
                a = i;
            }
        }
        if max_v <= 0.0 {
            break;
        }
        let b_raw = best.get(a).copied().unwrap_or(0);
        let (a, b) = (a.min(b_raw), a.max(b_raw));
        if a == b || !alive.get(b).copied().unwrap_or(false) {
            break;
        }

        // Update sum matrix S.
        for j in 0..n {
            let sbj = s.get(b * n + j).copied().unwrap_or(0.0);
            if let Some(slot) = s.get_mut(a * n + j) {
                *slot += sbj;
            }
        }
        for i in 0..n {
            let sib = s.get(i * n + b).copied().unwrap_or(0.0);
            if let Some(slot) = s.get_mut(i * n + a) {
                *slot += sib;
            }
        }
        if let Some(slot) = s.get_mut(a * n + a) {
            *slot = 0.0;
        }

        let sb = size.get(b).copied().unwrap_or(0.0);
        if let Some(slot) = size.get_mut(a) {
            *slot += sb;
        }
        if let Some(slot) = alive.get_mut(b) {
            *slot = false;
        }
        let moved = members.get_mut(b).map(std::mem::take).unwrap_or_default();
        if let Some(ma) = members.get_mut(a) {
            ma.extend(moved);
        }

        let sa = size.get(a).copied().unwrap_or(1.0);
        for j in 0..n {
            let val = if j == a || !alive.get(j).copied().unwrap_or(false) {
                f64::NEG_INFINITY
            } else {
                let sj = size.get(j).copied().unwrap_or(1.0);
                s.get(a * n + j).copied().unwrap_or(0.0) / (sa * sj)
            };
            if let Some(slot) = m.get_mut(a * n + j) {
                *slot = val;
            }
            if let Some(slot) = m.get_mut(j * n + a) {
                *slot = val;
            }
            if let Some(slot) = m.get_mut(b * n + j) {
                *slot = f64::NEG_INFINITY;
            }
            if let Some(slot) = m.get_mut(j * n + b) {
                *slot = f64::NEG_INFINITY;
            }
        }
        if let Some(slot) = best_v.get_mut(b) {
            *slot = f64::NEG_INFINITY;
        }
        let (ba, bva) = row_argmax_f64(&m, n, a);
        if let Some(slot) = best.get_mut(a) {
            *slot = ba;
        }
        if let Some(slot) = best_v.get_mut(a) {
            *slot = bva;
        }

        for j in 0..n {
            if j == a || !alive.get(j).copied().unwrap_or(false) {
                continue;
            }
            let cur_best = best.get(j).copied().unwrap_or(0);
            if cur_best == a || cur_best == b {
                let (bj, bvj) = row_argmax_f64(&m, n, j);
                if let Some(slot) = best.get_mut(j) {
                    *slot = bj;
                }
                if let Some(slot) = best_v.get_mut(j) {
                    *slot = bvj;
                }
            } else {
                let candidate = m.get(a * n + j).copied().unwrap_or(f64::NEG_INFINITY);
                if candidate > best_v.get(j).copied().unwrap_or(f64::NEG_INFINITY) {
                    if let Some(slot) = best.get_mut(j) {
                        *slot = a;
                    }
                    if let Some(slot) = best_v.get_mut(j) {
                        *slot = candidate;
                    }
                }
            }
        }
    }

    let mut out = Vec::new();
    for (i, is_alive) in alive.into_iter().enumerate() {
        if is_alive && let Some(mut grp) = members.get(i).cloned() {
            grp.sort_unstable();
            out.push(grp);
        }
    }
    out
}

fn row_argmax_f64(m: &[f64], n: usize, row: usize) -> (usize, f64) {
    let mut best_i = 0usize;
    let mut best_v = f64::NEG_INFINITY;
    if let Some(slice) = m.get(row * n..(row + 1) * n) {
        for (j, &v) in slice.iter().enumerate() {
            if v > best_v {
                best_v = v;
                best_i = j;
            }
        }
    }
    (best_i, best_v)
}

fn mean_logit(plane: &[f32], n: usize, groups: &[Vec<usize>]) -> Vec<f32> {
    let m = groups.len();
    let mut out = vec![0.0_f32; m * m];
    for (a, ga) in groups.iter().enumerate() {
        for (b, gb) in groups.iter().enumerate() {
            if a == b || ga.is_empty() || gb.is_empty() {
                continue;
            }
            let mut sum = 0.0_f64;
            for &i in ga {
                for &j in gb {
                    sum += f64::from(plane.get(i * n + j).copied().unwrap_or(0.0));
                }
            }
            #[expect(
                clippy::cast_possible_truncation,
                reason = "mean pairwise logit fits cleanly in f32"
            )]
            let mean = (sum / ((ga.len() * gb.len()) as f64)) as f32;
            if let Some(slot) = out.get_mut(a * m + b) {
                *slot = mean;
            }
        }
    }
    out
}

fn positive_group_matrix(ml: &[f32], m: usize, groups: &[Vec<usize>]) -> Vec<bool> {
    let ng = groups.len();
    let mut out = vec![false; m * ng];
    for c in 0..m {
        for (gi, g) in groups.iter().enumerate() {
            if g.is_empty() {
                continue;
            }
            let sum: f64 = g
                .iter()
                .map(|&other| f64::from(ml.get(c * m + other).copied().unwrap_or(0.0)))
                .sum();
            if sum / (g.len() as f64) > 0.0
                && let Some(slot) = out.get_mut(c * ng + gi)
            {
                *slot = true;
            }
        }
    }
    out
}

fn rel_span(mat: &[bool], c: usize, ng: usize, own: usize) -> (usize, usize) {
    let mut lo = own;
    let mut hi = own;
    while lo > 0 && mat.get(c * ng + (lo - 1)).copied().unwrap_or(false) {
        lo -= 1;
    }
    while hi + 1 < ng && mat.get(c * ng + (hi + 1)).copied().unwrap_or(false) {
        hi += 1;
    }
    (lo, hi)
}

fn geo_span(lo_v: f32, hi_v: f32, bands: &[(f32, f32)], own: usize) -> (usize, usize) {
    let mut first = own;
    let mut last = own;
    for (k, &(a, b)) in bands.iter().enumerate() {
        if hi_v.min(b) - lo_v.max(a) > 0.5 * (b - a) {
            first = first.min(k);
            last = last.max(k);
        }
    }
    (first, last)
}

fn median_group_center(cb: &[[f32; 4]], group: &[usize], vertical: bool) -> f32 {
    let vals: Vec<f32> = group
        .iter()
        .filter_map(|&c| {
            cb.get(c).map(|b| {
                if vertical {
                    (b[1] + b[3]) * 0.5
                } else {
                    (b[0] + b[2]) * 0.5
                }
            })
        })
        .collect();
    median_f32(&vals)
}

fn join_cell_words(ws: &[usize], words: &[TableWord]) -> String {
    let mut sorted = ws.to_vec();
    sorted.sort_by(|&a, &b| {
        let wa = words.get(a);
        let wb = words.get(b);
        match (wa, wb) {
            (Some(wa), Some(wb)) => wa
                .line
                .cmp(&wb.line)
                .then_with(|| wa.box_coords[0].total_cmp(&wb.box_coords[0])),
            _ => a.cmp(&b),
        }
    });
    let joined = sorted
        .iter()
        .filter_map(|&i| words.get(i).map(|w| w.text.as_str()))
        .collect::<Vec<_>>()
        .join(" ");
    let stripped = strip_leader_dots(&joined);
    if stripped.is_empty() {
        joined
    } else {
        stripped.to_string()
    }
}

/// Strip trailing space-separated runs of leader dots (`(\s+[.·…]+)+$`).
fn strip_leader_dots(s: &str) -> &str {
    let mut end = s.len();
    loop {
        let prefix = &s[..end];
        let mut idx = end;
        let mut saw_dot = false;
        for (byte_pos, ch) in prefix.char_indices().rev() {
            if matches!(ch, '.' | '·' | '…') {
                saw_dot = true;
                idx = byte_pos;
            } else {
                break;
            }
        }
        if !saw_dot {
            break;
        }
        let before_dots = &s[..idx];
        let mut ws_start = idx;
        let mut saw_ws = false;
        for (byte_pos, ch) in before_dots.char_indices().rev() {
            if ch.is_whitespace() {
                saw_ws = true;
                ws_start = byte_pos;
            } else {
                break;
            }
        }
        if !saw_ws {
            break;
        }
        end = ws_start;
    }
    &s[..end]
}

fn escape_html_text(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for ch in s.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            _ => out.push(ch),
        }
    }
    out
}

fn unescape_html(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(amp) = rest.find('&') {
        out.push_str(&rest[..amp]);
        let after = &rest[amp..];
        if let Some(semi) = after.find(';') {
            let entity = &after[1..semi];
            let decoded = match entity {
                "amp" => Some("&"),
                "lt" => Some("<"),
                "gt" => Some(">"),
                "quot" => Some("\""),
                "apos" | "#39" | "#x27" => Some("'"),
                "nbsp" => Some("\u{00A0}"),
                _ => None,
            };
            if let Some(rep) = decoded {
                out.push_str(rep);
                rest = &after[semi + 1..];
                continue;
            }
        }
        out.push('&');
        rest = &after[1..];
    }
    out.push_str(rest);
    out
}

fn strip_html_tags(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut in_tag = false;
    for ch in s.chars() {
        if ch == '<' {
            in_tag = true;
            out.push(' ');
        } else if ch == '>' {
            in_tag = false;
        } else if !in_tag {
            out.push(ch);
        }
    }
    out
}

fn find_tag_start(haystack: &str, tag: &str) -> Option<usize> {
    let open = format!("<{tag}");
    let bytes = haystack.as_bytes();
    let mut pos = 0usize;
    while let Some(rel) = haystack.get(pos..)?.find(&open) {
        let abs = pos + rel;
        let next_idx = abs + open.len();
        let next_byte = bytes.get(next_idx).copied();
        if matches!(next_byte, Some(b'>' | b' ' | b'\t' | b'\n' | b'\r')) {
            return Some(abs);
        }
        pos = abs + 1;
    }
    None
}

fn find_closing_tag(haystack: &str, tag: &str) -> Option<usize> {
    let close = format!("</{tag}>");
    haystack.find(&close)
}

fn find_next_cell_tag(haystack: &str) -> Option<(usize, bool)> {
    let td = find_tag_start(haystack, "td");
    let th = find_tag_start(haystack, "th");
    match (td, th) {
        (Some(a), Some(b)) => {
            if a < b {
                Some((a, false))
            } else {
                Some((b, true))
            }
        }
        (Some(a), None) => Some((a, false)),
        (None, Some(b)) => Some((b, true)),
        (None, None) => None,
    }
}

fn parse_attr_usize(attrs: &str, name: &str) -> Option<usize> {
    let needle = format!("{name}=\"");
    let start = attrs.find(&needle)? + needle.len();
    let rest = attrs.get(start..)?;
    let end = rest.find('"')?;
    rest.get(..end)?.parse::<usize>().ok()
}

fn group_rows_by_cy(boxes: &[[f32; 4]]) -> Vec<Vec<usize>> {
    let hts: Vec<f32> = boxes.iter().map(|b| b[3] - b[1]).collect();
    let h = median_f32(&hts).max(1.0);
    let cys: Vec<f32> = boxes.iter().map(|b| (b[1] + b[3]) * 0.5).collect();

    let mut order: Vec<usize> = (0..boxes.len()).collect();
    order.sort_by(|&a, &b| {
        let ca = cys.get(a).copied().unwrap_or(0.0);
        let cb = cys.get(b).copied().unwrap_or(0.0);
        ca.total_cmp(&cb)
    });

    let mut rows: Vec<Vec<usize>> = Vec::new();
    for i in order {
        let cy = cys.get(i).copied().unwrap_or(0.0);
        let fits = if let Some(last) = rows.last() {
            let mean: f32 = last
                .iter()
                .map(|&j| cys.get(j).copied().unwrap_or(0.0))
                .sum::<f32>()
                / (last.len().max(1) as f32);
            (cy - mean).abs() < 0.5 * h
        } else {
            false
        };
        if fits {
            if let Some(last) = rows.last_mut() {
                last.push(i);
            }
        } else {
            rows.push(vec![i]);
        }
    }
    for r in &mut rows {
        r.sort_by(|&a, &b| {
            let xa = boxes.get(a).map_or(0.0_f32, |bx| bx[0]);
            let xb = boxes.get(b).map_or(0.0_f32, |bx| bx[0]);
            xa.total_cmp(&xb)
        });
    }
    rows
}

fn merge_wrapped_rows(rows: Vec<Vec<usize>>, boxes: &[[f32; 4]]) -> Vec<Vec<usize>> {
    if rows.len() < 3 {
        return rows;
    }
    let hts: Vec<f32> = boxes.iter().map(|b| b[3] - b[1]).collect();
    let h = median_f32(&hts).max(1.0);
    let mut gaps = Vec::with_capacity(rows.len() - 1);
    for pair in rows.windows(2) {
        if let [cur, nxt] = pair {
            let cur_max_y = cur
                .iter()
                .filter_map(|&i| boxes.get(i).map(|b| b[3]))
                .fold(f32::NEG_INFINITY, f32::max);
            let nxt_min_y = nxt
                .iter()
                .filter_map(|&i| boxes.get(i).map(|b| b[1]))
                .fold(f32::INFINITY, f32::min);
            gaps.push(nxt_min_y - cur_max_y);
        }
    }
    let med = median_f32(&gaps);
    let mut iter = rows.into_iter();
    let Some(first) = iter.next() else {
        return Vec::new();
    };
    let mut prev_len = first.len();
    let mut out = vec![first];
    for (g, r) in gaps.into_iter().zip(iter) {
        let r_len = r.len();
        if g < 0.5 * med && g < 0.6 * h && r_len < prev_len {
            if let Some(last) = out.last_mut() {
                last.extend(r);
            }
        } else {
            out.push(r);
        }
        prev_len = r_len;
    }
    out
}

fn text_class_features(text: &str) -> [f32; 6] {
    let chars: Vec<char> = if text.is_empty() {
        vec![' ']
    } else {
        text.chars().collect()
    };
    let denom = chars.len().max(1) as f32;
    let mut digit = 0.0_f32;
    let mut alpha = 0.0_f32;
    let mut upper = 0.0_f32;
    let mut punct = 0.0_f32;
    let mut sym = 0.0_f32;
    let mut wide = false;

    for ch in chars {
        if is_unicode_digit(ch) {
            digit += 1.0;
        }
        if ch.is_alphabetic() {
            alpha += 1.0;
        }
        if ch.is_uppercase() {
            upper += 1.0;
        }
        if is_unicode_punct(ch) {
            punct += 1.0;
        } else if is_unicode_symbol(ch) {
            sym += 1.0;
        }
        if (ch as u32) > 0x2E7F {
            wide = true;
        }
    }
    [
        digit / denom,
        alpha / denom,
        upper / denom,
        punct / denom,
        sym / denom,
        if wide { 1.0 } else { 0.0 },
    ]
}

fn is_unicode_digit(ch: char) -> bool {
    ch.is_ascii_digit()
        || matches!(
            ch,
            '\u{00B2}' | '\u{00B3}' | '\u{00B9}' | '\u{2070}'..='\u{2089}'
        )
}

fn is_unicode_punct(ch: char) -> bool {
    if ch.is_ascii_punctuation() {
        return !matches!(ch, '$' | '+' | '<' | '=' | '>' | '^' | '`' | '|' | '~');
    }
    matches!(
        ch,
        '\u{00A1}'
            | '\u{00A7}'
            | '\u{00AB}'
            | '\u{00B6}'
            | '\u{00B7}'
            | '\u{00BB}'
            | '\u{00BF}'
            | '\u{2010}'..='\u{2027}'
            | '\u{2030}'..='\u{2043}'
            | '\u{3001}'..='\u{3003}'
            | '\u{FF01}'..='\u{FF03}'
            | '\u{FF05}'..='\u{FF0A}'
            | '\u{FF0C}'..='\u{FF0F}'
            | '\u{FF1A}'
            | '\u{FF1B}'
            | '\u{FF1F}'
            | '\u{FF20}'
    )
}

fn is_unicode_symbol(ch: char) -> bool {
    if matches!(ch, '$' | '+' | '<' | '=' | '>' | '^' | '`' | '|' | '~') {
        return true;
    }
    matches!(
        ch,
        '\u{00A2}'..='\u{00A6}'
            | '\u{00A8}'
            | '\u{00A9}'
            | '\u{00AC}'
            | '\u{00AE}'..='\u{00B1}'
            | '\u{00B4}'
            | '\u{00B8}'
            | '\u{00D7}'
            | '\u{00F7}'
            | '\u{2044}'
            | '\u{20A0}'..='\u{20CF}'
            | '\u{2100}'..='\u{27BF}'
    )
}

fn is_latin_letter(ch: char) -> bool {
    let cp = ch as u32;
    matches!(
        cp,
        0x0041..=0x005A
            | 0x0061..=0x007A
            | 0x00AA
            | 0x00BA
            | 0x00C0..=0x00D6
            | 0x00D8..=0x00F6
            | 0x00F8..=0x02AF
            | 0x1E00..=0x1EFF
            | 0x2C60..=0x2C7F
            | 0xA720..=0xA7FF
            | 0xAB30..=0xAB6F
    )
}

/// Compact NFKC compatibility normalization for Latin OCR tokens.
fn nfkc_compat(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for ch in s.chars() {
        match ch {
            '\u{00A0}' => out.push(' '),
            '\u{FB00}' => out.push_str("ff"),
            '\u{FB01}' => out.push_str("fi"),
            '\u{FB02}' => out.push_str("fl"),
            '\u{FB03}' => out.push_str("ffi"),
            '\u{FB04}' => out.push_str("ffl"),
            '\u{00B2}' => out.push('2'),
            '\u{00B3}' => out.push('3'),
            '\u{00B9}' => out.push('1'),
            '\u{2026}' => out.push_str("..."),
            '\u{FF01}'..='\u{FF5E}' => {
                if let Some(ascii) = char::from_u32((ch as u32) - 0xFEE0) {
                    out.push(ascii);
                }
            }
            _ => out.push(ch),
        }
    }
    out
}

fn crc32_ieee(bytes: &[u8]) -> u32 {
    let mut crc = 0xFFFF_FFFF_u32;
    for &b in bytes {
        crc ^= u32::from(b);
        for _ in 0..8 {
            if (crc & 1) != 0 {
                crc = (crc >> 1) ^ 0xEDB8_8320;
            } else {
                crc >>= 1;
            }
        }
    }
    !crc
}

fn is_numeric_cell(s: &str) -> bool {
    !s.is_empty()
        && s.chars().all(|c| {
            c.is_whitespace()
                || c.is_ascii_digit()
                || matches!(
                    c,
                    '$' | '€'
                        | '£'
                        | '¥'
                        | '%'
                        | '('
                        | ')'
                        | '+'
                        | '-'
                        | '–'
                        | '.'
                        | ','
                        | ':'
                        | '/'
                )
        })
}

fn count_math_tokens(s: &str) -> usize {
    let chars: Vec<char> = s.chars().collect();
    let mut i = 0usize;
    let mut count = 0usize;
    while i < chars.len() {
        let ch = chars.get(i).copied().unwrap_or(' ');
        if ch == '\\' && chars.get(i + 1).is_some_and(char::is_ascii_alphabetic) {
            count += 1;
            i += 2;
            while chars.get(i).is_some_and(char::is_ascii_alphabetic) {
                i += 1;
            }
            continue;
        }
        if matches!(
            ch,
            '$' | '='
                | '+'
                | '×'
                | '÷'
                | '±'
                | '∑'
                | '∫'
                | '√'
                | '∞'
                | '≤'
                | '≥'
                | '≠'
                | '≈'
                | '^'
                | '_'
                | '{'
                | '}'
        ) {
            count += 1;
        }
        i += 1;
    }
    count
}

fn is_whole_math(s: &str) -> bool {
    let Some(inner) = s.strip_prefix('$').and_then(|t| t.strip_suffix('$')) else {
        return false;
    };
    !inner.is_empty() && !inner.contains('$')
}

fn ends_with_sentence_punct(s: &str) -> bool {
    s.chars()
        .last()
        .is_some_and(|c| matches!(c, '.' | '!' | '?' | '。' | '！' | '？'))
}

fn parse_f64_array(val: &serde_json::Value, key: &str, expected_len: usize) -> Result<Vec<f64>> {
    let arr = val
        .get(key)
        .and_then(serde_json::Value::as_array)
        .ok_or_else(|| Error::Model(format!("table_verify missing `{key}` array")))?;
    if arr.len() != expected_len {
        return Err(Error::Model(format!(
            "table_verify `{key}` length {} does not match feature count {expected_len}",
            arr.len()
        )));
    }
    arr.iter()
        .map(|v| {
            v.as_f64()
                .ok_or_else(|| Error::Model(format!("table_verify `{key}` contains non-number")))
        })
        .collect()
}

fn median_from_hist(hist: &[usize; 256], total: usize) -> u8 {
    // Match numpy.percentile(c, 50) -> int(...) for uint8 values.
    let x = 0.5 * ((total.saturating_sub(1)) as f64);
    let i_lo = trunc_clamp_usize(x.floor(), total.saturating_sub(1));
    let i_hi = (i_lo + 1).min(total.saturating_sub(1));
    let g = x - x.floor();

    let mut cum = 0usize;
    let mut v_lo = 0_u8;
    let mut v_hi = 0_u8;
    let mut found_lo = false;
    for (val, &cnt) in hist.iter().enumerate() {
        cum += cnt;
        if !found_lo && cum > i_lo {
            #[expect(
                clippy::cast_possible_truncation,
                reason = "histogram index is in 0..256"
            )]
            {
                v_lo = val as u8;
            }
            found_lo = true;
        }
        if cum > i_hi {
            #[expect(
                clippy::cast_possible_truncation,
                reason = "histogram index is in 0..256"
            )]
            {
                v_hi = val as u8;
            }
            break;
        }
    }
    let interp = f64::from(v_lo) + (f64::from(v_hi) - f64::from(v_lo)) * g;
    #[expect(
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        reason = "interpolated uint8 percentile is in [0.0, 255.0]"
    )]
    let out = interp.clamp(0.0, 255.0) as u8;
    out
}

fn median_f32(vals: &[f32]) -> f32 {
    if vals.is_empty() {
        return 0.0;
    }
    let mut s = vals.to_vec();
    s.sort_by(f32::total_cmp);
    let mid = s.len() / 2;
    if s.len().is_multiple_of(2) {
        let a = s.get(mid - 1).copied().unwrap_or(0.0);
        let b = s.get(mid).copied().unwrap_or(0.0);
        (a + b) * 0.5
    } else {
        s.get(mid).copied().unwrap_or(0.0)
    }
}

fn median_f64(vals: &[f64]) -> f64 {
    if vals.is_empty() {
        return 0.0;
    }
    let mut s = vals.to_vec();
    s.sort_by(f64::total_cmp);
    let mid = s.len() / 2;
    if s.len().is_multiple_of(2) {
        let a = s.get(mid - 1).copied().unwrap_or(0.0);
        let b = s.get(mid).copied().unwrap_or(0.0);
        (a + b) * 0.5
    } else {
        s.get(mid).copied().unwrap_or(0.0)
    }
}

fn mean_f64(vals: &[f64]) -> f64 {
    if vals.is_empty() {
        return 0.0;
    }
    vals.iter().sum::<f64>() / (vals.len() as f64)
}

fn std_f64(vals: &[f64]) -> f64 {
    if vals.is_empty() {
        return 0.0;
    }
    let m = mean_f64(vals);
    let var = vals.iter().map(|&v| (v - m) * (v - m)).sum::<f64>() / (vals.len() as f64);
    var.sqrt()
}

fn sigmoid_f32(x: f32) -> f32 {
    1.0 / (1.0 + (-x).exp())
}

fn set_f32(slice: &mut [f32], idx: usize, val: f32) {
    if let Some(slot) = slice.get_mut(idx) {
        *slot = val;
    }
}

#[expect(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    reason = "value is clamped to [0, limit] before casting to usize"
)]
fn trunc_clamp_usize(v: f64, limit: usize) -> usize {
    if !v.is_finite() || v <= 0.0 {
        0
    } else {
        v.trunc().min(limit as f64) as usize
    }
}

#[expect(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    reason = "value is clamped to [0, limit] before casting to usize"
)]
fn floor_clamp_usize(v: f64, limit: usize) -> usize {
    if !v.is_finite() || v <= 0.0 {
        0
    } else {
        v.floor().min(limit as f64) as usize
    }
}

#[expect(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    reason = "value is clamped to [0, limit] before casting to usize"
)]
fn ceil_clamp_usize(v: f64, limit: usize) -> usize {
    if !v.is_finite() || v <= 0.0 {
        0
    } else {
        v.ceil().min(limit as f64) as usize
    }
}

fn trunc_sub_clamp(v: f64, offset: usize, limit: usize) -> usize {
    let iv = if !v.is_finite() {
        0_isize
    } else {
        #[expect(
            clippy::cast_possible_truncation,
            reason = "clamped to isize range before truncating"
        )]
        {
            v.trunc().clamp(isize::MIN as f64, isize::MAX as f64) as isize
        }
    };
    let off = isize::try_from(offset).unwrap_or(isize::MAX);
    let diff = iv.saturating_sub(off);
    if diff <= 0 {
        0
    } else {
        usize::try_from(diff).unwrap_or(limit).min(limit)
    }
}

fn ceil_sub_clamp(v: f64, offset: usize, limit: usize) -> usize {
    let iv = if !v.is_finite() {
        0_isize
    } else {
        #[expect(
            clippy::cast_possible_truncation,
            reason = "clamped to isize range before ceiling"
        )]
        {
            v.ceil().clamp(isize::MIN as f64, isize::MAX as f64) as isize
        }
    };
    let off = isize::try_from(offset).unwrap_or(isize::MAX);
    let diff = iv.saturating_sub(off);
    if diff <= 0 {
        0
    } else {
        usize::try_from(diff).unwrap_or(limit).min(limit)
    }
}

#[expect(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    reason = "positive finite rounded value fits in usize"
)]
fn py_round_usize(v: f64) -> usize {
    if !v.is_finite() || v <= 0.0 {
        0
    } else {
        v.round_ties_even().min(65_536.0) as usize
    }
}
