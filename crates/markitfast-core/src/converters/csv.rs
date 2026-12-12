use super::escape_cell;
use crate::{ConversionOptions, Converter, DocumentConverterResult, Error, Result, StreamInfo};

/// CSV to a Markdown table, like MarkItDown's `CsvConverter`.
pub struct CsvConverter;

impl Converter for CsvConverter {
    fn accepts(&self, info: &StreamInfo) -> bool {
        info.extension.as_deref() == Some(".csv")
            || info
                .mimetype
                .as_deref()
                .is_some_and(|m| m.starts_with("text/csv"))
    }

    fn convert(
        &self,
        bytes: &[u8],
        _info: &StreamInfo,
        _options: &ConversionOptions,
    ) -> Result<DocumentConverterResult> {
        let mut reader = csv::ReaderBuilder::new()
            .has_headers(false)
            .flexible(true)
            .from_reader(bytes);

        let mut rows: Vec<Vec<String>> = Vec::new();
        for record in reader.records() {
            let record = record.map_err(|e| Error::Conversion(e.to_string()))?;
            rows.push(record.iter().map(escape_cell).collect());
        }
        if rows.is_empty() {
            return Ok(DocumentConverterResult::new(""));
        }

        let width = rows.iter().map(Vec::len).max().unwrap_or(0);
        let mut out = String::new();
        for (i, row) in rows.iter().enumerate() {
            out.push('|');
            for col in 0..width {
                out.push(' ');
                out.push_str(row.get(col).map(String::as_str).unwrap_or(""));
                out.push_str(" |");
            }
            out.push('\n');
            if i == 0 {
                out.push('|');
                out.push_str(&" --- |".repeat(width));
                out.push('\n');
            }
        }
        Ok(DocumentConverterResult::new(out))
    }
}
