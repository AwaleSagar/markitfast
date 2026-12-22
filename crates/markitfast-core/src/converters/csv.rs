//! CSV-to-Markdown table converter matching MarkItDown's `CsvConverter`.

use super::decode_text;
use crate::markdown::write_escaped_table_cell;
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
        let text = text.trim_start_matches('\u{feff}');
        if text.is_empty() {
            return Ok(DocumentConverterResult::new(""));
        }

        if let Some(markdown) = render_simple_table(text) {
            return Ok(DocumentConverterResult::new(without_final_newline(
                markdown,
            )));
        }

        let markdown = render_general_csv(text)?;
        Ok(DocumentConverterResult::new(without_final_newline(
            markdown,
        )))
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

/// Metadata computed in a zero-allocation first pass over general RFC 4180 CSV.
struct CsvScanMeta {
    header_row: usize,
    first_body_row: Option<usize>,
    last_non_empty_row: usize,
    width: usize,
    effective_rows: usize,
}

/// First pass: scan RFC 4180 CSV bytes to enforce `MAX_CELLS`, determine table
/// width, and locate outer blank rows to trim — with zero heap allocations.
fn scan_csv_meta(input: &str) -> Result<Option<CsvScanMeta>> {
    let bytes = input.as_bytes();
    let mut remaining = MAX_CELLS;
    let mut in_quotes = false;
    let mut field_started = false;
    let mut cols: usize = 0;
    let mut row_idx: usize = 0;

    let mut header_row: Option<usize> = None;
    let mut first_body_row: Option<usize> = None;
    let mut last_non_empty_row: usize = 0;
    let mut max_width: usize = 0;

    let mut record_row = |row_cols: usize, idx: usize| {
        if row_cols > 0 {
            max_width = max_width.max(row_cols);
            if header_row.is_none() {
                header_row = Some(idx);
            } else if first_body_row.is_none() {
                first_body_row = Some(idx);
            }
            last_non_empty_row = idx;
        }
    };

    let mut i = 0usize;
    while let Some(&b) = bytes.get(i) {
        i += 1;
        if in_quotes {
            if b == b'"' {
                if bytes.get(i) == Some(&b'"') {
                    i += 1;
                } else {
                    in_quotes = false;
                }
            }
            continue;
        }

        if matches!(b, b',' | b'\r' | b'\n') {
            remaining = remaining.checked_sub(1).ok_or_else(cell_limit)?;
        }
        match b {
            b'"' if !field_started => {
                in_quotes = true;
                field_started = true;
            }
            b',' => {
                cols += 1;
                field_started = false;
            }
            b'\r' => {
                if bytes.get(i) == Some(&b'\n') {
                    i += 1;
                }
                let row_cols = if !field_started && cols == 0 {
                    0
                } else {
                    cols + 1
                };
                record_row(row_cols, row_idx);
                row_idx += 1;
                cols = 0;
                field_started = false;
            }
            b'\n' => {
                let row_cols = if !field_started && cols == 0 {
                    0
                } else {
                    cols + 1
                };
                record_row(row_cols, row_idx);
                row_idx += 1;
                cols = 0;
                field_started = false;
            }
            _ => {
                field_started = true;
            }
        }
    }

    if field_started || cols > 0 {
        if remaining == 0 {
            return Err(cell_limit());
        }
        record_row(cols + 1, row_idx);
    }

    let Some(header) = header_row else {
        return Ok(None);
    };
    if max_width == 0 {
        return Ok(None);
    }
    let effective_rows = match first_body_row {
        Some(body_start) => {
            1usize.saturating_add(last_non_empty_row.saturating_sub(body_start) + 1)
        }
        None => 1,
    };
    if max_width.saturating_mul(effective_rows) > MAX_CELLS {
        return Err(cell_limit());
    }

    Ok(Some(CsvScanMeta {
        header_row: header,
        first_body_row,
        last_non_empty_row,
        width: max_width,
        effective_rows,
    }))
}

/// Two-pass streaming RFC 4180 CSV renderer supporting `\n`, `\r\n`, and standalone `\r`
/// record separators, quoted multi-line cells, escaped quotes, and blank-row trimming
/// without allocating intermediate `Vec<Vec<String>>` or per-cell `String`s.
fn render_general_csv(input: &str) -> Result<String> {
    let Some(meta) = scan_csv_meta(input)? else {
        return Ok(String::new());
    };

    let mut out = String::with_capacity(
        input
            .len()
            .saturating_add(meta.effective_rows.saturating_mul(8)),
    );
    let mut field_buf = String::new();
    let bytes = input.as_bytes();

    let mut row_idx: usize = 0;
    let mut cols: usize = 0;
    let mut in_quotes = false;
    let mut field_started = false;
    let mut use_buf = false;
    let mut field_start: usize = 0;
    let mut field_end: usize = 0;
    let mut row_open = false;

    let keep_row = |idx: usize| -> bool {
        if idx == meta.header_row {
            return true;
        }
        meta.first_body_row
            .is_some_and(|body_start| idx >= body_start && idx <= meta.last_non_empty_row)
    };

    let flush_field = |out: &mut String,
                       field_buf: &mut String,
                       use_buf: bool,
                       start: usize,
                       end: usize,
                       row_open: &mut bool| {
        if !*row_open {
            out.push('|');
            *row_open = true;
        }
        out.push(' ');
        if use_buf {
            write_escaped_table_cell(out, field_buf);
            field_buf.clear();
        } else if let Some(slice) = input.get(start..end) {
            write_escaped_table_cell(out, slice);
        }
        out.push_str(" |");
    };

    let finish_rendered_row =
        |out: &mut String, rendered_cols: usize, idx: usize, row_open: &mut bool| {
            if !*row_open {
                out.push('|');
            }
            for _ in rendered_cols..meta.width {
                out.push_str("  |");
            }
            out.push('\n');
            *row_open = false;
            if idx == meta.header_row {
                out.push('|');
                for _ in 0..meta.width {
                    out.push_str(" --- |");
                }
                out.push('\n');
            }
        };

    let mut i = 0usize;
    while let Some(&b) = bytes.get(i) {
        let keep = keep_row(row_idx);
        if in_quotes {
            if b == b'"' {
                if bytes.get(i + 1) == Some(&b'"') {
                    if keep {
                        if !use_buf {
                            field_buf.clear();
                            if let Some(prefix) = input.get(field_start..i) {
                                field_buf.push_str(prefix);
                            }
                            use_buf = true;
                        }
                        field_buf.push('"');
                    }
                    i += 2;
                    continue;
                }
                in_quotes = false;
                if keep && !use_buf {
                    field_end = i;
                }
                i += 1;
                continue;
            }
            if keep && use_buf {
                // Copy a whole run of non-quote bytes at once (valid UTF-8 boundaries).
                let run_start = i;
                while bytes.get(i).is_some_and(|&c| c != b'"') {
                    i += 1;
                }
                if let Some(span) = input.get(run_start..i) {
                    field_buf.push_str(span);
                }
                continue;
            }
            i += 1;
            continue;
        }

        match b {
            b'"' if !field_started => {
                in_quotes = true;
                field_started = true;
                use_buf = false;
                field_start = i + 1;
                field_end = i + 1;
                i += 1;
            }
            b',' => {
                if keep {
                    flush_field(
                        &mut out,
                        &mut field_buf,
                        use_buf,
                        field_start,
                        field_end,
                        &mut row_open,
                    );
                }
                cols += 1;
                field_started = false;
                use_buf = false;
                field_start = i + 1;
                field_end = i + 1;
                i += 1;
            }
            b'\r' | b'\n' => {
                let next_i = if b == b'\r' && bytes.get(i + 1) == Some(&b'\n') {
                    i + 2
                } else {
                    i + 1
                };
                if keep {
                    let rendered_cols = if !field_started && cols == 0 {
                        0
                    } else {
                        flush_field(
                            &mut out,
                            &mut field_buf,
                            use_buf,
                            field_start,
                            field_end,
                            &mut row_open,
                        );
                        cols + 1
                    };
                    finish_rendered_row(&mut out, rendered_cols, row_idx, &mut row_open);
                }
                row_idx += 1;
                if row_idx > meta.last_non_empty_row {
                    return Ok(out);
                }
                cols = 0;
                field_started = false;
                use_buf = false;
                field_start = next_i;
                field_end = next_i;
                i = next_i;
            }
            _ => {
                if keep {
                    if !field_started {
                        field_start = i;
                        use_buf = false;
                    } else if field_end != i && !use_buf {
                        // Trailing characters after a closing quote (e.g. `"a"b`): switch to `field_buf`.
                        field_buf.clear();
                        if let Some(prefix) = input.get(field_start..field_end) {
                            field_buf.push_str(prefix);
                        }
                        use_buf = true;
                    }
                    let run_start = i;
                    while bytes
                        .get(i)
                        .is_some_and(|&c| !matches!(c, b',' | b'\r' | b'\n'))
                    {
                        i += 1;
                    }
                    if use_buf {
                        if let Some(span) = input.get(run_start..i) {
                            field_buf.push_str(span);
                        }
                    } else {
                        field_end = i;
                    }
                } else {
                    i += 1;
                }
                field_started = true;
            }
        }
    }

    if (field_started || cols > 0) && keep_row(row_idx) {
        if in_quotes && !use_buf {
            field_end = bytes.len();
        }
        flush_field(
            &mut out,
            &mut field_buf,
            use_buf,
            field_start,
            field_end,
            &mut row_open,
        );
        finish_rendered_row(&mut out, cols + 1, row_idx, &mut row_open);
    }

    Ok(out)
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

        let complex = "h1,h2\n\"a\"\"b\",\"c|d\"\n\"東京\"tail,\"unclosed";
        let out = CsvConverter
            .convert(
                complex.as_bytes(),
                &StreamInfo::with_extension("csv"),
                &opts,
            )
            .unwrap();
        assert_eq!(
            out.markdown,
            "| h1 | h2 |\n| --- | --- |\n| a\"b | c\\|d |\n| 東京tail | unclosed |"
        );
    }
}
