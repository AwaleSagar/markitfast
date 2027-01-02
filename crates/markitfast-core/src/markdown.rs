//! Shared Markdown formatting and normalization utilities.
//!
//! All converters use these helpers so headings, GitHub-Flavored Markdown tables,
//! nested lists, links, images, code fences, blockquotes, data URIs, and whitespace
//! follow one consistent convention matching Microsoft MarkItDown `v0.1.10`.

use std::borrow::Cow;
use std::fmt::Write as _;

use base64::Engine as _;
use percent_encoding::{AsciiSet, CONTROLS, utf8_percent_encode};

use crate::Result;
use crate::limits::TableBudget;

/// Largest buffer reserved up front for a table; bigger tables grow as they are written.
const MAX_TABLE_PREALLOC_BYTES: usize = 1024 * 1024;

/// Characters to percent-encode in Markdown link destinations while preserving
/// valid URL punctuation and existing `%HH` escape sequences.
const LINK_ENCODE_SET: &AsciiSet = &CONTROLS
    .add(b' ')
    .add(b'"')
    .add(b'<')
    .add(b'>')
    .add(b'(')
    .add(b')')
    .add(b'`');

/// Marker kind for a Markdown list item.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ListMarker {
    /// Unordered bullet (`* `, matching markdownify / MarkItDown defaults).
    Unordered,
    /// Ordered item (`1. `, `2. `, ...).
    Ordered(usize),
    /// GitHub-Flavored Markdown task checkbox (`* [x] ` or `* [ ] `).
    Task {
        /// Whether the checkbox is checked.
        checked: bool,
    },
}

/// Incremental Markdown document builder with consistent block separation.
#[derive(Debug, Default, Clone)]
pub struct MarkdownWriter {
    buf: String,
}

impl MarkdownWriter {
    /// Create an empty writer.
    pub fn new() -> Self {
        Self::default()
    }

    /// Create an empty writer with a pre-allocated buffer capacity.
    pub fn with_capacity(capacity: usize) -> Self {
        Self {
            buf: String::with_capacity(capacity),
        }
    }

    /// Returns `true` if no content has been written yet.
    pub fn is_empty(&self) -> bool {
        self.buf.is_empty()
    }

    /// Current byte length of the internal buffer.
    pub fn len(&self) -> usize {
        self.buf.len()
    }

    /// Ensure the buffer ends with a blank line (`\n\n`) when non-empty.
    pub fn ensure_blank_line(&mut self) {
        if self.buf.is_empty() {
            return;
        }
        if self.buf.ends_with("\n\n") {
            return;
        }
        if self.buf.ends_with('\n') {
            self.buf.push('\n');
        } else {
            self.buf.push_str("\n\n");
        }
    }

    /// Ensure the buffer ends with a single newline when non-empty.
    pub fn ensure_newline(&mut self) {
        if !self.buf.is_empty() && !self.buf.ends_with('\n') {
            self.buf.push('\n');
        }
    }

    /// Append an ATX heading (`#` through `######`), skipped if `text` is blank.
    pub fn push_heading(&mut self, level: u8, text: &str) {
        let formatted = heading(level, text);
        if formatted.is_empty() {
            return;
        }
        self.ensure_blank_line();
        self.buf.push_str(&formatted);
        self.buf.push('\n');
    }

    /// Append a paragraph block, skipped if `text` is blank.
    pub fn push_paragraph(&mut self, text: &str) {
        let trimmed = text.trim();
        if trimmed.is_empty() {
            return;
        }
        self.ensure_blank_line();
        self.buf.push_str(trimmed);
        self.buf.push('\n');
    }

    /// Append a GitHub-Flavored Markdown table from explicit headers and body rows.
    pub fn push_table<H, R, C>(&mut self, headers: &[H], rows: &[R])
    where
        H: AsRef<str>,
        R: AsRef<[C]>,
        C: AsRef<str>,
    {
        let table = format_table(headers, rows);
        if table.is_empty() {
            return;
        }
        self.ensure_blank_line();
        self.buf.push_str(&table);
    }

    /// Append a GitHub-Flavored Markdown table where the first row is the header row.
    pub fn push_table_rows<R, C>(&mut self, rows: &[R])
    where
        R: AsRef<[C]>,
        C: AsRef<str>,
    {
        let table = format_table_rows(rows);
        if table.is_empty() {
            return;
        }
        self.ensure_blank_line();
        self.buf.push_str(&table);
    }

    /// Append a single list item at `depth` (0 = top-level).
    pub fn push_list_item(&mut self, depth: usize, marker: ListMarker, text: &str) {
        self.ensure_newline();
        self.buf.push_str(&list_item(depth, marker, text));
        self.buf.push('\n');
    }

    /// Append a fenced code block with an adaptive backtick fence.
    pub fn push_code_block(&mut self, code: &str, language: Option<&str>) {
        self.ensure_blank_line();
        self.buf.push_str(&code_fence(code, language));
        self.buf.push('\n');
    }

    /// Append a blockquote block.
    pub fn push_blockquote(&mut self, text: &str) {
        let trimmed = text.trim();
        if trimmed.is_empty() {
            return;
        }
        self.ensure_blank_line();
        self.buf.push_str(&blockquote(trimmed));
        self.buf.push('\n');
    }

    /// Append a thematic break (`---`).
    pub fn push_horizontal_rule(&mut self) {
        self.ensure_blank_line();
        self.buf.push_str("---\n");
    }

    /// Append raw Markdown text directly without adding extra spacing.
    pub fn push_raw(&mut self, raw: &str) {
        self.buf.push_str(raw);
    }

    /// Consume the writer and return normalized Markdown (see [`normalize_output`]).
    pub fn finish(self) -> String {
        normalize_output(&self.buf)
    }

    /// Consume the writer and return the raw accumulated buffer without normalization.
    pub fn into_raw(self) -> String {
        self.buf
    }
}

/// Format an ATX heading (`#`..`######`), flattening embedded line breaks.
///
/// Returns an empty string if `text` contains only whitespace.
pub fn heading(level: u8, text: &str) -> String {
    let clamped = usize::from(level.clamp(1, 6));
    let clean = collapse_inline_newlines(text);
    let trimmed = clean.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    let mut out = String::with_capacity(clamped + 1 + trimmed.len());
    for _ in 0..clamped {
        out.push('#');
    }
    out.push(' ');
    out.push_str(trimmed);
    out
}

/// Escape characters that would break a GitHub-Flavored Markdown table cell
/// and append the result directly to `out` without intermediate allocation.
///
/// - Replaces `\r\n`, `\n`, and `\r` with a single space `" "`.
/// - Escapes `|` as `\|` and doubles any immediately preceding backslashes so
///   literal backslashes before a pipe do not escape the pipe's escape.
pub fn write_escaped_table_cell(out: &mut String, text: &str) {
    let bytes = text.as_bytes();
    let mut run_start = 0usize;
    let mut i = 0usize;

    while let Some(&b) = bytes.get(i) {
        if !matches!(b, b'\\' | b'|' | b'\r' | b'\n') {
            i += 1;
            continue;
        }
        if run_start < i
            && let Some(span) = text.get(run_start..i)
        {
            out.push_str(span);
        }
        match b {
            b'\\' => {
                let bs_start = i;
                while bytes.get(i) == Some(&b'\\') {
                    i += 1;
                }
                if let Some(bs_span) = text.get(bs_start..i) {
                    if bytes.get(i) == Some(&b'|') {
                        out.push_str(bs_span);
                        out.push_str(bs_span);
                        out.push_str("\\|");
                        i += 1;
                    } else {
                        out.push_str(bs_span);
                    }
                }
            }
            b'|' => {
                out.push_str("\\|");
                i += 1;
            }
            b'\r' => {
                i += 1;
                if bytes.get(i) == Some(&b'\n') {
                    i += 1;
                }
                out.push(' ');
            }
            _ => {
                // `b'\n'`
                i += 1;
                out.push(' ');
            }
        }
        run_start = i;
    }

    if run_start < bytes.len()
        && let Some(tail) = text.get(run_start..)
    {
        out.push_str(tail);
    }
}

/// Escape characters that would break a GitHub-Flavored Markdown table cell.
///
/// - Replaces `\r\n`, `\n`, and `\r` with a single space `" "`.
/// - Escapes `|` as `\|` and doubles any immediately preceding backslashes so
///   literal backslashes before a pipe do not escape the pipe's escape.
pub fn escape_table_cell(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    write_escaped_table_cell(&mut out, text);
    out
}

/// Format a GFM table given a header slice and body rows.
///
/// Ragged rows are padded with empty cells to match the widest row.
/// Returns an empty string when `headers` and `rows` are both empty.
///
/// The output is `rows.len() * widest row` cells and is not limited here, so bound
/// untrusted tables before calling this function.
pub fn format_table<H, R, C>(headers: &[H], rows: &[R]) -> String
where
    H: AsRef<str>,
    R: AsRef<[C]>,
    C: AsRef<str>,
{
    let width = table_width(headers, rows);
    if width == 0 {
        return String::new();
    }

    let estimated =
        (rows.len().saturating_add(2)).saturating_mul(width.saturating_mul(8).saturating_add(2));
    let mut out = String::with_capacity(estimated.min(MAX_TABLE_PREALLOC_BYTES));
    write_table_row(&mut out, headers, width);
    write_separator_row(&mut out, width);
    for row in rows {
        write_table_row(&mut out, row.as_ref(), width);
    }
    out
}

/// Format a GFM table where the first element of `rows` is the header row.
///
/// Returns an empty string when `rows` is empty or every row has zero columns.
pub fn format_table_rows<R, C>(rows: &[R]) -> String
where
    R: AsRef<[C]>,
    C: AsRef<str>,
{
    let Some((first, rest)) = rows.split_first() else {
        return String::new();
    };
    format_table(first.as_ref(), rest)
}

fn table_width<H, R, C>(headers: &[H], rows: &[R]) -> usize
where
    R: AsRef<[C]>,
{
    rows.iter()
        .map(|row| row.as_ref().len())
        .fold(headers.len(), usize::max)
}

/// [`format_table`] for untrusted tables: charges row padding to `budget` first.
///
/// # Errors
///
/// Returns [`crate::Error::TablePaddingLimitExceeded`] when the padding exceeds `budget`.
pub(crate) fn format_table_bounded<H, R, C>(
    headers: &[H],
    rows: &[R],
    budget: &TableBudget,
) -> Result<String>
where
    H: AsRef<str>,
    R: AsRef<[C]>,
    C: AsRef<str>,
{
    let width = table_width(headers, rows);
    let padding = rows
        .iter()
        .map(|row| width.saturating_sub(row.as_ref().len()))
        .fold(width.saturating_sub(headers.len()), usize::saturating_add);
    budget.charge(padding)?;
    Ok(format_table(headers, rows))
}

/// [`format_table_rows`] for untrusted tables: charges row padding to `budget` first.
///
/// # Errors
///
/// Returns [`crate::Error::TablePaddingLimitExceeded`] when the padding exceeds `budget`.
pub(crate) fn format_table_rows_bounded<R, C>(rows: &[R], budget: &TableBudget) -> Result<String>
where
    R: AsRef<[C]>,
    C: AsRef<str>,
{
    let Some((first, rest)) = rows.split_first() else {
        return Ok(String::new());
    };
    format_table_bounded(first.as_ref(), rest, budget)
}

fn write_table_row<C: AsRef<str>>(out: &mut String, cells: &[C], width: usize) {
    out.push('|');
    for col in 0..width {
        out.push(' ');
        if let Some(cell) = cells.get(col) {
            write_escaped_table_cell(out, cell.as_ref());
        }
        out.push_str(" |");
    }
    out.push('\n');
}

fn write_separator_row(out: &mut String, width: usize) {
    out.push('|');
    for _ in 0..width {
        out.push_str(" --- |");
    }
    out.push('\n');
}

/// Escape inline Markdown punctuation so `text` renders literally.
pub fn escape_inline(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for ch in text.chars() {
        if matches!(ch, '\\' | '*' | '_' | '`' | '[' | ']' | '<' | '>' | '~') {
            out.push('\\');
        }
        out.push(ch);
    }
    out
}

/// Escape only what would stop rendered Markdown `text` from working as link text:
/// unbalanced `[` or `]`, and a final backslash that would escape the closing `]`.
///
/// Balanced brackets, existing escapes and code spans are left as they are.
pub(crate) fn escape_link_text(text: &str) -> Cow<'_, str> {
    let bytes = text.as_bytes();
    let mut open = Vec::new();
    let mut unbalanced = Vec::new();
    let mut dangling_backslash = false;
    let mut i = 0;
    while let Some(&byte) = bytes.get(i) {
        let mut next = i + 1;
        match byte {
            b'\\' => {
                dangling_backslash = next == bytes.len();
                next += 1;
            }
            b'`' => next = skip_code_span(bytes, i),
            b'[' => open.push(i),
            b']' if open.pop().is_none() => unbalanced.push(i),
            _ => {}
        }
        i = next;
    }
    unbalanced.append(&mut open);
    if unbalanced.is_empty() && !dangling_backslash {
        return Cow::Borrowed(text);
    }
    unbalanced.sort_unstable();

    let mut out = String::with_capacity(text.len() + unbalanced.len() + 1);
    let mut copied = 0;
    for pos in unbalanced {
        out.push_str(text.get(copied..pos).unwrap_or_default());
        out.push('\\');
        copied = pos;
    }
    out.push_str(text.get(copied..).unwrap_or_default());
    if dangling_backslash {
        out.push('\\');
    }
    Cow::Owned(out)
}

/// Return the index after the code span opened by the backtick run at `start`,
/// or after the run itself when no run of the same length closes it.
fn skip_code_span(bytes: &[u8], start: usize) -> usize {
    let run_len = |from: usize| bytes.iter().skip(from).take_while(|&&b| b == b'`').count();
    let len = run_len(start);
    let mut i = start + len;
    while i < bytes.len() {
        let closing = run_len(i);
        if closing == len {
            return i + closing;
        }
        i += closing.max(1);
    }
    start + len
}

/// Sanitize image alt text by collapsing line breaks and brackets to spaces, and
/// doubling a final backslash so it cannot escape the closing `]`.
pub fn sanitize_alt_text(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    while let Some(ch) = chars.next() {
        match ch {
            '\r' => {
                if chars.peek() == Some(&'\n') {
                    let _ = chars.next();
                }
                out.push(' ');
            }
            '\n' | '[' | ']' => out.push(' '),
            other => out.push(other),
        }
    }
    let trailing_backslashes = out.bytes().rev().take_while(|&b| b == b'\\').count();
    if trailing_backslashes % 2 == 1 {
        out.push('\\');
    }
    out
}

/// Return `true` if `href` uses a safe link scheme (relative URL, `http`, `https`, or `file`).
///
/// Rejects unsafe schemes such as `javascript:` or `vbscript:`, matching MarkItDown's
/// `_CustomMarkdownify` link handling.
pub fn is_allowed_link_scheme(href: &str) -> bool {
    let trimmed = href.trim();
    if trimmed.is_empty() {
        return false;
    }
    // Check for an RFC 3986 scheme before any `/`, `?`, or `#`.
    let prefix = trimmed.split(['/', '?', '#']).next().unwrap_or(trimmed);
    if let Some((scheme, _)) = prefix.split_once(':') {
        let valid_scheme_chars = !scheme.is_empty()
            && scheme
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'+' | b'-' | b'.'));
        if valid_scheme_chars {
            return scheme.eq_ignore_ascii_case("http")
                || scheme.eq_ignore_ascii_case("https")
                || scheme.eq_ignore_ascii_case("file");
        }
    }
    true
}

/// Percent-encode unsafe characters in a Markdown link destination while preserving
/// existing `%HH` escape sequences.
pub fn encode_link_destination(href: &str) -> String {
    let trimmed = href.trim();
    let mut out = String::with_capacity(trimmed.len());
    let bytes = trimmed.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes.get(i) == Some(&b'%') {
            let is_valid_pct = bytes.get(i + 1).is_some_and(u8::is_ascii_hexdigit)
                && bytes.get(i + 2).is_some_and(u8::is_ascii_hexdigit);
            if is_valid_pct && let Some(seq) = trimmed.get(i..i + 3) {
                out.push_str(seq);
                i += 3;
                continue;
            }
        }
        if let Some(rest) = trimmed.get(i..)
            && let Some(ch) = rest.chars().next()
        {
            let mut buf = [0u8; 4];
            let ch_str = ch.encode_utf8(&mut buf);
            if ch == '%' {
                out.push_str("%25");
            } else {
                for encoded in utf8_percent_encode(ch_str, LINK_ENCODE_SET) {
                    out.push_str(encoded);
                }
            }
            i += ch.len_utf8();
            continue;
        }
        break;
    }
    out
}

/// Format a Markdown link `[text](href)` or `[text](href "title")`.
///
/// When `title` is `None` and `text` equals `href` for an `http://`/`https://` URL,
/// returns an autolink `<href>`.
pub fn format_link(text: &str, href: &str, title: Option<&str>) -> String {
    let dest = encode_link_destination(href);
    if dest.is_empty() {
        return text.to_string();
    }
    let clean_title = title.map(str::trim).filter(|t| !t.is_empty());
    if clean_title.is_none()
        && text == dest
        && (dest.starts_with("http://") || dest.starts_with("https://"))
    {
        return format!("<{dest}>");
    }
    let text = escape_link_text(text);
    match clean_title {
        Some(t) => {
            let escaped = t.replace('\\', "\\\\").replace('"', "\\\"");
            format!("[{text}]({dest} \"{escaped}\")")
        }
        None => format!("[{text}]({dest})"),
    }
}

/// Format a Markdown image `![alt](src)` or `![alt](src "title")`.
pub fn format_image(alt: &str, src: &str, title: Option<&str>) -> String {
    let clean_alt = sanitize_alt_text(alt);
    let trimmed_src = src.trim();
    let clean_title = title.map(str::trim).filter(|t| !t.is_empty());
    match clean_title {
        Some(t) => {
            let escaped = t.replace('\\', "\\\\").replace('"', "\\\"");
            format!("![{clean_alt}]({trimmed_src} \"{escaped}\")")
        }
        None => format!("![{clean_alt}]({trimmed_src})"),
    }
}

/// Format raw image bytes as a `data:` URI, truncating the payload when
/// `keep_data_uris` is `false` (matching MarkItDown's `data:<mime>;base64...` convention).
pub fn format_data_uri(mimetype: &str, bytes: &[u8], keep_data_uris: bool) -> String {
    if keep_data_uris {
        let encoded = base64::engine::general_purpose::STANDARD.encode(bytes);
        format!("data:{mimetype};base64,{encoded}")
    } else {
        format!("data:{mimetype};base64...")
    }
}

/// Truncate an existing `data:` URI at its first comma when `keep_data_uris` is `false`.
pub fn truncate_data_uri(uri: &str, keep_data_uris: bool) -> String {
    let trimmed = uri.trim();
    if keep_data_uris {
        return trimmed.to_string();
    }
    if trimmed.len() >= 5
        && trimmed
            .get(..5)
            .is_some_and(|p| p.eq_ignore_ascii_case("data:"))
        && let Some((prefix, _)) = trimmed.split_once(',')
    {
        return format!("{prefix}...");
    }
    trimmed.to_string()
}

/// Format a fenced code block using enough backticks to safely wrap `code`.
pub fn code_fence(code: &str, language: Option<&str>) -> String {
    let max_run = longest_backtick_run(code);
    let fence_len = (max_run + 1).max(3);
    let fence = "`".repeat(fence_len);
    let lang = language
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .unwrap_or("");

    let mut out = String::with_capacity(code.len() + fence_len * 2 + lang.len() + 4);
    out.push_str(&fence);
    out.push_str(lang);
    out.push('\n');
    out.push_str(code);
    if !code.is_empty() && !code.ends_with('\n') {
        out.push('\n');
    }
    out.push_str(&fence);
    out
}

/// Format an inline code span, selecting a backtick delimiter longer than any
/// backtick run inside `code`.
pub fn inline_code(code: &str) -> String {
    let delim_len = longest_backtick_run(code) + 1;
    let delim = "`".repeat(delim_len);
    let needs_pad = code.starts_with('`')
        || code.ends_with('`')
        || (code.starts_with(' ') && code.ends_with(' ') && !code.trim().is_empty());
    if needs_pad {
        format!("{delim} {code} {delim}")
    } else {
        format!("{delim}{code}{delim}")
    }
}

/// Format `text` as a Markdown blockquote (`> ` prefixed on every non-empty line).
pub fn blockquote(text: &str) -> String {
    let normalized = text.replace("\r\n", "\n").replace('\r', "\n");
    let mut out = String::with_capacity(normalized.len() + 16);
    for (idx, line) in normalized.split('\n').enumerate() {
        if idx > 0 {
            out.push('\n');
        }
        let trimmed = line.trim_end();
        if trimmed.is_empty() {
            out.push('>');
        } else {
            out.push_str("> ");
            out.push_str(trimmed);
        }
    }
    out
}

/// Format a single list item at nesting `depth` (0 = top level), aligning
/// continuation lines under the item's text.
pub fn list_item(depth: usize, marker: ListMarker, text: &str) -> String {
    let indent = "  ".repeat(depth);
    let mut prefix = String::with_capacity(indent.len() + 10);
    prefix.push_str(&indent);
    match marker {
        ListMarker::Unordered => prefix.push_str("* "),
        ListMarker::Ordered(n) => {
            let _ = write!(prefix, "{n}. ");
        }
        ListMarker::Task { checked } => {
            if checked {
                prefix.push_str("* [x] ");
            } else {
                prefix.push_str("* [ ] ");
            }
        }
    }

    let normalized = text.replace("\r\n", "\n").replace('\r', "\n");
    let continuation_indent = " ".repeat(prefix.len());
    let mut out = String::with_capacity(prefix.len() + normalized.len());
    for (idx, line) in normalized.split('\n').enumerate() {
        if idx == 0 {
            out.push_str(&prefix);
            out.push_str(line.trim_end());
        } else {
            out.push('\n');
            let trimmed = line.trim_end();
            if !trimmed.is_empty() {
                out.push_str(&continuation_indent);
                out.push_str(trimmed);
            }
        }
    }
    out
}

/// Normalize Markdown output in place, matching [`normalize_output`].
///
/// Performs a fast read-only scan first and returns immediately with zero
/// allocation or copying when `text` is already normalized.
pub fn normalize_output_in_place(text: &mut String) {
    if is_already_normalized(text) {
        return;
    }
    *text = normalize_output(text);
}

fn is_already_normalized(input: &str) -> bool {
    let mut consecutive_newlines = 0usize;
    for (idx, raw_line) in input.split('\n').enumerate() {
        if idx > 0 {
            consecutive_newlines += 1;
            if consecutive_newlines > 2 {
                return false;
            }
        }
        if raw_line.ends_with('\r') {
            return false;
        }
        let trimmed = raw_line.trim_end();
        if trimmed.len() != raw_line.len() {
            return false;
        }
        if !trimmed.is_empty() {
            consecutive_newlines = 0;
        }
    }
    true
}

/// Normalize Markdown output matching Microsoft MarkItDown `v0.1.10`'s global post-processing:
///
/// 1. Converts `\r\n` line endings to `\n`.
/// 2. Trims trailing whitespace from every line.
/// 3. Collapses runs of three or more consecutive newlines (`\n{3,}`) into `\n\n`.
pub fn normalize_output(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut consecutive_newlines = 0usize;

    for (idx, raw_line) in input.split('\n').enumerate() {
        if idx > 0 {
            consecutive_newlines += 1;
            if consecutive_newlines <= 2 {
                out.push('\n');
            }
        }
        let line = raw_line.strip_suffix('\r').unwrap_or(raw_line).trim_end();
        if !line.is_empty() {
            consecutive_newlines = 0;
            out.push_str(line);
        }
    }

    out
}

fn collapse_inline_newlines(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    while let Some(ch) = chars.next() {
        if ch == '\r' {
            if chars.peek() == Some(&'\n') {
                let _ = chars.next();
            }
            out.push(' ');
        } else if ch == '\n' {
            out.push(' ');
        } else {
            out.push(ch);
        }
    }
    out
}

fn longest_backtick_run(text: &str) -> usize {
    let mut max_run = 0usize;
    let mut current = 0usize;
    for b in text.bytes() {
        if b == b'`' {
            current += 1;
            max_run = max_run.max(current);
        } else {
            current = 0;
        }
    }
    max_run
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn heading_clamps_level_and_flattens_newlines() {
        assert_eq!(heading(0, "Title"), "# Title");
        assert_eq!(heading(2, "Sub\nTitle"), "## Sub Title");
        assert_eq!(heading(9, "Deep"), "###### Deep");
        assert_eq!(heading(1, "   "), "");
    }

    #[test]
    fn escape_table_cell_handles_pipes_backslashes_and_newlines() {
        assert_eq!(escape_table_cell("a|b"), "a\\|b");
        assert_eq!(escape_table_cell("a\\|b"), "a\\\\\\|b");
        assert_eq!(escape_table_cell("a\r\nb\nc\rd"), "a b c d");
        assert_eq!(escape_table_cell("trailing\\"), "trailing\\");
    }

    #[test]
    fn ragged_table_padding_is_budgeted_across_tables() {
        let wide = vec![String::new(); 3_000];
        let mut rows = vec![wide];
        rows.resize(2_000, vec![String::new()]);
        let budget = TableBudget::default();
        // One table of about 6M padding cells fits, a second one does not.
        assert!(format_table_rows_bounded(&rows, &budget).is_ok());
        for _ in 0..2 {
            assert!(matches!(
                format_table_rows_bounded(&rows, &budget),
                Err(crate::Error::TablePaddingLimitExceeded { .. })
            ));
        }
        // Real cells are not charged.
        let square = vec![vec!["x"; 10]; 10];
        let fresh = TableBudget::default();
        assert_eq!(
            format_table_rows_bounded(&square, &fresh).unwrap(),
            format_table_rows(&square)
        );
        fresh.charge(8 * 1024 * 1024).unwrap();
        assert!(fresh.charge(1).is_err());
    }

    #[test]
    fn format_table_pads_ragged_rows() {
        let rows = vec![vec!["Name", "Age"], vec!["Alice"], vec!["Bob", "30", "NY"]];
        assert_eq!(
            format_table_rows(&rows),
            "| Name | Age |  |\n| --- | --- | --- |\n| Alice |  |  |\n| Bob | 30 | NY |\n"
        );
    }

    #[test]
    fn code_fence_expands_for_inner_backticks() {
        let inner = "use ```rust\nfn main() {}\n```";
        assert_eq!(
            code_fence(inner, Some("md")),
            "````md\nuse ```rust\nfn main() {}\n```\n````"
        );
    }

    #[test]
    fn inline_code_wraps_backticks_safely() {
        assert_eq!(inline_code("foo"), "`foo`");
        assert_eq!(inline_code("`foo`"), "`` `foo` ``");
    }

    #[test]
    fn links_and_schemes_match_markitdown_rules() {
        assert!(is_allowed_link_scheme("https://example.com"));
        assert!(is_allowed_link_scheme("/relative/path"));
        assert!(!is_allowed_link_scheme("javascript:alert(1)"));
        assert_eq!(
            format_link(
                "Click",
                "https://example.com/a b%20c(1)",
                Some("My \"Title\"")
            ),
            "[Click](https://example.com/a%20b%20c%281%29 \"My \\\"Title\\\"\")"
        );
        assert_eq!(
            format_link("https://example.com", "https://example.com", None),
            "<https://example.com>"
        );
    }

    #[test]
    fn link_and_alt_text_cannot_close_or_reopen_their_brackets() {
        for (text, expected) in [
            ("a]b", r"a\]b"),
            ("[a", r"\[a"),
            ("][", r"\]\["),
            (r"C:\", r"C:\\"),
            (r"a\]b", r"a\]b"),
            ("[[1]]", "[[1]]"),
            ("`]` `` ` ] ``", "`]` `` ` ] ``"),
            ("` ]", r"` \]"),
            ("![x](y.png)", "![x](y.png)"),
        ] {
            assert_eq!(escape_link_text(text), expected, "input {text:?}");
        }
        assert_eq!(format_link("é]", "u", None), r"[é\]](u)");
        assert_eq!(format_image(r"a\", "u", None), r"![a\\](u)");
        assert_eq!(format_image(r"a\\", "u", None), r"![a\\](u)");
    }

    #[test]
    fn data_uri_formatting_and_truncation() {
        assert_eq!(
            format_data_uri("image/png", b"hi", false),
            "data:image/png;base64..."
        );
        assert_eq!(
            format_data_uri("image/png", b"hi", true),
            "data:image/png;base64,aGk="
        );
        assert_eq!(
            truncate_data_uri("data:image/png;base64,AAAA", false),
            "data:image/png;base64..."
        );
        assert_eq!(
            truncate_data_uri("data:image/png;base64,AAAA", true),
            "data:image/png;base64,AAAA"
        );
    }

    #[test]
    fn nested_list_and_blockquote() {
        assert_eq!(
            list_item(1, ListMarker::Ordered(2), "first\nsecond"),
            "  2. first\n     second"
        );
        assert_eq!(
            list_item(0, ListMarker::Task { checked: true }, "done"),
            "* [x] done"
        );
        assert_eq!(blockquote("line 1\n\nline 2"), "> line 1\n>\n> line 2");
    }

    #[test]
    fn normalize_output_matches_markitdown_postprocessing() {
        assert_eq!(
            normalize_output("Hello   \r\n\r\n\r\nWorld\t\r\n"),
            "Hello\n\nWorld\n"
        );
        assert_eq!(normalize_output("hello world"), "hello world");
        assert_eq!(
            normalize_output("| Name | Age |\n| --- | --- |\n| Alice | 30 |\n"),
            "| Name | Age |\n| --- | --- |\n| Alice | 30 |\n"
        );

        let mut already_clean = "| Name | Age |\n| --- | --- |\n| Alice | 30 |\n".to_string();
        let ptr_before = already_clean.as_ptr();
        normalize_output_in_place(&mut already_clean);
        assert_eq!(already_clean.as_ptr(), ptr_before);

        let mut dirty = "Hello   \r\n\r\n\r\nWorld\t\r\n".to_string();
        normalize_output_in_place(&mut dirty);
        assert_eq!(dirty, "Hello\n\nWorld\n");
    }

    #[test]
    fn markdown_writer_builds_consistent_document() {
        let mut w = MarkdownWriter::new();
        w.push_heading(1, "Report");
        w.push_paragraph("Intro text.");
        w.push_list_item(0, ListMarker::Unordered, "Item A");
        w.push_list_item(1, ListMarker::Unordered, "Subitem");
        w.push_blockquote("Note");
        w.push_code_block("let x = 1;", Some("rust"));
        assert_eq!(
            w.finish(),
            "# Report\n\nIntro text.\n* Item A\n  * Subitem\n\n> Note\n\n```rust\nlet x = 1;\n```\n"
        );
    }
}
