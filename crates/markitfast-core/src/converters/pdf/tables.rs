//! Bordered and borderless PDF table detection and GFM cell extraction.
//!
//! Combines two complementary detectors:
//! 1. **Bordered tables**: clusters axis-aligned horizontal and vertical vector
//!    ruling lines into connected grid components, assigns text spans to cells by
//!    bounding box, and emits clean rows for [`crate::markdown::format_table_rows`].
//! 2. **Borderless & mixed prose+table regions**: scans contiguous visual-line bands
//!    for consistent multi-column X-alignment, supporting sparse tables while rejecting
//!    single-column prose, multi-column academic text, and large titles.

use std::cmp::{Ordering, Reverse};
use std::collections::{BinaryHeap, VecDeque};

use super::content::{PageElements, PageGeometry, RulingLine, TextSpan};
use super::layout::{
    LayoutBlock, LineSegment, VisualLine, assemble_visual_lines, looks_numeric_or_code,
    reconstruct_prose_blocks, split_multicolumn_zones,
};

/// Tolerance (in points) for clustering collinear grid line coordinates.
const GRID_CLUSTER_TOL: f64 = 3.0;
/// Tolerance (in points) for testing whether a horizontal and vertical line intersect.
const INTERSECT_TOL: f64 = 3.5;
/// Padding (in points) around a grid box when assigning spans to cells.
const CELL_BOX_PAD: f64 = 2.0;
/// Maximum columns allowed in a detected bordered table (filters vector plots).
const MAX_BORDERED_COLS: usize = 25;
/// Maximum rows allowed in a detected bordered table (filters vector plots).
const MAX_BORDERED_ROWS: usize = 80;
/// Maximum columns allowed in a detected borderless table.
const MAX_BORDERLESS_COLS: usize = 16;

/// A vector-bordered table extracted from a page along with its bounding box.
#[derive(Debug, Clone)]
pub(crate) struct BorderedTable {
    pub(crate) x0: f64,
    pub(crate) y0: f64,
    pub(crate) y1: f64,
    pub(crate) rows: Vec<Vec<String>>,
}

/// Detect all vector-bordered tables on `page` and mark consumed span indices.
pub(crate) fn detect_bordered_tables(page: &PageElements) -> (Vec<BorderedTable>, Vec<bool>) {
    let mut consumed = vec![false; page.spans.len()];
    if page.h_lines.len() < 2 || page.v_lines.len() < 2 || page.spans.is_empty() {
        return (Vec::new(), consumed);
    }

    let h_segs = merge_collinear_lines(&page.h_lines, true);
    let mut v_segs = merge_collinear_lines(&page.v_lines, false);
    if h_segs.len() < 2 || v_segs.len() < 2 {
        return (Vec::new(), consumed);
    }

    // Sort vertical segments by x0 so each horizontal segment only inspects intersecting
    // verticals in O(log V + I) via binary search instead of O(H * V).
    v_segs.sort_by(|a, b| a.x0.total_cmp(&b.x0).then_with(|| a.y0.total_cmp(&b.y0)));

    // Build bipartite adjacency between horizontal and vertical segments that intersect.
    let nh = h_segs.len();
    let nv = v_segs.len();
    let mut h_adj: Vec<Vec<usize>> = vec![Vec::new(); nh];
    let mut v_adj: Vec<Vec<usize>> = vec![Vec::new(); nv];

    for (hi, h) in h_segs.iter().enumerate() {
        let x_lo = h.x0 - INTERSECT_TOL;
        let x_hi = h.x1 + INTERSECT_TOL;
        let v_start = v_segs.partition_point(|v| v.x0 < x_lo);
        for (vi, v) in v_segs.iter().enumerate().skip(v_start) {
            if v.x0 > x_hi {
                break;
            }
            if h.y0 >= v.y0 - INTERSECT_TOL && h.y0 <= v.y1 + INTERSECT_TOL {
                if let Some(list) = h_adj.get_mut(hi) {
                    list.push(vi);
                }
                if let Some(list) = v_adj.get_mut(vi) {
                    list.push(hi);
                }
            }
        }
    }

    // Pre-index horizontal spans by y_mid so each component only scans spans in its Y-band.
    let mut spans_by_y: Vec<(f64, usize)> = page
        .spans
        .iter()
        .enumerate()
        .filter(|(_, s)| s.angle_deg.abs() <= 20.0)
        .map(|(idx, s)| (s.y_mid(), idx))
        .collect();
    spans_by_y.sort_by(|a, b| a.0.total_cmp(&b.0));

    // Find connected components of intersecting H and V segments.
    let mut h_visited = vec![false; nh];
    let mut v_visited = vec![false; nv];
    let mut tables = Vec::new();

    for start_h in 0..nh {
        if h_visited.get(start_h).copied().unwrap_or(true) {
            continue;
        }
        if h_adj.get(start_h).is_none_or(Vec::is_empty) {
            continue;
        }

        let mut comp_h = Vec::new();
        let mut comp_v = Vec::new();
        let mut queue: VecDeque<(bool, usize)> = VecDeque::new();
        if let Some(flag) = h_visited.get_mut(start_h) {
            *flag = true;
        }
        queue.push_back((true, start_h));

        while let Some((is_h, idx)) = queue.pop_front() {
            if is_h {
                comp_h.push(idx);
                if let Some(neighbors) = h_adj.get(idx) {
                    for &vi in neighbors {
                        if !v_visited.get(vi).copied().unwrap_or(true) {
                            if let Some(flag) = v_visited.get_mut(vi) {
                                *flag = true;
                            }
                            queue.push_back((false, vi));
                        }
                    }
                }
            } else {
                comp_v.push(idx);
                if let Some(neighbors) = v_adj.get(idx) {
                    for &hi in neighbors {
                        if !h_visited.get(hi).copied().unwrap_or(true) {
                            if let Some(flag) = h_visited.get_mut(hi) {
                                *flag = true;
                            }
                            queue.push_back((true, hi));
                        }
                    }
                }
            }
        }

        if let Some(table) = build_bordered_table_from_component(
            &comp_h,
            &comp_v,
            &h_segs,
            &v_segs,
            page,
            &spans_by_y,
            &mut consumed,
        ) {
            tables.push(table);
        }
    }

    tables.sort_by(|a, b| a.y0.total_cmp(&b.y0).then_with(|| a.x0.total_cmp(&b.x0)));
    (tables, consumed)
}

fn merge_collinear_lines(lines: &[RulingLine], horizontal: bool) -> Vec<RulingLine> {
    if lines.is_empty() {
        return Vec::new();
    }
    let mut sorted = lines.to_vec();
    if horizontal {
        sorted.sort_by(|a, b| a.y0.total_cmp(&b.y0).then_with(|| a.x0.total_cmp(&b.x0)));
    } else {
        sorted.sort_by(|a, b| a.x0.total_cmp(&b.x0).then_with(|| a.y0.total_cmp(&b.y0)));
    }

    let mut merged: Vec<RulingLine> = Vec::with_capacity(sorted.len());
    for line in sorted {
        let mut did_merge = false;
        for existing in merged.iter_mut().rev().take(16) {
            if horizontal {
                if (existing.y0 - line.y0).abs() <= 2.0
                    && line.x0 <= existing.x1 + 3.5
                    && line.x1 >= existing.x0 - 3.5
                {
                    existing.x0 = existing.x0.min(line.x0);
                    existing.x1 = existing.x1.max(line.x1);
                    let ym = (existing.y0 + line.y0) * 0.5;
                    existing.y0 = ym;
                    existing.y1 = ym;
                    did_merge = true;
                    break;
                }
            } else if (existing.x0 - line.x0).abs() <= 2.0
                && line.y0 <= existing.y1 + 3.5
                && line.y1 >= existing.y0 - 3.5
            {
                existing.y0 = existing.y0.min(line.y0);
                existing.y1 = existing.y1.max(line.y1);
                let xm = (existing.x0 + line.x0) * 0.5;
                existing.x0 = xm;
                existing.x1 = xm;
                did_merge = true;
                break;
            }
        }
        if !did_merge {
            merged.push(line);
        }
    }
    merged
}

fn cluster_coords(mut vals: Vec<f64>, tol: f64) -> Vec<f64> {
    if vals.is_empty() {
        return Vec::new();
    }
    vals.sort_by(f64::total_cmp);
    let mut out: Vec<f64> = Vec::new();
    let mut sum = vals.first().copied().unwrap_or(0.0);
    let mut count = 1usize;
    let mut anchor = sum;

    for &v in vals.iter().skip(1) {
        if (v - anchor).abs() <= tol {
            sum += v;
            count += 1;
            anchor = v;
        } else {
            #[expect(
                clippy::cast_precision_loss,
                reason = "cluster centroid averaging only needs approximate precision"
            )]
            let mean = sum / (count as f64);
            out.push(mean);
            sum = v;
            count = 1;
            anchor = v;
        }
    }
    #[expect(
        clippy::cast_precision_loss,
        reason = "cluster centroid averaging only needs approximate precision"
    )]
    let mean = sum / (count as f64);
    out.push(mean);
    out
}

fn build_bordered_table_from_component(
    comp_h: &[usize],
    comp_v: &[usize],
    h_segs: &[RulingLine],
    v_segs: &[RulingLine],
    page: &PageElements,
    spans_by_y: &[(f64, usize)],
    consumed: &mut [bool],
) -> Option<BorderedTable> {
    let raw_ys: Vec<f64> = comp_h
        .iter()
        .filter_map(|&idx| h_segs.get(idx).map(|h| h.y0))
        .collect();
    let raw_xs: Vec<f64> = comp_v
        .iter()
        .filter_map(|&idx| v_segs.get(idx).map(|v| v.x0))
        .collect();

    let ys = cluster_coords(raw_ys, GRID_CLUSTER_TOL);
    let xs = cluster_coords(raw_xs, GRID_CLUSTER_TOL);

    if ys.len() < 3 || xs.len() < 3 {
        return None;
    }
    let n_rows = ys.len() - 1;
    let n_cols = xs.len() - 1;
    if n_rows > MAX_BORDERED_ROWS || n_cols > MAX_BORDERED_COLS {
        return None;
    }

    let x0 = xs.first().copied()?;
    let x1 = xs.last().copied()?;
    let y0 = ys.first().copied()?;
    let y1 = ys.last().copied()?;

    // Collect spans whose center falls inside the table box using the Y-sorted index.
    let mut cell_spans: Vec<Vec<Vec<&TextSpan>>> = vec![vec![Vec::new(); n_cols]; n_rows];
    let mut candidate_span_indices = Vec::new();

    let y_lo = y0 - CELL_BOX_PAD;
    let y_hi = y1 + CELL_BOX_PAD;
    let start_pos = spans_by_y.partition_point(|&(cy, _)| cy < y_lo);
    for &(cy, idx) in spans_by_y.iter().skip(start_pos) {
        if cy > y_hi {
            break;
        }
        if consumed.get(idx).copied().unwrap_or(false) {
            continue;
        }
        let Some(span) = page.spans.get(idx) else {
            continue;
        };
        let cx = span.x_mid();
        if cx < x0 - CELL_BOX_PAD || cx > x1 + CELL_BOX_PAD {
            continue;
        }
        let Some(row_idx) = find_interval(&ys, cy) else {
            continue;
        };
        let Some(col_idx) = find_interval(&xs, cx) else {
            continue;
        };
        if let Some(cell) = cell_spans.get_mut(row_idx).and_then(|r| r.get_mut(col_idx)) {
            cell.push(span);
            candidate_span_indices.push(idx);
        }
    }

    if candidate_span_indices.len() < 4 {
        return None;
    }

    // Format text inside each cell using `assemble_visual_lines` for accurate word spacing,
    // while tracking cell density so decorative outer layout frames (like multi-panel invoice
    // boxes containing entire nested unruled tables or long disclaimers) are rejected.
    let mut grid: Vec<Vec<String>> = Vec::with_capacity(n_rows);
    let mut max_lines_in_cell = 0usize;
    let mut total_cell_lines = 0usize;
    let mut non_empty_cell_count = 0usize;
    let mut nested_table_cell = false;

    for row in &cell_spans {
        let mut row_cells = Vec::with_capacity(n_cols);
        for cell in row {
            if cell.is_empty() {
                row_cells.push(String::new());
            } else {
                let lines = assemble_visual_lines(cell);
                let line_cnt = lines.len();
                max_lines_in_cell = max_lines_in_cell.max(line_cnt);
                total_cell_lines += line_cnt;
                non_empty_cell_count += 1;
                let multi_seg_lines = lines.iter().filter(|l| l.segments.len() >= 2).count();
                if line_cnt >= 4 && multi_seg_lines >= 2 {
                    nested_table_cell = true;
                }
                let text = lines
                    .iter()
                    .map(VisualLine::full_text)
                    .filter(|s| !s.is_empty())
                    .collect::<Vec<_>>()
                    .join(" ");
                row_cells.push(text);
            }
        }
        grid.push(row_cells);
    }

    if nested_table_cell {
        return None;
    }

    let cleaned = trim_empty_rows_and_cols(grid);
    if !is_valid_bordered_grid(
        &cleaned,
        max_lines_in_cell,
        total_cell_lines,
        non_empty_cell_count,
    ) {
        return None;
    }

    for idx in candidate_span_indices {
        if let Some(flag) = consumed.get_mut(idx) {
            *flag = true;
        }
    }

    Some(BorderedTable {
        x0,
        y0,
        y1,
        rows: cleaned,
    })
}

fn find_interval(bounds: &[f64], val: f64) -> Option<usize> {
    if bounds.len() < 2 {
        return None;
    }
    let first = bounds.first().copied()?;
    let last = bounds.last().copied()?;
    if val < first - CELL_BOX_PAD || val > last + CELL_BOX_PAD {
        return None;
    }
    let last_cell = bounds.len() - 2;
    let pos = bounds.partition_point(|&b| b < val);
    Some(pos.saturating_sub(1).min(last_cell))
}

fn trim_empty_rows_and_cols(rows: Vec<Vec<String>>) -> Vec<Vec<String>> {
    let non_empty_rows: Vec<Vec<String>> = rows
        .into_iter()
        .filter(|r| r.iter().any(|c| !c.trim().is_empty()))
        .collect();
    let col_count = non_empty_rows.iter().map(Vec::len).max().unwrap_or(0);
    if col_count == 0 {
        return Vec::new();
    }
    let active_cols: Vec<usize> = (0..col_count)
        .filter(|&c| {
            non_empty_rows
                .iter()
                .any(|r| r.get(c).is_some_and(|s| !s.trim().is_empty()))
        })
        .collect();

    non_empty_rows
        .into_iter()
        .map(|r| {
            active_cols
                .iter()
                .map(|&c| r.get(c).cloned().unwrap_or_default())
                .collect()
        })
        .collect()
}

fn is_valid_bordered_grid(
    rows: &[Vec<String>],
    max_lines_in_cell: usize,
    total_cell_lines: usize,
    non_empty_cell_count: usize,
) -> bool {
    let n_rows = rows.len();
    let n_cols = rows.first().map_or(0, Vec::len);
    if n_rows < 2 || n_cols < 2 {
        return false;
    }
    // Reject decorative outer form frames (e.g. 2-panel boxes containing multi-paragraph
    // disclaimers or many unruled sub-rows).
    if n_cols == 2 && max_lines_in_cell >= 6 {
        return false;
    }
    if non_empty_cell_count > 0 && total_cell_lines >= non_empty_cell_count.saturating_mul(3) {
        return false;
    }
    let mut populated_cells = 0usize;
    let mut multi_cell_rows = 0usize;
    for row in rows {
        let non_empty = row.iter().filter(|c| !c.trim().is_empty()).count();
        populated_cells += non_empty;
        if non_empty >= 2 {
            multi_cell_rows += 1;
        }
    }
    let total_cells = n_rows.saturating_mul(n_cols).max(1);
    populated_cells >= 4 && multi_cell_rows >= 2 && populated_cells * 5 >= total_cells
}

// ---------------------------------------------------------------------------
// Page-level integration of Bordered Tables, Multi-Column Prose & Borderless Tables
// ---------------------------------------------------------------------------

/// Build the full ordered sequence of [`LayoutBlock`]s for a PDF page, combining
/// bordered tables, multi-column prose reading order, and borderless tables.
pub(crate) fn build_page_blocks(page: &PageElements) -> Vec<LayoutBlock> {
    let (bordered_tables, consumed) = detect_bordered_tables(page);

    let remaining_spans: Vec<&TextSpan> = page
        .spans
        .iter()
        .enumerate()
        .filter_map(|(idx, s)| (!consumed.get(idx).copied().unwrap_or(false)).then_some(s))
        .collect();

    let remaining_lines = assemble_visual_lines(&remaining_spans);
    let body_fs = estimate_page_body_fs(&remaining_lines, page);

    if bordered_tables.is_empty() {
        return process_unbordered_band(&remaining_lines, page.geom, body_fs);
    }

    // Partition remaining visual lines into vertical bands separated by bordered tables
    // so prose above, between, and below embedded tables stays in exact reading order.
    let mut blocks: Vec<LayoutBlock> = Vec::new();
    let mut line_idx = 0usize;

    for table in &bordered_tables {
        let before_start = line_idx;
        while line_idx < remaining_lines.len() {
            let Some(line) = remaining_lines.get(line_idx) else {
                break;
            };
            if line.y_mid() < table.y0 {
                line_idx += 1;
            } else {
                break;
            }
        }
        if let Some(before_slice) = remaining_lines.get(before_start..line_idx)
            && !before_slice.is_empty()
        {
            blocks.extend(process_unbordered_band(before_slice, page.geom, body_fs));
        }

        // Also capture any side-by-side lines vertically overlapping the table (rare, e.g. 2-col
        // page with a narrow bordered table in one column) without dropping them.
        let side_start = line_idx;
        while line_idx < remaining_lines.len() {
            let Some(line) = remaining_lines.get(line_idx) else {
                break;
            };
            if line.y_mid() <= table.y1 + 1.0 {
                line_idx += 1;
            } else {
                break;
            }
        }
        if let Some(side_slice) = remaining_lines.get(side_start..line_idx)
            && !side_slice.is_empty()
        {
            // If side text sits to the left of the table, emit it before; otherwise after.
            let left_of_table = side_slice.iter().all(|l| l.x1 <= table.x0 + 4.0);
            if left_of_table {
                blocks.extend(process_unbordered_band(side_slice, page.geom, body_fs));
                blocks.push(LayoutBlock::Table(table.rows.clone()));
            } else {
                blocks.push(LayoutBlock::Table(table.rows.clone()));
                blocks.extend(process_unbordered_band(side_slice, page.geom, body_fs));
            }
        } else {
            blocks.push(LayoutBlock::Table(table.rows.clone()));
        }
    }

    if line_idx < remaining_lines.len()
        && let Some(tail) = remaining_lines.get(line_idx..)
    {
        blocks.extend(process_unbordered_band(tail, page.geom, body_fs));
    }

    blocks
}

fn estimate_page_body_fs(lines: &[VisualLine], page: &PageElements) -> f64 {
    if !lines.is_empty() {
        return super::layout::estimate_body_font_size(lines);
    }
    let mut sizes: Vec<f64> = page
        .spans
        .iter()
        .filter(|s| s.font_size.is_finite() && s.font_size > 1.0)
        .map(|s| s.font_size)
        .collect();
    if sizes.is_empty() {
        return 11.0;
    }
    sizes.sort_by(f64::total_cmp);
    sizes.get(sizes.len() / 2).copied().unwrap_or(11.0)
}

fn process_unbordered_band(
    lines: &[VisualLine],
    geom: PageGeometry,
    body_fs: f64,
) -> Vec<LayoutBlock> {
    if lines.is_empty() {
        return Vec::new();
    }
    // First split genuine multi-column prose zones (e.g. 2- or 3-column academic papers).
    let zones = split_multicolumn_zones(lines, geom, 0);
    let mut out = Vec::new();
    for zone in zones {
        out.extend(extract_borderless_tables_and_prose(&zone, geom, body_fs));
    }
    out
}

// ---------------------------------------------------------------------------
// Borderless table & mixed prose+table band detector
// ---------------------------------------------------------------------------

/// Partition a single-column zone into interleaved prose blocks and borderless GFM tables.
fn extract_borderless_tables_and_prose(
    lines: &[VisualLine],
    geom: PageGeometry,
    body_fs: f64,
) -> Vec<LayoutBlock> {
    if lines.len() < 2 {
        return reconstruct_prose_blocks(lines, body_fs);
    }

    let mut out: Vec<LayoutBlock> = Vec::new();
    let mut prose_start = 0usize;
    let mut i = 0usize;

    while i < lines.len() {
        if let Some((end_idx, table_rows)) = try_match_borderless_table_at(lines, i, geom, body_fs)
        {
            if let Some(prose_slice) = lines.get(prose_start..i)
                && !prose_slice.is_empty()
            {
                out.extend(reconstruct_prose_blocks(prose_slice, body_fs));
            }
            out.push(LayoutBlock::Table(table_rows));
            i = end_idx;
            prose_start = end_idx;
        } else {
            i += 1;
        }
    }

    if let Some(prose_slice) = lines.get(prose_start..)
        && !prose_slice.is_empty()
    {
        out.extend(reconstruct_prose_blocks(prose_slice, body_fs));
    }
    out
}

/// Attempt to match a contiguous borderless table starting at `lines[start]`.
///
/// Returns `Some((exclusive_end_idx, table_rows))` when a validated multi-column
/// tabular band begins at `start`.
fn try_match_borderless_table_at(
    lines: &[VisualLine],
    start: usize,
    geom: PageGeometry,
    body_fs: f64,
) -> Option<(usize, Vec<Vec<String>>)> {
    let first = lines.get(start)?;
    // A borderless table must start on a multi-segment line (at least 2 separated columns),
    // not on a large display title, and not on a MasterFormat partial numbering row (".1 ...").
    if first.segments.len() < 2
        || first.font_size >= body_fs * 1.35
        || starts_with_partial_numbering(first)
    {
        return None;
    }

    // Grow a candidate contiguous band of tabular lines using an O(log k) running median.
    let mut end = start + 1;
    let mut row_dys = RunningMedian::default();
    let mut prev_multi_idx = start;

    while end < lines.len() {
        let Some(cur) = lines.get(end) else {
            break;
        };
        let Some(prev) = lines.get(end - 1) else {
            break;
        };

        // Large display headings or MasterFormat partial numbering terminate any borderless table.
        if cur.font_size >= body_fs * 1.35 || starts_with_partial_numbering(cur) {
            break;
        }

        let dy = cur.y0 - prev.y0;
        if let Some(typ_dy) = row_dys.median() {
            if dy > (typ_dy * 1.60).max(body_fs * 2.4) {
                break;
            }
        } else if dy > body_fs * 3.8 {
            break;
        }

        if cur.segments.len() >= 2 {
            // Ensure this row shares some horizontal structure with the band so far rather than
            // jumping into an unrelated full-width sentence split by a stray gap.
            if dy > 1.0 {
                row_dys.push(dy);
            }
            prev_multi_idx = end;
            end += 1;
            continue;
        }

        // Single-segment line: allow bridging at most ONE sparse single-cell row ONLY if
        // the very next line is a multi-segment row aligned with the table, AND this single
        // segment is narrow (does not span across multiple columns like prose or GRAND TOTAL).
        let single_seg = cur.segments.first();
        let seg_width = single_seg.map_or(0.0, |s| s.x1 - s.x0);
        let next_is_multi = lines
            .get(end + 1)
            .is_some_and(|nxt| nxt.segments.len() >= 2 && nxt.font_size < body_fs * 1.35);
        let not_heading_or_total = single_seg.is_some_and(|s| {
            let t = s.text.trim();
            !t.ends_with(':') && !t.to_ascii_lowercase().starts_with("grand total")
        });

        if next_is_multi
            && end == prev_multi_idx + 1
            && seg_width < geom.width * 0.42
            && not_heading_or_total
        {
            if dy > 1.0 {
                row_dys.push(dy);
            }
            end += 1;
        } else {
            break;
        }
    }

    // Trim any trailing single-segment line (e.g. a footer label).
    while end > start + 1 {
        let is_single = lines.get(end - 1).is_some_and(|l| l.segments.len() < 2);
        if is_single {
            end -= 1;
        } else {
            break;
        }
    }

    let band = lines.get(start..end)?;
    if band.len() < 2 {
        return None;
    }

    let table_rows = cluster_band_into_table(band, body_fs)?;
    Some((end, table_rows))
}

/// Project segment X-intervals across `band` into column buckets and validate as a true table.
fn cluster_band_into_table(band: &[VisualLine], body_fs: f64) -> Option<Vec<Vec<String>>> {
    let mut intervals: Vec<(f64, f64)> = Vec::new();
    for line in band {
        for seg in &line.segments {
            intervals.push((seg.x0, seg.x1));
        }
    }
    if intervals.len() < 4 {
        return None;
    }

    // Merge overlapping X-intervals into distinct column bands.
    intervals.sort_by(|a, b| a.0.total_cmp(&b.0).then_with(|| a.1.total_cmp(&b.1)));
    let merge_tol = (body_fs * 0.20).clamp(1.5, 4.0);
    let mut col_bands: Vec<(f64, f64)> = Vec::new();

    for (sx0, sx1) in intervals {
        if let Some(last) = col_bands.last_mut()
            && sx0 <= last.1 + merge_tol
        {
            last.1 = last.1.max(sx1);
            continue;
        }
        col_bands.push((sx0, sx1));
    }

    let n_cols = col_bands.len();
    if !(2..=MAX_BORDERLESS_COLS).contains(&n_cols) {
        return None;
    }

    // Assign every segment in every row to its best matching column band.
    let mut grid: Vec<Vec<String>> = Vec::with_capacity(band.len());
    for line in band {
        let mut row = vec![String::new(); n_cols];
        for seg in &line.segments {
            let col_idx = best_column_for_segment(seg, &col_bands);
            if let Some(cell) = row.get_mut(col_idx) {
                if !cell.is_empty() {
                    cell.push(' ');
                }
                cell.push_str(seg.text.trim());
            }
        }
        grid.push(row);
    }

    let cleaned = trim_empty_rows_and_cols(grid);
    if validate_borderless_table(&cleaned, band) {
        Some(cleaned)
    } else {
        None
    }
}

fn best_column_for_segment(seg: &LineSegment, col_bands: &[(f64, f64)]) -> usize {
    let mut best_idx = 0usize;
    let mut best_overlap = -1.0f64;
    let mut best_dist = f64::INFINITY;
    let mid = seg.x_mid();

    for (idx, &(cx0, cx1)) in col_bands.iter().enumerate() {
        let overlap = (seg.x1.min(cx1) - seg.x0.max(cx0)).max(0.0);
        let col_mid = (cx0 + cx1) * 0.5;
        let dist = (mid - col_mid).abs();
        if overlap > best_overlap || ((overlap - best_overlap).abs() < 0.01 && dist < best_dist) {
            best_overlap = overlap;
            best_dist = dist;
            best_idx = idx;
        }
    }
    best_idx
}

/// Strictly validate a candidate borderless table to avoid false positives on paper titles,
/// author blocks, equations, and prose paragraphs while preserving sparse invoices/forms.
fn validate_borderless_table(rows: &[Vec<String>], band: &[VisualLine]) -> bool {
    let n_rows = rows.len();
    let n_cols = rows.first().map_or(0, Vec::len);
    if n_rows < 2 || !(2..=MAX_BORDERLESS_COLS).contains(&n_cols) {
        return false;
    }

    let mut col_counts = vec![0usize; n_cols];
    let mut multi_cell_rows = 0usize;
    let mut populated_cells = 0usize;
    let mut numeric_cells = 0usize;
    let mut total_cell_chars = 0usize;

    for row in rows {
        let mut row_non_empty = 0usize;
        for (c, cell) in row.iter().enumerate() {
            let t = cell.trim();
            if !t.is_empty() {
                row_non_empty += 1;
                populated_cells += 1;
                total_cell_chars += t.chars().count();
                if let Some(cnt) = col_counts.get_mut(c) {
                    *cnt += 1;
                }
                if looks_numeric_or_code(t) {
                    numeric_cells += 1;
                }
            }
        }
        if row_non_empty >= 2 {
            multi_cell_rows += 1;
        }
    }

    if multi_cell_rows < 2 {
        return false;
    }

    // Require strong column alignment across rows (rejects staggered title/author lines where
    // each word lands in its own 1-row column, like LoRA's title!).
    let supported_cols = col_counts.iter().filter(|&&c| c >= 2).count();
    if supported_cols < 2 {
        return false;
    }
    #[expect(
        clippy::cast_precision_loss,
        reason = "table validation ratios only need approximate precision"
    )]
    let col_support_ratio = (supported_cols as f64) / (n_cols as f64);
    if col_support_ratio < 0.60 {
        return false;
    }

    let total_cells = n_rows.saturating_mul(n_cols).max(1);
    #[expect(
        clippy::cast_precision_loss,
        reason = "table validation ratios only need approximate precision"
    )]
    let occupancy = (populated_cells as f64) / (total_cells as f64);
    if occupancy < 0.30 {
        return false;
    }

    #[expect(
        clippy::cast_precision_loss,
        reason = "average cell length only needs approximate precision"
    )]
    let avg_cell_chars = (total_cell_chars as f64) / (populated_cells.max(1) as f64);
    #[expect(
        clippy::cast_precision_loss,
        reason = "numeric ratio only needs approximate precision"
    )]
    let numeric_ratio = (numeric_cells as f64) / (populated_cells.max(1) as f64);

    // Reject author/email blocks (e.g. academic paper title blocks with @email addresses or
    // affiliation markers like ∗/†/‡ and zero numeric cells).
    let email_cells = rows
        .iter()
        .flat_map(|r| r.iter())
        .filter(|c| c.contains('@') && !c.contains(' '))
        .count();
    let author_marker_cells = rows
        .iter()
        .flat_map(|r| r.iter())
        .filter(|c| {
            c.contains('\u{2217}')
                || c.contains('*')
                || c.contains('\u{2020}')
                || c.contains('\u{2021}')
        })
        .count();
    if (email_cells >= 2 || author_marker_cells >= 2) && n_rows <= 4 && numeric_cells == 0 {
        return false;
    }

    // For tiny 2-row x 2-column bands, require either numeric/code evidence or key-value shape
    // (avoid turning two-line equations or side-by-side affiliations into tables).
    if n_rows == 2 && n_cols == 2 {
        let has_bold_header = band.first().is_some_and(|l| l.is_bold);
        if numeric_cells == 0 && !has_bold_header {
            return false;
        }
    }

    // For 2-column bands with long prose sentences and no numeric values, treat as prose.
    !(n_cols == 2 && avg_cell_chars >= 28.0 && numeric_ratio < 0.15)
}

fn starts_with_partial_numbering(line: &VisualLine) -> bool {
    let Some(first_seg) = line.segments.first() else {
        return false;
    };
    let token = first_seg.text.split_whitespace().next().unwrap_or("");
    let Some(rest) = token.strip_prefix('.') else {
        return false;
    };
    !rest.is_empty() && rest.bytes().all(|b| b.is_ascii_digit())
}

/// `f64` wrapper ordered by `f64::total_cmp` for two-heap running median.
#[derive(Debug, Clone, Copy)]
struct OrdF64(f64);

impl PartialEq for OrdF64 {
    fn eq(&self, other: &Self) -> bool {
        self.0.total_cmp(&other.0).is_eq()
    }
}

impl Eq for OrdF64 {}

impl PartialOrd for OrdF64 {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for OrdF64 {
    fn cmp(&self, other: &Self) -> Ordering {
        self.0.total_cmp(&other.0)
    }
}

/// Maintains the upper median (`sorted[len / 2]`) in O(log n) per push and O(1) per query.
#[derive(Default)]
struct RunningMedian {
    /// Max-heap holding the smaller `len / 2` elements.
    lower: BinaryHeap<OrdF64>,
    /// Min-heap holding the larger `len - len / 2` elements; its top is `sorted[len / 2]`.
    upper: BinaryHeap<Reverse<OrdF64>>,
}

impl RunningMedian {
    fn push(&mut self, val: f64) {
        let v = OrdF64(val);
        if self.upper.peek().is_none_or(|&Reverse(top)| v >= top) {
            self.upper.push(Reverse(v));
        } else {
            self.lower.push(v);
        }
        // Maintain invariant: `upper.len() == lower.len()` or `upper.len() == lower.len() + 1`.
        if self.upper.len() > self.lower.len() + 1 {
            if let Some(Reverse(moved)) = self.upper.pop() {
                self.lower.push(moved);
            }
        } else if self.lower.len() > self.upper.len()
            && let Some(moved) = self.lower.pop()
        {
            self.upper.push(Reverse(moved));
        }
    }

    fn median(&self) -> Option<f64> {
        self.upper.peek().map(|&Reverse(v)| v.0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mk_span(text: &str, x0: f64, y0: f64, x1: f64, y1: f64) -> TextSpan {
        TextSpan {
            text: text.to_string(),
            x0,
            y0,
            x1,
            y1,
            font_size: 10.0,
            space_width_pt: 2.8,
            is_bold: false,
            angle_deg: 0.0,
            order: 0,
        }
    }

    #[test]
    fn bordered_table_reconstructs_exact_grid() {
        let h_lines = vec![
            RulingLine {
                x0: 50.0,
                y0: 100.0,
                x1: 250.0,
                y1: 100.0,
            },
            RulingLine {
                x0: 50.0,
                y0: 120.0,
                x1: 250.0,
                y1: 120.0,
            },
            RulingLine {
                x0: 50.0,
                y0: 140.0,
                x1: 250.0,
                y1: 140.0,
            },
        ];
        let v_lines = vec![
            RulingLine {
                x0: 50.0,
                y0: 100.0,
                x1: 50.0,
                y1: 140.0,
            },
            RulingLine {
                x0: 150.0,
                y0: 100.0,
                x1: 150.0,
                y1: 140.0,
            },
            RulingLine {
                x0: 250.0,
                y0: 100.0,
                x1: 250.0,
                y1: 140.0,
            },
        ];
        let spans = vec![
            mk_span("Key", 60.0, 105.0, 90.0, 115.0),
            mk_span("Value", 160.0, 105.0, 200.0, 115.0),
            mk_span("Alpha", 60.0, 125.0, 100.0, 135.0),
            mk_span("42", 160.0, 125.0, 180.0, 135.0),
        ];
        let page = PageElements {
            geom: PageGeometry::new(0.0, 0.0, 612.0, 792.0, 0),
            spans,
            h_lines,
            v_lines,
            image_count: 0,
            #[cfg(feature = "ocr")]
            ocr_images: Vec::new(),
            image_coverage: 0.0,
            non_whitespace_chars: 15,
        };
        let (tables, consumed) = detect_bordered_tables(&page);
        assert_eq!(tables.len(), 1);
        assert!(consumed.iter().all(|&c| c));
        assert_eq!(
            tables[0].rows,
            vec![
                vec!["Key".to_string(), "Value".to_string()],
                vec!["Alpha".to_string(), "42".to_string()],
            ]
        );
    }

    #[test]
    fn borderless_table_validator_rejects_staggered_title_rows() {
        let staggered = vec![
            vec![
                "LORA:".into(),
                "".into(),
                "LOW-RANK".into(),
                "".into(),
                "ADAPTATION".into(),
            ],
            vec![
                "".into(),
                "OF".into(),
                "".into(),
                "MODELS".into(),
                "".into(),
            ],
        ];
        assert!(!validate_borderless_table(&staggered, &[]));
    }

    #[test]
    fn running_median_matches_sorted_upper_median() {
        let mut rm = RunningMedian::default();
        assert_eq!(rm.median(), None);
        let inputs = [14.0, 12.0, 18.0, 12.0, 11.5, 25.0, 12.5, 13.0];
        let mut sorted = Vec::new();
        for v in inputs {
            rm.push(v);
            sorted.push(v);
            sorted.sort_by(f64::total_cmp);
            assert_eq!(rm.median(), Some(sorted[sorted.len() / 2]));
        }
    }

    #[test]
    fn find_interval_binary_search_handles_edges_and_padding() {
        let bounds = [10.0, 20.0, 35.0, 50.0];
        assert_eq!(find_interval(&bounds, 7.9), None);
        assert_eq!(find_interval(&bounds, 8.0), Some(0));
        assert_eq!(find_interval(&bounds, 10.0), Some(0));
        assert_eq!(find_interval(&bounds, 15.0), Some(0));
        assert_eq!(find_interval(&bounds, 20.0), Some(0));
        assert_eq!(find_interval(&bounds, 20.1), Some(1));
        assert_eq!(find_interval(&bounds, 35.0), Some(1));
        assert_eq!(find_interval(&bounds, 50.0), Some(2));
        assert_eq!(find_interval(&bounds, 52.0), Some(2));
        assert_eq!(find_interval(&bounds, 52.1), None);
    }
}
