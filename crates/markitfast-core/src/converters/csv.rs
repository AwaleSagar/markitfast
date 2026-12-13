//! CSV-to-Markdown table converter matching MarkItDown's `CsvConverter`.

use super::{decode_text, escape_cell};
use crate::{ConversionOptions, Converter, DocumentConverterResult, Result, StreamInfo};

// A wide header followed by short records can produce quadratic output.
const MAX_CELLS: usize = 8 * 1024 * 1024;

fn cell_limit() -> crate::Error {
    crate::Error::TableCellLimitExceeded { limit: MAX_CELLS }
}

/// CSV to a GitHub-Flavored Markdown table, matching MarkItDown's `CsvConverter`.
pub struct CsvConverter;

impl Converter for CsvConverter {
    fn accepts(&self, info: &StreamInfo) -> bool {
        info.extension.as_deref() == Some(".csv")
            || info
                .mimetype_essence()
                .is_some_and(|mime| mime == "text/csv" || mime == "application/csv")
    }

    fn convert(
        &self,
        bytes: &[u8],
        info: &StreamInfo,
        _options: &ConversionOptions,
    ) -> Result<DocumentConverterResult> {
        if bytes.is_empty() {
            return Ok(DocumentConverterResult::new(""));
        }

        let text = decode_text(bytes, info.charset.as_deref())?;
        if text.is_empty() {
            return Ok(DocumentConverterResult::new(""));
        }

        if let Some(markdown) = render_simple_table(&text) {
            return Ok(DocumentConverterResult::new(without_final_newline(
                markdown,
            )));
        }

        let mut rows = parse_csv_rows(&text)?;
        trim_outer_blank_rows(&mut rows);

        if rows.is_empty() {
            return Ok(DocumentConverterResult::new(""));
        }

        let width = rows.iter().map(Vec::len).max().unwrap_or(0);
        if width == 0 {
            return Ok(DocumentConverterResult::new(""));
        }

        if width.saturating_mul(rows.len()) > MAX_CELLS {
            return Err(cell_limit());
        }

        let mut out = String::with_capacity(text.len().saturating_add(rows.len() * 8));
        for (row_idx, row) in rows.iter().enumerate() {
            out.push('|');
            for col in 0..width {
                out.push(' ');
                if let Some(cell) = row.get(col) {
                    out.push_str(&escape_cell(cell));
                }
                out.push_str(" |");
            }
            out.push('\n');
            if row_idx == 0 {
                out.push('|');
                for _ in 0..width {
                    out.push_str(" --- |");
                }
                out.push('\n');
            }
        }

        Ok(DocumentConverterResult::new(without_final_newline(out)))
    }
}

/// MarkItDown joins table rows with `\n`, so the table ends without a line break.
fn without_final_newline(mut table: String) -> String {
    if table.ends_with('\n') {
        table.pop();
    }
    table
}

/// Write rectangular CSV directly from borrowed fields. Leave embedded delimiters,
/// escaped quotes, blank records, bare CR, pipes and padding to the general parser.
fn render_simple_table(text: &str) -> Option<String> {
    if text.contains('|') {
        return None;
    }
    let has_quotes = text.contains('"');
    let mut out = String::with_capacity(text.len());
    let mut width = 0;
    let mut remaining = MAX_CELLS;
    for (index, row) in text.lines().enumerate() {
        if row.is_empty() || row.contains('\r') {
            return None;
        }
        let mut columns = 0;
        out.push('|');
        for field in row.split(',') {
            remaining = remaining.checked_sub(1)?;
            // A split inside a quoted field leaves an unmatched quote. Discard
            // the tentative output and reparse the full input in that case.
            let cell = if has_quotes {
                let value = match field.strip_prefix('"') {
                    Some(rest) => rest.strip_suffix('"')?,
                    None => field,
                };
                if value.contains('"') {
                    return None;
                }
                value
            } else {
                field
            };
            out.push(' ');
            out.push_str(cell);
            out.push_str(" |");
            columns += 1;
        }
        out.push('\n');
        if index == 0 {
            width = columns;
            out.push('|');
            for _ in 0..width {
                out.push_str(" --- |");
            }
            out.push('\n');
        } else if columns != width {
            return None;
        }
    }
    Some(out)
}

/// Parse RFC 4180 CSV supporting `\n`, `\r\n`, and standalone `\r` record separators,
/// quoted multi-line cells, and explicit empty rows (`Vec::new()`) for blank lines
/// (matching Python's `csv.reader` with `newline=""`).
fn parse_csv_rows(input: &str) -> Result<Vec<Vec<String>>> {
    let mut remaining = MAX_CELLS;
    let mut rows: Vec<Vec<String>> = Vec::new();
    let mut row: Vec<String> = Vec::new();
    let mut field = String::new();
    let mut in_quotes = false;
    let mut field_started = false;

    let mut chars = input.chars().peekable();
    while let Some(ch) = chars.next() {
        if in_quotes {
            if ch == '"' {
                if chars.peek() == Some(&'"') {
                    let _ = chars.next();
                    field.push('"');
                } else {
                    in_quotes = false;
                }
            } else {
                field.push(ch);
            }
            continue;
        }

        // Charge blank rows too. Delimiters inside quoted data never reach here.
        if matches!(ch, ',' | '\r' | '\n') {
            remaining = remaining.checked_sub(1).ok_or_else(cell_limit)?;
        }
        match ch {
            '"' if !field_started => {
                in_quotes = true;
                field_started = true;
            }
            ',' => {
                row.push(std::mem::take(&mut field));
                field_started = false;
            }
            '\r' => {
                if chars.peek() == Some(&'\n') {
                    let _ = chars.next();
                }
                finish_row(&mut rows, &mut row, &mut field, field_started);
                field_started = false;
            }
            '\n' => {
                finish_row(&mut rows, &mut row, &mut field, field_started);
                field_started = false;
            }
            other => {
                field.push(other);
                field_started = true;
            }
        }
    }

    // Flush any trailing record without a final newline.
    if field_started || !row.is_empty() {
        if remaining == 0 {
            return Err(cell_limit());
        }
        row.push(field);
        rows.push(row);
    }

    Ok(rows)
}

fn finish_row(
    rows: &mut Vec<Vec<String>>,
    row: &mut Vec<String>,
    field: &mut String,
    field_started: bool,
) {
    if !field_started && row.is_empty() {
        // Blank line produces an empty row `[]` matching Python's `csv.reader`.
        rows.push(Vec::new());
    } else {
        row.push(std::mem::take(field));
        rows.push(std::mem::take(row));
    }
}

/// Trim empty rows at the start, immediately after the header row, and at the end
/// in O(n) time while preserving empty rows in the middle of the body.
fn trim_outer_blank_rows(rows: &mut Vec<Vec<String>>) {
    let mut start = 0;
    while rows.get(start).is_some_and(Vec::is_empty) {
        start += 1;
    }
    if start == rows.len() {
        rows.clear();
        return;
    }

    let header_idx = start;
    let mut body_start = header_idx + 1;
    while rows.get(body_start).is_some_and(Vec::is_empty) {
        body_start += 1;
    }

    let mut end = rows.len();
    while end > body_start && rows.get(end - 1).is_some_and(Vec::is_empty) {
        end -= 1;
    }

    rows.truncate(end);
    if body_start > header_idx + 1 {
        rows.drain(header_idx + 1..body_start);
    }
    if header_idx > 0 {
        rows.drain(..header_idx);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_quadratic_padding_before_rendering() {
        let input = format!("{}\n{}", ",".repeat(4096), "x\n".repeat(4096));
        let error = crate::MarkItFast::new()
            .convert_bytes(input.as_bytes(), &StreamInfo::with_extension("csv"))
            .unwrap_err();
        assert!(matches!(error, crate::Error::TableCellLimitExceeded { .. }));
        assert!(error.is_resource_limit());
    }

    #[test]
    fn simple_table_preserves_empty_cells_and_unicode_and_defers_special_cases() {
        assert_eq!(
            render_simple_table("a,b,c\r\n,東京,\r\n,Å,").as_deref(),
            Some("| a | b | c |\n| --- | --- | --- |\n|  | 東京 |  |\n|  | Å |  |\n")
        );
        assert_eq!(
            render_simple_table("a,b\n\"\",\"London\"\n").as_deref(),
            Some("| a | b |\n| --- | --- |\n|  | London |\n")
        );
        for input in [
            "\"x\"\"y\"",
            "\"a\nb\"",
            "a,b\nx",
            "a,b\n\nc,d",
            "x\ry",
            "a|b",
            "\"x,y\"",
        ] {
            assert_eq!(render_simple_table(input), None);
        }
    }

    #[test]
    fn accepts_csv_extension_and_mimetypes() {
        assert!(CsvConverter.accepts(&StreamInfo::with_extension("csv")));
        assert!(CsvConverter.accepts(&StreamInfo::with_mimetype("text/csv")));
        assert!(CsvConverter.accepts(&StreamInfo::with_mimetype("application/csv")));
        assert!(!CsvConverter.accepts(&StreamInfo::with_extension("txt")));
    }

    #[test]
    fn handles_cr_lf_crlf_and_quoted_line_breaks() {
        let opts = ConversionOptions::default();
        for sep in ["\n", "\r\n", "\r"] {
            let input = format!("name,notes{sep}Alice,\"first{sep}second\"{sep}Bob,plain{sep}");
            let out = CsvConverter
                .convert(input.as_bytes(), &StreamInfo::with_extension("csv"), &opts)
                .unwrap();
            assert_eq!(
                out.markdown,
                "| name | notes |\n| --- | --- |\n| Alice | first second |\n| Bob | plain |"
            );
        }
    }

    #[test]
    fn strips_bom_trims_outer_blanks_and_keeps_internal_blank_rows() {
        let opts = ConversionOptions::default();
        let data = b"\xEF\xBB\xBF\n\nname,age\n\nAlice,30\n\nBob,40,Seattle\n\n";
        let out = CsvConverter
            .convert(data, &StreamInfo::with_extension("csv"), &opts)
            .unwrap();
        assert_eq!(
            out.markdown,
            "| name | age |  |\n\
             | --- | --- | --- |\n\
             | Alice | 30 |  |\n\
             |  |  |  |\n\
             | Bob | 40 | Seattle |"
        );
    }

    #[test]
    fn escapes_pipes_with_preceding_backslashes_and_handles_empty() {
        let opts = ConversionOptions::default();
        let data = b"a,b\n\"left\\|right\",\"left\\\\|right\"\n";
        let out = CsvConverter
            .convert(data, &StreamInfo::with_extension("csv"), &opts)
            .unwrap();
        assert_eq!(
            out.markdown,
            "| a | b |\n| --- | --- |\n| left\\\\\\|right | left\\\\\\\\\\|right |"
        );

        let all_blank = CsvConverter
            .convert(b"\n\n\n", &StreamInfo::with_extension("csv"), &opts)
            .unwrap();
        assert_eq!(all_blank.markdown, "");

        let bad_charset = StreamInfo {
            extension: Some(".csv".into()),
            charset: Some("no-such-encoding".into()),
            ..Default::default()
        };
        assert!(
            CsvConverter
                .convert(b"a,b\n1,2\n", &bad_charset, &opts)
                .is_err()
        );
    }
}
