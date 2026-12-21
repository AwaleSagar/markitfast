//! Spreadsheet converters for `.xlsx`, `.xlsm`, `.xlsb`, `.ods`, and legacy BIFF `.xls`.
//!
//! ZIP-based spreadsheets are pre-validated through [`crate::archive::open_zip_archive`]
//! before passing bytes to `calamine` so decompression bombs, oversized sheets,
//! disallowed codecs, and nesting limits fail deterministically with terminal resource errors.

use std::fmt::Write as _;
use std::io::Cursor;

use calamine::{Data, Ods, Range, Reader, Xls, Xlsb, Xlsx, open_workbook_auto_from_rs};

use crate::archive::open_zip_archive;
use crate::limits::ConversionContext;
use crate::markdown;
use crate::{ConversionOptions, Converter, DocumentConverterResult, Error, Result, StreamInfo};

/// Extensions handled by [`XlsxConverter`] (ZIP-backed modern spreadsheets).
const XLSX_EXTENSIONS: &[&str] = &[".xlsx", ".xlsm", ".xlsb", ".ods"];

/// MIME types handled by [`XlsxConverter`].
const XLSX_MIMETYPES: &[&str] = &[
    "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet",
    "application/vnd.ms-excel.sheet.macroenabled.12",
    "application/vnd.ms-excel.sheet.binary.macroenabled.12",
    "application/vnd.oasis.opendocument.spreadsheet",
];

/// MIME types handled by [`XlsConverter`].
const XLS_MIMETYPES: &[&str] = &[
    "application/vnd.ms-excel",
    "application/excel",
    "application/x-excel",
    "application/x-msexcel",
];

/// Maximum fraction digits inferred for a numeric column to match pandas/MarkItDown display.
const MAX_INFERRED_DECIMALS: usize = 6;

/// Interval (in rows) between periodic timeout checks while rendering large sheets.
const TIMEOUT_CHECK_ROW_INTERVAL: usize = 1024;

/// Converter for modern spreadsheets (`.xlsx`, `.xlsm`, `.xlsb`, `.ods`).
///
/// Matches MarkItDown's `XlsxConverter` output (`## <SheetName>` followed by a GFM table
/// per worksheet) while validating archive safety limits before parsing with `calamine`.
pub struct XlsxConverter;

/// Converter for legacy binary Excel spreadsheets (`.xls`, BIFF5/BIFF8).
///
/// Matches MarkItDown's `XlsConverter` output (`## <SheetName>` followed by a GFM table
/// per worksheet) in pure Rust via `calamine`.
pub struct XlsConverter;

impl Converter for XlsxConverter {
    fn accepts(&self, info: &StreamInfo) -> bool {
        if let Some(ext) = info.extension.as_deref()
            && XLSX_EXTENSIONS.iter().any(|e| ext.eq_ignore_ascii_case(e))
        {
            return true;
        }
        if let Some(mime) = info.mimetype_essence() {
            let lower = mime.to_ascii_lowercase();
            if XLSX_MIMETYPES
                .iter()
                .any(|prefix| lower.starts_with(prefix))
            {
                return true;
            }
        }
        false
    }

    fn convert(
        &self,
        bytes: &[u8],
        info: &StreamInfo,
        options: &ConversionOptions,
    ) -> Result<DocumentConverterResult> {
        let tracker = crate::ResourceTracker::from_options(options);
        let ctx = ConversionContext::new(options, &tracker, None);
        self.convert_with_context(bytes, info, &ctx)
    }

    fn convert_with_context(
        &self,
        bytes: &[u8],
        info: &StreamInfo,
        ctx: &ConversionContext<'_>,
    ) -> Result<DocumentConverterResult> {
        ctx.check_timeout()?;
        if bytes.is_empty() {
            return Err(Error::Conversion("empty spreadsheet input".into()));
        }

        // Validate every ZIP entry against ArchiveLimits/ResourceTracker BEFORE calamine
        // decompresses any worksheet or sharedStrings XML.
        validate_zip_spreadsheet(bytes, ctx)?;

        let ext = info.extension.as_deref();
        let mime = info.mimetype_essence();

        let markdown = if ext == Some(".xlsb")
            || mime == Some("application/vnd.ms-excel.sheet.binary.macroenabled.12")
        {
            let mut wb: Xlsb<Cursor<&[u8]>> = Xlsb::new(Cursor::new(bytes))
                .map_err(|e| Error::Conversion(format!("invalid xlsb workbook: {e}")))?;
            render_workbook(&mut wb, ctx)?
        } else if ext == Some(".ods")
            || mime == Some("application/vnd.oasis.opendocument.spreadsheet")
        {
            let mut wb: Ods<Cursor<&[u8]>> = Ods::new(Cursor::new(bytes))
                .map_err(|e| Error::Conversion(format!("invalid ods workbook: {e}")))?;
            render_workbook(&mut wb, ctx)?
        } else if matches!(ext, Some(".xlsx" | ".xlsm"))
            || matches!(
                mime,
                Some(
                    "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet"
                        | "application/vnd.ms-excel.sheet.macroenabled.12"
                )
            )
        {
            let mut wb: Xlsx<Cursor<&[u8]>> = Xlsx::new(Cursor::new(bytes))
                .map_err(|e| Error::Conversion(format!("invalid xlsx workbook: {e}")))?;
            render_workbook(&mut wb, ctx)?
        } else {
            let mut wb = open_workbook_auto_from_rs(Cursor::new(bytes))
                .map_err(|e| Error::Conversion(format!("invalid spreadsheet workbook: {e}")))?;
            render_workbook(&mut wb, ctx)?
        };

        Ok(DocumentConverterResult::new(markdown))
    }
}

impl Converter for XlsConverter {
    fn accepts(&self, info: &StreamInfo) -> bool {
        if info
            .extension
            .as_deref()
            .is_some_and(|ext| ext.eq_ignore_ascii_case(".xls"))
        {
            return true;
        }
        if let Some(mime) = info.mimetype_essence() {
            let lower = mime.to_ascii_lowercase();
            if XLS_MIMETYPES.iter().any(|prefix| lower.starts_with(prefix)) {
                return true;
            }
        }
        false
    }

    fn convert(
        &self,
        bytes: &[u8],
        info: &StreamInfo,
        options: &ConversionOptions,
    ) -> Result<DocumentConverterResult> {
        let tracker = crate::ResourceTracker::from_options(options);
        let ctx = ConversionContext::new(options, &tracker, None);
        self.convert_with_context(bytes, info, &ctx)
    }

    fn convert_with_context(
        &self,
        bytes: &[u8],
        _info: &StreamInfo,
        ctx: &ConversionContext<'_>,
    ) -> Result<DocumentConverterResult> {
        ctx.check_timeout()?;
        if bytes.is_empty() {
            return Err(Error::Conversion("empty xls input".into()));
        }

        let mut wb: Xls<Cursor<&[u8]>> = Xls::new(Cursor::new(bytes))
            .map_err(|e| Error::Conversion(format!("invalid xls workbook: {e}")))?;
        let markdown = render_workbook(&mut wb, ctx)?;
        Ok(DocumentConverterResult::new(markdown))
    }
}

/// Validate all entries in a ZIP-based spreadsheet against cumulative archive safety limits.
fn validate_zip_spreadsheet(bytes: &[u8], ctx: &ConversionContext<'_>) -> Result<()> {
    let (mut archive, child_ctx) = open_zip_archive(bytes, ctx)?;
    for idx in 0..archive.len() {
        let _ = archive.read_entry_by_index(idx, &child_ctx)?;
    }
    Ok(())
}

/// Per-column numeric formatting hint derived from data rows.
#[derive(Debug, Clone, Copy, Default)]
struct ColumnFormat {
    /// True if all non-empty data cells in this column are numeric (`Int` or finite `Float`).
    all_numeric: bool,
    /// True if at least one numeric cell has a non-zero fractional part.
    has_fraction: bool,
    /// Maximum decimal places observed across fractional values (capped at [`MAX_INFERRED_DECIMALS`]).
    max_decimals: usize,
}

fn render_workbook<RS, R>(workbook: &mut R, ctx: &ConversionContext<'_>) -> Result<String>
where
    RS: std::io::Read + std::io::Seek,
    R: Reader<RS>,
    R::Error: std::fmt::Display,
{
    let sheet_names: Vec<String> = workbook.sheet_names();
    let mut out = String::new();

    for (idx, name) in sheet_names.iter().enumerate() {
        ctx.check_timeout()?;
        if idx > 0 && !out.is_empty() {
            if !out.ends_with('\n') {
                out.push('\n');
            }
            out.push('\n');
        }
        let heading_line = markdown::heading(2, name);
        if heading_line.is_empty() {
            out.push_str("## Sheet\n");
        } else {
            out.push_str(&heading_line);
            out.push('\n');
        }

        let range = workbook
            .worksheet_range(name)
            .map_err(|e| Error::Conversion(format!("failed to read worksheet '{name}': {e}")))?;

        render_sheet_range(&range, &mut out, ctx)?;
    }

    Ok(out.trim_end().to_string())
}

fn render_sheet_range(
    range: &Range<Data>,
    out: &mut String,
    ctx: &ConversionContext<'_>,
) -> Result<()> {
    let (height, width) = range.get_size();
    if height == 0 || width == 0 {
        return Ok(());
    }

    // Collect non-empty row indices, trimming completely blank leading/trailing rows.
    let mut first_non_empty: Option<usize> = None;
    let mut last_non_empty: usize = 0;
    for (r_idx, row) in range.rows().enumerate() {
        if r_idx % TIMEOUT_CHECK_ROW_INTERVAL == 0 {
            ctx.check_timeout()?;
        }
        if row.iter().any(|cell| !matches!(cell, Data::Empty)) {
            if first_non_empty.is_none() {
                first_non_empty = Some(r_idx);
            }
            last_non_empty = r_idx;
        }
    }

    let Some(start_row) = first_non_empty else {
        return Ok(());
    };

    // Determine effective column bounds across the active rows so trailing empty columns are omitted.
    let mut effective_width = 0usize;
    for (r_idx, row) in range.rows().enumerate() {
        if r_idx < start_row || r_idx > last_non_empty {
            continue;
        }
        for (c_idx, cell) in row.iter().enumerate() {
            if !matches!(cell, Data::Empty) {
                effective_width = effective_width.max(c_idx + 1);
            }
        }
    }
    if effective_width == 0 {
        return Ok(());
    }

    // Analyze numeric precision per column across data rows (after header row) so whole numbers
    // in integer columns render without `.0` while fractional columns stay cleanly aligned.
    let col_formats = analyze_columns(range, start_row, last_non_empty, effective_width);

    let mut formatted_rows: Vec<Vec<String>> =
        Vec::with_capacity(last_non_empty.saturating_sub(start_row) + 1);

    for (r_idx, row) in range.rows().enumerate() {
        if r_idx < start_row || r_idx > last_non_empty {
            continue;
        }
        if r_idx % TIMEOUT_CHECK_ROW_INTERVAL == 0 {
            ctx.check_timeout()?;
        }
        let is_header = r_idx == start_row;
        let mut cells = Vec::with_capacity(effective_width);
        for c_idx in 0..effective_width {
            let cell = row.get(c_idx).unwrap_or(&Data::Empty);
            let col_fmt = if is_header {
                ColumnFormat::default()
            } else {
                col_formats.get(c_idx).copied().unwrap_or_default()
            };
            cells.push(format_cell(cell, col_fmt));
        }
        formatted_rows.push(cells);
    }

    let table = markdown::format_table_rows(&formatted_rows);
    out.push_str(&table);
    Ok(())
}

fn analyze_columns(
    range: &Range<Data>,
    start_row: usize,
    last_non_empty: usize,
    width: usize,
) -> Vec<ColumnFormat> {
    let mut stats = vec![
        ColumnFormat {
            all_numeric: true,
            has_fraction: false,
            max_decimals: 0,
        };
        width
    ];
    let mut saw_any_value = vec![false; width];

    for (r_idx, row) in range.rows().enumerate() {
        if r_idx <= start_row || r_idx > last_non_empty {
            continue;
        }
        for (c_idx, stat) in stats.iter_mut().enumerate() {
            let cell = row.get(c_idx).unwrap_or(&Data::Empty);
            match cell {
                Data::Empty => {}
                Data::Int(_) => {
                    if let Some(seen) = saw_any_value.get_mut(c_idx) {
                        *seen = true;
                    }
                }
                Data::Float(v) if v.is_finite() => {
                    if let Some(seen) = saw_any_value.get_mut(c_idx) {
                        *seen = true;
                    }
                    if v.fract() != 0.0 {
                        stat.has_fraction = true;
                        let dec = count_decimal_places(&v.to_string());
                        if dec <= MAX_INFERRED_DECIMALS {
                            stat.max_decimals = stat.max_decimals.max(dec);
                        }
                    }
                }
                _ => {
                    stat.all_numeric = false;
                }
            }
        }
    }

    for (stat, seen) in stats.iter_mut().zip(saw_any_value) {
        if !seen {
            stat.all_numeric = false;
        }
    }
    stats
}

fn count_decimal_places(value: &str) -> usize {
    value
        .split_once('.')
        .map_or(0, |(_, fraction)| fraction.len())
}

fn format_cell(cell: &Data, col_fmt: ColumnFormat) -> String {
    match cell {
        Data::Empty => String::new(),
        Data::String(s) => s.clone(),
        Data::Int(i) => i.to_string(),
        Data::Float(v) => format_float(*v, col_fmt),
        Data::Bool(b) => {
            if *b {
                "True".into()
            } else {
                "False".into()
            }
        }
        Data::DateTime(dt) => format_excel_serial(dt.as_f64()),
        Data::DateTimeIso(s) | Data::DurationIso(s) => s.clone(),
        Data::Error(e) => e.to_string(),
    }
}

fn format_float(v: f64, col_fmt: ColumnFormat) -> String {
    if v.is_nan() {
        return "NaN".into();
    }
    if v.is_infinite() {
        return if v.is_sign_positive() {
            "inf".into()
        } else {
            "-inf".into()
        };
    }
    let clean = if v == 0.0 { 0.0 } else { v };

    // The inferred width is a minimum. Pad the shortest round-trip
    // representation so a precise outlier can never round down to zero.
    let mut value = clean.to_string();
    if col_fmt.all_numeric && col_fmt.has_fraction && col_fmt.max_decimals > 0 {
        let decimals = count_decimal_places(&value);
        if decimals == 0 {
            value.push('.');
        }
        value.extend((decimals..col_fmt.max_decimals).map(|_| '0'));
    }
    value
}

/// Convert an Excel serial date/time float (1900 epoch) to `YYYY-MM-DD HH:MM:SS` or `HH:MM:SS`.
fn format_excel_serial(serial: f64) -> String {
    if !serial.is_finite() || serial < 0.0 {
        return serial.to_string();
    }

    // Time-only values (0 <= serial < 1) have no calendar date component.
    let total_secs_f = (serial * 86_400.0).round();
    if total_secs_f < 0.0 || total_secs_f > (i64::MAX as f64) {
        return serial.to_string();
    }
    #[expect(
        clippy::cast_possible_truncation,
        reason = "total_secs_f is checked to be finite, non-negative, and <= i64::MAX"
    )]
    let total_secs = total_secs_f as i64;
    let whole_days = total_secs.div_euclid(86_400);
    let secs_of_day = total_secs.rem_euclid(86_400);
    let hour = secs_of_day / 3600;
    let minute = (secs_of_day % 3600) / 60;
    let second = secs_of_day % 60;

    if serial < 1.0 && whole_days == 0 {
        return format!("{hour:02}:{minute:02}:{second:02}");
    }

    // Excel's 1900 date system erroneously treats 1900-02-29 (serial 60) as valid.
    // Day 0 is 1899-12-30 for serial >= 60, and 1899-12-31 for serial 1..=59.
    // Days from 1899-12-30 to Unix epoch (1970-01-01) = 25_569.
    let adjusted_days = if whole_days >= 60 {
        whole_days
    } else {
        whole_days + 1
    };
    let unix_days = adjusted_days - 25_569;
    let (year, month, day) = civil_from_unix_days(unix_days);

    let mut out = String::with_capacity(19);
    let _ = write!(
        out,
        "{year:04}-{month:02}-{day:02} {hour:02}:{minute:02}:{second:02}"
    );
    out
}

/// Howard Hinnant's civil-from-days algorithm converting days since 1970-01-01 to `(Y, M, D)`.
fn civil_from_unix_days(z: i64) -> (i64, u32, u32) {
    let z = z + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = if m <= 2 { y + 1 } else { y };
    let month = u32::try_from(m).unwrap_or(1);
    let day = u32::try_from(d).unwrap_or(1);
    (year, month, day)
}

#[cfg(test)]
mod tests {
    use std::io::Write as _;

    use zip::CompressionMethod;
    use zip::write::SimpleFileOptions;

    use super::*;

    #[test]
    fn mixed_precision_column_pads_without_rounding() {
        let mut range = Range::new((0, 0), (5, 0));
        range.set_value((0, 0), Data::String("value".into()));
        range.set_value((1, 0), Data::Float(0.5));
        range.set_value((2, 0), Data::Float("3.14159265358979".parse().unwrap()));
        range.set_value((3, 0), Data::Float(1e-12));
        range.set_value((4, 0), Data::Float(123456789.123));
        range.set_value((5, 0), Data::Float(-0.0000001));

        let options = ConversionOptions::default();
        let tracker = crate::ResourceTracker::from_options(&options);
        let ctx = ConversionContext::new(&options, &tracker, None);
        let mut output = String::new();
        render_sheet_range(&range, &mut output, &ctx).unwrap();
        assert_eq!(
            output.trim(),
            "| value |\n| --- |\n| 0.500 |\n| 3.14159265358979 |\n| 0.000000000001 |\n| 123456789.123 |\n| -0.0000001 |"
        );
    }

    #[test]
    fn formats_excel_serial_dates_and_times() {
        // 2025-01-15 00:00:00 (Excel serial 45672)
        assert_eq!(format_excel_serial(45672.0), "2025-01-15 00:00:00");
        // 1970-01-01 00:00:00 (Excel serial 25569)
        assert_eq!(format_excel_serial(25569.0), "1970-01-01 00:00:00");
        // 2025-01-15 10:30:00
        assert_eq!(
            format_excel_serial(45672.0 + 10.5 / 24.0),
            "2025-01-15 10:30:00"
        );
        // Time only: 12:00:00
        assert_eq!(format_excel_serial(0.5), "12:00:00");
    }

    #[test]
    fn rejects_zip_bomb_before_calamine_parsing() {
        let bomb = vec![0u8; 2 * 1024 * 1024];
        let mut cursor = Cursor::new(Vec::new());
        {
            let mut w = zip::ZipWriter::new(&mut cursor);
            let opts = SimpleFileOptions::default().compression_method(CompressionMethod::Deflated);
            w.start_file("xl/worksheets/sheet1.xml", opts).unwrap();
            w.write_all(&bomb).unwrap();
            w.finish().unwrap();
        }
        let zip_bytes = cursor.into_inner();

        let opts = ConversionOptions::default();
        let info = StreamInfo::with_extension(".xlsx");
        let err = XlsxConverter.convert(&zip_bytes, &info, &opts).unwrap_err();
        assert!(err.is_archive_limit(), "expected archive limit, got {err}");
        assert!(err.is_terminal());
    }

    #[test]
    fn handles_legacy_show_zeroes_attribute_in_xlsx() {
        let mut cursor = Cursor::new(Vec::new());
        {
            let mut w = zip::ZipWriter::new(&mut cursor);
            let opts = SimpleFileOptions::default().compression_method(CompressionMethod::Deflated);

            w.start_file("[Content_Types].xml", opts).unwrap();
            w.write_all(
                br#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types">
  <Default Extension="rels" ContentType="application/vnd.openxmlformats-package.relationships+xml"/>
  <Default Extension="xml" ContentType="application/xml"/>
  <Override PartName="/xl/workbook.xml" ContentType="application/vnd.openxmlformats-officedocument.spreadsheetml.sheet.main+xml"/>
  <Override PartName="/xl/worksheets/sheet1.xml" ContentType="application/vnd.openxmlformats-officedocument.spreadsheetml.worksheet+xml"/>
</Types>"#,
            )
            .unwrap();

            w.start_file("_rels/.rels", opts).unwrap();
            w.write_all(
                br#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">
  <Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument" Target="xl/workbook.xml"/>
</Relationships>"#,
            )
            .unwrap();

            w.start_file("xl/workbook.xml", opts).unwrap();
            w.write_all(
                br#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<workbook xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships">
  <sheets><sheet name="Legacy" sheetId="1" r:id="rId1"/></sheets>
</workbook>"#,
            )
            .unwrap();

            w.start_file("xl/_rels/workbook.xml.rels", opts).unwrap();
            w.write_all(
                br#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">
  <Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/worksheet" Target="worksheets/sheet1.xml"/>
</Relationships>"#,
            )
            .unwrap();

            w.start_file("xl/worksheets/sheet1.xml", opts).unwrap();
            w.write_all(
                br#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<worksheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main">
  <sheetViews><sheetView showZeroes="1" workbookViewId="0"/></sheetViews>
  <sheetData>
    <row r="1"><c r="A1" t="inlineStr"><is><t>Col</t></is></c></row>
    <row r="2"><c r="A2"><v>42</v></c></row>
  </sheetData>
</worksheet>"#,
            )
            .unwrap();
            w.finish().unwrap();
        }

        let res = XlsxConverter
            .convert(
                &cursor.into_inner(),
                &StreamInfo::with_extension(".xlsx"),
                &ConversionOptions::default(),
            )
            .unwrap();
        assert_eq!(res.markdown, "## Legacy\n| Col |\n| --- |\n| 42 |");
    }
}
