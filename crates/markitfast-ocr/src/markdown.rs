// Copyright 2025-2026 Datalab (Indra OCR)
// Ported from `indra_ocr` 1.3.1 (`layout_post.py`), licensed under the Apache
// License, Version 2.0 (the "License"); you may not use this file except in
// compliance with the License. You may obtain a copy of the License at
// http://www.apache.org/licenses/LICENSE-2.0

//! Markdown assembly from layout blocks and extracted tables.
//!
//! Ports Indra OCR 1.3.1's `page_markdown` and `join_lines` from
//! `layout_post.py`, with one `markitfast` refinement: simple rectangular
//! tables (no `rowspan > 1` or `colspan > 1`) are rendered as GitHub-Flavored
//! Markdown pipe tables, while tables with merged cells are rendered as HTML
//! `<table>` markup.

use std::collections::BTreeMap;

use crate::layout::{Block, BlockKind, split_table_cells};
use crate::recognize::{RecognizedLine, Vocab};
use crate::tables::{ParsedHtmlCell, TableResult, geometric_table_html, parse_html_cells};

/// Options controlling Markdown rendering in [`page_markdown`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MarkdownOptions {
    /// Keep running page headers and footers (`Page-Header` / `Page-Footer`).
    ///
    /// Defaults to `true` to match Indra's `mode='ocr', furniture=True`.
    pub furniture: bool,
}

impl Default for MarkdownOptions {
    fn default() -> Self {
        Self { furniture: true }
    }
}

/// Join the lines of a single paragraph or heading.
///
/// Mirrors `layout_post.join_lines` in Indra OCR 1.3.1:
/// - Rejoins words hyphenated across a line break (`"tumori-"` + `"genesis"`
///   -> `"tumorigenesis"`) when the hyphen follows an alphabetic character and
///   the next line starts with a lowercase alphabetic character.
/// - Joins adjacent CJK characters without inserting an ASCII space.
/// - Otherwise separates non-empty trimmed lines with a single space.
#[must_use]
pub fn join_lines(texts: &[&str]) -> String {
    let mut out = String::new();
    for raw in texts {
        let t = raw.trim();
        if t.is_empty() {
            continue;
        }
        let Some(first_ch) = t.chars().next() else {
            continue;
        };
        if should_dehyphenate(&out, first_ch) {
            out.pop();
            out.push_str(t);
        } else if out.chars().next_back().is_some_and(is_cjk) && is_cjk(first_ch) {
            out.push_str(t);
        } else {
            if !out.is_empty() {
                out.push(' ');
            }
            out.push_str(t);
        }
    }
    out
}

/// Render a structured [`TableResult`] as Markdown.
///
/// Emits a GFM pipe table when every cell has `rowspan == 1` and
/// `colspan == 1`. Falls back to the HTML `<table>` in [`TableResult::html`]
/// when any cell spans multiple rows or columns.
#[must_use]
pub fn render_table_markdown(table: &TableResult) -> String {
    let has_spans = table.cells.iter().any(|c| c.rowspan > 1 || c.colspan > 1);
    if has_spans {
        return table.html.clone();
    }
    if table.num_rows == 0 || table.num_cols == 0 {
        return table.outside_text.clone();
    }

    let mut grid = vec![vec![String::new(); table.num_cols]; table.num_rows];
    for cell in &table.cells {
        if let Some(row) = grid.get_mut(cell.row)
            && let Some(slot) = row.get_mut(cell.col)
        {
            if slot.is_empty() {
                *slot = cell.text.clone();
            } else if !cell.text.is_empty() {
                slot.push(' ');
                slot.push_str(&cell.text);
            }
        }
    }

    let pipe = format_pipe_table(&grid);
    if table.outside_text.is_empty() {
        pipe
    } else if pipe.is_empty() {
        table.outside_text.clone()
    } else {
        format!("{}\n\n{pipe}", table.outside_text)
    }
}

/// Render an HTML `<table>` string (for example from [`geometric_table_html`])
/// as a GFM pipe table when no cell has `rowspan > 1` or `colspan > 1`, or
/// return the original HTML unchanged when merged cells are present.
#[must_use]
pub fn render_html_table_markdown(html: &str) -> String {
    let Some(table_pos) = html.find("<table") else {
        return html.to_string();
    };
    let prefix = html.get(..table_pos).unwrap_or("").trim();
    let table_html = html.get(table_pos..).unwrap_or(html);

    let cells = parse_html_cells(table_html);
    if cells.is_empty() {
        return html.to_string();
    }
    if cells.iter().any(|c| c.rowspan > 1 || c.colspan > 1) {
        return html.to_string();
    }

    let grid = cells_to_grid(&cells);
    let pipe = format_pipe_table(&grid);
    if prefix.is_empty() {
        pipe
    } else if pipe.is_empty() {
        prefix.to_string()
    } else {
        format!("{prefix}\n\n{pipe}")
    }
}

/// Assemble full-page Markdown from ordered [`Block`]s, [`RecognizedLine`]s,
/// and optional extracted [`TableResult`]s keyed by block index.
///
/// Mirrors `layout_post.page_markdown` in Indra OCR 1.3.1:
/// - `SectionHeader` -> `## <joined text>`
/// - `ListGroup` -> one line per bullet/numbered item
/// - `Table` -> GFM pipe table for simple tables, HTML `<table>` when merged
///   cells (`rowspan > 1` or `colspan > 1`) are present; uses `tables[block_idx]`
///   when available and falls back to geometric table assembly otherwise
/// - `PageHeader` / `PageFooter` -> included when `options.furniture` is `true`,
///   dropped otherwise
/// - `Picture` -> `![](picture-<k>)`
/// - All other blocks -> paragraph via [`join_lines`]
#[must_use]
pub fn page_markdown(
    lines: &[RecognizedLine],
    blocks: &[Block],
    tables: &BTreeMap<usize, TableResult>,
    options: &MarkdownOptions,
) -> String {
    let vocab = Vocab::indra_tiny().ok();
    let mut parts: Vec<String> = Vec::with_capacity(blocks.len());
    let mut picture_idx = 0usize;

    for (blk_idx, block) in blocks.iter().enumerate() {
        if block.kind == BlockKind::Picture {
            parts.push(format!("![](picture-{picture_idx})"));
            picture_idx += 1;
            continue;
        }

        if block.kind.is_furniture() && !options.furniture {
            continue;
        }

        if let Some(table) = tables.get(&blk_idx) {
            let rendered = render_table_markdown(table);
            if !rendered.is_empty() {
                parts.push(rendered);
            }
            continue;
        }

        let texts_b: Vec<&str> = if block.line_indices.is_empty() {
            block.text.lines().collect()
        } else {
            block
                .line_indices
                .iter()
                .filter_map(|&idx| lines.get(idx).map(|ln| ln.text.as_str()))
                .collect()
        };

        if texts_b.is_empty() {
            continue;
        }

        if texts_b.iter().all(|t| is_whole_math(t.trim())) {
            let math_lines: Vec<String> = texts_b
                .iter()
                .map(|t| {
                    let trimmed = t.trim();
                    let inner = trimmed
                        .strip_prefix('$')
                        .and_then(|s| s.strip_suffix('$'))
                        .unwrap_or(trimmed);
                    format!("$${inner}$$")
                })
                .collect();
            parts.push(math_lines.join("\n"));
            continue;
        }

        match block.kind {
            BlockKind::SectionHeader => {
                let joined = join_lines(&texts_b);
                if !joined.is_empty() {
                    parts.push(format!("## {joined}"));
                }
            }
            BlockKind::Table if block.line_indices.len() > 1 => {
                let rendered = render_geometric_table_block(lines, &block.line_indices, vocab);
                if !rendered.is_empty() {
                    parts.push(rendered);
                }
            }
            BlockKind::ListGroup => {
                let mut items: Vec<Vec<&str>> = Vec::new();
                for &t in &texts_b {
                    if items.is_empty() || is_list_item_start(t) {
                        items.push(vec![t]);
                    } else if let Some(last) = items.last_mut() {
                        last.push(t);
                    }
                }
                let rendered_items: Vec<String> = items
                    .iter()
                    .map(|it| join_lines(it))
                    .filter(|s| !s.is_empty())
                    .collect();
                if !rendered_items.is_empty() {
                    parts.push(rendered_items.join("\n"));
                }
            }
            _ => {
                let joined = join_lines(&texts_b);
                if !joined.is_empty() {
                    parts.push(joined);
                }
            }
        }
    }

    parts
        .into_iter()
        .filter(|p| !p.is_empty())
        .collect::<Vec<_>>()
        .join("\n\n")
}

/// Build geometric fallback Markdown for a `Table` block when `tsr_rel.onnx`
/// did not produce a [`TableResult`].
fn render_geometric_table_block(
    lines: &[RecognizedLine],
    line_indices: &[usize],
    vocab: Option<&Vocab>,
) -> String {
    let mut cell_boxes: Vec<[f32; 4]> = Vec::new();
    let mut cell_texts: Vec<String> = Vec::new();

    for &idx in line_indices {
        let Some(line) = lines.get(idx) else {
            continue;
        };
        if let Some(v) = vocab {
            let split = split_table_cells(line, v);
            if split.is_empty() {
                cell_boxes.push(line.box_coords);
                cell_texts.push(line.text.clone());
            } else {
                for seg in split {
                    cell_boxes.push(seg.box_coords);
                    cell_texts.push(seg.text);
                }
            }
        } else {
            cell_boxes.push(line.box_coords);
            cell_texts.push(line.text.clone());
        }
    }

    if cell_boxes.is_empty() {
        return String::new();
    }
    let text_refs: Vec<&str> = cell_texts.iter().map(String::as_str).collect();
    let html = geometric_table_html(&cell_boxes, &text_refs);
    render_html_table_markdown(&html)
}

fn cells_to_grid(cells: &[ParsedHtmlCell]) -> Vec<Vec<String>> {
    let num_rows = cells.iter().map(|c| c.row + 1).max().unwrap_or(0);
    let num_cols = cells.iter().map(|c| c.col + 1).max().unwrap_or(0);
    if num_rows == 0 || num_cols == 0 {
        return Vec::new();
    }
    let mut grid = vec![vec![String::new(); num_cols]; num_rows];
    for cell in cells {
        if let Some(row) = grid.get_mut(cell.row)
            && let Some(slot) = row.get_mut(cell.col)
        {
            if slot.is_empty() {
                *slot = cell.text.clone();
            } else if !cell.text.is_empty() {
                slot.push(' ');
                slot.push_str(&cell.text);
            }
        }
    }
    grid
}

fn format_pipe_table(grid: &[Vec<String>]) -> String {
    let Some(header) = grid.first() else {
        return String::new();
    };
    let num_cols = header.len();
    if num_cols == 0 {
        return String::new();
    }

    let mut lines = Vec::with_capacity(grid.len() + 1);
    lines.push(format_pipe_row(header, num_cols));

    let mut sep = String::with_capacity(num_cols * 7 + 1);
    sep.push('|');
    for _ in 0..num_cols {
        sep.push_str(" ---- |");
    }
    lines.push(sep);

    for row in grid.iter().skip(1) {
        lines.push(format_pipe_row(row, num_cols));
    }
    lines.join("\n")
}

fn format_pipe_row(row: &[String], num_cols: usize) -> String {
    let mut line = String::from("|");
    for col in 0..num_cols {
        let cell = row.get(col).map_or("", String::as_str);
        line.push(' ');
        push_escaped_pipe_cell(&mut line, cell);
        line.push_str(" |");
    }
    line
}

fn push_escaped_pipe_cell(dst: &mut String, text: &str) {
    let mut prev_ws = false;
    for ch in text.trim().chars() {
        match ch {
            '|' => {
                dst.push_str("\\|");
                prev_ws = false;
            }
            '\n' | '\r' => {
                if !prev_ws {
                    dst.push(' ');
                    prev_ws = true;
                }
            }
            c => {
                dst.push(c);
                prev_ws = c.is_whitespace();
            }
        }
    }
}

fn should_dehyphenate(out: &str, next_first: char) -> bool {
    if !next_first.is_alphabetic() || !next_first.is_lowercase() {
        return false;
    }
    let mut rev = out.chars().rev();
    if rev.next() != Some('-') {
        return false;
    }
    rev.next().is_some_and(char::is_alphabetic)
}

fn is_cjk(c: char) -> bool {
    let o = u32::from(c);
    (0x3000..=0x30FF).contains(&o)
        || (0x3400..=0x9FFF).contains(&o)
        || (0xF900..=0xFAFF).contains(&o)
        || (0xFF00..=0xFFEF).contains(&o)
        || (0x20000..=0x2FA1F).contains(&o)
}

fn is_whole_math(trimmed: &str) -> bool {
    let Some(inner) = trimmed.strip_prefix('$').and_then(|s| s.strip_suffix('$')) else {
        return false;
    };
    !inner.is_empty() && !inner.contains('$')
}

/// Match `layout_post._ITEM`:
/// `^\s*([•\-–▪◦*·→]|\(?\d{1,3}[.)]|\(?[a-zA-Z][.)])(\s|$)`.
fn is_list_item_start(line: &str) -> bool {
    let s = line.trim_start();
    let Some(first) = s.chars().next() else {
        return false;
    };

    if matches!(first, '•' | '-' | '–' | '▪' | '◦' | '*' | '·' | '→') {
        let rest = &s[first.len_utf8()..];
        return rest.is_empty() || rest.chars().next().is_some_and(char::is_whitespace);
    }

    let body = s.strip_prefix('(').unwrap_or(s);
    let mut chars = body.chars().peekable();

    // 1..=3 ASCII digits followed by '.' or ')'
    let mut digits = 0usize;
    while chars.peek().is_some_and(char::is_ascii_digit) {
        chars.next();
        digits += 1;
    }
    if (1..=3).contains(&digits) {
        if matches!(chars.next(), Some('.' | ')')) {
            return chars.peek().is_none_or(|c| c.is_whitespace());
        }
        return false;
    }

    // Single ASCII letter followed by '.' or ')'
    let mut letter_chars = body.chars();
    if letter_chars.next().is_some_and(|c| c.is_ascii_alphabetic())
        && matches!(letter_chars.next(), Some('.' | ')'))
    {
        return letter_chars.next().is_none_or(char::is_whitespace);
    }

    false
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tables::TableCell;

    #[test]
    fn join_lines_handles_hyphens_and_cjk() {
        assert_eq!(join_lines(&["tumori-", "genesis"]), "tumorigenesis");
        assert_eq!(join_lines(&["self-", "Driving"]), "self- Driving");
        assert_eq!(join_lines(&["Hello", "world"]), "Hello world");
        assert_eq!(join_lines(&["日本語", "テスト"]), "日本語テスト");
    }

    #[test]
    fn list_item_start_matches_indra_patterns() {
        assert!(is_list_item_start("• Item"));
        assert!(is_list_item_start("- Item"));
        assert!(is_list_item_start("1. First"));
        assert!(is_list_item_start("(2) Second"));
        assert!(is_list_item_start("a) Alpha"));
        assert!(is_list_item_start("•"));
        assert!(!is_list_item_start("1234. Too many digits"));
        assert!(!is_list_item_start("continuation line"));
    }

    #[test]
    fn simple_table_renders_as_pipe_table_and_merged_as_html() {
        let simple = TableResult {
            num_rows: 2,
            num_cols: 2,
            num_header_rows: 1,
            cells: vec![
                TableCell {
                    row: 0,
                    col: 0,
                    rowspan: 1,
                    colspan: 1,
                    is_header: true,
                    text: "Name".to_string(),
                    word_indices: vec![],
                },
                TableCell {
                    row: 0,
                    col: 1,
                    rowspan: 1,
                    colspan: 1,
                    is_header: true,
                    text: "Value".to_string(),
                    word_indices: vec![],
                },
                TableCell {
                    row: 1,
                    col: 0,
                    rowspan: 1,
                    colspan: 1,
                    is_header: false,
                    text: "A | B".to_string(),
                    word_indices: vec![],
                },
                TableCell {
                    row: 1,
                    col: 1,
                    rowspan: 1,
                    colspan: 1,
                    is_header: false,
                    text: "42".to_string(),
                    word_indices: vec![],
                },
            ],
            outside_text: String::new(),
            html: "<table><tr><th>Name</th><th>Value</th></tr><tr><td>A | B</td><td>42</td></tr></table>".to_string(),
        };
        let md = render_table_markdown(&simple);
        assert_eq!(md, "| Name | Value |\n| ---- | ---- |\n| A \\| B | 42 |");

        let mut merged = simple;
        merged.cells[0].colspan = 2;
        merged.html = "<table>\n<tr><th colspan=\"2\">Name</th></tr>\n</table>".to_string();
        assert_eq!(render_table_markdown(&merged), merged.html);
    }
}
