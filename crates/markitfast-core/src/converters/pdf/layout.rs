//! Spatial layout analysis, visual line assembly, multi-column reading order,
//! paragraph reconstruction, de-hyphenation, heading detection, and list preservation.

use super::content::{PageGeometry, TextSpan};
use crate::limits::TableBudget;
use crate::{Result, markdown};

/// A contiguous horizontal text segment inside a [`VisualLine`].
///
/// Spans separated by normal word spacing are merged into one `LineSegment`,
/// while spans separated by a wide horizontal gap (>= column threshold) form
/// separate segments for multi-column and borderless table analysis.
#[derive(Debug, Clone)]
pub(crate) struct LineSegment {
    /// Combined text of this segment (words separated by single spaces).
    pub(crate) text: String,
    /// Left edge in top-down page coordinates (pt).
    pub(crate) x0: f64,
    /// Top edge in top-down page coordinates (pt).
    pub(crate) y0: f64,
    /// Right edge in top-down page coordinates (pt).
    pub(crate) x1: f64,
    /// Bottom edge in top-down page coordinates (pt).
    pub(crate) y1: f64,
    /// Dominant font size in points.
    pub(crate) font_size: f64,
    /// Whether the majority of text in this segment is bold.
    pub(crate) is_bold: bool,
}

impl LineSegment {
    /// Horizontal center of the segment.
    pub(crate) fn x_mid(&self) -> f64 {
        (self.x0 + self.x1) * 0.5
    }
}

/// A single horizontal visual line composed of one or more [`LineSegment`]s.
#[derive(Debug, Clone)]
pub(crate) struct VisualLine {
    /// Segments ordered strictly left-to-right.
    pub(crate) segments: Vec<LineSegment>,
    /// Leftmost X across all segments.
    pub(crate) x0: f64,
    /// Topmost Y across all segments.
    pub(crate) y0: f64,
    /// Rightmost X across all segments.
    pub(crate) x1: f64,
    /// Bottommost Y across all segments.
    pub(crate) y1: f64,
    /// Representative font size (weighted by character count).
    pub(crate) font_size: f64,
    /// Whether this line is predominantly bold.
    pub(crate) is_bold: bool,
}

impl VisualLine {
    /// Vertical center of the line.
    pub(crate) fn y_mid(&self) -> f64 {
        (self.y0 + self.y1) * 0.5
    }

    /// Combined text of all segments joined by single spaces.
    pub(crate) fn full_text(&self) -> String {
        let mut out = String::new();
        for seg in &self.segments {
            let t = seg.text.trim();
            if t.is_empty() {
                continue;
            }
            if !out.is_empty() {
                out.push(' ');
            }
            out.push_str(t);
        }
        out
    }

    /// Construct a `VisualLine` from a non-empty list of segments.
    pub(crate) fn from_segments(segments: Vec<LineSegment>) -> Option<Self> {
        let first = segments.first()?;
        let mut x0 = first.x0;
        let mut y0 = first.y0;
        let mut x1 = first.x1;
        let mut y1 = first.y1;
        let mut fs_sum = 0.0f64;
        let mut bold_chars = 0usize;
        let mut total_chars = 0usize;

        for seg in &segments {
            x0 = x0.min(seg.x0);
            y0 = y0.min(seg.y0);
            x1 = x1.max(seg.x1);
            y1 = y1.max(seg.y1);
            let n = seg
                .text
                .chars()
                .filter(|c| !c.is_whitespace())
                .count()
                .max(1);
            #[expect(
                clippy::cast_precision_loss,
                reason = "character count weighting only needs approximate precision"
            )]
            let weight = n as f64;
            fs_sum += seg.font_size * weight;
            total_chars += n;
            if seg.is_bold {
                bold_chars += n;
            }
        }

        #[expect(
            clippy::cast_precision_loss,
            reason = "character count weighting only needs approximate precision"
        )]
        let font_size = fs_sum / (total_chars.max(1) as f64);
        let is_bold = bold_chars * 2 >= total_chars.max(1);

        Some(Self {
            segments,
            x0,
            y0,
            x1,
            y1,
            font_size,
            is_bold,
        })
    }
}

/// High-level structured layout block produced by spatial analysis.
#[derive(Debug, Clone)]
pub(crate) enum LayoutBlock {
    /// Detected heading block (level 1..=6).
    Heading {
        /// Heading level derived from relative font size / weight.
        level: u8,
        /// Heading text.
        text: String,
    },
    /// Prose paragraph block.
    Paragraph(String),
    /// Bullet or numbered list item block.
    ListItem(String),
    /// Extracted GFM table rows (first row = header).
    Table(Vec<Vec<String>>),
}

/// Options controlling how [`LayoutBlock`]s are rendered into Markdown.
#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct RenderOptions {
    /// When `true`, emit `#` ATX prefixes for detected headings.
    ///
    /// Defaults to `false` to match MarkItDown `v0.1.10`'s PDF Markdown output
    /// while still preserving heading block boundaries.
    pub(crate) emit_atx_headings: bool,
}

/// Assemble raw [`TextSpan`]s into sorted horizontal [`VisualLine`]s.
///
/// Spans rotated more than 20° from horizontal (such as vertical margin arXiv stamps)
/// are filtered out of horizontal line assembly so they do not corrupt columns or tables.
pub(crate) fn assemble_visual_lines(spans: &[&TextSpan]) -> Vec<VisualLine> {
    let mut horiz: Vec<&TextSpan> = spans
        .iter()
        .copied()
        .filter(|s| s.angle_deg.abs() <= 20.0 && !s.text.trim().is_empty())
        .collect();

    if horiz.is_empty() {
        return Vec::new();
    }

    horiz.sort_by(|a, b| {
        a.y_mid()
            .total_cmp(&b.y_mid())
            .then_with(|| a.x0.total_cmp(&b.x0))
            .then_with(|| a.order.cmp(&b.order))
    });

    // Cluster spans into visual line buckets by vertical overlap / baseline proximity.
    let mut raw_lines: Vec<Vec<&TextSpan>> = Vec::new();
    let mut line_y_mids: Vec<f64> = Vec::new();
    let mut line_heights: Vec<f64> = Vec::new();

    for span in horiz {
        let s_mid = span.y_mid();
        let s_h = span.height();
        let mut best_idx: Option<usize> = None;
        let mut best_dist = f64::INFINITY;

        // Only inspect recent lines since spans are sorted by y_mid.
        let start_scan = raw_lines.len().saturating_sub(12);
        for idx in start_scan..raw_lines.len() {
            let l_mid = line_y_mids.get(idx).copied().unwrap_or(0.0);
            let l_h = line_heights.get(idx).copied().unwrap_or(10.0);
            let dist = (s_mid - l_mid).abs();
            let tol = (l_h.min(s_h) * 0.45).clamp(2.5, 8.0);
            if dist <= tol && dist < best_dist {
                best_dist = dist;
                best_idx = Some(idx);
            }
        }

        if let Some(idx) = best_idx {
            if let Some(bucket) = raw_lines.get_mut(idx) {
                let old_len = bucket.len();
                bucket.push(span);
                #[expect(
                    clippy::cast_precision_loss,
                    reason = "running average over line spans only needs approximate precision"
                )]
                let n = old_len as f64;
                if let Some(ym) = line_y_mids.get_mut(idx) {
                    *ym = (*ym * n + s_mid) / (n + 1.0);
                }
                if let Some(lh) = line_heights.get_mut(idx) {
                    *lh = (*lh * n + s_h) / (n + 1.0);
                }
            }
        } else {
            raw_lines.push(vec![span]);
            line_y_mids.push(s_mid);
            line_heights.push(s_h);
        }
    }

    // Build VisualLines with deduplication, word spacing, and segment splitting.
    let mut lines = Vec::with_capacity(raw_lines.len());
    for mut bucket in raw_lines {
        bucket.sort_by(|a, b| a.x0.total_cmp(&b.x0).then_with(|| a.order.cmp(&b.order)));
        let deduped = deduplicate_overprint_spans(&bucket);
        if let Some(vl) = build_visual_line_from_spans(&deduped) {
            lines.push(vl);
        }
    }

    lines.sort_by(|a, b| {
        a.y_mid()
            .total_cmp(&b.y_mid())
            .then_with(|| a.x0.total_cmp(&b.x0))
    });
    lines
}

/// Remove faux-bold / shadow duplicate spans rendered at nearly identical coordinates.
fn deduplicate_overprint_spans<'a>(sorted_spans: &[&'a TextSpan]) -> Vec<&'a TextSpan> {
    let mut out: Vec<&'a TextSpan> = Vec::with_capacity(sorted_spans.len());
    for &span in sorted_spans {
        let is_dup = out.last().is_some_and(|prev| {
            prev.text == span.text
                && (prev.x0 - span.x0).abs() <= 1.2
                && (prev.y0 - span.y0).abs() <= 1.2
        });
        if !is_dup {
            out.push(span);
        }
    }
    out
}

fn build_visual_line_from_spans(spans: &[&TextSpan]) -> Option<VisualLine> {
    let first = *spans.first()?;
    let mut segments: Vec<LineSegment> = Vec::new();

    let mut cur_text = normalize_inline_spaces(&first.text);
    let mut cur_x0 = first.x0;
    let mut cur_y0 = first.y0;
    let mut cur_x1 = first.x1;
    let mut cur_y1 = first.y1;
    let mut cur_fs_sum = first.font_size * span_char_weight(first);
    let mut cur_weight = span_char_weight(first);
    let mut cur_bold_weight = if first.is_bold { cur_weight } else { 0.0 };
    let mut prev_span = first;

    for &span in spans.iter().skip(1) {
        let gap = span.x0 - cur_x1;
        let fs = prev_span.font_size.min(span.font_size).max(4.0);
        let space_ref = prev_span
            .space_width_pt
            .max(span.space_width_pt)
            .clamp(fs * 0.18, fs * 0.65);
        // Word-space threshold catches tight LaTeX TJ spaces and font-style transitions
        // without splitting kerned letters.
        let space_thresh = (space_ref * 0.35).clamp(fs * 0.09, fs * 0.24);
        // Column-gap threshold separates borderless table columns & multi-column gutters.
        let col_gap_thresh = (fs * 1.25).max(9.5);

        let clean_next = normalize_inline_spaces(&span.text);
        if clean_next.is_empty() {
            continue;
        }

        if gap >= col_gap_thresh {
            let trimmed = cur_text.trim().to_string();
            if !trimmed.is_empty() {
                segments.push(LineSegment {
                    text: trimmed,
                    x0: cur_x0,
                    y0: cur_y0,
                    x1: cur_x1,
                    y1: cur_y1,
                    font_size: cur_fs_sum / cur_weight.max(1.0),
                    is_bold: cur_bold_weight * 2.0 >= cur_weight.max(1.0),
                });
            }
            cur_text = clean_next;
            cur_x0 = span.x0;
            cur_y0 = span.y0;
            cur_x1 = span.x1;
            cur_y1 = span.y1;
            let w = span_char_weight(span);
            cur_fs_sum = span.font_size * w;
            cur_weight = w;
            cur_bold_weight = if span.is_bold { w } else { 0.0 };
        } else {
            let needs_space = gap >= space_thresh
                && !cur_text.ends_with(' ')
                && !clean_next.starts_with(' ')
                && !should_suppress_inserted_space(&cur_text, &clean_next, gap, fs);
            if needs_space {
                cur_text.push(' ');
            }
            cur_text.push_str(&clean_next);
            cur_x0 = cur_x0.min(span.x0);
            cur_y0 = cur_y0.min(span.y0);
            cur_x1 = cur_x1.max(span.x1);
            cur_y1 = cur_y1.max(span.y1);
            let w = span_char_weight(span);
            cur_fs_sum += span.font_size * w;
            cur_weight += w;
            if span.is_bold {
                cur_bold_weight += w;
            }
        }
        prev_span = span;
    }

    let trimmed = cur_text.trim().to_string();
    if !trimmed.is_empty() {
        segments.push(LineSegment {
            text: trimmed,
            x0: cur_x0,
            y0: cur_y0,
            x1: cur_x1,
            y1: cur_y1,
            font_size: cur_fs_sum / cur_weight.max(1.0),
            is_bold: cur_bold_weight * 2.0 >= cur_weight.max(1.0),
        });
    }

    VisualLine::from_segments(segments)
}

fn should_suppress_inserted_space(prev: &str, next: &str, gap: f64, fs: f64) -> bool {
    // Small gap immediately before closing punctuation or after opening punctuation.
    if gap < fs * 0.22 {
        let next_first = next.chars().next();
        if matches!(
            next_first,
            Some('.' | ',' | ';' | ':' | ')' | ']' | '}' | '?' | '!')
        ) {
            return true;
        }
        let prev_last = prev.chars().last();
        if matches!(prev_last, Some('(' | '[' | '{')) {
            return true;
        }
    }
    false
}

fn span_char_weight(span: &TextSpan) -> f64 {
    let n = span
        .text
        .chars()
        .filter(|c| !c.is_whitespace())
        .count()
        .max(1);
    #[expect(
        clippy::cast_precision_loss,
        reason = "character count weighting only needs approximate precision"
    )]
    let w = n as f64;
    w
}

fn normalize_inline_spaces(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut prev_space = false;
    for ch in s.chars() {
        if ch.is_whitespace() {
            if !prev_space {
                out.push(' ');
                prev_space = true;
            }
        } else {
            out.push(ch);
            prev_space = false;
        }
    }
    out
}

/// Estimate the median body font size across a set of visual lines.
pub(crate) fn estimate_body_font_size(lines: &[VisualLine]) -> f64 {
    let mut sizes: Vec<f64> = lines
        .iter()
        .filter(|l| l.font_size.is_finite() && l.font_size > 1.0)
        .map(|l| l.font_size)
        .collect();
    if sizes.is_empty() {
        return 11.0;
    }
    sizes.sort_by(f64::total_cmp);
    sizes.get(sizes.len() / 2).copied().unwrap_or(11.0)
}

/// Detect whether `lines` contains a multi-column prose zone (2 or 3 columns) and,
/// if so, split into ordered column-by-column zones while preserving full-width
/// banners/titles above and below the columns.
///
/// Returns ordered groups of `VisualLine`s in reading order (banner -> col 1 -> col 2 -> ...).
pub(crate) fn split_multicolumn_zones(
    lines: &[VisualLine],
    geom: PageGeometry,
    depth: u32,
) -> Vec<Vec<VisualLine>> {
    if lines.len() < 6 || depth >= 2 {
        return vec![lines.to_vec()];
    }

    let Some(gutter_x) = find_prose_vertical_gutter(lines, geom) else {
        return vec![lines.to_vec()];
    };

    // Partition lines vertically into full-width zones (crossing gutter_x) and
    // gutter-respecting multi-column runs.
    let mut result: Vec<Vec<VisualLine>> = Vec::new();
    let mut col_run_left: Vec<VisualLine> = Vec::new();
    let mut col_run_right: Vec<VisualLine> = Vec::new();
    let mut full_run: Vec<VisualLine> = Vec::new();

    let flush_full = |full: &mut Vec<VisualLine>, out: &mut Vec<Vec<VisualLine>>| {
        if !full.is_empty() {
            out.push(std::mem::take(full));
        }
    };

    let flush_cols = |left: &mut Vec<VisualLine>,
                      right: &mut Vec<VisualLine>,
                      out: &mut Vec<Vec<VisualLine>>| {
        if left.is_empty() && right.is_empty() {
            return;
        }
        let left_taken = std::mem::take(left);
        let right_taken = std::mem::take(right);
        if left_taken.len() >= 3 && right_taken.len() >= 3 {
            // Recursively check each column (supports 3-column layouts!).
            let left_zones = split_multicolumn_zones(&left_taken, geom, depth + 1);
            let right_zones = split_multicolumn_zones(&right_taken, geom, depth + 1);
            out.extend(left_zones);
            out.extend(right_zones);
        } else {
            let mut merged = left_taken;
            merged.extend(right_taken);
            merged.sort_by(|a, b| a.y_mid().total_cmp(&b.y_mid()));
            out.push(merged);
        }
    };

    for line in lines {
        let crosses_gutter = line
            .segments
            .iter()
            .any(|seg| seg.x0 < gutter_x - 3.0 && seg.x1 > gutter_x + 3.0);

        if crosses_gutter {
            flush_cols(&mut col_run_left, &mut col_run_right, &mut result);
            full_run.push(line.clone());
            continue;
        }

        let mut left_segs = Vec::new();
        let mut right_segs = Vec::new();
        for seg in &line.segments {
            if seg.x_mid() < gutter_x {
                left_segs.push(seg.clone());
            } else {
                right_segs.push(seg.clone());
            }
        }

        if !left_segs.is_empty() || !right_segs.is_empty() {
            flush_full(&mut full_run, &mut result);
            if let Some(l_line) = VisualLine::from_segments(left_segs) {
                col_run_left.push(l_line);
            }
            if let Some(r_line) = VisualLine::from_segments(right_segs) {
                col_run_right.push(r_line);
            }
        }
    }

    flush_cols(&mut col_run_left, &mut col_run_right, &mut result);
    flush_full(&mut full_run, &mut result);

    if result.is_empty() {
        vec![lines.to_vec()]
    } else {
        result
    }
}

/// Find a vertical whitespace gutter separating multi-column prose, rejecting tabular layouts.
///
/// Samples candidates every 4pt across the central 22%..78% of the content span. The best
/// score inside a clear strip is not always at its midpoint, so every sample is scored.
fn find_prose_vertical_gutter(lines: &[VisualLine], geom: PageGeometry) -> Option<f64> {
    let min_x = lines.iter().map(|l| l.x0).fold(f64::INFINITY, f64::min);
    let max_x = lines.iter().map(|l| l.x1).fold(f64::NEG_INFINITY, f64::max);
    let span_w = max_x - min_x;
    if span_w < (geom.width * 0.45).max(200.0) {
        return None;
    }

    // Collect segment intervals, skipping banner/title lines that span most of the width.
    let intervals: Vec<(f64, f64)> = lines
        .iter()
        .flat_map(|line| &line.segments)
        .filter(|seg| (seg.x1 - seg.x0) <= span_w * 0.68)
        .map(|seg| (seg.x0, seg.x1))
        .collect();
    if intervals.len() < 6 {
        return None;
    }

    let scan_lo = min_x + span_w * 0.22;
    let scan_hi = min_x + span_w * 0.78;
    let step = 4.0f64;
    // A gutter needs a clear strip at least 12pt wide.
    let half_gap = 6.0;

    let mut best_gutter: Option<(f64, f64)> = None; // (score, gutter_x)
    let mut x = scan_lo;
    while x <= scan_hi {
        // Allow at most 1 stray segment crossing the gutter (e.g. a lone equation or caption).
        let blocked = intervals
            .iter()
            .filter(|&&(sx0, sx1)| sx0 < x + half_gap && sx1 > x - half_gap)
            .nth(1)
            .is_some();
        if !blocked
            && let Some(score) = evaluate_prose_gutter(lines, x)
            && best_gutter.is_none_or(|(best_s, _)| score > best_s)
        {
            best_gutter = Some((score, x));
        }
        x += step;
    }

    best_gutter.map(|(_, gx)| gx)
}

/// Streaming per-side prose metrics accumulated without intermediate `Vec<String>` allocations.
#[derive(Default)]
struct SideStats {
    line_count: usize,
    total_chars: usize,
    total_words: usize,
    ymin: f64,
    ymax: f64,
    continuations: usize,
    prev_ends_hyphen: bool,
}

impl SideStats {
    fn new() -> Self {
        Self {
            ymin: f64::INFINITY,
            ymax: f64::NEG_INFINITY,
            ..Self::default()
        }
    }

    fn record_line(
        &mut self,
        y_mid: f64,
        chars: usize,
        words: usize,
        starts_lower: bool,
        ends_hyphen: bool,
    ) {
        if self.line_count > 0 && (starts_lower || self.prev_ends_hyphen) {
            self.continuations += 1;
        }
        self.line_count += 1;
        self.total_chars += chars;
        self.total_words += words;
        self.ymin = self.ymin.min(y_mid);
        self.ymax = self.ymax.max(y_mid);
        self.prev_ends_hyphen = ends_hyphen;
    }

    #[expect(
        clippy::cast_precision_loss,
        reason = "average length only needs approximate precision"
    )]
    fn avg_chars(&self) -> f64 {
        if self.line_count == 0 {
            0.0
        } else {
            (self.total_chars as f64) / (self.line_count as f64)
        }
    }

    #[expect(
        clippy::cast_precision_loss,
        reason = "average word count only needs approximate precision"
    )]
    fn avg_words(&self) -> f64 {
        if self.line_count == 0 {
            0.0
        } else {
            (self.total_words as f64) / (self.line_count as f64)
        }
    }

    #[expect(
        clippy::cast_precision_loss,
        reason = "continuation ratio only needs approximate precision"
    )]
    fn continuation_ratio(&self) -> f64 {
        if self.line_count < 2 {
            0.0
        } else {
            (self.continuations as f64) / ((self.line_count - 1) as f64)
        }
    }
}

/// Score a candidate gutter X and return `Some(score)` ONLY if both sides genuinely look like
/// multi-column prose rather than a borderless table or key-value form.
fn evaluate_prose_gutter(lines: &[VisualLine], gutter_x: f64) -> Option<f64> {
    let mut left = SideStats::new();
    let mut right = SideStats::new();
    let mut total_segs = 0usize;
    let mut numeric_segs = 0usize;
    let mut multi_seg_lines_inside_side = 0usize;

    for line in lines {
        let crosses = line
            .segments
            .iter()
            .any(|s| s.x0 < gutter_x - 3.0 && s.x1 > gutter_x + 3.0);
        if crosses {
            continue;
        }

        let mut l_segs = 0usize;
        let mut l_chars = 0usize;
        let mut l_words = 0usize;
        let mut l_starts_lower = false;
        let mut l_ends_hyphen = false;

        let mut r_segs = 0usize;
        let mut r_chars = 0usize;
        let mut r_words = 0usize;
        let mut r_starts_lower = false;
        let mut r_ends_hyphen = false;

        for seg in &line.segments {
            total_segs += 1;
            if looks_numeric_or_code(&seg.text) {
                numeric_segs += 1;
            }
            let seg_chars = seg.text.chars().count();
            let seg_words = seg.text.split_whitespace().count();
            if seg.x_mid() < gutter_x {
                if l_segs == 0 {
                    l_starts_lower = seg
                        .text
                        .trim_start()
                        .chars()
                        .next()
                        .is_some_and(char::is_lowercase);
                } else {
                    // Account for the single joining space between segments.
                    l_chars += 1;
                }
                l_segs += 1;
                l_chars += seg_chars;
                l_words += seg_words;
                let trimmed_end = seg.text.trim_end();
                if !trimmed_end.is_empty() {
                    l_ends_hyphen = trimmed_end.ends_with('-');
                }
            } else {
                if r_segs == 0 {
                    r_starts_lower = seg
                        .text
                        .trim_start()
                        .chars()
                        .next()
                        .is_some_and(char::is_lowercase);
                } else {
                    r_chars += 1;
                }
                r_segs += 1;
                r_chars += seg_chars;
                r_words += seg_words;
                let trimmed_end = seg.text.trim_end();
                if !trimmed_end.is_empty() {
                    r_ends_hyphen = trimmed_end.ends_with('-');
                }
            }
        }

        if l_segs >= 2 || r_segs >= 2 {
            multi_seg_lines_inside_side += 1;
        }
        let ym = line.y_mid();
        if l_segs > 0 {
            left.record_line(ym, l_chars, l_words, l_starts_lower, l_ends_hyphen);
        }
        if r_segs > 0 {
            right.record_line(ym, r_chars, r_words, r_starts_lower, r_ends_hyphen);
        }
    }

    if left.line_count < 3 || right.line_count < 3 {
        return None;
    }

    // Require vertical overlap between left and right columns.
    let overlap = (left.ymax.min(right.ymax) - left.ymin.max(right.ymin)).max(0.0);
    let union = (left.ymax.max(right.ymax) - left.ymin.min(right.ymin)).max(1.0);
    if overlap / union < 0.35 {
        return None;
    }

    // Reject multi-column tables (e.g. 4-6 column invoices where each half holds 2-3 sub-columns).
    let side_line_count = left.line_count.max(right.line_count);
    if multi_seg_lines_inside_side * 2 >= side_line_count {
        // Unless it is a 3-column academic layout where each segment is long prose.
        let long_prose_segs = lines
            .iter()
            .flat_map(|l| l.segments.iter())
            .filter(|s| s.text.chars().count() >= 22)
            .count();
        if long_prose_segs * 2 < total_segs.max(1) {
            return None;
        }
    }

    let left_avg_chars = left.avg_chars();
    let right_avg_chars = right.avg_chars();
    let left_avg_words = left.avg_words();
    let right_avg_words = right.avg_words();

    if left_avg_chars < 20.0
        || right_avg_chars < 20.0
        || left_avg_words < 3.2
        || right_avg_words < 3.2
    {
        return None;
    }

    #[expect(
        clippy::cast_precision_loss,
        reason = "ratio comparison only needs approximate precision"
    )]
    let numeric_ratio = (numeric_segs as f64) / (total_segs.max(1) as f64);
    if numeric_ratio >= 0.25 {
        return None;
    }

    let cont_ratio = left.continuation_ratio().max(right.continuation_ratio());
    if cont_ratio < 0.20 && (left_avg_chars < 28.0 || right_avg_chars < 28.0) {
        return None;
    }

    #[expect(
        clippy::cast_precision_loss,
        reason = "gutter score only needs approximate precision"
    )]
    let balanced_lines = left.line_count.min(right.line_count) as f64;
    Some(balanced_lines * (1.0 + cont_ratio) * (overlap / union))
}

/// Returns `true` if a text segment looks like a number, currency, percentage, date, or SKU code.
pub(crate) fn looks_numeric_or_code(text: &str) -> bool {
    let t = text.trim();
    if t.is_empty() {
        return false;
    }
    let mut digits = 0usize;
    let mut letters = 0usize;
    for ch in t.chars() {
        if ch.is_ascii_digit() {
            digits += 1;
        } else if ch.is_alphabetic() {
            letters += 1;
        }
    }
    if digits == 0 {
        return false;
    }
    // Pure number / currency / percent / date (e.g. "$4,200,000", "98.0%", "2024-11-15", "-23").
    if letters == 0 {
        return true;
    }
    // Short alphanumeric SKU/ID codes (e.g. "A-101", "SKU-8847", "B-07", "EST-1008").
    t.len() <= 16 && !t.contains(' ') && digits >= 2 && letters <= 5
}

/// Reconstruct headings, paragraphs, and list items from a single-column stream of [`VisualLine`]s.
pub(crate) fn reconstruct_prose_blocks(lines: &[VisualLine], body_fs: f64) -> Vec<LayoutBlock> {
    if lines.is_empty() {
        return Vec::new();
    }

    // Estimate typical single-column line spacing and left/right margins.
    let mut gaps: Vec<f64> = Vec::new();
    for pair in lines.windows(2) {
        if let (Some(a), Some(b)) = (pair.first(), pair.get(1)) {
            let dy = b.y0 - a.y0;
            if dy > 2.0 && dy < body_fs * 3.5 {
                gaps.push(dy);
            }
        }
    }
    gaps.sort_by(f64::total_cmp);
    let median_dy = gaps
        .get(gaps.len() / 2)
        .copied()
        .unwrap_or(body_fs * 1.35)
        .max(body_fs * 1.05);

    let mut left_xs: Vec<f64> = lines.iter().map(|l| l.x0).collect();
    left_xs.sort_by(f64::total_cmp);
    let col_left = left_xs.get(left_xs.len() / 5).copied().unwrap_or(0.0);
    let col_right = lines.iter().map(|l| l.x1).fold(0.0f64, f64::max);
    let col_width = (col_right - col_left).max(1.0);

    let mut blocks: Vec<LayoutBlock> = Vec::new();
    let mut cur_para = String::new();
    let mut cur_is_list = false;
    let mut prev_line: Option<&VisualLine> = None;

    let flush_para = |para: &mut String, is_list: &mut bool, out: &mut Vec<LayoutBlock>| {
        let trimmed = para.trim();
        if !trimmed.is_empty() {
            if *is_list {
                out.push(LayoutBlock::ListItem(trimmed.to_string()));
            } else {
                out.push(LayoutBlock::Paragraph(trimmed.to_string()));
            }
        }
        para.clear();
        *is_list = false;
    };

    for (idx, line) in lines.iter().enumerate() {
        let raw_text = line.full_text();
        let text = raw_text.trim();
        if text.is_empty() {
            continue;
        }

        // MasterFormat standalone partial numbering line (e.g. ".1", ".2") keeps its own line
        // so `merge_partial_numbering_lines` merges it cleanly with the following clause.
        if is_partial_numbering_token(text) {
            flush_para(&mut cur_para, &mut cur_is_list, &mut blocks);
            blocks.push(LayoutBlock::Paragraph(text.to_string()));
            prev_line = Some(line);
            continue;
        }

        // Heading detection via relative font size / weight.
        if let Some(level) = detect_heading_level(
            line,
            text,
            body_fs,
            prev_line,
            lines.get(idx + 1),
            median_dy,
        ) {
            flush_para(&mut cur_para, &mut cur_is_list, &mut blocks);
            blocks.push(LayoutBlock::Heading {
                level,
                text: text.to_string(),
            });
            prev_line = Some(line);
            continue;
        }

        // A sentence that wraps before a year (`... published in` / `2017. The`)
        // looks like a numbered item. It is not one if it follows a full,
        // unfinished line.
        let wraps_before_year = starts_with_year(text)
            && !cur_para.is_empty()
            && prev_line.is_some_and(|prev| {
                let dy = line.y0 - prev.y0;
                dy > 0.0
                    && dy <= median_dy * 1.32
                    && (prev.x1 - col_left) >= col_width * 0.72
                    && !prev.full_text().trim_end().ends_with(['.', '?', '!', ':'])
            });

        // Bullet or numbered list item detection.
        if !wraps_before_year && let Some(normalized_item) = normalize_list_line(text) {
            flush_para(&mut cur_para, &mut cur_is_list, &mut blocks);
            cur_para.push_str(&normalized_item);
            cur_is_list = true;
            prev_line = Some(line);
            continue;
        }

        // Decide whether this line starts a new paragraph or continues the previous line.
        let starts_new_para = match prev_line {
            None => true,
            Some(prev) => {
                let dy = line.y0 - prev.y0;
                let big_vgap = dy > median_dy * 1.32;
                let fs_jump = (line.font_size - prev.font_size).abs() > 1.5;
                let prev_text = prev.full_text();
                let prev_trimmed = prev_text.trim_end();
                let prev_ends_sentence = prev_trimmed.ends_with('.')
                    || prev_trimmed.ends_with('?')
                    || prev_trimmed.ends_with('!')
                    || prev_trimmed.ends_with(':');
                let prev_was_short = col_width > 120.0 && (prev.x1 - col_left) < col_width * 0.72;
                let indented_new = (line.x0 - col_left) > body_fs * 1.1 && prev_ends_sentence;
                // Keep standalone header/metadata lines like "Customer: Acme" / "Date: 2025-02-01" separate.
                let looks_kv_line =
                    is_short_key_value_line(text) || is_short_key_value_line(prev_trimmed);

                cur_para.is_empty()
                    || big_vgap
                    || fs_jump
                    || (prev_was_short && prev_ends_sentence)
                    || indented_new
                    || looks_kv_line
            }
        };

        if starts_new_para {
            flush_para(&mut cur_para, &mut cur_is_list, &mut blocks);
            cur_para.push_str(text);
        } else {
            append_wrapped_line(&mut cur_para, text);
        }
        prev_line = Some(line);
    }

    flush_para(&mut cur_para, &mut cur_is_list, &mut blocks);
    blocks
}

fn detect_heading_level(
    line: &VisualLine,
    text: &str,
    body_fs: f64,
    prev_line: Option<&VisualLine>,
    next_line: Option<&VisualLine>,
    median_dy: f64,
) -> Option<u8> {
    if text.len() > 160 {
        return None;
    }
    let ratio = line.font_size / body_fs.max(1.0);
    if ratio >= 1.45 {
        return Some(1);
    }
    if ratio >= 1.15 {
        return Some(2);
    }
    if line.is_bold && text.len() <= 90 && !text.ends_with('.') {
        let gap_before = prev_line.map_or(median_dy * 2.0, |p| line.y0 - p.y0);
        let gap_after = next_line.map_or(median_dy * 2.0, |n| n.y0 - line.y0);
        let next_not_bold = next_line.is_none_or(|n| !n.is_bold);
        if next_not_bold && (gap_before >= median_dy * 0.9 || gap_after >= median_dy * 0.9) {
            return Some(3);
        }
    }
    None
}

fn is_short_key_value_line(text: &str) -> bool {
    if text.len() > 80 {
        return false;
    }
    if let Some((key, val)) = text.split_once(':') {
        let k = key.trim();
        let v = val.trim();
        !k.is_empty()
            && !v.is_empty()
            && k.split_whitespace().count() <= 4
            && !k.ends_with('.')
            && !k.contains(',')
    } else {
        false
    }
}

/// Join a wrapped line onto `para`, performing soft-hyphen and line-wrap de-hyphenation.
fn append_wrapped_line(para: &mut String, next: &str) {
    // Always strip Unicode soft hyphen U+00AD at line break.
    if para.ends_with('\u{00AD}') {
        para.pop();
        para.push_str(next);
        return;
    }

    // De-hyphenate ASCII '-' across line wrap when preceded by >= 2 letters and followed by a
    // lowercase letter (e.g. "con-\nfirming" -> "confirming"), while preserving true compound
    // hyphenated words (e.g. "multi-agent", "fine-tuning", "English-to-German").
    if para.ends_with('-') {
        let next_starts_lower = next.chars().next().is_some_and(char::is_lowercase);
        let without_hyphen = para.strip_suffix('-').unwrap_or(para);
        let left_word = without_hyphen
            .rsplit(|c: char| !c.is_alphabetic())
            .next()
            .unwrap_or("");
        let next_word = next.split_whitespace().next().unwrap_or("");
        let is_compound = next_word.contains('-')
            || matches!(
                left_word.to_ascii_lowercase().as_str(),
                "multi"
                    | "pre"
                    | "post"
                    | "non"
                    | "self"
                    | "cross"
                    | "fine"
                    | "real"
                    | "large"
                    | "small"
                    | "low"
                    | "high"
                    | "open"
                    | "well"
                    | "single"
                    | "two"
                    | "three"
                    | "end"
                    | "sub"
                    | "inter"
                    | "semi"
                    | "anti"
                    | "chat"
                    | "english"
                    | "conversation"
                    | "retrieval"
                    | "general"
                    | "built"
            );
        if next_starts_lower && left_word.chars().count() >= 2 && !is_compound {
            para.pop();
            para.push_str(next);
            return;
        }
        if is_compound && next_starts_lower {
            para.push_str(next);
            return;
        }
        // `GPT-` / `4` and `Navier-` / `Stokes`: the hyphen belongs to the word,
        // so join without a space. A dash set off by a space is left alone.
        if without_hyphen.ends_with(char::is_alphanumeric)
            && next.starts_with(|c: char| c.is_uppercase() || c.is_numeric())
        {
            para.push_str(next);
            return;
        }
    }

    if !para.is_empty() && !para.ends_with(' ') {
        para.push(' ');
    }
    para.push_str(next);
}

/// Normalize leading Unicode bullets to Markdown `* ` while preserving numbered lists verbatim.
fn normalize_list_line(text: &str) -> Option<String> {
    let trimmed = text.trim_start();
    // Unicode bullet characters.
    for bullet in [
        '\u{2022}', '\u{25E6}', '\u{25AA}', '\u{2023}', '\u{2219}', '\u{2043}',
    ] {
        if let Some(rest) = trimmed.strip_prefix(bullet) {
            let item = rest.trim_start();
            if !item.is_empty() {
                return Some(format!("* {item}"));
            }
        }
    }
    // ASCII `- ` or `* ` bullet.
    if let Some(rest) = trimmed
        .strip_prefix("- ")
        .or_else(|| trimmed.strip_prefix("* "))
    {
        let item = rest.trim_start();
        if !item.is_empty() {
            return Some(format!("* {item}"));
        }
    }
    // Numbered list item like "1. Item" or "2) Item" (require >= 1 digit + separator + space).
    let bytes = trimmed.as_bytes();
    let mut d = 0usize;
    while d < bytes.len() && bytes.get(d).is_some_and(u8::is_ascii_digit) {
        d += 1;
    }
    if d > 0 && d <= 4 {
        let sep = bytes.get(d).copied();
        let after = bytes.get(d + 1).copied();
        if matches!(sep, Some(b'.' | b')')) && after == Some(b' ') {
            return Some(trimmed.to_string());
        }
    }
    None
}

/// Returns `true` if `s` starts with a year from 1900 to 2099 followed by `.` or `)`.
fn starts_with_year(s: &str) -> bool {
    s.split_once(['.', ')']).is_some_and(|(year, _)| {
        year.len() == 4
            && year
                .parse::<u16>()
                .is_ok_and(|y| (1900..=2099).contains(&y))
    })
}

/// Returns `true` if `s` is a standalone MasterFormat partial numbering token (`.1`, `.2`, `.10`).
fn is_partial_numbering_token(s: &str) -> bool {
    let Some(rest) = s.strip_prefix('.') else {
        return false;
    };
    !rest.is_empty() && rest.bytes().all(|b| b.is_ascii_digit())
}

/// Returns `true` if the trimmed line `s` is a Markdown table row.
fn is_table_row(s: &str) -> bool {
    s.len() > 1 && s.starts_with('|') && s.ends_with('|')
}

/// Returns `true` if the trimmed line `s` is a Markdown bullet item.
fn is_bullet_item(s: &str) -> bool {
    s.starts_with("* ") || s.starts_with("- ")
}

/// Returns `true` if the trimmed line `s` opens a Markdown heading or code fence,
/// as OCR transcriptions can.
fn is_heading_or_fence(s: &str) -> bool {
    let level = s.bytes().take_while(|&b| b == b'#').count();
    let is_heading = (1..=6).contains(&level) && s.as_bytes().get(level) == Some(&b' ');
    is_heading || s.starts_with("```")
}

/// Merge standalone MasterFormat partial numbering lines (`.1\nText` -> `.1 Text`),
/// following Microsoft MarkItDown `v0.1.10` except that a number is never merged
/// with another number, a table row, a bullet item, a heading or a code fence.
pub(crate) fn merge_partial_numbering_lines(text: &str) -> String {
    let lines: Vec<&str> = text.split('\n').collect();
    let mut out: Vec<String> = Vec::with_capacity(lines.len());
    let mut i = 0usize;

    while i < lines.len() {
        let line = lines.get(i).copied().unwrap_or("");
        let stripped = line.trim();
        if is_partial_numbering_token(stripped) {
            let mut j = i + 1;
            while j < lines.len() && lines.get(j).copied().unwrap_or("").trim().is_empty() {
                j += 1;
            }
            // Another number is not this one's clause. MarkItDown joins them
            // (`.1 .2`), which strips `.2` from the text it numbers. Nor is
            // a table row, bullet item, heading or code fence: text before
            // its marker breaks it.
            if let Some(next_line) = lines.get(j).map(|next| next.trim()).filter(|next| {
                !is_partial_numbering_token(next)
                    && !is_table_row(next)
                    && !is_bullet_item(next)
                    && !is_heading_or_fence(next)
            }) {
                out.push(format!("{stripped} {next_line}"));
                i = j + 1;
                continue;
            }
        }
        out.push(line.to_string());
        i += 1;
    }

    out.join("\n")
}

/// Render an ordered list of [`LayoutBlock`]s into normalized Markdown.
///
/// # Errors
///
/// Returns [`crate::Error::TablePaddingLimitExceeded`] when table padding exceeds `budget`.
pub(crate) fn render_blocks(
    blocks: &[LayoutBlock],
    opts: RenderOptions,
    budget: &TableBudget,
) -> Result<String> {
    let mut out = String::new();
    let mut prev_was_list = false;

    for block in blocks {
        match block {
            LayoutBlock::Heading { level, text } => {
                let trimmed = text.trim();
                if trimmed.is_empty() {
                    continue;
                }
                if !out.is_empty() {
                    out.push_str("\n\n");
                }
                if opts.emit_atx_headings {
                    out.push_str(&markdown::heading(*level, trimmed));
                } else {
                    out.push_str(trimmed);
                }
                prev_was_list = false;
            }
            LayoutBlock::Paragraph(text) => {
                let trimmed = text.trim();
                if trimmed.is_empty() {
                    continue;
                }
                if !out.is_empty() {
                    out.push_str("\n\n");
                }
                out.push_str(trimmed);
                prev_was_list = false;
            }
            LayoutBlock::ListItem(item) => {
                let trimmed = item.trim();
                if trimmed.is_empty() {
                    continue;
                }
                if !out.is_empty() {
                    if prev_was_list {
                        out.push('\n');
                    } else {
                        out.push_str("\n\n");
                    }
                }
                out.push_str(trimmed);
                prev_was_list = true;
            }
            LayoutBlock::Table(rows) => {
                let rendered = markdown::format_table_rows_bounded(rows, budget)?;
                let trimmed = rendered.trim_end_matches('\n');
                if trimmed.is_empty() {
                    continue;
                }
                if !out.is_empty() {
                    out.push_str("\n\n");
                }
                out.push_str(trimmed);
                prev_was_list = false;
            }
        }
    }

    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Body lines 14 pt apart, each `(text, right edge)`.
    fn prose_lines(rows: &[(&str, f64)]) -> Vec<VisualLine> {
        let mut y0 = 100.0;
        rows.iter()
            .map(|&(text, x1)| {
                let y1 = y0 + 10.0;
                let line = VisualLine {
                    segments: vec![LineSegment {
                        text: text.to_string(),
                        x0: 72.0,
                        y0,
                        x1,
                        y1,
                        font_size: 10.0,
                        is_bold: false,
                    }],
                    x0: 72.0,
                    y0,
                    x1,
                    y1,
                    font_size: 10.0,
                    is_bold: false,
                };
                y0 += 14.0;
                line
            })
            .collect()
    }

    fn render_prose(rows: &[(&str, f64)]) -> Vec<String> {
        reconstruct_prose_blocks(&prose_lines(rows), 10.0)
            .into_iter()
            .map(|block| match block {
                LayoutBlock::Paragraph(text) => format!("p:{text}"),
                LayoutBlock::ListItem(text) => format!("li:{text}"),
                other => format!("{other:?}"),
            })
            .collect()
    }

    #[test]
    fn year_at_a_line_wrap_does_not_start_a_list() {
        assert_eq!(
            render_prose(&[
                ("The model was first described in", 500.0),
                ("2017. It has been widely used since.", 300.0),
            ]),
            ["p:The model was first described in 2017. It has been widely used since."]
        );
    }

    #[test]
    fn numbered_items_after_a_short_or_finished_line_stay_list_items() {
        for (first, right) in [
            ("References", 130.0),
            ("The sources are listed here.", 500.0),
        ] {
            assert_eq!(
                render_prose(&[(first, right), ("2017. Attention", 500.0)]),
                [format!("p:{first}"), "li:2017. Attention".to_string()]
            );
        }
        assert_eq!(
            render_prose(&[("The steps to follow are these", 500.0), ("1. Open", 130.0)]),
            ["p:The steps to follow are these", "li:1. Open"]
        );
    }

    #[test]
    fn partial_numbering_merge_matches_markitdown() {
        let input = "2. Specification Clauses\n\n.1\n\nAll parsers must bound memory.\n\n.2\nDefault pure Rust.";
        let merged = merge_partial_numbering_lines(input);
        assert_eq!(
            merged,
            "2. Specification Clauses\n\n.1 All parsers must bound memory.\n\n.2 Default pure Rust."
        );
    }

    #[test]
    fn partial_numbering_merge_keeps_consecutive_numbers_apart() {
        let input = ".1\n\n.2\n\nText\n.3\n.4";
        assert_eq!(
            merge_partial_numbering_lines(input),
            ".1\n\n.2 Text\n.3\n.4"
        );
    }

    #[test]
    fn partial_numbering_merge_keeps_list_items_intact() {
        for input in [".1\n\n* Bolts\n* Nuts", ".1\n- Bolts"] {
            assert_eq!(merge_partial_numbering_lines(input), input);
        }
    }

    #[test]
    fn partial_numbering_merge_keeps_headings_and_code_fences_intact() {
        for input in [".1\n\n## Scope", ".1\n# Scope", ".1\n\n```\ncode\n```"] {
            assert_eq!(merge_partial_numbering_lines(input), input);
        }
        assert_eq!(merge_partial_numbering_lines(".1\n#4 rebar"), ".1 #4 rebar");
    }

    #[test]
    fn partial_numbering_merge_keeps_table_header_intact() {
        let input = ".1\n\n| Item | Qty |\n| --- | --- |\n| Bolt | 4 |";
        assert_eq!(merge_partial_numbering_lines(input), input);
    }

    #[test]
    fn wrapped_line_dehyphenates_soft_and_ascii_hyphens() {
        let mut para = "con-".to_string();
        append_wrapped_line(&mut para, "firming the layout");
        assert_eq!(para, "confirming the layout");

        let mut soft = "auto\u{00AD}".to_string();
        append_wrapped_line(&mut soft, "matic");
        assert_eq!(soft, "automatic");
    }

    #[test]
    fn wrapped_line_keeps_hyphen_tight_before_capital_or_digit() {
        for (first, next, joined) in [
            ("GPT-", "4 results", "GPT-4 results"),
            ("pages 2010-", "2012", "pages 2010-2012"),
            (
                "the Navier-",
                "Stokes equations",
                "the Navier-Stokes equations",
            ),
            // A dash set off by a space is punctuation, not part of a word.
            ("the result -", "The end", "the result - The end"),
        ] {
            let mut para = first.to_string();
            append_wrapped_line(&mut para, next);
            assert_eq!(para, joined);
        }
    }

    #[test]
    fn bullet_normalization_converts_unicode_bullets() {
        assert_eq!(
            normalize_list_line("• First item").as_deref(),
            Some("* First item")
        );
        assert_eq!(
            normalize_list_line("1. Step one").as_deref(),
            Some("1. Step one")
        );
        assert_eq!(normalize_list_line("Normal sentence"), None);
    }
}
