use crate::{
    ConversionOptions, Converter, DocumentConverterResult, Error, PRIORITY_GENERIC_FILE_FORMAT,
    Result, StreamInfo,
};

/// Text-based formats that pass through unchanged.
const TEXT_EXTENSIONS: &[&str] = &[".txt", ".text", ".md", ".markdown", ".json", ".jsonl"];

/// Plain text, like MarkItDown's `PlainTextConverter`.
pub struct PlainTextConverter;

impl Converter for PlainTextConverter {
    fn accepts(&self, info: &StreamInfo) -> bool {
        info.extension
            .as_deref()
            .is_some_and(|e| TEXT_EXTENSIONS.contains(&e))
            || info
                .mimetype
                .as_deref()
                .is_some_and(|m| m.starts_with("text/"))
    }

    fn priority(&self) -> f64 {
        PRIORITY_GENERIC_FILE_FORMAT
    }

    fn convert(
        &self,
        bytes: &[u8],
        _info: &StreamInfo,
        _options: &ConversionOptions,
    ) -> Result<DocumentConverterResult> {
        let text = std::str::from_utf8(bytes)
            .map_err(|e| Error::Conversion(format!("input is not UTF-8: {e}")))?;
        Ok(DocumentConverterResult::new(text))
    }
}
