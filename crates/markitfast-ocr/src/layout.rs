// Copyright 2025-2026 Datalab (Indra OCR)
// Ported from `indra_ocr` 1.3.1 (`order_post.py`, `layout_post.py`, `pipeline.py`),
// licensed under the Apache License, Version 2.0 (the "License"); you may not use
// this file except in compliance with the License. You may obtain a copy of the
// License at http://www.apache.org/licenses/LICENSE-2.0

//! Layout block classification, line splitting, and reading-order decoding (`order.onnx`).
//!
//! Ports Indra OCR 1.3.1's `order_post.py`, `layout_post.py`, and the layout
//! assembly steps of `pipeline.py`:
//! - Splitting lines that span column gutters or wide whitespace gaps
//!   ([`gutter_cuts`], [`split_line`], [`tidy_lines`]).
//! - Extracting the 16-dimensional geometric + text feature vector
//!   ([`line_features`]) and 12x48 linear-resized line thumbnails
//!   ([`line_thumbs`]) expected by `order.onnx`.
//! - Running `order.onnx` via [`ModelRunner::run_order`], decoding reading
//!   order with average-linkage block clustering + local insertion search
//!   ([`decode_blocks_order`], [`decode_order`]), and grouping ordered lines
//!   into labeled [`Block`]s ([`build_blocks`]).

use crate::detect::PictureBox;
use crate::error::{Error, Result};
use crate::model::{
    ModelRunner, ORDER_FEAT_DIM, ORDER_NUM_CLASSES, ORDER_THUMB_HEIGHT, ORDER_THUMB_WIDTH,
};
use crate::raster::Gray;
use crate::recognize::{RecognizedLine, Token, Vocab};

/// Number of geometric features per line in [`line_features`].
pub const N_GEOM: usize = 10;

/// Number of text features per line in [`line_features`].
pub const N_TEXT: usize = 6;

/// Total features per line in [`line_features`] (`N_GEOM + N_TEXT == 16`).
pub const N_FEATS: usize = N_GEOM + N_TEXT;

/// Cut a detected line where neighbouring non-space characters are more than
/// this many line heights apart (outside tables).
pub const SPLIT_GAP: f32 = 3.0;

/// Cut a table line into cells where neighbouring non-space characters are
/// more than this many line heights apart.
pub const CELL_GAP: f32 = 1.8;

/// Cut at a smaller gap when other lines' edges align with it (column gutter).
pub const GUTTER_GAP: f32 = 1.6;

/// Minimum number of other line edges that must align with a gutter gap.
pub const GUTTER_EDGES: usize = 3;

/// Maximum horizontal gap (in line heights) between a lone list marker and its
/// item text when rejoining in [`tidy_lines`].
pub const MARKER_GAP: f32 = 2.5;

/// Vertical context padding (in line heights) above and below each line when
/// building thumbnails for `order.onnx`.
const THUMB_CTX: f64 = 0.25;

/// Default number of local-search insertion sweeps in [`decode_order`].
const DEFAULT_ORDER_SWEEPS: usize = 4;

/// Block category predicted by `order.onnx` (plus `Picture` from `det.onnx`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum BlockKind {
    /// Body text paragraph.
    Text,
    /// Section heading.
    SectionHeader,
    /// Running page header (furniture).
    PageHeader,
    /// Running page footer (furniture).
    PageFooter,
    /// Bulleted or numbered list.
    ListGroup,
    /// Tabular data region.
    Table,
    /// Figure or table caption.
    Caption,
    /// Footnote text.
    Footnote,
    /// Table of contents block.
    TableOfContents,
    /// Form fields block.
    Form,
    /// Picture/figure region detected by `det.onnx`.
    Picture,
}

impl BlockKind {
    /// Convert a 0-based `order.onnx` class index (`0..10`) to a [`BlockKind`].
    ///
    /// Unknown indices fall back to [`BlockKind::Text`].
    #[must_use]
    pub const fn from_class_id(id: usize) -> Self {
        match id {
            1 => Self::SectionHeader,
            2 => Self::PageHeader,
            3 => Self::PageFooter,
            4 => Self::ListGroup,
            5 => Self::Table,
            6 => Self::Caption,
            7 => Self::Footnote,
            8 => Self::TableOfContents,
            9 => Self::Form,
            _ => Self::Text,
        }
    }

    /// Return the 0-based `order.onnx` class index, or `None` for [`BlockKind::Picture`].
    #[must_use]
    pub const fn class_id(self) -> Option<usize> {
        match self {
            Self::Text => Some(0),
            Self::SectionHeader => Some(1),
            Self::PageHeader => Some(2),
            Self::PageFooter => Some(3),
            Self::ListGroup => Some(4),
            Self::Table => Some(5),
            Self::Caption => Some(6),
            Self::Footnote => Some(7),
            Self::TableOfContents => Some(8),
            Self::Form => Some(9),
            Self::Picture => None,
        }
    }

    /// Return the canonical Indra block label string (e.g. `"Section-Header"`).
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Text => "Text",
            Self::SectionHeader => "Section-Header",
            Self::PageHeader => "Page-Header",
            Self::PageFooter => "Page-Footer",
            Self::ListGroup => "List-Group",
            Self::Table => "Table",
            Self::Caption => "Caption",
            Self::Footnote => "Footnote",
            Self::TableOfContents => "Table-Of-Contents",
            Self::Form => "Form",
            Self::Picture => "Picture",
        }
    }

    /// Whether lines inside this block are ordered row-by-row (`Table`, `Form`,
    /// `Table-Of-Contents`) rather than by XY-cut.
    #[must_use]
    pub const fn is_grid(self) -> bool {
        matches!(self, Self::Table | Self::Form | Self::TableOfContents)
    }

    /// Whether this block is page furniture (`Page-Header` or `Page-Footer`).
    #[must_use]
    pub const fn is_furniture(self) -> bool {
        matches!(self, Self::PageHeader | Self::PageFooter)
    }
}

/// A grouped layout block in page reading order.
#[derive(Debug, Clone, PartialEq)]
pub struct Block {
    /// Predicted block category.
    pub kind: BlockKind,
    /// Bounding box `[x0, y0, x1, y1]` in page pixels (union of member lines).
    pub bbox: [f32; 4],
    /// Indices into [`LayoutResult::lines`] belonging to this block, in reading order.
    ///
    /// Empty for [`BlockKind::Picture`].
    pub line_indices: Vec<usize>,
    /// Newline-joined text of the block's lines (empty for [`BlockKind::Picture`]).
    pub text: String,
}

/// Configuration for [`layout`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LayoutOptions {
    /// Split lines on wide gaps / column gutters and tidy leaders/list markers
    /// before running `order.onnx` (default: `true`).
    pub split_and_tidy: bool,
    /// Page is set in vertical columns (uses XY-cut blocks instead of `order.onnx`
    /// ordering, default: `false`).
    pub vertical: bool,
    /// Retain `table_logits` from `order.onnx` for table-head assembly
    /// (default: `false`).
    pub table_heads: bool,
}

impl Default for LayoutOptions {
    fn default() -> Self {
        Self {
            split_and_tidy: true,
            vertical: false,
            table_heads: false,
        }
    }
}

/// Output of the layout and reading-order stage.
#[derive(Debug, Clone, PartialEq)]
pub struct LayoutResult {
    /// Tidied lines in their pre-order index space.
    pub lines: Vec<RecognizedLine>,
    /// Reading order as indices into [`LayoutResult::lines`].
    pub order: Vec<usize>,
    /// Layout blocks in reading order.
    pub blocks: Vec<Block>,
    /// Per-line class logits from `order.onnx`, flattened `[n, 10]` (empty when `n < 2`).
    pub class_logits: Vec<f32>,
    /// Pairwise same-block logits from `order.onnx`, flattened `[n, n]` (empty when `n < 2`).
    pub same_block_logits: Vec<f32>,
    /// Pairwise reading-order logits from `order.onnx`, flattened `[n, n]` (empty when `n < 2`).
    pub order_logits: Vec<f32>,
    /// Optional pairwise table relation logits `[3, n, n]` when `table_heads` is enabled.
    pub table_logits: Option<Vec<f32>>,
    /// Whether the page text was detected as predominantly right-to-left.
    pub is_rtl: bool,
}

impl LayoutResult {
    /// Return the recognized lines in reading order.
    #[must_use]
    pub fn ordered_lines(&self) -> Vec<&RecognizedLine> {
        self.order
            .iter()
            .filter_map(|&idx| self.lines.get(idx))
            .collect()
    }
}

/// Most lines given to the layout model, whose memory grows with their square.
///
/// A full newspaper page has about 1,200. Pages above this get plain text blocks
/// in geometric reading order, without headings or tables.
pub const MAX_LAYOUT_LINES: usize = 1500;

/// Run the full layout and reading-order stage on recognized page lines.
///
/// Mirrors `OrtOCR.assemble` + `OrtOCR.reading_order` from Indra OCR 1.3.1:
/// 1. Detects page text direction (LTR vs RTL).
/// 2. Optionally splits lines at column gutters / wide gaps ([`SPLIT_GAP`])
///    and tidies leader lines and lone list markers.
/// 3. Computes [`line_features`] and (when `gray` is provided) [`line_thumbs`],
///    runs `order.onnx`, and decodes reading order via [`decode_blocks_order`].
/// 4. Groups ordered lines into labeled [`Block`]s and inserts any detected
///    [`PictureBox`] regions in reading order.
///
/// If `cancel` is provided, it is polled before inference and post-processing;
/// returning `true` aborts with [`Error::Cancelled`].
///
/// # Errors
///
/// Returns an error if `page_wh` has a zero dimension, `order.onnx` inference
/// fails, or `cancel` returns `true`.
pub fn layout(
    runner: &ModelRunner,
    gray: Option<&Gray>,
    page_wh: (usize, usize),
    lines: &[RecognizedLine],
    pictures: &[PictureBox],
    options: &LayoutOptions,
    mut cancel: Option<&mut dyn FnMut() -> bool>,
) -> Result<LayoutResult> {
    if page_wh.0 == 0 || page_wh.1 == 0 {
        return Err(Error::InvalidInput(format!(
            "page dimensions must be non-zero, got {page_wh:?}"
        )));
    }
    check_cancelled(&mut cancel)?;

    let is_rtl = detect_page_rtl(lines);
    let vocab = Vocab::indra_tiny()?;

    let mut working_lines = if options.split_and_tidy {
        split_and_tidy_lines(lines, is_rtl, vocab)
    } else {
        lines.to_vec()
    };

    check_cancelled(&mut cancel)?;

    let n = working_lines.len();
    if n < 2 {
        let order: Vec<usize> = (0..n).collect();
        let mut blocks = Vec::new();
        if let Some(line) = working_lines.first() {
            blocks.push(Block {
                kind: BlockKind::Text,
                bbox: line.box_coords,
                line_indices: vec![0],
                text: line.text.clone(),
            });
        }
        insert_pictures(&mut blocks, pictures);
        return Ok(LayoutResult {
            lines: working_lines,
            order,
            blocks,
            class_logits: Vec::new(),
            same_block_logits: Vec::new(),
            order_logits: Vec::new(),
            table_logits: None,
            is_rtl,
        });
    }

    if n > MAX_LAYOUT_LINES {
        let blocks = geometric_blocks(&working_lines);
        let order = blocks
            .iter()
            .flat_map(|b| &b.line_indices)
            .copied()
            .collect();
        return Ok(LayoutResult {
            lines: working_lines,
            order,
            blocks,
            class_logits: Vec::new(),
            same_block_logits: Vec::new(),
            order_logits: Vec::new(),
            table_logits: None,
            is_rtl,
        });
    }

    let page_w_f = page_wh.0 as f32;
    let page_h_f = page_wh.1 as f32;

    let OrderStageOutput {
        mut order,
        mut class_logits,
        mut same_block_logits,
        mut order_logits,
        mut table_logits,
    } = run_order_stage(
        runner,
        gray,
        (page_w_f, page_h_f),
        &working_lines,
        is_rtl,
        options.table_heads,
    )?;

    check_cancelled(&mut cancel)?;

    if options.vertical {
        // The order model does not read vertical pages: turned, their columns
        // look like a table. Use XY-cut blocks and suppress grid classes.
        let boxes: Vec<[f32; 4]> = working_lines.iter().map(|l| l.box_coords).collect();
        let xy_blocks = xycut_blocks(&boxes, 1.0);
        order = xy_blocks.iter().flatten().copied().collect();
        same_block_logits = vec![-1.0_f32; n * n];
        for blk in &xy_blocks {
            for &i in blk {
                for &j in blk {
                    if let Some(slot) = same_block_logits.get_mut(i * n + j) {
                        *slot = 1.0;
                    }
                }
            }
        }
        for i in 0..n {
            for grid_id in [5_usize, 8, 9] {
                if let Some(slot) = class_logits.get_mut(i * ORDER_NUM_CLASSES + grid_id) {
                    *slot = -1e4;
                }
            }
        }
        table_logits = None;
    } else if options.table_heads && table_logits.is_some() {
        // When table heads are active, split table lines into cells and re-run
        // order.onnx if any line was split.
        let mut any_table = false;
        let mut is_table = vec![false; n];
        for (i, flag) in is_table.iter_mut().enumerate() {
            if argmax_class(&class_logits, i) == BlockKind::Table {
                *flag = true;
                any_table = true;
            }
        }
        if any_table {
            let mut next_lines = Vec::with_capacity(n);
            for (i, line) in working_lines.iter().enumerate() {
                if is_table.get(i).copied().unwrap_or(false) {
                    next_lines.extend(split_table_cells(line, vocab));
                } else {
                    next_lines.push(line.clone());
                }
            }
            if next_lines.len() != working_lines.len() && next_lines.len() >= 2 {
                check_cancelled(&mut cancel)?;
                working_lines = next_lines;
                let next_out = run_order_stage(
                    runner,
                    gray,
                    (page_w_f, page_h_f),
                    &working_lines,
                    is_rtl,
                    options.table_heads,
                )?;
                order = next_out.order;
                class_logits = next_out.class_logits;
                same_block_logits = next_out.same_block_logits;
                order_logits = next_out.order_logits;
                table_logits = next_out.table_logits;
            }
        }
    }

    let blocks = build_blocks(
        &working_lines,
        &order,
        &class_logits,
        &same_block_logits,
        pictures,
    );

    Ok(LayoutResult {
        lines: working_lines,
        order,
        blocks,
        class_logits,
        same_block_logits,
        order_logits,
        table_logits,
        is_rtl,
    })
}

/// Plain text blocks for a page with too many lines for the layout model.
///
/// Cuts the page at its widest gaps, then reads each part from top to bottom.
fn geometric_blocks(lines: &[RecognizedLine]) -> Vec<Block> {
    /// Bounds the recursion; the widest gaps are cut first.
    const MAX_DEPTH: usize = 32;

    fn cut(boxes: &[[f32; 4]], ids: Vec<usize>, gap: f32, depth: usize, out: &mut Vec<Vec<usize>>) {
        let part: Vec<[f32; 4]> = ids.iter().filter_map(|&i| boxes.get(i).copied()).collect();
        if depth < MAX_DEPTH && ids.len() > 1 {
            let rows = best_xy_cut(&part, 1);
            let columns = best_xy_cut(&part, 0);
            let (width, at, sorted) = if rows.0 >= columns.0 { rows } else { columns };
            if let Some(at) = at
                && width >= gap
            {
                let mut first: Vec<usize> =
                    sorted.iter().filter_map(|&i| ids.get(i).copied()).collect();
                let second = first.split_off(at.min(first.len()));
                cut(boxes, first, gap, depth + 1, out);
                cut(boxes, second, gap, depth + 1, out);
                return;
            }
        }
        let mut ids = ids;
        let corner = |i: &usize| boxes.get(*i).map_or((0.0, 0.0), |b| (b[1], b[0]));
        ids.sort_by(|a, b| {
            let (a, b) = (corner(a), corner(b));
            a.0.total_cmp(&b.0).then(a.1.total_cmp(&b.1))
        });
        out.push(ids);
    }

    let boxes: Vec<[f32; 4]> = lines.iter().map(|l| l.box_coords).collect();
    let heights: Vec<f32> = boxes.iter().map(|b| b[3] - b[1]).collect();
    let mut groups = Vec::new();
    cut(
        &boxes,
        (0..boxes.len()).collect(),
        median_f32(&heights),
        0,
        &mut groups,
    );
    groups
        .into_iter()
        .filter_map(|ids| {
            let members: Vec<&RecognizedLine> = ids.iter().filter_map(|&i| lines.get(i)).collect();
            let bbox = members.iter().map(|l| l.box_coords).reduce(|a, b| {
                [
                    a[0].min(b[0]),
                    a[1].min(b[1]),
                    a[2].max(b[2]),
                    a[3].max(b[3]),
                ]
            })?;
            let text: Vec<&str> = members.iter().map(|l| l.text.as_str()).collect();
            Some(Block {
                kind: BlockKind::Text,
                bbox,
                text: text.join("\n"),
                line_indices: ids,
            })
        })
        .collect()
}

/// Group ordered lines into labeled [`Block`]s and insert any [`PictureBox`]es
/// in reading order.
///
/// Mirrors `layout_post.page_blocks` and picture insertion in `pipeline.py`.
/// Can be called again if a downstream stage (such as `table_verify`) modifies
/// `class_logits` to relabel a false table.
#[must_use]
pub fn build_blocks(
    lines: &[RecognizedLine],
    order: &[usize],
    class_logits: &[f32],
    same_block_logits: &[f32],
    pictures: &[PictureBox],
) -> Vec<Block> {
    let n = lines.len();
    let grouped = split_blocks(order, same_block_logits, n);
    let mut blocks = Vec::with_capacity(grouped.len() + pictures.len());

    for blk in grouped {
        if blk.is_empty() {
            continue;
        }
        let kind = block_kind_from_logits(class_logits, &blk);
        let mut x0 = f32::INFINITY;
        let mut y0 = f32::INFINITY;
        let mut x1 = f32::NEG_INFINITY;
        let mut y1 = f32::NEG_INFINITY;
        let mut text = String::new();

        for (pos, &idx) in blk.iter().enumerate() {
            let Some(line) = lines.get(idx) else {
                continue;
            };
            x0 = x0.min(line.box_coords[0]);
            y0 = y0.min(line.box_coords[1]);
            x1 = x1.max(line.box_coords[2]);
            y1 = y1.max(line.box_coords[3]);
            if pos > 0 {
                text.push('\n');
            }
            text.push_str(&line.text);
        }

        if !x0.is_finite() {
            x0 = 0.0;
            y0 = 0.0;
            x1 = 0.0;
            y1 = 0.0;
        }

        blocks.push(Block {
            kind,
            bbox: [x0, y0, x1, y1],
            line_indices: blk,
            text,
        });
    }

    insert_pictures(&mut blocks, pictures);
    blocks
}

fn insert_pictures(blocks: &mut Vec<Block>, pictures: &[PictureBox]) {
    for pic in pictures {
        let cy = 0.5 * (pic.y0 + pic.y1);
        let at = blocks
            .iter()
            .position(|b| {
                let bcy = 0.5 * (b.bbox[1] + b.bbox[3]);
                bcy > cy && pic.x1.min(b.bbox[2]) > pic.x0.max(b.bbox[0])
            })
            .unwrap_or(blocks.len());
        blocks.insert(
            at,
            Block {
                kind: BlockKind::Picture,
                bbox: pic.coords(),
                line_indices: Vec::new(),
                text: String::new(),
            },
        );
    }
}

struct OrderStageOutput {
    order: Vec<usize>,
    class_logits: Vec<f32>,
    same_block_logits: Vec<f32>,
    order_logits: Vec<f32>,
    table_logits: Option<Vec<f32>>,
}

fn run_order_stage(
    runner: &ModelRunner,
    gray: Option<&Gray>,
    page_wh: (f32, f32),
    lines: &[RecognizedLine],
    is_rtl: bool,
    keep_table_logits: bool,
) -> Result<OrderStageOutput> {
    let n = lines.len();
    let img_boxes: Vec<[f32; 4]> = lines.iter().map(|l| l.box_coords).collect();
    let geo_boxes: Vec<[f32; 4]> = if is_rtl {
        img_boxes
            .iter()
            .map(|&b| mirror_box(b, page_wh.0))
            .collect()
    } else {
        img_boxes.clone()
    };
    let texts: Vec<&str> = lines.iter().map(|l| l.text.as_str()).collect();

    let feats = line_features(&geo_boxes, page_wh, Some(&texts));
    let mask = vec![true; n];
    let (thumbs, has_img) = if let Some(img) = gray {
        (line_thumbs(img, &img_boxes)?, vec![1.0_f32; n])
    } else {
        (
            vec![0.0_f32; n * ORDER_THUMB_HEIGHT * ORDER_THUMB_WIDTH],
            vec![0.0_f32; n],
        )
    };

    let out = runner.run_order(&feats, &mask, &thumbs, &has_img, n)?;
    let order = decode_blocks_order(
        &out.order_logits,
        &out.same_block_logits,
        &geo_boxes,
        Some(&out.class_logits),
        n,
    );
    let table_logits = keep_table_logits.then_some(out.table_logits);
    Ok(OrderStageOutput {
        order,
        class_logits: out.class_logits,
        same_block_logits: out.same_block_logits,
        order_logits: out.order_logits,
        table_logits,
    })
}

fn mirror_box(b: [f32; 4], page_w: f32) -> [f32; 4] {
    [page_w - b[2], b[1], page_w - b[0], b[3]]
}

// ---------------------------------------------------------------------------
// Line splitting & tidying (pipeline.py)
// ---------------------------------------------------------------------------

/// Find column-gutter cut x-positions for each line.
///
/// Mirrors `OrtOCR.gutter_cuts` in `pipeline.py`: a gap wider than
/// `GUTTER_GAP * h` between consecutive non-space tokens is marked as a gutter
/// cut when at least [`GUTTER_EDGES`] other lines end near its left edge or
/// start near its right edge (within `0.5 * h`).
#[must_use]
pub fn gutter_cuts(lines: &[RecognizedLine], space_id: Option<i32>) -> Vec<Vec<f32>> {
    let mut cuts = Vec::with_capacity(lines.len());
    for (i, line) in lines.iter().enumerate() {
        let h = (line.box_coords[3] - line.box_coords[1]).max(1.0);
        let xs: Vec<f32> = line
            .tokens
            .iter()
            .filter(|tk| !is_space_token(tk.id, space_id))
            .map(|tk| tk.x)
            .collect();
        let mut mine = Vec::new();
        for pair in xs.windows(2) {
            let (Some(&a), Some(&c)) = (pair.first(), pair.get(1)) else {
                continue;
            };
            if c - a <= GUTTER_GAP * h {
                continue;
            }
            let gl = a + 0.35 * h;
            let gr = c - 0.35 * h;
            let mut near_count = 0usize;
            for (j, other) in lines.iter().enumerate() {
                if j == i {
                    continue;
                }
                if (other.box_coords[2] - gl).abs() < 0.5 * h
                    || (other.box_coords[0] - gr).abs() < 0.5 * h
                {
                    near_count += 1;
                }
            }
            if near_count >= GUTTER_EDGES {
                mine.push(0.5 * (a + c));
            }
        }
        cuts.push(mine);
    }
    cuts
}

/// Split a single recognized line wherever consecutive non-space tokens are
/// separated by more than `gap * line_height` or straddle any cut position in
/// `extra_cuts`.
///
/// Mirrors `OrtOCR.split_line` in `pipeline.py`. Returns a single-element
/// vector containing a clone of `line` when no cut is made.
#[must_use]
pub fn split_line(
    line: &RecognizedLine,
    gap: f32,
    extra_cuts: &[f32],
    vocab: &Vocab,
) -> Vec<RecognizedLine> {
    if line.tokens.is_empty() {
        return vec![line.clone()];
    }

    let space_id = vocab.space_id();
    let h = (line.box_coords[3] - line.box_coords[1]).max(1.0);
    let thresh = gap * h;

    let mut at: Vec<f32> = extra_cuts.to_vec();
    at.sort_by(f32::total_cmp);

    let mut segs: Vec<Vec<Token>> = vec![Vec::new()];
    let mut prev: Option<f32> = None;

    for &tk in &line.tokens {
        if !is_space_token(tk.id, space_id) {
            let cut =
                prev.is_some_and(|p| (tk.x - p > thresh) || at.iter().any(|&c| p < c && c < tk.x));
            if cut {
                segs.push(Vec::new());
            }
            prev = Some(tk.x);
        }
        if let Some(last) = segs.last_mut() {
            last.push(tk);
        }
    }

    if segs.len() == 1 {
        let ids: Vec<i32> = line.tokens.iter().map(|t| t.id).collect();
        return vec![RecognizedLine {
            box_coords: line.box_coords,
            text: vocab.decode(&ids),
            conf: line.conf,
            tokens: line.tokens.clone(),
        }];
    }

    let mut out = Vec::with_capacity(segs.len());
    for sg in segs {
        let ids: Vec<i32> = sg.iter().map(|t| t.id).collect();
        let text = vocab.decode(&ids).trim().to_string();
        let mut min_x = f32::INFINITY;
        let mut max_x = f32::NEG_INFINITY;
        for tk in &sg {
            if !is_space_token(tk.id, space_id) {
                min_x = min_x.min(tk.x);
                max_x = max_x.max(tk.x);
            }
        }
        if !text.is_empty() && min_x.is_finite() && max_x.is_finite() {
            let bx = [
                line.box_coords[0].max(min_x - 0.35 * h),
                line.box_coords[1],
                line.box_coords[2].min(max_x + 0.35 * h),
                line.box_coords[3],
            ];
            out.push(RecognizedLine {
                box_coords: bx,
                text,
                conf: line.conf,
                tokens: sg,
            });
        }
    }
    out
}

/// Split a table line into cell segments using [`CELL_GAP`].
///
/// Convenience helper for table extraction and verification.
#[must_use]
pub fn split_table_cells(line: &RecognizedLine, vocab: &Vocab) -> Vec<RecognizedLine> {
    split_line(line, CELL_GAP, &[], vocab)
}

/// Drop dot-leader / rule-only lines and rejoin lone list markers (`•`, `1.`,
/// `(a)`) with the item text on the same row.
///
/// Mirrors `pipeline.tidy_lines` in Indra OCR 1.3.1.
#[must_use]
pub fn tidy_lines(
    mut lines: Vec<RecognizedLine>,
    rtl: bool,
    space_id: Option<i32>,
) -> Vec<RecognizedLine> {
    let n = lines.len();
    let mut keep = vec![true; n];

    for (i, line) in lines.iter().enumerate() {
        let h = line.box_coords[3] - line.box_coords[1];
        let w = line.box_coords[2] - line.box_coords[0];
        let core: String = line.text.chars().filter(|&c| c != ' ').collect();
        if !core.is_empty() && core.chars().all(is_leader_char) {
            let wide = w >= 3.0 * h;
            let has_dash = core.chars().any(is_dash_char);
            if (core.chars().count() >= 3 || wide || !has_dash)
                && let Some(flag) = keep.get_mut(i)
            {
                *flag = false;
            }
        }
    }

    for i in 0..n {
        if !keep.get(i).copied().unwrap_or(false) {
            continue;
        }
        let Some(marker_line) = lines.get(i) else {
            continue;
        };
        let t = marker_line.text.trim();
        if !(is_bullet_str(t) || is_enumerator(t)) {
            continue;
        }
        let marker_box = marker_line.box_coords;
        let hi = marker_box[3] - marker_box[1];

        let mut best: Option<usize> = None;
        let mut best_gap: Option<f32> = None;

        for (j, cand) in lines.iter().enumerate() {
            if j == i || !keep.get(j).copied().unwrap_or(false) || cand.text.trim().is_empty() {
                continue;
            }
            let hj = cand.box_coords[3] - cand.box_coords[1];
            let ov = marker_box[3].min(cand.box_coords[3]) - marker_box[1].max(cand.box_coords[1]);
            if ov < 0.5 * hi.min(hj) {
                continue;
            }
            let gap = if rtl {
                marker_box[0] - cand.box_coords[2]
            } else {
                cand.box_coords[0] - marker_box[2]
            };
            if gap >= -0.3 * hi
                && gap <= MARKER_GAP * hi.max(hj)
                && best_gap.is_none_or(|bg| gap < bg)
            {
                best = Some(j);
                best_gap = Some(gap);
            }
        }

        let Some(best_idx) = best else {
            continue;
        };

        let marker_text = t.to_string();
        let marker_tokens = marker_line.tokens.clone();

        if let Some(target) = lines.get_mut(best_idx) {
            if !rtl
                && !marker_tokens.is_empty()
                && !target.tokens.is_empty()
                && let Some(sp) = space_id
            {
                let mid_x = 0.5 * (marker_box[2] + target.box_coords[0]);
                let mut merged_tokens =
                    Vec::with_capacity(marker_tokens.len() + 1 + target.tokens.len());
                merged_tokens.extend_from_slice(&marker_tokens);
                merged_tokens.push(Token { id: sp, x: mid_x });
                merged_tokens.extend_from_slice(&target.tokens);
                target.tokens = merged_tokens;
            }
            target.text = format!("{marker_text} {}", target.text.trim());
            target.box_coords = [
                marker_box[0].min(target.box_coords[0]),
                marker_box[1].min(target.box_coords[1]),
                marker_box[2].max(target.box_coords[2]),
                marker_box[3].max(target.box_coords[3]),
            ];
            if let Some(flag) = keep.get_mut(i) {
                *flag = false;
            }
        }
    }

    lines
        .into_iter()
        .zip(keep)
        .filter_map(|(line, ok)| ok.then_some(line))
        .collect()
}

/// Apply [`gutter_cuts`], [`split_line`] (with [`SPLIT_GAP`]), and [`tidy_lines`].
#[must_use]
pub fn split_and_tidy_lines(
    lines: &[RecognizedLine],
    rtl: bool,
    vocab: &Vocab,
) -> Vec<RecognizedLine> {
    if lines.is_empty() {
        return Vec::new();
    }
    let space_id = vocab.space_id();
    let cuts = gutter_cuts(lines, space_id);
    let mut split_all = Vec::with_capacity(lines.len());
    for (line, at) in lines.iter().zip(cuts.iter()) {
        split_all.extend(split_line(line, SPLIT_GAP, at, vocab));
    }
    tidy_lines(split_all, rtl, space_id)
}

// ---------------------------------------------------------------------------
// Feature extraction & thumbnails (order_post.py, pipeline.py)
// ---------------------------------------------------------------------------

/// Compute display length with East Asian Wide/Fullwidth characters counted as 2.
///
/// Mirrors `order_post.display_len` in Indra OCR 1.3.1.
#[must_use]
pub fn display_len(text: &str) -> usize {
    text.chars()
        .map(|c| if is_east_asian_wide(c) { 2 } else { 1 })
        .sum()
}

/// Extract `[N, 16]` float32 features for `order.onnx`.
///
/// Mirrors `order_post.line_features` in Indra OCR 1.3.1.
#[must_use]
pub fn line_features(boxes: &[[f32; 4]], page_wh: (f32, f32), texts: Option<&[&str]>) -> Vec<f32> {
    let n = boxes.len();
    if n == 0 {
        return Vec::new();
    }
    let (page_w, page_h) = page_wh;
    let mut heights = Vec::with_capacity(n);
    for b in boxes {
        heights.push((b[3] - b[1]).max(1e-3));
    }
    let med_h = median_f32(&heights);
    let med_h_norm = med_h / page_h * 20.0;

    let mut out = vec![0.0_f32; n * ORDER_FEAT_DIM];
    for (i, b) in boxes.iter().enumerate() {
        let w = (b[2] - b[0]).max(1e-3);
        let h = (b[3] - b[1]).max(1e-3);
        let base = i * ORDER_FEAT_DIM;
        let Some(row) = out.get_mut(base..base + ORDER_FEAT_DIM) else {
            continue;
        };

        // Geometric features (10)
        if let Some(slot) = row.get_mut(0) {
            *slot = b[0] / page_w;
        }
        if let Some(slot) = row.get_mut(1) {
            *slot = b[1] / page_h;
        }
        if let Some(slot) = row.get_mut(2) {
            *slot = b[2] / page_w;
        }
        if let Some(slot) = row.get_mut(3) {
            *slot = b[3] / page_h;
        }
        if let Some(slot) = row.get_mut(4) {
            *slot = (b[0] + b[2]) / (2.0 * page_w);
        }
        if let Some(slot) = row.get_mut(5) {
            *slot = (b[1] + b[3]) / (2.0 * page_h);
        }
        if let Some(slot) = row.get_mut(6) {
            *slot = w / page_w;
        }
        if let Some(slot) = row.get_mut(7) {
            *slot = (h / med_h).ln();
        }
        if let Some(slot) = row.get_mut(8) {
            *slot = (w / h).ln() / 4.0;
        }
        if let Some(slot) = row.get_mut(9) {
            *slot = med_h_norm;
        }

        // Text features (6)
        if let Some(txts) = texts
            && let Some(&raw) = txts.get(i)
        {
            let t = raw.trim();
            if !t.is_empty() {
                let char_count = t.chars().count();
                let digit_count = t.chars().filter(|&c| is_py_digit(c)).count();
                let first_char = t.chars().next();
                let last_char = t.chars().next_back();

                #[expect(
                    clippy::cast_possible_truncation,
                    reason = "text feature values are small bounded floats that fit in f32"
                )]
                let len_feat = ((display_len(t) as f64).ln_1p() / 5.0) as f32;
                #[expect(
                    clippy::cast_possible_truncation,
                    reason = "digit fraction in [0.0, 1.0] fits in f32"
                )]
                let digit_feat = (digit_count as f64 / char_count as f64) as f32;

                let is_list_start = first_char.is_some_and(is_list_bullet_feat)
                    || (char_count > 3 && prefix3_is_numbered(t));
                let ends_hyphen = t.ends_with('-');
                let ends_sentence = last_char.is_some_and(is_sentence_end);
                let starts_upper = first_char.is_some_and(char::is_uppercase);

                if let Some(slot) = row.get_mut(10) {
                    *slot = len_feat;
                }
                if let Some(slot) = row.get_mut(11) {
                    *slot = digit_feat;
                }
                if let Some(slot) = row.get_mut(12) {
                    *slot = if is_list_start { 1.0 } else { 0.0 };
                }
                if let Some(slot) = row.get_mut(13) {
                    *slot = if ends_hyphen { 1.0 } else { 0.0 };
                }
                if let Some(slot) = row.get_mut(14) {
                    *slot = if ends_sentence { 1.0 } else { 0.0 };
                }
                if let Some(slot) = row.get_mut(15) {
                    *slot = if starts_upper { 1.0 } else { 0.0 };
                }
            }
        }
    }
    out
}

/// Extract `[N, 1, 12, 48]` float32 line thumbnails (`1.0` = ink, `0.0` = white)
/// for `order.onnx`.
///
/// Mirrors `pipeline.line_thumbs` with Indra Tiny's `meta.json` settings
/// (`th = 12`, `tw = 48`, `interp = "linear"`).
///
/// # Errors
///
/// Returns an error if resizing a cropped line fails.
pub fn line_thumbs(gray: &Gray, boxes: &[[f32; 4]]) -> Result<Vec<f32>> {
    let n = boxes.len();
    let th = ORDER_THUMB_HEIGHT;
    let tw = ORDER_THUMB_WIDTH;
    let stride = th * tw;
    let mut out = vec![0.0_f32; n * stride];

    let img_h = gray.height();
    let img_w = gray.width();
    let img_h_f = img_h as f64;
    let img_w_f = img_w as f64;

    for (i, b) in boxes.iter().enumerate() {
        if !b.iter().all(|v| v.is_finite()) {
            continue;
        }
        let x0 = f64::from(b[0]);
        let y0 = f64::from(b[1]);
        let x1 = f64::from(b[2]);
        let y1 = f64::from(b[3]);
        let h = (y1 - y0).max(2.0);

        let a = clamp_trunc_usize((y0 - THUMB_CTX * h).max(0.0), img_h);
        let z = clamp_trunc_usize((y1 + THUMB_CTX * h).min(img_h_f).max(0.0), img_h);
        let c = clamp_trunc_usize(x0.max(0.0), img_w);
        let d = clamp_trunc_usize(x1.min(img_w_f).max(0.0), img_w);

        if z.saturating_sub(a) < 2 || d.saturating_sub(c) < 1 {
            continue;
        }

        let crop = gray.crop(c, a, d, z)?;
        let crop_w = crop.width() as f64;
        let crop_h = crop.height() as f64;
        let target_w = round_ties_even_usize(crop_w * (th as f64) / crop_h).clamp(1, tw);
        let resized = crop.resize_linear(target_w, th)?;

        let base = i * stride;
        for row_y in 0..th {
            let Some(src_row) = resized.row(row_y) else {
                continue;
            };
            let dst_start = base + row_y * tw;
            let Some(dst_row) = out.get_mut(dst_start..dst_start + target_w) else {
                continue;
            };
            for (dst_px, &src_px) in dst_row.iter_mut().zip(src_row.iter()) {
                *dst_px = (255.0 - f32::from(src_px)) / 255.0;
            }
        }
    }

    Ok(out)
}

// ---------------------------------------------------------------------------
// Clustering, reading-order decoding, and geometric fallbacks (order_post.py)
// ---------------------------------------------------------------------------

/// Average-linkage clustering of pairwise same-block logits (`[n, n]`).
///
/// Repeatedly merges the two clusters with the highest mean pairwise logit
/// while that mean is strictly positive. Mirrors `order_post._cluster`.
#[must_use]
pub fn cluster_same_block(same: &[f32], n: usize) -> Vec<Vec<usize>> {
    if n == 0 {
        return Vec::new();
    }
    if n == 1 {
        return vec![vec![0]];
    }

    let mut s = vec![0.0_f64; n * n];
    for i in 0..n {
        for j in 0..n {
            if i != j {
                let val = same.get(i * n + j).copied().unwrap_or(0.0);
                if let Some(slot) = s.get_mut(i * n + j) {
                    *slot = f64::from(val);
                }
            }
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
        if let Some(row) = m.get(i * n..(i + 1) * n) {
            let (idx, val) = argmax_f64(row);
            if let Some(b) = best.get_mut(i) {
                *b = idx;
            }
            if let Some(bv) = best_v.get_mut(i) {
                *bv = val;
            }
        }
    }

    for _ in 0..(n - 1) {
        let (a_raw, max_v) = argmax_f64(&best_v);
        if max_v <= 0.0 {
            break;
        }
        let b_raw = best.get(a_raw).copied().unwrap_or(0);
        let (a, b) = if a_raw < b_raw {
            (a_raw, b_raw)
        } else {
            (b_raw, a_raw)
        };
        if a == b
            || !alive.get(a).copied().unwrap_or(false)
            || !alive.get(b).copied().unwrap_or(false)
        {
            break;
        }

        // S[a] += S[b] and S[:, a] += S[:, b]
        for j in 0..n {
            let sbj = s.get(b * n + j).copied().unwrap_or(0.0);
            if let Some(saj) = s.get_mut(a * n + j) {
                *saj += sbj;
            }
        }
        for j in 0..n {
            let sjb = s.get(j * n + b).copied().unwrap_or(0.0);
            if let Some(sja) = s.get_mut(j * n + a) {
                *sja += sjb;
            }
        }
        if let Some(saa) = s.get_mut(a * n + a) {
            *saa = 0.0;
        }

        let size_b = size.get(b).copied().unwrap_or(0.0);
        if let Some(sa) = size.get_mut(a) {
            *sa += size_b;
        }
        let size_a = size.get(a).copied().unwrap_or(1.0);

        if let Some(flag) = alive.get_mut(b) {
            *flag = false;
        }
        let moved = members.get_mut(b).map(std::mem::take).unwrap_or_default();
        if let Some(ma) = members.get_mut(a) {
            ma.extend(moved);
        }

        // Recompute row/col a of M and invalidate row/col b.
        let mut row_a = vec![f64::NEG_INFINITY; n];
        for j in 0..n {
            if j != a && alive.get(j).copied().unwrap_or(false) {
                let sj = size.get(j).copied().unwrap_or(1.0);
                let val = s.get(a * n + j).copied().unwrap_or(0.0) / (size_a * sj);
                if let Some(slot) = row_a.get_mut(j) {
                    *slot = val;
                }
            }
        }

        for j in 0..n {
            let v = row_a.get(j).copied().unwrap_or(f64::NEG_INFINITY);
            if let Some(slot) = m.get_mut(a * n + j) {
                *slot = v;
            }
            if let Some(slot) = m.get_mut(j * n + a) {
                *slot = v;
            }
            if let Some(slot) = m.get_mut(b * n + j) {
                *slot = f64::NEG_INFINITY;
            }
            if let Some(slot) = m.get_mut(j * n + b) {
                *slot = f64::NEG_INFINITY;
            }
        }

        if let Some(bv) = best_v.get_mut(b) {
            *bv = f64::NEG_INFINITY;
        }
        let (ba, bva) = argmax_f64(&row_a);
        if let Some(slot) = best.get_mut(a) {
            *slot = ba;
        }
        if let Some(slot) = best_v.get_mut(a) {
            *slot = bva;
        }

        // Update stale rows (whose best partner was a or b) and rows improved by a.
        for j in 0..n {
            if j == a || !alive.get(j).copied().unwrap_or(false) {
                continue;
            }
            let cur_best = best.get(j).copied().unwrap_or(0);
            if (cur_best == a || cur_best == b)
                && let Some(row_j) = m.get(j * n..(j + 1) * n)
            {
                let (bj, bvj) = argmax_f64(row_j);
                if let Some(slot) = best.get_mut(j) {
                    *slot = bj;
                }
                if let Some(slot) = best_v.get_mut(j) {
                    *slot = bvj;
                }
            }
            let ra_j = row_a.get(j).copied().unwrap_or(f64::NEG_INFINITY);
            let bv_j = best_v.get(j).copied().unwrap_or(f64::NEG_INFINITY);
            if ra_j > bv_j {
                if let Some(slot) = best.get_mut(j) {
                    *slot = a;
                }
                if let Some(slot) = best_v.get_mut(j) {
                    *slot = ra_j;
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

/// Decode a reading order from a pairwise order logit matrix `a` (`[n, n]`,
/// `a[i, j] > 0` means `i` before `j`).
///
/// Starts from row-minus-column log-probability ranking and refines with
/// insertion local search. Mirrors `order_post.decode_order`.
#[must_use]
pub fn decode_order(a: &[f32], n: usize, sweeps: usize) -> Vec<usize> {
    if n <= 1 {
        return (0..n).collect();
    }

    let mut lp = vec![0.0_f64; n * n];
    for i in 0..n {
        for j in 0..n {
            let v = f64::from(a.get(i * n + j).copied().unwrap_or(0.0));
            let log_p = log_sigmoid(v);
            if let Some(slot) = lp.get_mut(i * n + j) {
                *slot = log_p;
            }
        }
    }

    let mut row_sum = vec![0.0_f64; n];
    let mut col_sum = vec![0.0_f64; n];
    for i in 0..n {
        let mut rsum = 0.0_f64;
        for j in 0..n {
            let v = lp.get(i * n + j).copied().unwrap_or(0.0);
            rsum += v;
            if let Some(cs) = col_sum.get_mut(j) {
                *cs += v;
            }
        }
        if let Some(rs) = row_sum.get_mut(i) {
            *rs = rsum;
        }
    }

    let mut order: Vec<usize> = (0..n).collect();
    order.sort_by(|&i, &j| {
        let ki = -row_sum.get(i).copied().unwrap_or(0.0) + col_sum.get(i).copied().unwrap_or(0.0);
        let kj = -row_sum.get(j).copied().unwrap_or(0.0) + col_sum.get(j).copied().unwrap_or(0.0);
        ki.total_cmp(&kj)
    });

    let mut rest = Vec::with_capacity(n - 1);
    let mut prefix = vec![0.0_f64; n];
    let mut suffix = vec![0.0_f64; n];

    for _ in 0..sweeps {
        let mut improved = false;
        let snapshot = order.clone();
        for x in snapshot {
            let Some(cur) = order.iter().position(|&v| v == x) else {
                continue;
            };
            rest.clear();
            for &v in &order {
                if v != x {
                    rest.push(v);
                }
            }
            let rlen = rest.len();
            if let Some(p0) = prefix.get_mut(0) {
                *p0 = 0.0;
            }
            for (idx, &r) in rest.iter().enumerate() {
                let prev_sum = prefix.get(idx).copied().unwrap_or(0.0);
                let add = lp.get(r * n + x).copied().unwrap_or(0.0);
                if let Some(slot) = prefix.get_mut(idx + 1) {
                    *slot = prev_sum + add;
                }
            }
            if let Some(slast) = suffix.get_mut(rlen) {
                *slast = 0.0;
            }
            for idx in (0..rlen).rev() {
                let r = rest.get(idx).copied().unwrap_or(0);
                let next_sum = suffix.get(idx + 1).copied().unwrap_or(0.0);
                let add = lp.get(x * n + r).copied().unwrap_or(0.0);
                if let Some(slot) = suffix.get_mut(idx) {
                    *slot = next_sum + add;
                }
            }

            let mut best_k = 0usize;
            let mut best_gain = f64::NEG_INFINITY;
            let mut cur_gain = f64::NEG_INFINITY;
            for k in 0..=rlen {
                let g =
                    prefix.get(k).copied().unwrap_or(0.0) + suffix.get(k).copied().unwrap_or(0.0);
                if k == cur {
                    cur_gain = g;
                }
                if g > best_gain {
                    best_gain = g;
                    best_k = k;
                }
            }

            if best_gain > cur_gain + 1e-6 {
                order.clear();
                if let Some(head) = rest.get(..best_k) {
                    order.extend_from_slice(head);
                }
                order.push(x);
                if let Some(tail) = rest.get(best_k..) {
                    order.extend_from_slice(tail);
                }
                improved = true;
            }
        }
        if !improved {
            break;
        }
    }

    order
}

/// Order boxes top-to-bottom (row-quantized to half the median line height),
/// left-to-right.
///
/// Mirrors `order_post.order_top_down`.
#[must_use]
pub fn order_top_down(boxes: &[[f32; 4]]) -> Vec<usize> {
    if boxes.is_empty() {
        return Vec::new();
    }
    let heights: Vec<f32> = boxes.iter().map(|b| b[3] - b[1]).collect();
    let h = f64::from(median_f32(&heights));
    let step = (h * 0.5).max(1e-3);

    let mut idx: Vec<usize> = (0..boxes.len()).collect();
    idx.sort_by(|&a, &b| {
        let ba = boxes.get(a).copied().unwrap_or([0.0; 4]);
        let bb = boxes.get(b).copied().unwrap_or([0.0; 4]);
        let row_a = (0.5 * (f64::from(ba[1]) + f64::from(ba[3])) / step).round_ties_even();
        let row_b = (0.5 * (f64::from(bb[1]) + f64::from(bb[3])) / step).round_ties_even();
        row_a
            .total_cmp(&row_b)
            .then_with(|| ba[0].total_cmp(&bb[0]))
    });
    idx
}

/// Order boxes by recursive XY-cut (splitting at the widest whitespace gap on
/// either axis; upper before lower, left before right).
///
/// Mirrors `order_post.order_xycut`.
#[must_use]
pub fn order_xycut(boxes: &[[f32; 4]]) -> Vec<usize> {
    let ids: Vec<usize> = (0..boxes.len()).collect();
    xycut_rec(boxes, &ids)
}

fn xycut_rec(boxes: &[[f32; 4]], ids: &[usize]) -> Vec<usize> {
    if ids.len() <= 1 {
        return ids.to_vec();
    }
    let sub: Vec<[f32; 4]> = ids
        .iter()
        .map(|&i| boxes.get(i).copied().unwrap_or([0.0; 4]))
        .collect();
    let (gy, ky, oy) = best_xy_cut(&sub, 1);
    let (gx, kx, ox) = best_xy_cut(&sub, 0);
    if ky.is_none() && kx.is_none() {
        return order_top_down(&sub)
            .into_iter()
            .filter_map(|i| ids.get(i).copied())
            .collect();
    }
    let (k, o) = if gy >= gx {
        (ky.unwrap_or(0), oy)
    } else {
        (kx.unwrap_or(0), ox)
    };
    let left: Vec<usize> = o
        .get(..k)
        .unwrap_or(&[])
        .iter()
        .filter_map(|&i| ids.get(i).copied())
        .collect();
    let right: Vec<usize> = o
        .get(k..)
        .unwrap_or(&[])
        .iter()
        .filter_map(|&i| ids.get(i).copied())
        .collect();
    let mut out = xycut_rec(boxes, &left);
    out.extend(xycut_rec(boxes, &right));
    out
}

/// Partition boxes into reading-order blocks via recursive XY-cut requiring a
/// whitespace gap of at least `min_gap` median line heights.
///
/// Mirrors `order_post.xycut_blocks`.
#[must_use]
pub fn xycut_blocks(boxes: &[[f32; 4]], min_gap: f32) -> Vec<Vec<usize>> {
    if boxes.is_empty() {
        return Vec::new();
    }
    let heights: Vec<f32> = boxes.iter().map(|b| b[3] - b[1]).collect();
    let h = median_f32(&heights);
    let ids: Vec<usize> = (0..boxes.len()).collect();
    xycut_blocks_rec(boxes, &ids, min_gap * h)
}

fn xycut_blocks_rec(boxes: &[[f32; 4]], ids: &[usize], thresh: f32) -> Vec<Vec<usize>> {
    let sub: Vec<[f32; 4]> = ids
        .iter()
        .map(|&i| boxes.get(i).copied().unwrap_or([0.0; 4]))
        .collect();
    if ids.len() > 1 {
        let (gy, ky, oy) = best_xy_cut(&sub, 1);
        let (gx, kx, ox) = best_xy_cut(&sub, 0);
        let (gap, k_opt, o) = if gy >= gx { (gy, ky, oy) } else { (gx, kx, ox) };
        if let Some(k) = k_opt
            && gap >= thresh
        {
            let left: Vec<usize> = o
                .get(..k)
                .unwrap_or(&[])
                .iter()
                .filter_map(|&i| ids.get(i).copied())
                .collect();
            let right: Vec<usize> = o
                .get(k..)
                .unwrap_or(&[])
                .iter()
                .filter_map(|&i| ids.get(i).copied())
                .collect();
            let mut out = xycut_blocks_rec(boxes, &left, thresh);
            out.extend(xycut_blocks_rec(boxes, &right, thresh));
            return out;
        }
    }
    let ordered: Vec<usize> = order_xycut(&sub)
        .into_iter()
        .filter_map(|i| ids.get(i).copied())
        .collect();
    vec![ordered]
}

fn best_xy_cut(boxes: &[[f32; 4]], axis: usize) -> (f32, Option<usize>, Vec<usize>) {
    let span = |bx: &[f32; 4]| -> (f32, f32) {
        if axis == 1 {
            (bx[1], bx[3])
        } else {
            (bx[0], bx[2])
        }
    };
    let mut o: Vec<usize> = (0..boxes.len()).collect();
    o.sort_by(|&a, &b| {
        let la = boxes.get(a).map_or(0.0, |bx| span(bx).0);
        let lb = boxes.get(b).map_or(0.0, |bx| span(bx).0);
        la.total_cmp(&lb)
    });
    let first = o.first().copied().unwrap_or(0);
    let mut end = boxes.get(first).map_or(0.0, |bx| span(bx).1);
    let mut best_gap = 0.0_f32;
    let mut best_k: Option<usize> = None;
    for (k, &idx) in o.iter().enumerate().skip(1) {
        let (lo, hi) = boxes.get(idx).map_or((0.0, 0.0), span);
        let gap = lo - end;
        if gap > best_gap {
            best_gap = gap;
            best_k = Some(k);
        }
        end = end.max(hi);
    }
    (best_gap, best_k, o)
}

/// Reading order using `order.onnx` layout heads: cluster into blocks, order
/// lines inside each block geometrically, then order blocks by mean pairwise
/// order logits.
///
/// Mirrors `order_post.decode_blocks_order`.
#[must_use]
pub fn decode_blocks_order(
    a: &[f32],
    same: &[f32],
    boxes: &[[f32; 4]],
    cls: Option<&[f32]>,
    n: usize,
) -> Vec<usize> {
    if n <= 1 {
        return (0..n).collect();
    }
    let blocks = cluster_same_block(same, n);
    let mut inner: Vec<Vec<usize>> = Vec::with_capacity(blocks.len());

    for blk in &blocks {
        let bx: Vec<[f32; 4]> = blk
            .iter()
            .map(|&i| boxes.get(i).copied().unwrap_or([0.0; 4]))
            .collect();
        let is_grid = cls.is_some_and(|c| block_kind_from_logits(c, blk).is_grid());
        let local = if is_grid {
            order_top_down(&bx)
        } else {
            order_xycut(&bx)
        };
        inner.push(
            local
                .into_iter()
                .filter_map(|k| blk.get(k).copied())
                .collect(),
        );
    }

    let m = blocks.len();
    let mut ab = vec![0.0_f32; m * m];
    for p in 0..m {
        let Some(bp) = blocks.get(p) else {
            continue;
        };
        for q in (p + 1)..m {
            let Some(bq) = blocks.get(q) else {
                continue;
            };
            let denom = (bp.len() * bq.len()) as f64;
            if denom <= 0.0 {
                continue;
            }
            let mut sum = 0.0_f64;
            for &i in bp {
                for &j in bq {
                    sum += f64::from(a.get(i * n + j).copied().unwrap_or(0.0));
                }
            }
            #[expect(
                clippy::cast_possible_truncation,
                reason = "mean pairwise logit fits in f32 matching numpy float32 cast"
            )]
            let mean = (sum / denom) as f32;
            if let Some(slot) = ab.get_mut(p * m + q) {
                *slot = mean;
            }
            if let Some(slot) = ab.get_mut(q * m + p) {
                *slot = -mean;
            }
        }
    }

    let block_order = decode_order(&ab, m, DEFAULT_ORDER_SWEEPS);
    let mut out = Vec::with_capacity(n);
    for k in block_order {
        if let Some(lines_in_blk) = inner.get(k) {
            out.extend_from_slice(lines_in_blk);
        }
    }
    out
}

/// Partition an ordered list of line indices into contiguous runs whose
/// adjacent lines have a positive same-block logit.
///
/// Mirrors `layout_post.split_blocks`.
#[must_use]
pub fn split_blocks(order: &[usize], same: &[f32], n: usize) -> Vec<Vec<usize>> {
    let mut blocks: Vec<Vec<usize>> = Vec::new();
    for &i in order {
        let same_as_prev = blocks
            .last()
            .and_then(|blk| blk.last())
            .is_some_and(|&prev| same.get(prev * n + i).copied().unwrap_or(-1.0) > 0.0);
        if same_as_prev {
            if let Some(last) = blocks.last_mut() {
                last.push(i);
            }
        } else {
            blocks.push(vec![i]);
        }
    }
    blocks
}

// ---------------------------------------------------------------------------
// Internal helpers
// ---------------------------------------------------------------------------

fn check_cancelled(cancel: &mut Option<&mut dyn FnMut() -> bool>) -> Result<()> {
    if let Some(cb) = cancel.as_deref_mut()
        && cb()
    {
        return Err(Error::Cancelled);
    }
    Ok(())
}

fn is_space_token(id: i32, space_id: Option<i32>) -> bool {
    space_id.is_some_and(|sp| id == sp)
}

fn argmax_class(class_logits: &[f32], line_idx: usize) -> BlockKind {
    let base = line_idx * ORDER_NUM_CLASSES;
    let Some(row) = class_logits.get(base..base + ORDER_NUM_CLASSES) else {
        return BlockKind::Text;
    };
    let mut best_c = 0usize;
    let mut best_v = f32::NEG_INFINITY;
    for (c, &v) in row.iter().enumerate() {
        if v > best_v {
            best_v = v;
            best_c = c;
        }
    }
    BlockKind::from_class_id(best_c)
}

fn block_kind_from_logits(class_logits: &[f32], blk: &[usize]) -> BlockKind {
    let mut sums = [0.0_f64; ORDER_NUM_CLASSES];
    for &idx in blk {
        let base = idx * ORDER_NUM_CLASSES;
        let Some(row) = class_logits.get(base..base + ORDER_NUM_CLASSES) else {
            continue;
        };
        for (dst, &val) in sums.iter_mut().zip(row.iter()) {
            *dst += f64::from(val);
        }
    }
    let (best_c, _) = argmax_f64(&sums);
    BlockKind::from_class_id(best_c)
}

fn argmax_f64(slice: &[f64]) -> (usize, f64) {
    let mut best_idx = 0usize;
    let mut best_val = f64::NEG_INFINITY;
    for (i, &v) in slice.iter().enumerate() {
        if v > best_val {
            best_val = v;
            best_idx = i;
        }
    }
    (best_idx, best_val)
}

fn log_sigmoid(x: f64) -> f64 {
    if x >= 0.0 {
        -(-x).exp().ln_1p()
    } else {
        x - x.exp().ln_1p()
    }
}

fn median_f32(values: &[f32]) -> f32 {
    if values.is_empty() {
        return 0.0;
    }
    let mut sorted = values.to_vec();
    sorted.sort_by(f32::total_cmp);
    let mid = sorted.len() / 2;
    if sorted.len() % 2 == 1 {
        sorted.get(mid).copied().unwrap_or(0.0)
    } else {
        let lo = sorted.get(mid.saturating_sub(1)).copied().unwrap_or(0.0);
        let hi = sorted.get(mid).copied().unwrap_or(0.0);
        0.5 * (lo + hi)
    }
}

fn is_leader_char(c: char) -> bool {
    matches!(c, '.' | '·' | '…' | '‥' | '_' | '-' | '–' | '—' | '=')
}

fn is_dash_char(c: char) -> bool {
    matches!(c, '-' | '–' | '—')
}

fn is_bullet_str(s: &str) -> bool {
    let mut chars = s.chars();
    let Some(c) = chars.next() else {
        return false;
    };
    if chars.next().is_some() {
        return false;
    }
    matches!(
        c,
        '•' | '◦' | '▪' | '▫' | '●' | '○' | '■' | '□' | '‣' | '⁃' | '∙' | '*'
    )
}

/// Matches `r"(\d{1,3}|[A-Za-z])[.)]|\((\d{1,3}|[A-Za-z]|[ivxlcIVXLC]{1,5})\)"`
/// as a full match.
fn is_enumerator(s: &str) -> bool {
    if let Some(inner) = s.strip_prefix('(').and_then(|rest| rest.strip_suffix(')')) {
        let len = inner.len();
        if len == 1 && inner.bytes().all(|b| b.is_ascii_alphabetic()) {
            return true;
        }
        if (1..=3).contains(&len) && inner.bytes().all(|b| b.is_ascii_digit()) {
            return true;
        }
        if (1..=5).contains(&len)
            && inner.bytes().all(|b| {
                matches!(
                    b,
                    b'i' | b'v' | b'x' | b'l' | b'c' | b'I' | b'V' | b'X' | b'L' | b'C'
                )
            })
        {
            return true;
        }
        return false;
    }

    let Some(stem) = s.strip_suffix('.').or_else(|| s.strip_suffix(')')) else {
        return false;
    };
    let len = stem.len();
    if len == 1 && stem.bytes().all(|b| b.is_ascii_alphabetic()) {
        return true;
    }
    (1..=3).contains(&len) && stem.bytes().all(|b| b.is_ascii_digit())
}

fn is_list_bullet_feat(c: char) -> bool {
    matches!(c, '•' | '-' | '–' | '▪' | '◦' | '*' | '·' | '→')
}

fn is_sentence_end(c: char) -> bool {
    matches!(
        c,
        '.' | '!' | '?' | ':' | ';' | '。' | '！' | '？' | '：' | '；' | '．'
    )
}

fn is_py_digit(c: char) -> bool {
    c.is_ascii_digit() || matches!(c, '²' | '³' | '¹' | '⁰' | '⁴'..='⁹' | '₀'..='₉')
}

fn prefix3_is_numbered(t: &str) -> bool {
    let prefix: String = t.chars().take(3).collect();
    let trimmed = prefix.trim_end_matches(['.', ')']);
    !trimmed.is_empty() && trimmed.chars().all(is_py_digit)
}

fn is_east_asian_wide(c: char) -> bool {
    let cp = u32::from(c);
    matches!(
        cp,
        0x1100..=0x115F
            | 0x2329..=0x232A
            | 0x2E80..=0x303E
            | 0x3040..=0xA4CF
            | 0xAC00..=0xD7A3
            | 0xF900..=0xFAFF
            | 0xFE10..=0xFE19
            | 0xFE30..=0xFE6F
            | 0xFF00..=0xFF60
            | 0xFFE0..=0xFFE6
            | 0x20000..=0x2FFFD
            | 0x30000..=0x3FFFD
    )
}

fn is_rtl_char(c: char) -> bool {
    let cp = u32::from(c);
    matches!(
        cp,
        0x0590..=0x08FF
            | 0xFB1D..=0xFDFF
            | 0xFE70..=0xFEFF
            | 0x10800..=0x10FFF
            | 0x1E800..=0x1EFFF
    )
}

fn detect_page_rtl(lines: &[RecognizedLine]) -> bool {
    let mut n_rtl = 0usize;
    let mut n_ltr = 0usize;
    for line in lines {
        for c in line.text.chars() {
            if c.is_alphabetic() {
                if is_rtl_char(c) {
                    n_rtl += 1;
                } else {
                    n_ltr += 1;
                }
            }
        }
    }
    n_rtl > n_ltr
}

#[expect(
    clippy::cast_possible_truncation,
    reason = "value is clamped to [0, limit] before casting to usize"
)]
fn clamp_trunc_usize(v: f64, limit: usize) -> usize {
    if !v.is_finite() || v <= 0.0 {
        0
    } else {
        (v.trunc() as usize).min(limit)
    }
}

#[expect(
    clippy::cast_possible_truncation,
    reason = "non-negative finite value rounded and bounded before casting to usize"
)]
fn round_ties_even_usize(v: f64) -> usize {
    if !v.is_finite() || v <= 0.0 {
        0
    } else {
        v.round_ties_even().min(ORDER_THUMB_WIDTH as f64) as usize
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn enumerator_matches_python_regex() {
        for valid in ["1.", "12)", "a.", "B)", "(3)", "(b)", "(iv)", "(XIV)"] {
            assert!(is_enumerator(valid), "expected enumerator: {valid}");
        }
        for invalid in ["", "1", "1234.", "(1234)", "ab.", "(abcdef)", "hello."] {
            assert!(!is_enumerator(invalid), "unexpected enumerator: {invalid}");
        }
    }

    #[test]
    fn cluster_and_decode_order_basic() {
        // Two blocks: {0, 1} and {2, 3}, with block 1 before block 0.
        let same = vec![
            0.0, 4.0, -5.0, -5.0, //
            4.0, 0.0, -5.0, -5.0, //
            -5.0, -5.0, 0.0, 4.0, //
            -5.0, -5.0, 4.0, 0.0, //
        ];
        let clusters = cluster_same_block(&same, 4);
        assert_eq!(clusters, vec![vec![0, 1], vec![2, 3]]);

        let a = vec![
            0.0, 3.0, -4.0, -4.0, //
            -3.0, 0.0, -4.0, -4.0, //
            4.0, 4.0, 0.0, 3.0, //
            4.0, 4.0, -3.0, 0.0, //
        ];
        let boxes = [
            [100.0, 10.0, 200.0, 20.0],
            [100.0, 25.0, 200.0, 35.0],
            [10.0, 10.0, 80.0, 20.0],
            [10.0, 25.0, 80.0, 35.0],
        ];
        let ord = decode_blocks_order(&a, &same, &boxes, None, 4);
        assert_eq!(ord, vec![2, 3, 0, 1]);
    }
}
