//! Spreadsheet converters for `.xlsx`, `.xlsm`, `.xlsb`, `.ods`, and legacy BIFF `.xls`.
//!
//! ZIP-based spreadsheets are pre-validated through [`crate::archive::open_zip_archive`]
//! before passing bytes to `calamine` so decompression bombs, oversized sheets,
//! disallowed codecs, and nesting limits fail deterministically with terminal resource errors.
//!
//! A worksheet is a dense grid spanning its outermost cells, so two far-apart cells
//! imply millions of empty ones. Those are charged to the shared table padding budget.
//! A shared string can fill any number of cells, so the rendered text is bounded too.

use std::fmt::Write as _;
use std::io::Cursor;

use calamine::{
    Cell, CellType, Data, DataRef, ExcelDateTime, ExcelDateTimeType, Ods, Range, Reader, SheetType,
    Sheets, Xls, Xlsb, Xlsx, XlsxError, open_workbook_auto_from_rs,
};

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
        if let Some(mime) = info.mimetype_essence()
            && XLSX_MIMETYPES
                .iter()
                .any(|prefix| starts_with_ignore_ascii_case(mime, prefix))
        {
            return true;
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
            render_workbook(&mut wb, ctx, render_sheet)?
        } else if ext == Some(".ods")
            || mime == Some("application/vnd.oasis.opendocument.spreadsheet")
        {
            let mut wb: Ods<Cursor<&[u8]>> = Ods::new(Cursor::new(bytes))
                .map_err(|e| Error::Conversion(format!("invalid ods workbook: {e}")))?;
            render_workbook(&mut wb, ctx, render_sheet)?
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
            render_workbook(&mut wb, ctx, render_xlsx_sheet)?
        } else {
            let wb = open_workbook_auto_from_rs(Cursor::new(bytes))
                .map_err(|e| Error::Conversion(format!("invalid spreadsheet workbook: {e}")))?;
            match wb {
                Sheets::Xlsx(mut wb) => render_workbook(&mut wb, ctx, render_xlsx_sheet)?,
                mut wb => render_workbook(&mut wb, ctx, render_sheet)?,
            }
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
        if let Some(mime) = info.mimetype_essence()
            && XLS_MIMETYPES
                .iter()
                .any(|prefix| starts_with_ignore_ascii_case(mime, prefix))
        {
            return true;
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
        let markdown = render_workbook(&mut wb, ctx, render_sheet)?;
        Ok(DocumentConverterResult::new(markdown))
    }
}

fn starts_with_ignore_ascii_case(haystack: &str, prefix: &str) -> bool {
    haystack
        .as_bytes()
        .get(..prefix.len())
        .is_some_and(|head| head.eq_ignore_ascii_case(prefix.as_bytes()))
}

/// Validate all entries in a ZIP-based spreadsheet against cumulative archive safety limits
/// without retaining decompressed entry bytes in memory.
fn validate_zip_spreadsheet(bytes: &[u8], ctx: &ConversionContext<'_>) -> Result<()> {
    let (mut archive, child_ctx) = open_zip_archive(bytes, ctx)?;
    for idx in 0..archive.len() {
        archive.validate_entry_by_index(idx, &child_ctx)?;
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

/// Charge the empty cells of a `height` by `width` sheet grid holding `filled` values.
fn charge_empty_cells(
    height: usize,
    width: usize,
    filled: usize,
    ctx: &ConversionContext<'_>,
) -> Result<()> {
    let empty = height.saturating_mul(width).saturating_sub(filled);
    ctx.tracker().table_budget().charge(empty)
}

fn worksheet_error(name: &str, error: impl std::fmt::Display) -> Error {
    Error::Conversion(format!("failed to read worksheet '{name}': {error}"))
}

/// Read a sheet through `calamine`, which caps the grid it allocates.
fn read_range<RS, R>(
    workbook: &mut R,
    name: &str,
    ctx: &ConversionContext<'_>,
) -> Result<Range<Data>>
where
    RS: std::io::Read + std::io::Seek,
    R: Reader<RS>,
    R::Error: std::fmt::Display,
{
    let range = workbook
        .worksheet_range(name)
        .map_err(|e| worksheet_error(name, e))?;
    let (height, width) = range.get_size();
    charge_empty_cells(height, width, range.used_cells().count(), ctx)?;
    Ok(range)
}

/// Read an xlsx sheet, checking the size of its grid before allocating it.
///
/// Otherwise the same as `calamine`'s `worksheet_range_ref`: shared strings are
/// borrowed from the workbook, not copied into every cell that uses them.
fn read_xlsx_range<'a, RS>(
    workbook: &'a mut Xlsx<RS>,
    name: &str,
    ctx: &ConversionContext<'_>,
) -> Result<Range<DataRef<'a>>>
where
    RS: std::io::Read + std::io::Seek,
{
    let mut reader = match workbook.worksheet_cells_reader(name) {
        Ok(reader) => reader,
        Err(XlsxError::NotAWorksheet(_)) => return Ok(Range::default()),
        Err(e) => return Err(worksheet_error(name, e)),
    };

    let mut cells: Vec<Cell<DataRef<'a>>> = Vec::new();
    let (mut top, mut left) = (u32::MAX, u32::MAX);
    let (mut bottom, mut right) = (0_u32, 0_u32);
    while let Some(cell) = reader.next_cell().map_err(|e| worksheet_error(name, e))? {
        if matches!(cell.get_value(), DataRef::Empty) {
            continue;
        }
        if cells.len().is_multiple_of(TIMEOUT_CHECK_ROW_INTERVAL) {
            ctx.check_timeout()?;
        }
        let (row, column) = cell.get_position();
        top = top.min(row);
        bottom = bottom.max(row);
        left = left.min(column);
        right = right.max(column);
        cells.push(cell);
    }

    if !cells.is_empty() {
        let span = |first: u32, last: u32| {
            usize::try_from(last - first)
                .unwrap_or(usize::MAX)
                .saturating_add(1)
        };
        charge_empty_cells(span(top, bottom), span(left, right), cells.len(), ctx)?;
    }
    Range::from_sparse(cells).map_err(|e| worksheet_error(name, e))
}

/// A cell of an owned or a borrowing `calamine` grid.
trait SheetCell: CellType {
    /// The cell's value without copying its text. Text of any kind is a
    /// [`DataRef::SharedString`].
    fn view(&self) -> DataRef<'_>;
}

impl SheetCell for Data {
    fn view(&self) -> DataRef<'_> {
        match self {
            Data::String(s) | Data::DateTimeIso(s) | Data::DurationIso(s) => {
                DataRef::SharedString(s)
            }
            Data::Int(i) => DataRef::Int(*i),
            Data::Float(v) => DataRef::Float(*v),
            Data::Bool(b) => DataRef::Bool(*b),
            Data::DateTime(dt) => DataRef::DateTime(*dt),
            Data::Error(e) => DataRef::Error(e.clone()),
            Data::Empty => DataRef::Empty,
        }
    }
}

impl SheetCell for DataRef<'_> {
    fn view(&self) -> DataRef<'_> {
        match self {
            DataRef::String(s) | DataRef::DateTimeIso(s) | DataRef::DurationIso(s) => {
                DataRef::SharedString(s)
            }
            DataRef::SharedString(s) => DataRef::SharedString(s),
            DataRef::Int(i) => DataRef::Int(*i),
            DataRef::Float(v) => DataRef::Float(*v),
            DataRef::Bool(b) => DataRef::Bool(*b),
            DataRef::DateTime(dt) => DataRef::DateTime(*dt),
            DataRef::Error(e) => DataRef::Error(e.clone()),
            DataRef::Empty => DataRef::Empty,
        }
    }
}

/// Render one sheet read through [`read_range`].
fn render_sheet<RS, R>(
    workbook: &mut R,
    name: &str,
    out: &mut String,
    ctx: &ConversionContext<'_>,
) -> Result<()>
where
    RS: std::io::Read + std::io::Seek,
    R: Reader<RS>,
    R::Error: std::fmt::Display,
{
    render_sheet_range(&read_range(workbook, name, ctx)?, out, ctx)
}

/// Render one sheet read through [`read_xlsx_range`].
fn render_xlsx_sheet<RS>(
    workbook: &mut Xlsx<RS>,
    name: &str,
    out: &mut String,
    ctx: &ConversionContext<'_>,
) -> Result<()>
where
    RS: std::io::Read + std::io::Seek,
{
    render_sheet_range(&read_xlsx_range(workbook, name, ctx)?, out, ctx)
}

fn render_workbook<RS, R>(
    workbook: &mut R,
    ctx: &ConversionContext<'_>,
    render: impl Fn(&mut R, &str, &mut String, &ConversionContext<'_>) -> Result<()>,
) -> Result<String>
where
    RS: std::io::Read + std::io::Seek,
    R: Reader<RS>,
{
    // Chart sheets and VBA modules have no cells, and MarkItDown does not list them.
    let sheet_names: Vec<String> = workbook
        .sheets_metadata()
        .iter()
        .filter(|sheet| !matches!(sheet.typ, SheetType::ChartSheet | SheetType::Vba))
        .map(|sheet| sheet.name.clone())
        .collect();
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

        render(workbook, name, &mut out, ctx)?;
    }

    let trimmed_len = out.trim_end().len();
    out.truncate(trimmed_len);
    Ok(out)
}

fn render_sheet_range<C: SheetCell>(
    range: &Range<C>,
    out: &mut String,
    ctx: &ConversionContext<'_>,
) -> Result<()> {
    let (height, width) = range.get_size();
    if height == 0 || width == 0 {
        return Ok(());
    }

    // Single pass: find first/last non-empty row and effective column width simultaneously.
    let mut first_non_empty: Option<usize> = None;
    let mut last_non_empty: usize = 0;
    let mut effective_width = 0usize;
    for (r_idx, row) in range.rows().enumerate() {
        if r_idx % TIMEOUT_CHECK_ROW_INTERVAL == 0 {
            ctx.check_timeout()?;
        }
        if let Some(last_col) = row
            .iter()
            .rposition(|cell| !matches!(cell.view(), DataRef::Empty))
        {
            if first_non_empty.is_none() {
                first_non_empty = Some(r_idx);
            }
            last_non_empty = r_idx;
            effective_width = effective_width.max(last_col + 1);
        }
    }

    let Some(start_row) = first_non_empty else {
        return Ok(());
    };
    if effective_width == 0 {
        return Ok(());
    }

    // Analyze numeric precision per column across data rows (after header row) so whole numbers
    // in integer columns render without `.0` while fractional columns stay cleanly aligned.
    let col_formats = analyze_columns(range, start_row, last_non_empty, effective_width);

    let row_count = last_non_empty.saturating_sub(start_row) + 1;
    out.reserve(
        row_count
            .saturating_add(1)
            .saturating_mul(effective_width.saturating_mul(8).saturating_add(2)),
    );

    for (r_idx, row) in range.rows().enumerate().skip(start_row).take(row_count) {
        if r_idx % TIMEOUT_CHECK_ROW_INTERVAL == 0 {
            ctx.check_timeout()?;
        }
        let is_header = r_idx == start_row;
        out.push('|');
        for c_idx in 0..effective_width {
            out.push(' ');
            let cell = row.get(c_idx).map_or(DataRef::Empty, SheetCell::view);
            if let DataRef::SharedString(text) = cell {
                ctx.tracker().record_referenced_bytes(text.len())?;
            }
            let col_fmt = if is_header {
                ColumnFormat::default()
            } else {
                col_formats.get(c_idx).copied().unwrap_or_default()
            };
            write_cell(out, &cell, col_fmt);
            out.push_str(" |");
        }
        out.push('\n');
        if is_header {
            out.push('|');
            for _ in 0..effective_width {
                out.push_str(" --- |");
            }
            out.push('\n');
        }
    }

    Ok(())
}

fn analyze_columns<C: SheetCell>(
    range: &Range<C>,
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

    let body_count = last_non_empty.saturating_sub(start_row);
    for row in range.rows().skip(start_row + 1).take(body_count) {
        for (c_idx, stat) in stats.iter_mut().enumerate() {
            if !stat.all_numeric {
                continue;
            }
            let cell = row.get(c_idx).map_or(DataRef::Empty, SheetCell::view);
            match cell {
                DataRef::Empty => {}
                DataRef::Int(_) => {
                    if let Some(seen) = saw_any_value.get_mut(c_idx) {
                        *seen = true;
                    }
                }
                DataRef::Float(v) if v.is_finite() => {
                    if let Some(seen) = saw_any_value.get_mut(c_idx) {
                        *seen = true;
                    }
                    if v.fract() != 0.0 {
                        stat.has_fraction = true;
                        if stat.max_decimals < MAX_INFERRED_DECIMALS {
                            let dec = count_decimal_places(v);
                            if dec <= MAX_INFERRED_DECIMALS {
                                stat.max_decimals = stat.max_decimals.max(dec);
                            }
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

struct StackBuf {
    buf: [u8; 64],
    len: usize,
}

impl StackBuf {
    fn new() -> Self {
        Self {
            buf: [0u8; 64],
            len: 0,
        }
    }

    fn as_str(&self) -> &str {
        self.buf
            .get(..self.len)
            .and_then(|s| std::str::from_utf8(s).ok())
            .unwrap_or("")
    }
}

impl std::fmt::Write for StackBuf {
    fn write_str(&mut self, s: &str) -> std::fmt::Result {
        let bytes = s.as_bytes();
        let end = self.len.saturating_add(bytes.len());
        let Some(dst) = self.buf.get_mut(self.len..end) else {
            return Err(std::fmt::Error);
        };
        dst.copy_from_slice(bytes);
        self.len = end;
        Ok(())
    }
}

fn count_decimal_places(v: f64) -> usize {
    let mut sb = StackBuf::new();
    if write!(sb, "{v}").is_err() {
        return MAX_INFERRED_DECIMALS + 1;
    }
    let s = sb.as_str();
    if let Some((_, frac)) = s.split_once('.') {
        if frac.contains(['e', 'E']) {
            return MAX_INFERRED_DECIMALS + 1;
        }
        frac.trim_end_matches('0').len()
    } else {
        0
    }
}

fn write_cell(out: &mut String, cell: &DataRef<'_>, col_fmt: ColumnFormat) {
    match cell {
        DataRef::Empty => {}
        DataRef::SharedString(s) => markdown::write_escaped_table_cell(out, s),
        DataRef::String(s) | DataRef::DateTimeIso(s) | DataRef::DurationIso(s) => {
            markdown::write_escaped_table_cell(out, s);
        }
        DataRef::Int(i) => {
            let start = out.len();
            let _ = write!(out, "{i}");
            pad_decimals(out, start, col_fmt);
        }
        DataRef::Float(v) => write_float(out, *v, col_fmt),
        DataRef::Bool(b) => out.push_str(if *b { "True" } else { "False" }),
        DataRef::DateTime(dt) if dt.is_duration() => write_duration(out, dt.as_f64()),
        DataRef::DateTime(dt) => write_excel_serial(out, serial_in_1900_system(dt)),
        DataRef::Error(e) => {
            let s = e.to_string();
            markdown::write_escaped_table_cell(out, &s);
        }
    }
}

fn write_float(out: &mut String, v: f64, col_fmt: ColumnFormat) {
    if v.is_nan() {
        out.push_str("NaN");
        return;
    }
    if v.is_infinite() {
        if v.is_sign_positive() {
            out.push_str("inf");
        } else {
            out.push_str("-inf");
        }
        return;
    }
    let clean = if v == 0.0 { 0.0 } else { v };

    let start = out.len();
    let _ = write!(out, "{clean}");
    pad_decimals(out, start, col_fmt);
}

/// Pad the number written from `start` with zeros if its column holds fractions.
///
/// The inferred width is a minimum. Padding the shortest round-trip representation
/// means a precise outlier can never round down to zero.
fn pad_decimals(out: &mut String, start: usize, col_fmt: ColumnFormat) {
    if col_fmt.all_numeric && col_fmt.has_fraction && col_fmt.max_decimals > 0 {
        let decimals = out
            .get(start..)
            .and_then(|text| text.split_once('.'))
            .map_or(0, |(_, fraction)| fraction.len());
        if decimals == 0 {
            out.push('.');
        }
        out.extend((decimals..col_fmt.max_decimals).map(|_| '0'));
    }
}

/// Append an elapsed time in days as `HH:MM:SS`, where hours may exceed 23.
fn write_duration(out: &mut String, days: f64) {
    let total_secs_f = (days * 86_400.0).round();
    if !(0.0..=(i64::MAX as f64)).contains(&total_secs_f) {
        let _ = write!(out, "{days}");
        return;
    }
    #[expect(
        clippy::cast_possible_truncation,
        reason = "total_secs_f is checked to be in 0..=i64::MAX"
    )]
    let total_secs = total_secs_f as i64;
    let hours = total_secs / 3600;
    let minutes = (total_secs % 3600) / 60;
    let seconds = total_secs % 60;
    let _ = write!(out, "{hours:02}:{minutes:02}:{seconds:02}");
}

/// The cell's serial number, rebased to the 1900 epoch if the workbook uses the 1904 one.
///
/// Times of day are the same in both systems.
fn serial_in_1900_system(dt: &ExcelDateTime) -> f64 {
    /// Days between the two epochs.
    const EPOCH_1904_OFFSET: f64 = 1462.0;

    let serial = dt.as_f64();
    // Serials past year 9999 are not dates, so do not ask `calamine` to decode them.
    if !(1.0..2_958_466.0).contains(&serial) {
        return serial;
    }
    // `calamine` keeps the epoch private but applies it when decoding, so compare
    // with the same serial decoded under the 1900 system.
    let as_1900 = ExcelDateTime::new(serial, ExcelDateTimeType::DateTime, false);
    if dt.to_ymd_hms_milli() == as_1900.to_ymd_hms_milli() {
        serial
    } else {
        serial + EPOCH_1904_OFFSET
    }
}

/// Append an Excel serial date/time float (1900 epoch) formatted as `YYYY-MM-DD HH:MM:SS`
/// or `HH:MM:SS` directly into `out`.
fn write_excel_serial(out: &mut String, serial: f64) {
    if !serial.is_finite() || serial < 0.0 {
        let _ = write!(out, "{serial}");
        return;
    }

    // Time-only values (0 <= serial < 1) have no calendar date component.
    let total_secs_f = (serial * 86_400.0).round();
    if total_secs_f < 0.0 || total_secs_f > (i64::MAX as f64) {
        let _ = write!(out, "{serial}");
        return;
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
        let _ = write!(out, "{hour:02}:{minute:02}:{second:02}");
        return;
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

    let _ = write!(
        out,
        "{year:04}-{month:02}-{day:02} {hour:02}:{minute:02}:{second:02}"
    );
}

#[cfg(test)]
fn format_excel_serial(serial: f64) -> String {
    let mut out = String::with_capacity(19);
    write_excel_serial(&mut out, serial);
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
    fn integer_cells_pad_like_floats_in_fractional_columns() {
        // `calamine` reports many whole numbers in `.xls` and `.xlsb` as `Int`.
        let mut range = Range::new((0, 0), (2, 1));
        range.set_value((0, 0), Data::String("mixed".into()));
        range.set_value((0, 1), Data::String("whole".into()));
        range.set_value((1, 0), Data::Int(10));
        range.set_value((1, 1), Data::Int(1));
        range.set_value((2, 0), Data::Float(2.25));
        range.set_value((2, 1), Data::Float(2.0));

        let options = ConversionOptions::default();
        let tracker = crate::ResourceTracker::from_options(&options);
        let ctx = ConversionContext::new(&options, &tracker, None);
        let mut output = String::new();
        render_sheet_range(&range, &mut output, &ctx).unwrap();
        assert_eq!(
            output.trim(),
            "| mixed | whole |\n| --- | --- |\n| 10.00 | 1 |\n| 2.25 | 2 |"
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
    fn honours_the_1904_date_system() {
        let parts = [
            (
                "_rels/.rels",
                r#"<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument" Target="xl/workbook.xml"/></Relationships>"#,
            ),
            (
                "xl/workbook.xml",
                r#"<workbook xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships"><workbookPr date1904="1"/><sheets><sheet name="Mac" sheetId="1" r:id="rId1"/></sheets></workbook>"#,
            ),
            (
                "xl/_rels/workbook.xml.rels",
                r#"<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/worksheet" Target="worksheets/sheet1.xml"/></Relationships>"#,
            ),
            (
                "xl/styles.xml",
                r#"<styleSheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main"><cellXfs count="3"><xf numFmtId="0"/><xf numFmtId="22"/><xf numFmtId="46"/></cellXfs></styleSheet>"#,
            ),
            (
                "xl/worksheets/sheet1.xml",
                r#"<worksheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main"><sheetData><row r="1"><c r="A1" t="inlineStr"><is><t>When</t></is></c></row><row r="2"><c r="A2" s="1"><v>0.5</v></c></row><row r="3"><c r="A3" s="1"><v>44210.5</v></c></row><row r="4"><c r="A4" s="2"><v>1.5</v></c></row></sheetData></worksheet>"#,
            ),
        ];
        let mut cursor = Cursor::new(Vec::new());
        {
            let mut w = zip::ZipWriter::new(&mut cursor);
            for (name, xml) in parts {
                w.start_file(name, SimpleFileOptions::default()).unwrap();
                w.write_all(xml.as_bytes()).unwrap();
            }
            w.finish().unwrap();
        }

        let res = XlsxConverter
            .convert(
                &cursor.into_inner(),
                &StreamInfo::with_extension(".xlsx"),
                &ConversionOptions::default(),
            )
            .unwrap();
        // Times of day and elapsed durations do not depend on the epoch.
        assert_eq!(
            res.markdown,
            "## Mac\n| When |\n| --- |\n| 12:00:00 |\n| 2025-01-15 12:00:00 |\n| 36:00:00 |"
        );
    }

    #[test]
    fn skips_chart_sheets() {
        let parts = [
            (
                "_rels/.rels",
                r#"<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument" Target="xl/workbook.xml"/></Relationships>"#,
            ),
            (
                "xl/workbook.xml",
                r#"<workbook xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships"><sheets><sheet name="Chart1" sheetId="2" r:id="rId2"/><sheet name="Data" sheetId="1" r:id="rId1"/></sheets></workbook>"#,
            ),
            (
                "xl/_rels/workbook.xml.rels",
                r#"<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/worksheet" Target="worksheets/sheet1.xml"/><Relationship Id="rId2" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/chartsheet" Target="chartsheets/sheet1.xml"/></Relationships>"#,
            ),
            (
                "xl/chartsheets/sheet1.xml",
                r#"<chartsheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main"><sheetViews><sheetView workbookViewId="0"/></sheetViews></chartsheet>"#,
            ),
            (
                "xl/worksheets/sheet1.xml",
                r#"<worksheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main"><sheetData><row r="1"><c r="A1" t="inlineStr"><is><t>Col</t></is></c></row><row r="2"><c r="A2"><v>42</v></c></row></sheetData></worksheet>"#,
            ),
        ];
        let mut cursor = Cursor::new(Vec::new());
        {
            let mut w = zip::ZipWriter::new(&mut cursor);
            for (name, xml) in parts {
                w.start_file(name, SimpleFileOptions::default()).unwrap();
                w.write_all(xml.as_bytes()).unwrap();
            }
            w.finish().unwrap();
        }

        let res = XlsxConverter
            .convert(
                &cursor.into_inner(),
                &StreamInfo::with_extension(".xlsx"),
                &ConversionOptions::default(),
            )
            .unwrap();
        assert_eq!(res.markdown, "## Data\n| Col |\n| --- |\n| 42 |");
    }

    fn zip_parts(parts: &[(&str, &str)]) -> Vec<u8> {
        let mut cursor = Cursor::new(Vec::new());
        let mut w = zip::ZipWriter::new(&mut cursor);
        for (name, xml) in parts {
            w.start_file(*name, SimpleFileOptions::default()).unwrap();
            w.write_all(xml.as_bytes()).unwrap();
        }
        w.finish().unwrap();
        cursor.into_inner()
    }

    const ROOT_RELS: &str = r#"<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument" Target="xl/workbook.xml"/></Relationships>"#;

    /// An xlsx whose `sheets` entries all point at one sheet with two far-apart cells.
    fn sparse_xlsx(sheets: usize, far_cell: &str) -> Vec<u8> {
        let entries: String = (1..=sheets)
            .map(|i| format!(r#"<sheet name="S{i}" sheetId="{i}" r:id="rId1"/>"#))
            .collect();
        let workbook = format!(
            r#"<workbook xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships"><sheets>{entries}</sheets></workbook>"#
        );
        let sheet = format!(
            r#"<worksheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main"><sheetData><row><c r="A1"><v>1</v></c></row><row><c r="{far_cell}"><v>2</v></c></row></sheetData></worksheet>"#
        );
        zip_parts(&[
            (
                "_rels/.rels",
                r#"<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument" Target="xl/workbook.xml"/></Relationships>"#,
            ),
            ("xl/workbook.xml", &workbook),
            (
                "xl/_rels/workbook.xml.rels",
                r#"<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/worksheet" Target="worksheets/sheet1.xml"/></Relationships>"#,
            ),
            ("xl/worksheets/sheet1.xml", &sheet),
        ])
    }

    #[test]
    fn renders_every_kind_of_text_cell() {
        let bytes = zip_parts(&[
            ("_rels/.rels", ROOT_RELS),
            (
                "xl/workbook.xml",
                r#"<workbook xmlns:r="r"><sheets><sheet name="S" sheetId="1" r:id="rId1"/></sheets></workbook>"#,
            ),
            (
                "xl/_rels/workbook.xml.rels",
                r#"<Relationships><Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/worksheet" Target="worksheets/sheet1.xml"/><Relationship Id="rId2" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/sharedStrings" Target="sharedStrings.xml"/></Relationships>"#,
            ),
            (
                "xl/sharedStrings.xml",
                "<sst><si><t>shared | pipe</t></si></sst>",
            ),
            (
                "xl/worksheets/sheet1.xml",
                r#"<worksheet><sheetData><row r="1"><c r="A1" t="s"><v>0</v></c><c r="B1" t="inlineStr"><is><t>inline</t></is></c><c r="C1" t="str"><v>formula</v></c><c r="D1" t="d"><v>2024-01-02</v></c></row><row r="2"><c r="A2" t="s"><v>0</v></c><c r="B2" t="b"><v>1</v></c><c r="C2" t="e"><v>#N/A</v></c><c r="D2"><v>1.5</v></c></row></sheetData></worksheet>"#,
            ),
        ]);

        let res = XlsxConverter
            .convert(
                &bytes,
                &StreamInfo::with_extension(".xlsx"),
                &ConversionOptions::default(),
            )
            .unwrap();

        assert_eq!(
            res.markdown,
            "## S\n\
             | shared \\| pipe | inline | formula | 2024-01-02 |\n\
             | --- | --- | --- | --- |\n\
             | shared \\| pipe | True | #N/A | 1.5 |"
        );
    }

    #[test]
    fn bounds_the_empty_cells_of_sparse_sheets() {
        let ods = zip_parts(&[
            ("mimetype", "application/vnd.oasis.opendocument.spreadsheet"),
            (
                "META-INF/manifest.xml",
                r#"<manifest:manifest xmlns:manifest="urn:oasis:names:tc:opendocument:xmlns:manifest:1.0"/>"#,
            ),
            (
                "content.xml",
                r#"<office:document-content xmlns:office="urn:oasis:names:tc:opendocument:xmlns:office:1.0" xmlns:table="urn:oasis:names:tc:opendocument:xmlns:table:1.0" xmlns:text="urn:oasis:names:tc:opendocument:xmlns:text:1.0"><office:body><office:spreadsheet><table:table table:name="S"><table:table-row><table:table-cell office:value-type="string"><text:p>a</text:p></table:table-cell></table:table-row><table:table-row table:number-rows-repeated="100000"><table:table-cell/></table:table-row><table:table-row><table:table-cell table:number-columns-repeated="99"/><table:table-cell office:value-type="string"><text:p>b</text:p></table:table-cell></table:table-row></table:table></office:spreadsheet></office:body></office:document-content>"#,
            ),
        ]);
        let cases = [
            // One sheet of 20 million cells.
            (".xlsx", sparse_xlsx(1, "CV200000")),
            // Each sheet is within the budget, but together they are not.
            (".xlsx", sparse_xlsx(4, "CV30000")),
            // 10 million cells.
            (".ods", ods),
        ];
        for (ext, bytes) in cases {
            let err = XlsxConverter
                .convert(
                    &bytes,
                    &StreamInfo::with_extension(ext),
                    &ConversionOptions::default(),
                )
                .unwrap_err();
            assert!(
                matches!(err, Error::TablePaddingLimitExceeded { .. }),
                "{ext}: {err}"
            );
        }
    }

    #[test]
    fn bounds_the_text_repeated_by_shared_strings() {
        let shared = format!("<sst><si><t>{}</t></si></sst>", "x".repeat(1000));
        let cells = r#"<c t="s"><v>0</v></c>"#.repeat(30);
        let sheet = format!("<worksheet><sheetData><row>{cells}</row></sheetData></worksheet>");
        // Both sheets share one part: each renders 30,000 bytes of text.
        let bytes = zip_parts(&[
            ("_rels/.rels", ROOT_RELS),
            (
                "xl/workbook.xml",
                r#"<workbook xmlns:r="r"><sheets><sheet name="A" sheetId="1" r:id="rId1"/><sheet name="B" sheetId="2" r:id="rId1"/></sheets></workbook>"#,
            ),
            (
                "xl/_rels/workbook.xml.rels",
                r#"<Relationships><Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/worksheet" Target="worksheets/sheet1.xml"/><Relationship Id="rId2" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/sharedStrings" Target="sharedStrings.xml"/></Relationships>"#,
            ),
            ("xl/sharedStrings.xml", &shared),
            ("xl/worksheets/sheet1.xml", &sheet),
        ]);
        let convert = |max_unpacked_bytes| {
            XlsxConverter.convert(
                &bytes,
                &StreamInfo::with_extension(".xlsx"),
                &ConversionOptions {
                    max_unpacked_bytes,
                    ..ConversionOptions::default()
                },
            )
        };

        assert!(convert(60_000).is_ok());
        let err = convert(50_000).unwrap_err();
        assert!(
            matches!(err, Error::UnpackedLimitExceeded { limit: 50_000 }),
            "{err}"
        );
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
