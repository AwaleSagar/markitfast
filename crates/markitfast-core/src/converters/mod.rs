//! Built-in converters. The port order is in docs/PLAN.md, phase 3.

mod csv;
mod plain_text;

pub use self::csv::CsvConverter;
pub use plain_text::PlainTextConverter;

/// Escape characters that would break a Markdown table cell.
pub(crate) fn escape_cell(s: &str) -> String {
    s.replace('|', "\\|").replace(['\r', '\n'], " ")
}
