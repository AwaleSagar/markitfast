// Copyright 2025-2026 Datalab (Indra OCR)
// Ported from `indra_ocr` 1.3.1 (`pipeline.py`), licensed under the Apache
// License, Version 2.0 (the "License"); you may not use this file except in
// compliance with the License. You may obtain a copy of the License at
// http://www.apache.org/licenses/LICENSE-2.0

//! End-to-end pure-Rust OCR engine orchestrating all seven pipeline stages.
//!
//! Ports Indra OCR 1.3.1's `OrtOCR.__call__`, `_read`, and `assemble` from
//! `pipeline.py`:
//! 1. Image decoding with pre-allocation size limits (`decode.rs`)
//! 2. Page orientation detection and deskewing (`orient.rs`)
//! 3. Text-line and picture detection (`detect.rs`)
//! 4. CTC line recognition (`recognize.rs`)
//! 5. Layout block classification and reading order (`layout.rs`)
//! 6. Table structure extraction and false-table verification (`tables.rs`)
//! 7. Markdown assembly (`markdown.rs`)

use std::collections::BTreeMap;
use std::time::Instant;

use crate::decode::{
    DecodeLimits, decode_ccitt_fax, decode_jpeg, decode_raw_1bit, decode_raw_gray, decode_raw_rgb,
};
use crate::detect::{DetectOptions, detect_with_options};
use crate::error::{Error, Result};
use crate::layout::{
    Block, BlockKind, LayoutOptions, build_blocks, layout as run_layout, split_table_cells,
};
use crate::markdown::{MarkdownOptions, page_markdown};
use crate::model::{ModelRunner, ORDER_NUM_CLASSES};
use crate::orient::{OrientOptions, VERTICAL, orientation, quarter_turns, unrotate_box, upright};
use crate::raster::Gray;
use crate::recognize::{RecognizeOptions, RecognizedLine, Vocab, recognize};
use crate::tables::{
    ColSpanMode, TableOptions, TableResult, TableVerifier, VerifyBlockInput, geometric_table_html,
    read_table,
};

/// Configuration for [`Engine`].
#[derive(Debug, Clone, PartialEq)]
pub struct Options {
    /// Worker thread count for RTen inference (`None` uses RTen's default pool).
    pub threads: Option<usize>,
    /// Keep running page headers and footers (`Page-Header` / `Page-Footer`) in
    /// the generated Markdown (default: `true`, matching Indra `mode='ocr', furniture=True`).
    pub furniture: bool,
    /// Run neural table structure extraction (`tsr_split.onnx` + `tsr_rel.onnx`)
    /// on detected `Table` blocks (default: `true`).
    pub tables: bool,
    /// Run `TableVerifier::indra_tiny()` to relabel false `Table` blocks
    /// (default: `true`).
    pub verify_tables: bool,
    /// Run `orient.onnx` to detect and undo 90°/180°/270° page rotations
    /// (default: `true`).
    pub orient: bool,
    /// Estimate and undo small page skew angles (`±45°`) before detection
    /// (default: `true`).
    pub deskew: bool,
    /// Optional known counter-clockwise page rotation in degrees (a multiple of
    /// 90). When set, `orient.onnx` is skipped and this rotation is undone.
    pub rotation: Option<i32>,
    /// Resource limits enforced before decoding or processing images.
    pub decode_limits: DecodeLimits,
    /// Text-line detection options.
    pub detect: DetectOptions,
    /// Line recognition options.
    pub recognize: RecognizeOptions,
}

impl Default for Options {
    fn default() -> Self {
        Self {
            threads: None,
            furniture: true,
            tables: true,
            verify_tables: true,
            orient: true,
            deskew: true,
            rotation: None,
            decode_limits: DecodeLimits::default(),
            detect: DetectOptions::default(),
            recognize: RecognizeOptions::default(),
        }
    }
}

/// Per-stage wall-clock timings in milliseconds for one [`Page`].
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct PageTimings {
    /// Orientation and deskewing stage time in milliseconds.
    pub orient_ms: f64,
    /// Text-line detection stage time in milliseconds.
    pub detect_ms: f64,
    /// CTC line recognition stage time in milliseconds.
    pub recognize_ms: f64,
    /// Layout and reading-order stage time in milliseconds.
    pub layout_ms: f64,
    /// Table extraction and verification stage time in milliseconds.
    pub table_ms: f64,
    /// Markdown rendering stage time in milliseconds.
    pub markdown_ms: f64,
    /// Total end-to-end page processing time in milliseconds.
    pub total_ms: f64,
}

/// Full OCR result for one page image.
#[derive(Debug, Clone, PartialEq)]
pub struct Page {
    /// Recognized text lines in reading order.
    pub lines: Vec<RecognizedLine>,
    /// Grouped layout blocks in reading order.
    pub blocks: Vec<Block>,
    /// Verified extracted tables in block order.
    pub tables: Vec<TableResult>,
    /// Quarter-turn rotation undone in degrees counter-clockwise (`0`, `90`,
    /// `180`, or `270`; always `0` when `vertical` is `true`).
    pub turn: u16,
    /// Small skew angle in degrees undone after turning (rounded to 2 decimals).
    pub skew: f64,
    /// Whether the page was detected as vertical columns.
    pub vertical: bool,
    /// Final page Markdown (empty string on blank pages).
    pub markdown: String,
    /// Per-stage timing breakdown.
    pub timings: PageTimings,
}

/// Pure-Rust built-in OCR engine powered by Indra Tiny models.
#[derive(Debug, Clone)]
pub struct Engine {
    runner: ModelRunner,
    options: Options,
}

impl Default for Engine {
    fn default() -> Self {
        Self {
            runner: ModelRunner::new(),
            options: Options::default(),
        }
    }
}

impl Engine {
    /// Create a new OCR [`Engine`] with the given [`Options`].
    ///
    /// # Errors
    ///
    /// Returns [`Error::InvalidInput`] if `options.threads` is `Some(0)` or if
    /// `options.rotation` is not a multiple of 90 degrees.
    pub fn new(options: Options) -> Result<Self> {
        if let Some(rot) = options.rotation {
            quarter_turns(rot)?;
        }
        let runner = match options.threads {
            Some(n) => ModelRunner::with_threads(n)?,
            None => ModelRunner::new(),
        };
        Ok(Self { runner, options })
    }

    /// Return the active engine [`Options`].
    #[must_use]
    pub fn options(&self) -> &Options {
        &self.options
    }

    /// Run the full 7-stage OCR pipeline on a decoded grayscale [`Gray`] image.
    ///
    /// If `cancel` is provided, it is polled between every stage and inside
    /// detection tiles, recognition batches, and table blocks; returning `true`
    /// aborts with [`Error::Cancelled`].
    ///
    /// # Errors
    ///
    /// Returns [`Error::LimitExceeded`] if the image exceeds
    /// [`Options::decode_limits`], [`Error::Cancelled`] if cancelled, or a
    /// raster/model error on failure.
    pub fn recognize_gray(
        &self,
        gray: &Gray,
        mut cancel: Option<&mut dyn FnMut() -> bool>,
    ) -> Result<Page> {
        let total_start = Instant::now();
        check_cancelled(&mut cancel)?;
        self.options
            .decode_limits
            .check_dimensions(gray.width(), gray.height())?;

        let mut timings = PageTimings::default();

        // Stage 2: Orient (turn + deskew)
        let t_orient = Instant::now();
        let (work_gray_owned, turn, skew_raw, vertical) =
            self.run_orient_stage(gray, reborrow_cancel(&mut cancel))?;
        let work_gray: &Gray = work_gray_owned.as_ref().unwrap_or(gray);
        let skew = round_two_decimals(skew_raw);
        timings.orient_ms = elapsed_ms(t_orient);

        check_cancelled(&mut cancel)?;

        // Stage 3: Detect
        let t_det = Instant::now();
        let det = detect_with_options(
            &self.runner,
            work_gray,
            &self.options.detect,
            reborrow_cancel(&mut cancel),
        )?;
        timings.detect_ms = elapsed_ms(t_det);

        // Blank page fast-path: 0 detected lines -> empty output, no invented text.
        if det.lines.is_empty() {
            timings.total_ms = elapsed_ms(total_start);
            return Ok(Page {
                lines: Vec::new(),
                blocks: Vec::new(),
                tables: Vec::new(),
                turn,
                skew,
                vertical,
                markdown: String::new(),
                timings,
            });
        }

        check_cancelled(&mut cancel)?;

        // Stage 4: Recognize
        let t_rec = Instant::now();
        let rec_lines = recognize(
            &self.runner,
            work_gray,
            &det.lines,
            &self.options.recognize,
            reborrow_cancel(&mut cancel),
        )?;
        timings.recognize_ms = elapsed_ms(t_rec);

        check_cancelled(&mut cancel)?;

        // Stage 5: Layout & reading order
        let t_layout = Instant::now();
        let layout_opts = LayoutOptions {
            split_and_tidy: true,
            vertical,
            table_heads: false,
        };
        let layout_pictures = if vertical {
            &[]
        } else {
            det.pictures.as_slice()
        };
        let layout_res = run_layout(
            &self.runner,
            Some(work_gray),
            (work_gray.width(), work_gray.height()),
            &rec_lines,
            layout_pictures,
            &layout_opts,
            reborrow_cancel(&mut cancel),
        )?;
        timings.layout_ms = elapsed_ms(t_layout);

        check_cancelled(&mut cancel)?;

        // Stage 6: Tables + TableVerifier
        let t_table = Instant::now();
        let mut blocks = layout_res.blocks.clone();
        let mut table_by_block: BTreeMap<usize, TableResult> = BTreeMap::new();

        if layout_res.lines.len() >= 2 && !vertical {
            let mut tsr_by_lines: BTreeMap<Vec<usize>, TableResult> = BTreeMap::new();
            let table_opts = TableOptions {
                mirror: layout_res.is_rtl,
                col_spans: ColSpanMode::Rel2,
            };

            if self.options.tables {
                for blk in &blocks {
                    if blk.kind != BlockKind::Table || blk.line_indices.len() < 2 {
                        continue;
                    }
                    check_cancelled(&mut cancel)?;
                    let blk_lines: Vec<RecognizedLine> = blk
                        .line_indices
                        .iter()
                        .filter_map(|&idx| layout_res.lines.get(idx).cloned())
                        .collect();
                    if let Some(tbl) = read_table(
                        &self.runner,
                        work_gray,
                        &blk_lines,
                        &table_opts,
                        reborrow_cancel(&mut cancel),
                    )? {
                        tsr_by_lines.insert(blk.line_indices.clone(), tbl);
                    }
                }
            }

            if self.options.verify_tables && !layout_res.class_logits.is_empty() {
                let verifier = TableVerifier::indra_tiny()?;
                let table_blocks: Vec<&Block> = blocks
                    .iter()
                    .filter(|b| b.kind == BlockKind::Table)
                    .collect();

                if !table_blocks.is_empty() {
                    let page_w = work_gray.width() as f32;
                    let all_boxes: Vec<[f32; 4]> = layout_res
                        .lines
                        .iter()
                        .map(|ln| {
                            if layout_res.is_rtl {
                                mirror_box(ln.box_coords, page_w)
                            } else {
                                ln.box_coords
                            }
                        })
                        .collect();
                    let all_texts: Vec<&str> =
                        layout_res.lines.iter().map(|ln| ln.text.as_str()).collect();
                    let vocab = Vocab::indra_tiny()?;

                    let mut class_logits = layout_res.class_logits.clone();
                    let mut relabeled = false;
                    let table_cls_id = BlockKind::Table.class_id().unwrap_or(5);

                    for blk in &table_blocks {
                        check_cancelled(&mut cancel)?;
                        let (html_str, from_tsr) =
                            if let Some(tbl) = tsr_by_lines.get(&blk.line_indices) {
                                (tbl.html.clone(), true)
                            } else if blk.line_indices.len() > 1 {
                                (
                                    geometric_fallback_html(
                                        &layout_res.lines,
                                        &blk.line_indices,
                                        layout_res.is_rtl,
                                        page_w,
                                        vocab,
                                    ),
                                    false,
                                )
                            } else {
                                (String::new(), false)
                            };

                        let verify_in = VerifyBlockInput {
                            block_line_indices: &blk.line_indices,
                            all_boxes: &all_boxes,
                            all_texts: &all_texts,
                            all_class_logits: &layout_res.class_logits,
                            html_table: &html_str,
                            num_table_blocks: table_blocks.len(),
                            heads_ok: false,
                            from_tsr,
                        };

                        if verifier.is_false_table(&verify_in, Some(work_gray)) {
                            relabeled = true;
                            tsr_by_lines.remove(&blk.line_indices);
                            for &line_idx in &blk.line_indices {
                                if let Some(slot) = class_logits
                                    .get_mut(line_idx * ORDER_NUM_CLASSES + table_cls_id)
                                {
                                    *slot = -1e4;
                                }
                            }
                        }
                    }

                    if relabeled {
                        blocks = build_blocks(
                            &layout_res.lines,
                            &layout_res.order,
                            &class_logits,
                            &layout_res.same_block_logits,
                            layout_pictures,
                        );
                    }
                }
            }

            for (blk_idx, blk) in blocks.iter().enumerate() {
                if blk.kind == BlockKind::Table
                    && let Some(tbl) = tsr_by_lines.remove(&blk.line_indices)
                {
                    table_by_block.insert(blk_idx, tbl);
                }
            }
        }
        timings.table_ms = elapsed_ms(t_table);

        check_cancelled(&mut cancel)?;

        // Stage 7: Markdown
        let t_md = Instant::now();
        let md_opts = MarkdownOptions {
            furniture: self.options.furniture,
        };
        let markdown = page_markdown(&layout_res.lines, &blocks, &table_by_block, &md_opts);
        timings.markdown_ms = elapsed_ms(t_md);

        // Map lines and blocks back to the turned (pre-deskew) page frame, matching pipeline.py.
        let mut ordered_lines: Vec<RecognizedLine> = layout_res
            .order
            .iter()
            .filter_map(|&idx| layout_res.lines.get(idx).cloned())
            .collect();
        let w = work_gray.width();
        let h = work_gray.height();
        if skew_raw != 0.0 {
            for ln in &mut ordered_lines {
                ln.box_coords = unrotate_box(ln.box_coords, skew_raw, w, h);
            }
            for blk in &mut blocks {
                blk.bbox = unrotate_box(blk.bbox, skew_raw, w, h);
            }
        }
        if vertical {
            let wf = h as f32;
            let map_back = |b: [f32; 4]| [wf - b[3], b[0], wf - b[1], b[2]];
            for ln in &mut ordered_lines {
                ln.box_coords = map_back(ln.box_coords);
            }
            for blk in &mut blocks {
                blk.bbox = map_back(blk.bbox);
            }
        }

        let tables: Vec<TableResult> = table_by_block.into_values().collect();
        timings.total_ms = elapsed_ms(total_start);

        Ok(Page {
            lines: ordered_lines,
            blocks,
            tables,
            turn,
            skew,
            vertical,
            markdown,
            timings,
        })
    }

    /// Decode a JPEG byte stream and run the full OCR pipeline.
    ///
    /// # Errors
    ///
    /// Returns decode, limit, cancellation, or OCR errors.
    pub fn recognize_jpeg(
        &self,
        bytes: &[u8],
        mut cancel: Option<&mut dyn FnMut() -> bool>,
    ) -> Result<Page> {
        check_cancelled(&mut cancel)?;
        let gray = decode_jpeg(bytes, &self.options.decode_limits)?;
        self.recognize_gray(&gray, cancel)
    }

    /// Decode a CCITT Group 3 (1-D, `k == 0`) or Group 4 (`k < 0`) fax stream
    /// and run the full OCR pipeline.
    ///
    /// # Errors
    ///
    /// Returns decode, limit, unsupported, cancellation, or OCR errors.
    pub fn recognize_ccitt_fax(
        &self,
        bytes: &[u8],
        width: usize,
        height: usize,
        k: i64,
        inverted: bool,
        mut cancel: Option<&mut dyn FnMut() -> bool>,
    ) -> Result<Page> {
        check_cancelled(&mut cancel)?;
        let gray = decode_ccitt_fax(
            bytes,
            width,
            height,
            k,
            inverted,
            &self.options.decode_limits,
        )?;
        self.recognize_gray(&gray, cancel)
    }

    /// Decode a raw 8-bit grayscale pixel buffer and run the full OCR pipeline.
    ///
    /// # Errors
    ///
    /// Returns decode, limit, cancellation, or OCR errors.
    pub fn recognize_raw_gray(
        &self,
        bytes: &[u8],
        width: usize,
        height: usize,
        inverted: bool,
        mut cancel: Option<&mut dyn FnMut() -> bool>,
    ) -> Result<Page> {
        check_cancelled(&mut cancel)?;
        let gray = decode_raw_gray(bytes, width, height, inverted, &self.options.decode_limits)?;
        self.recognize_gray(&gray, cancel)
    }

    /// Decode a raw 24-bit interleaved RGB pixel buffer and run the full OCR
    /// pipeline.
    ///
    /// # Errors
    ///
    /// Returns decode, limit, cancellation, or OCR errors.
    pub fn recognize_raw_rgb(
        &self,
        bytes: &[u8],
        width: usize,
        height: usize,
        mut cancel: Option<&mut dyn FnMut() -> bool>,
    ) -> Result<Page> {
        check_cancelled(&mut cancel)?;
        let gray = decode_raw_rgb(bytes, width, height, &self.options.decode_limits)?;
        self.recognize_gray(&gray, cancel)
    }

    /// Decode a raw 1-bit packed monochrome buffer and run the full OCR
    /// pipeline.
    ///
    /// # Errors
    ///
    /// Returns decode, limit, cancellation, or OCR errors.
    pub fn recognize_raw_1bit(
        &self,
        bytes: &[u8],
        width: usize,
        height: usize,
        inverted: bool,
        mut cancel: Option<&mut dyn FnMut() -> bool>,
    ) -> Result<Page> {
        check_cancelled(&mut cancel)?;
        let gray = decode_raw_1bit(bytes, width, height, inverted, &self.options.decode_limits)?;
        self.recognize_gray(&gray, cancel)
    }

    fn run_orient_stage(
        &self,
        gray: &Gray,
        mut cancel: Option<&mut dyn FnMut() -> bool>,
    ) -> Result<(Option<Gray>, u16, f64, bool)> {
        if !self.options.orient && !self.options.deskew && self.options.rotation.is_none() {
            return Ok((None, 0, 0.0, false));
        }

        if self.options.deskew {
            let orient_opts = OrientOptions {
                turn: self.options.orient,
                rotation: self.options.rotation,
                ..OrientOptions::default()
            };
            let res = upright(&self.runner, gray, &orient_opts, cancel)?;
            return Ok((
                Some(res.image),
                res.rotation_deg,
                res.skew_deg,
                res.vertical,
            ));
        }

        // Turn-only mode (deskew == false).
        let k = if let Some(rot_deg) = self.options.rotation {
            quarter_turns(rot_deg)?
        } else if self.options.orient {
            check_cancelled(&mut cancel)?;
            orientation(&self.runner, gray, OrientOptions::default().orient_min)?
        } else {
            0
        };
        let vertical = k == VERTICAL;
        let ccw_turns = if vertical { 1 } else { (4 - (k % 4)) % 4 };
        let turned = if ccw_turns == 0 {
            None
        } else {
            Some(gray.rot90(ccw_turns)?)
        };
        let rotation_deg = if vertical { 0 } else { 90 * u16::from(k) };
        Ok((turned, rotation_deg, 0.0, vertical))
    }
}

fn geometric_fallback_html(
    lines: &[RecognizedLine],
    line_indices: &[usize],
    is_rtl: bool,
    page_w: f32,
    vocab: &Vocab,
) -> String {
    let mut boxes = Vec::new();
    let mut texts = Vec::new();
    for &idx in line_indices {
        let Some(line) = lines.get(idx) else {
            continue;
        };
        for seg in split_table_cells(line, vocab) {
            let bx = if is_rtl {
                mirror_box(seg.box_coords, page_w)
            } else {
                seg.box_coords
            };
            boxes.push(bx);
            texts.push(seg.text);
        }
    }
    if boxes.is_empty() {
        return String::new();
    }
    let text_refs: Vec<&str> = texts.iter().map(String::as_str).collect();
    geometric_table_html(&boxes, &text_refs)
}

fn mirror_box(b: [f32; 4], page_w: f32) -> [f32; 4] {
    [page_w - b[2], b[1], page_w - b[0], b[3]]
}

fn round_two_decimals(v: f64) -> f64 {
    (v * 100.0).round() / 100.0
}

fn elapsed_ms(start: Instant) -> f64 {
    start.elapsed().as_secs_f64() * 1e3
}

fn reborrow_cancel<'a>(
    cancel: &'a mut Option<&mut dyn FnMut() -> bool>,
) -> Option<&'a mut dyn FnMut() -> bool> {
    match cancel {
        Some(cb) => Some(&mut **cb),
        None => None,
    }
}

fn check_cancelled(cancel: &mut Option<&mut dyn FnMut() -> bool>) -> Result<()> {
    if let Some(cb) = cancel.as_deref_mut()
        && cb()
    {
        return Err(Error::Cancelled);
    }
    Ok(())
}
