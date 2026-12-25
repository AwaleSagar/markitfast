// Copyright 2025-2026 Datalab (Indra OCR)
// Ported from `indra_ocr` 1.3.1 (`pipeline.py`), licensed under the Apache
// License, Version 2.0 (the "License"); you may not use this file except in
// compliance with the License. You may obtain a copy of the License at
// http://www.apache.org/licenses/LICENSE-2.0

//! Page orientation detection, quarter-turn disambiguation, and deskewing.
//!
//! Ports Indra OCR 1.3.1's `estimate_skew`, `preview`, `rotate_page`,
//! `unrotate_box`, `orient_input`, `orientation_probs`, `orientation`,
//! `read_turn`, `read_half_turn`, `upright`, and `_turn` from `pipeline.py`:
//! - Estimates small page tilt (`±45°`) via coarse-to-fine horizontal ink
//!   profile sharpness.
//! - Classifies 0° / 90° / 180° / 270° / vertical page orientation using the
//!   embedded `orient.onnx` model.
//! - Disambiguates low-confidence sideways predictions (`read_turn`) and
//!   verifies 180° predictions (`read_half_turn`) by reading up to 8 longest
//!   lines with `det.onnx` + `rec.onnx`.
//! - Rotates and deskews the page image so downstream detection and recognition
//!   operate on an upright, level page.

use crate::detect::{DetectOptions, LineBox, detect_with_options};
use crate::error::{Error, Result};
use crate::model::{ModelRunner, ORIENT_INPUT_SIDE, ORIENT_NUM_CLASSES};
use crate::raster::{BorderMode, Gray, check_dimensions, rotation_matrix_2d};
use crate::recognize::{RecognizeOptions, recognize_boxes};

/// Square input side length expected by `orient.onnx` (768 px).
pub const ORIENT_SIDE: usize = ORIENT_INPUT_SIDE;

/// Maximum long side in pixels for the preview image shared by skew estimation
/// and orientation classification.
pub const PREVIEW_SIDE: usize = 1600;

/// Default fine thumbnail side length in pixels for [`estimate_skew`].
pub const SKEW_SIDE: usize = 800;

/// Most threads used to score candidate skew angles.
const SKEW_THREADS: usize = 4;

/// Minimum `orient.onnx` class probability required to apply a turn directly.
pub const ORIENT_MIN: f32 = 0.95;

/// Class index produced by `orient.onnx` for pages set in vertical columns.
pub const VERTICAL: u8 = 4;

/// Combined sideways probability mass (`p[1] + p[3] + p[VERTICAL]`) above which
/// [`read_turn`] disambiguates an uncertain orientation prediction.
pub const SIDEWAYS_MASS: f32 = 0.8;

/// Maximum number of longest text lines recognized per candidate turn during
/// [`read_turn`] and [`read_half_turn`].
pub const SIDEWAYS_LINES: usize = 8;

/// Maximum tilt angle in degrees searched in each direction by [`estimate_skew`].
pub const DESKEW_MAX: f64 = 45.0;

/// Minimum absolute skew angle in degrees required to trigger deskew rotation.
pub const DESKEW_MIN: f64 = 0.3;

/// Mean ink threshold below which a page is treated as blank by [`estimate_skew`].
const BLANK_INK_MEAN: f64 = 0.003 * 255.0;

/// Configuration for [`upright`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct OrientOptions {
    /// Whether to run `orient.onnx` to detect 90°/180°/270°/vertical turns
    /// (default: `true`). Ignored when `rotation` is `Some`.
    pub turn: bool,
    /// Optional known counter-clockwise content rotation in degrees (must be a
    /// multiple of 90). When set, `orient.onnx` is skipped and this turn is
    /// undone directly.
    pub rotation: Option<i32>,
    /// Minimum class probability required to accept `orient.onnx`'s top class
    /// directly (default: [`ORIENT_MIN`]).
    pub orient_min: f32,
    /// Maximum long side for the downscaled preview image (default: [`PREVIEW_SIDE`]).
    pub preview_side: usize,
    /// Fine thumbnail long side for [`estimate_skew`] (default: [`SKEW_SIDE`]).
    pub skew_side: usize,
}

impl Default for OrientOptions {
    fn default() -> Self {
        Self {
            turn: true,
            rotation: None,
            orient_min: ORIENT_MIN,
            preview_side: PREVIEW_SIDE,
            skew_side: SKEW_SIDE,
        }
    }
}

/// Output of [`upright`]: the upright, deskewed page and orientation metadata.
#[derive(Debug, Clone, PartialEq)]
pub struct OrientResult {
    /// Upright, deskewed grayscale page image.
    pub image: Gray,
    /// Quarter turns undone (`0`, `1`, `2`, `3`), or [`VERTICAL`] (`4`).
    pub quarter_turns: u8,
    /// Content rotation undone in degrees counter-clockwise (`0`, `90`, `180`,
    /// `270`; always `0` when `vertical` is `true`).
    pub rotation_deg: u16,
    /// Initial skew angle in degrees estimated on the input page before turning.
    pub initial_skew_deg: f64,
    /// Final skew angle in degrees undone on the turned page (`0.0` if below
    /// [`DESKEW_MIN`]).
    pub skew_deg: f64,
    /// Whether the page was classified as vertical columns (`quarter_turns == VERTICAL`).
    pub vertical: bool,
    /// Raw 5-class probabilities from `orient.onnx`, if the model was executed.
    pub probs: Option<[f32; ORIENT_NUM_CLASSES]>,
}

/// Convert a counter-clockwise rotation in degrees (a multiple of 90) into
/// quarter turns in `0..=3`.
///
/// Matches `pipeline.quarter_turns` in Indra OCR 1.3.1.
///
/// # Errors
///
/// Returns [`Error::InvalidInput`] if `rotation_deg` is not a multiple of 90.
pub fn quarter_turns(rotation_deg: i32) -> Result<u8> {
    if rotation_deg % 90 != 0 {
        return Err(Error::InvalidInput(format!(
            "rotation must be a multiple of 90 degrees, not {rotation_deg}"
        )));
    }
    let turns = (rotation_deg.div_euclid(90)).rem_euclid(4);
    #[expect(
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        reason = "rem_euclid(4) is guaranteed to be in 0..=3"
    )]
    Ok(turns as u8)
}

/// Downscale `gray` once so its long side is at most `side` pixels using
/// `INTER_AREA` averaging.
///
/// If `gray.width().max(gray.height()) <= side`, returns a clone of `gray`.
/// Matches `pipeline.preview` in Indra OCR 1.3.1.
///
/// # Errors
///
/// Returns [`Error::InvalidInput`] if `side == 0`, or a raster error if
/// resizing fails.
pub fn preview(gray: &Gray, side: usize) -> Result<Gray> {
    if side == 0 {
        return Err(Error::InvalidInput(
            "preview side must be at least 1".to_string(),
        ));
    }
    let h = gray.height();
    let w = gray.width();
    let max_side = h.max(w);
    if max_side <= side {
        return Ok(gray.clone());
    }
    let scale = (side as f64) / (max_side as f64);
    let dst_w = py_round_min_one((w as f64) * scale);
    let dst_h = py_round_min_one((h as f64) * scale);
    gray.resize_area(dst_w, dst_h)
}

/// Rotate a grayscale page counter-clockwise by `degrees` about its center,
/// preserving dimensions and replicating border pixels.
///
/// Matches `pipeline.rotate_page` (`cv2.warpAffine` with `BORDER_REPLICATE`).
///
/// # Errors
///
/// Returns an error if the image exceeds raster dimension limits.
pub fn rotate_page(gray: &Gray, degrees: f64) -> Result<Gray> {
    gray.rotate(degrees, BorderMode::Replicate)
}

/// Map a bounding box `[x0, y0, x1, y1]` from `rotate_page(gray, degrees)` back
/// to the coordinate frame of `gray` before deskewing.
///
/// Computes the axis-aligned bounding box of the four inverse-rotated corners,
/// clamped to `[0, width] x [0, height]` and rounded to 0.1 pixels, matching
/// `pipeline.unrotate_box` in Indra OCR 1.3.1.
#[must_use]
pub fn unrotate_box(box_coords: [f32; 4], degrees: f64, width: usize, height: usize) -> [f32; 4] {
    let w = width as f64;
    let h = height as f64;
    let mat = rotation_matrix_2d(w / 2.0, h / 2.0, -degrees, 1.0);
    let [x0, y0, x1, y1] = box_coords.map(f64::from);
    let corners = [(x0, y0), (x1, y0), (x0, y1), (x1, y1)];

    let mut min_x = f64::INFINITY;
    let mut min_y = f64::INFINITY;
    let mut max_x = f64::NEG_INFINITY;
    let mut max_y = f64::NEG_INFINITY;

    for (cx, cy) in corners {
        let rx = mat[0][0] * cx + mat[0][1] * cy + mat[0][2];
        let ry = mat[1][0] * cx + mat[1][1] * cy + mat[1][2];
        min_x = min_x.min(rx);
        min_y = min_y.min(ry);
        max_x = max_x.max(rx);
        max_y = max_y.max(ry);
    }

    [
        round_tenths_f32(min_x.clamp(0.0, w)),
        round_tenths_f32(min_y.clamp(0.0, h)),
        round_tenths_f32(max_x.clamp(0.0, w)),
        round_tenths_f32(max_y.clamp(0.0, h)),
    ]
}

/// Prepare the `[side * side]` float32 ink map (`1.0` = ink, `0.0` = paper)
/// expected by `orient.onnx`.
///
/// Scales the page so its long side equals `side` via `INTER_AREA` and pads the
/// bottom and right with `0.0`, matching `pipeline.orient_input`.
///
/// # Errors
///
/// Returns [`Error::InvalidInput`] if `side == 0`, or an error if dimensions
/// exceed safe raster limits.
pub fn orient_input(gray: &Gray, side: usize) -> Result<Vec<f32>> {
    if side == 0 {
        return Err(Error::InvalidInput(
            "orient_input side must be at least 1".to_string(),
        ));
    }
    let total = check_dimensions(side, side)?;
    let h = gray.height();
    let w = gray.width();
    let scale = (side as f64) / (h.max(w) as f64);
    let dst_w = py_round_min_one((w as f64) * scale).min(side);
    let dst_h = py_round_min_one((h as f64) * scale).min(side);
    let small = gray.resize_area(dst_w, dst_h)?;

    let mut out = vec![0.0_f32; total];
    for y in 0..dst_h {
        let src_row = small.row(y).ok_or_else(|| {
            Error::InvalidInput(format!("orient thumbnail missing row {y} of {dst_h}"))
        })?;
        let dst_start = y * side;
        let dst_row = out
            .get_mut(dst_start..dst_start + dst_w)
            .ok_or_else(|| Error::InvalidInput("orient buffer row out of bounds".to_string()))?;
        for (dst_px, &src_px) in dst_row.iter_mut().zip(src_row.iter()) {
            *dst_px = 1.0 - f32::from(src_px) / 255.0;
        }
    }
    Ok(out)
}

/// Estimate the counter-clockwise skew angle in degrees (`±45°`) that levels
/// the text rows of `gray`.
///
/// Uses Indra OCR 1.3.1's 3-stage coarse-to-fine search (`2.0°` on a
/// `side * 3 / 16` thumbnail, then `0.5°` and `0.1°` on a `side` thumbnail)
/// maximizing the squared row-to-row difference of the horizontal ink profile.
/// Blank pages (mean ink `< 0.003 * 255`) return `0.0`.
///
/// If `cancel` is provided, it is polled before each search stage and angle
/// evaluation; returning `true` aborts with [`Error::Cancelled`].
///
/// # Errors
///
/// Returns [`Error::InvalidInput`] if `side == 0`, [`Error::Cancelled`] if
/// cancelled, or a raster error if resizing/rotation fails.
pub fn estimate_skew(
    gray: &Gray,
    side: usize,
    mut cancel: Option<&mut dyn FnMut() -> bool>,
) -> Result<f64> {
    if side == 0 {
        return Err(Error::InvalidInput(
            "estimate_skew side must be at least 1".to_string(),
        ));
    }
    check_cancelled(&mut cancel)?;

    let fine = ink_thumb(gray, side)?;
    let sum: u64 = fine.as_slice().iter().map(|&v| u64::from(v)).sum();
    let mean = (sum as f64) / (fine.len() as f64);
    if mean < BLANK_INK_MEAN {
        return Ok(0.0);
    }

    let coarse_side = (side * 3 / 16).max(1);
    let coarse = ink_thumb(gray, coarse_side)?;

    // Stage 1: coarse 2-degree grid over [-DESKEW_MAX, +DESKEW_MAX].
    let mut grid = Vec::with_capacity(46);
    let mut angle = -DESKEW_MAX;
    while angle <= DESKEW_MAX + 1e-6 {
        grid.push(angle);
        angle += 2.0;
    }

    check_cancelled(&mut cancel)?;
    let scores = sharpness_scores(&coarse, &grid)?;

    // Pick the two highest-scoring coarse angles (matching np.argsort(scores)[-2:]) plus 0.0.
    let mut order: Vec<usize> = (0..scores.len()).collect();
    order.sort_by(|&i, &j| {
        let si = scores.get(i).copied().unwrap_or(f64::NEG_INFINITY);
        let sj = scores.get(j).copied().unwrap_or(f64::NEG_INFINITY);
        si.total_cmp(&sj)
    });

    let mut starts: Vec<f64> = vec![0.0];
    let top_start = order.len().saturating_sub(2);
    if let Some(top_indices) = order.get(top_start..) {
        for &idx in top_indices {
            if let Some(&a0) = grid.get(idx)
                && !starts.iter().any(|&s| (s - a0).abs() < 1e-9)
            {
                starts.push(a0);
            }
        }
    }

    // Stage 2: 0.5-degree refinement around each start on the full `side` thumbnail.
    let mut near_angles: Vec<f64> = Vec::new();
    for &a0 in &starts {
        let mut a = a0 - 2.0;
        while a <= a0 + 2.0 + 1e-6 {
            if !near_angles
                .iter()
                .any(|&existing| (existing - a).abs() < 1e-9)
            {
                near_angles.push(a);
            }
            a += 0.5;
        }
    }

    let mut best_near_angle = 0.0_f64;
    let mut best_near_score = f64::NEG_INFINITY;
    check_cancelled(&mut cancel)?;
    let near_scores = sharpness_scores(&fine, &near_angles)?;
    for (&a, &score) in near_angles.iter().zip(&near_scores) {
        if score > best_near_score {
            best_near_score = score;
            best_near_angle = a;
        }
    }

    // Stage 3: 0.1-degree refinement around the best 0.5-degree angle.
    // Compute exact tenths (`tenths / 10.0`) so boundary values like `-0.3` do
    // not fall just below `DESKEW_MIN` due to binary float accumulation.
    let base_tenths = (best_near_angle * 10.0).round();
    let mut best_angle = best_near_angle;
    let mut best_score = f64::NEG_INFINITY;
    check_cancelled(&mut cancel)?;
    let tenths: Vec<f64> = (-5_i32..=5)
        .map(|step| (base_tenths + f64::from(step)) / 10.0)
        .collect();
    let tenth_scores = sharpness_scores(&fine, &tenths)?;
    for (&a, &score) in tenths.iter().zip(&tenth_scores) {
        if score > best_score {
            best_score = score;
            best_angle = a;
        }
    }

    Ok(best_angle)
}

/// Run `orient.onnx` on `gray` and return the 5 class probabilities
/// `[p_0, p_90, p_180, p_270, p_vertical]`.
///
/// Matches `OrtOCR.orientation_probs` in Indra OCR 1.3.1.
///
/// # Errors
///
/// Returns an error if input preprocessing fails, `orient.onnx` fails to run,
/// or the output does not contain 5 probabilities.
pub fn orientation_probs(runner: &ModelRunner, gray: &Gray) -> Result<[f32; ORIENT_NUM_CLASSES]> {
    let input = orient_input(gray, ORIENT_SIDE)?;
    let out = runner.run_orient(&input, 1)?;
    let slice = out
        .data
        .get(..ORIENT_NUM_CLASSES)
        .ok_or_else(|| Error::InvalidShape {
            model: "orient",
            output: "p",
            detail: format!(
                "expected at least {ORIENT_NUM_CLASSES} probabilities, got {}",
                out.data.len()
            ),
        })?;
    let mut probs = [0.0_f32; ORIENT_NUM_CLASSES];
    probs.copy_from_slice(slice);
    Ok(probs)
}

/// Predict the page's quarter-turn class (`0..=3` or [`VERTICAL`]) from
/// `orient.onnx`, returning `0` when no class exceeds `orient_min`.
///
/// Matches `OrtOCR.orientation` in Indra OCR 1.3.1.
///
/// # Errors
///
/// Returns an error if [`orientation_probs`] fails.
pub fn orientation(runner: &ModelRunner, gray: &Gray, orient_min: f32) -> Result<u8> {
    let probs = orientation_probs(runner, gray)?;
    let (k, max_p) = argmax_probs(&probs);
    Ok(if max_p > orient_min { k } else { 0 })
}

/// Apply quarter-turn `k` (or [`VERTICAL`]) and deskew `gray`.
///
/// If `k` is `1`, `3`, or [`VERTICAL`], skew is re-estimated on the turned page
/// (using `small` if provided, otherwise the turned full page) because former
/// columns become rows. If the resulting skew angle has `|a| >= DESKEW_MIN`,
/// the page is deskewed with [`rotate_page`]; otherwise the returned skew is
/// `0.0`.
///
/// Matches `OrtOCR._turn` in Indra OCR 1.3.1.
///
/// # Errors
///
/// Returns [`Error::Cancelled`] if cancelled, or an error if rotation or skew
/// estimation fails.
pub fn apply_turn(
    gray: &Gray,
    k: u8,
    initial_skew: f64,
    small: Option<&Gray>,
    skew_side: usize,
    mut cancel: Option<&mut dyn FnMut() -> bool>,
) -> Result<(Gray, u8, f64)> {
    check_cancelled(&mut cancel)?;
    let ccw_turns = undo_ccw_turns(k);
    let mut turned = if ccw_turns == 0 {
        gray.clone()
    } else {
        gray.rot90(ccw_turns)?
    };

    let mut skew = initial_skew;
    if matches!(k, 1 | 3 | VERTICAL) {
        if let Some(s) = small {
            let s_turned = s.rot90(ccw_turns)?;
            skew = estimate_skew(&s_turned, skew_side, reborrow_cancel(&mut cancel))?;
        } else {
            skew = estimate_skew(&turned, skew_side, reborrow_cancel(&mut cancel))?;
        }
    }

    check_cancelled(&mut cancel)?;
    if skew.abs() >= DESKEW_MIN {
        turned = rotate_page(&turned, skew)?;
    } else {
        skew = 0.0;
    }
    Ok((turned, k, skew))
}

/// Disambiguate a page whose `orient.onnx` prediction is uncertain (`<= orient_min`)
/// but puts at least [`SIDEWAYS_MASS`] probability on sideways orientations.
///
/// Reads up to [`SIDEWAYS_LINES`] of the longest lines upright (`0`), turned
/// 90° clockwise (`1`), and turned 90° counter-clockwise (`3` or [`VERTICAL`]),
/// picking the orientation with the highest mean recognizer confidence.
///
/// Matches `OrtOCR.read_turn` in Indra OCR 1.3.1.
///
/// # Errors
///
/// Returns [`Error::Cancelled`] if cancelled, or an error if rotation,
/// detection, or recognition fails.
pub fn read_turn(
    runner: &ModelRunner,
    gray: &Gray,
    initial_skew: f64,
    small: Option<&Gray>,
    probs: &[f32; ORIENT_NUM_CLASSES],
    skew_side: usize,
    mut cancel: Option<&mut dyn FnMut() -> bool>,
) -> Result<u8> {
    let (up, _, _) = apply_turn(
        gray,
        0,
        initial_skew,
        small,
        skew_side,
        reborrow_cancel(&mut cancel),
    )?;
    let (ccw, _, _) = apply_turn(
        gray,
        3,
        initial_skew,
        small,
        skew_side,
        reborrow_cancel(&mut cancel),
    )?;

    let sel_ccw = longest_line_boxes(runner, &ccw, reborrow_cancel(&mut cancel))?;
    let h = ccw.height() as f32;
    let w = ccw.width() as f32;
    let cw = ccw.rot90(2)?;
    let sel_cw: Vec<[f32; 4]> = sel_ccw
        .iter()
        .map(|&[x0, y0, x1, y1]| [w - x1, h - y1, w - x0, h - y0])
        .collect();

    let sel_up = longest_line_boxes(runner, &up, reborrow_cancel(&mut cancel))?;
    let conf_up = mean_rec_conf(runner, &up, &sel_up, reborrow_cancel(&mut cancel))?;
    let conf_cw = mean_rec_conf(runner, &cw, &sel_cw, reborrow_cancel(&mut cancel))?;
    let conf_ccw = mean_rec_conf(runner, &ccw, &sel_ccw, reborrow_cancel(&mut cancel))?;

    let p_vert = probs.get(usize::from(VERTICAL)).copied().unwrap_or(0.0);
    let side = if p_vert > probs[3] { VERTICAL } else { 3 };

    let candidates = [(0_u8, conf_up), (1_u8, conf_cw), (side, conf_ccw)];
    let mut best_k = 0_u8;
    let mut best_conf = 0.0_f64;
    for (cand_k, cand_conf) in candidates {
        if cand_conf > best_conf {
            best_conf = cand_conf;
            best_k = cand_k;
        }
    }
    Ok(if best_conf > 0.0 { best_k } else { 0 })
}

/// Verify a predicted 180° turn (`k == 2`) by comparing mean recognizer
/// confidence on up to [`SIDEWAYS_LINES`] longest lines upright vs rotated 180°.
///
/// Returns `2` when the 180°-rotated page reads with strictly higher confidence
/// than the upright page, and `0` otherwise.
///
/// Matches `OrtOCR.read_half_turn` in Indra OCR 1.3.1.
///
/// # Errors
///
/// Returns [`Error::Cancelled`] if cancelled, or an error if rotation,
/// detection, or recognition fails.
pub fn read_half_turn(
    runner: &ModelRunner,
    gray: &Gray,
    initial_skew: f64,
    small: Option<&Gray>,
    skew_side: usize,
    mut cancel: Option<&mut dyn FnMut() -> bool>,
) -> Result<u8> {
    let (up, _, _) = apply_turn(
        gray,
        0,
        initial_skew,
        small,
        skew_side,
        reborrow_cancel(&mut cancel),
    )?;
    let (down, _, _) = apply_turn(
        gray,
        2,
        initial_skew,
        small,
        skew_side,
        reborrow_cancel(&mut cancel),
    )?;

    let sel_up = longest_line_boxes(runner, &up, reborrow_cancel(&mut cancel))?;
    let conf_up = mean_rec_conf(runner, &up, &sel_up, reborrow_cancel(&mut cancel))?;

    let sel_down = longest_line_boxes(runner, &down, reborrow_cancel(&mut cancel))?;
    let conf_down = mean_rec_conf(runner, &down, &sel_down, reborrow_cancel(&mut cancel))?;

    Ok(if conf_down > conf_up { 2 } else { 0 })
}

/// Orient and deskew a grayscale page image.
///
/// Runs the full Stage 2 orientation flow matching `OrtOCR.__call__` + `_turn`
/// in Indra OCR 1.3.1:
/// 1. Builds a preview thumbnail (`options.preview_side`, default `1600`).
/// 2. Estimates initial skew on the preview (`options.skew_side`, default `800`).
/// 3. Determines the quarter turn (`0..=3` or [`VERTICAL`]) from
///    `options.rotation` if provided, or via `orient.onnx` + [`read_turn`] /
///    [`read_half_turn`] when `options.turn` is `true`.
/// 4. Applies the turn and deskews the full-resolution page via [`apply_turn`].
///
/// # Errors
///
/// Returns [`Error::InvalidInput`] if options are invalid, [`Error::Cancelled`]
/// if `cancel` returns `true`, or a model/raster error on failure.
pub fn upright(
    runner: &ModelRunner,
    gray: &Gray,
    options: &OrientOptions,
    mut cancel: Option<&mut dyn FnMut() -> bool>,
) -> Result<OrientResult> {
    check_cancelled(&mut cancel)?;
    let small = preview(gray, options.preview_side)?;
    let initial_skew_deg = estimate_skew(&small, options.skew_side, reborrow_cancel(&mut cancel))?;

    let mut probs_out = None;
    let k = if let Some(rot_deg) = options.rotation {
        quarter_turns(rot_deg)?
    } else if options.turn {
        check_cancelled(&mut cancel)?;
        let orient_img = if initial_skew_deg.abs() >= DESKEW_MIN {
            rotate_page(&small, initial_skew_deg)?
        } else {
            small.clone()
        };
        let probs = orientation_probs(runner, &orient_img)?;
        probs_out = Some(probs);
        let (top_k, top_p) = argmax_probs(&probs);
        if top_p <= options.orient_min {
            let p_vert = probs.get(usize::from(VERTICAL)).copied().unwrap_or(0.0);
            let sideways = probs[1] + probs[3] + p_vert;
            if sideways >= SIDEWAYS_MASS {
                read_turn(
                    runner,
                    gray,
                    initial_skew_deg,
                    Some(&small),
                    &probs,
                    options.skew_side,
                    reborrow_cancel(&mut cancel),
                )?
            } else {
                0
            }
        } else if top_k == 2 {
            read_half_turn(
                runner,
                gray,
                initial_skew_deg,
                Some(&small),
                options.skew_side,
                reborrow_cancel(&mut cancel),
            )?
        } else {
            top_k
        }
    } else {
        0
    };

    let (image, quarter_turns_undone, skew_deg) = apply_turn(
        gray,
        k,
        initial_skew_deg,
        Some(&small),
        options.skew_side,
        reborrow_cancel(&mut cancel),
    )?;
    let vertical = quarter_turns_undone == VERTICAL;
    let rotation_deg = if vertical {
        0
    } else {
        90 * u16::from(quarter_turns_undone)
    };

    Ok(OrientResult {
        image,
        quarter_turns: quarter_turns_undone,
        rotation_deg,
        initial_skew_deg,
        skew_deg,
        vertical,
        probs: probs_out,
    })
}

/// Build an inverted 8-bit ink thumbnail (`255 - small`) with long side `side`.
fn ink_thumb(gray: &Gray, side: usize) -> Result<Gray> {
    let h = gray.height();
    let w = gray.width();
    let scale = (side as f64) / (h.max(w) as f64);
    let dst_w = py_round_min_one((w as f64) * scale);
    let dst_h = py_round_min_one((h as f64) * scale);
    let small = gray.resize_area(dst_w, dst_h)?;
    let inv: Vec<u8> = small.as_slice().iter().map(|&px| 255 - px).collect();
    Gray::new(dst_w, dst_h, inv)
}

/// [`row_sharpness`] of `ink` at each angle, computed on up to [`SKEW_THREADS`] threads.
fn sharpness_scores(ink: &Gray, angles: &[f64]) -> Result<Vec<f64>> {
    let threads = std::thread::available_parallelism()
        .map_or(1, std::num::NonZeroUsize::get)
        .min(SKEW_THREADS);
    let chunk = angles.len().div_ceil(threads).max(1);
    let score_all = |part: &[f64]| -> Result<Vec<f64>> {
        part.iter().map(|&a| row_sharpness(ink, a)).collect()
    };
    let (first, rest) = angles.split_at(chunk.min(angles.len()));
    std::thread::scope(|scope| {
        let workers: Vec<_> = rest
            .chunks(chunk)
            .map(|part| scope.spawn(move || score_all(part)))
            .collect();
        let mut scores = score_all(first)?;
        for worker in workers {
            let part = worker
                .join()
                .map_err(|_| Error::Model("skew estimation thread failed".to_string()))?;
            scores.extend(part?);
        }
        Ok(scores)
    })
}

/// Horizontal ink profile row-to-row sharpness after rotating `ink` by `degrees`
/// counter-clockwise with constant zero (paper) border fill.
fn row_sharpness(ink: &Gray, degrees: f64) -> Result<f64> {
    let rotated = ink.rotate(degrees, BorderMode::Constant(0))?;
    let h = rotated.height();
    if h < 2 {
        return Ok(0.0);
    }
    let mut prev_sum = 0_i64;
    if let Some(first_row) = rotated.row(0) {
        for &px in first_row {
            prev_sum += i64::from(px);
        }
    }
    let mut sharpness = 0.0_f64;
    for y in 1..h {
        let mut row_sum = 0_i64;
        if let Some(row) = rotated.row(y) {
            for &px in row {
                row_sum += i64::from(px);
            }
        }
        let diff = (row_sum - prev_sum) as f64;
        sharpness += diff * diff;
        prev_sum = row_sum;
    }
    Ok(sharpness)
}

/// Number of 90° counter-clockwise `Gray::rot90` steps needed to undo `k`.
fn undo_ccw_turns(k: u8) -> u8 {
    if k == VERTICAL { 1 } else { (4 - (k % 4)) % 4 }
}

/// Return `(argmax_class, max_prob)` for a 5-class probability vector.
fn argmax_probs(probs: &[f32; ORIENT_NUM_CLASSES]) -> (u8, f32) {
    let mut best_idx = 0_u8;
    let mut best_val = f32::NEG_INFINITY;
    for (idx, &p) in probs.iter().enumerate() {
        if p > best_val {
            best_val = p;
            #[expect(
                clippy::cast_possible_truncation,
                reason = "idx is bounded by ORIENT_NUM_CLASSES (5) < u8::MAX"
            )]
            {
                best_idx = idx as u8;
            }
        }
    }
    (best_idx, best_val)
}

/// Detect lines on `gray` and return up to [`SIDEWAYS_LINES`] boxes sorted by
/// descending width.
fn longest_line_boxes(
    runner: &ModelRunner,
    gray: &Gray,
    cancel: Option<&mut dyn FnMut() -> bool>,
) -> Result<Vec<[f32; 4]>> {
    let det = detect_with_options(runner, gray, &DetectOptions::default(), cancel)?;
    let mut boxes: Vec<LineBox> = det.lines;
    boxes.sort_by(|a, b| {
        let wa = a.x1 - a.x0;
        let wb = b.x1 - b.x0;
        wb.total_cmp(&wa)
    });
    boxes.truncate(SIDEWAYS_LINES);
    Ok(boxes.into_iter().map(|b| b.coords()).collect())
}

/// Mean recognizer confidence over `boxes` on `gray` (`0.0` if `boxes` is empty).
fn mean_rec_conf(
    runner: &ModelRunner,
    gray: &Gray,
    boxes: &[[f32; 4]],
    cancel: Option<&mut dyn FnMut() -> bool>,
) -> Result<f64> {
    if boxes.is_empty() {
        return Ok(0.0);
    }
    let lines = recognize_boxes(runner, gray, boxes, &RecognizeOptions::default(), cancel)?;
    if lines.is_empty() {
        return Ok(0.0);
    }
    let sum: f64 = lines.iter().map(|ln| f64::from(ln.conf)).sum();
    Ok(sum / (lines.len() as f64))
}

/// Reborrow an optional mutable cancellation callback for a shorter lifetime.
fn reborrow_cancel<'a>(
    cancel: &'a mut Option<&mut dyn FnMut() -> bool>,
) -> Option<&'a mut dyn FnMut() -> bool> {
    match cancel {
        Some(cb) => Some(&mut **cb),
        None => None,
    }
}

/// Poll an optional cancellation callback.
fn check_cancelled(cancel: &mut Option<&mut dyn FnMut() -> bool>) -> Result<()> {
    if let Some(cb) = cancel.as_deref_mut()
        && cb()
    {
        return Err(Error::Cancelled);
    }
    Ok(())
}

/// Python-compatible `max(1, round(v))` using round-half-to-even.
fn py_round_min_one(v: f64) -> usize {
    if !v.is_finite() || v <= 1.0 {
        return 1;
    }
    let rounded = v.round_ties_even();
    #[expect(
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        reason = "rounded is finite and > 1.0, bounded by image dimensions"
    )]
    {
        (rounded as usize).max(1)
    }
}

/// Round a finite coordinate to 1 decimal place (matching Python `round(v, 1)`).
fn round_tenths_f32(v: f64) -> f32 {
    let r = (v * 10.0).round_ties_even() / 10.0;
    #[expect(
        clippy::cast_possible_truncation,
        reason = "clamped page coordinate fits cleanly in f32"
    )]
    {
        r as f32
    }
}
