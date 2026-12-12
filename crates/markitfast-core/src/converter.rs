use std::path::Path;

use crate::Result;

/// What is known about an input before conversion.
#[derive(Debug, Clone, Default)]
pub struct StreamInfo {
    /// Lower-case extension including the dot, e.g. ".csv".
    pub extension: Option<String>,
    /// MIME type, e.g. "text/csv", if known.
    pub mimetype: Option<String>,
    /// Original file name, if known.
    pub filename: Option<String>,
    /// Text encoding, e.g. "utf-8", if known.
    pub charset: Option<String>,
}

impl StreamInfo {
    /// Build stream info from a file path (extension and file name).
    pub fn from_path(path: &Path) -> Self {
        Self {
            extension: path
                .extension()
                .map(|e| format!(".{}", e.to_string_lossy().to_lowercase())),
            filename: path.file_name().map(|f| f.to_string_lossy().into_owned()),
            ..Default::default()
        }
    }

    /// Build stream info from an extension, with or without the leading dot.
    pub fn with_extension(ext: &str) -> Self {
        let ext = ext.trim_start_matches('.').to_lowercase();
        Self {
            extension: Some(format!(".{ext}")),
            ..Default::default()
        }
    }
}

/// Limits and switches that apply to every conversion.
#[derive(Debug, Clone)]
pub struct ConversionOptions {
    /// Inputs larger than this are refused.
    pub max_input_bytes: usize,
    /// Upper bound on bytes unpacked from archives (ZIP, DOCX, ...).
    pub max_unpacked_bytes: usize,
    /// Maximum nesting depth for archives inside archives.
    pub max_nesting_depth: u32,
}

impl Default for ConversionOptions {
    fn default() -> Self {
        Self {
            max_input_bytes: 512 * 1024 * 1024,
            max_unpacked_bytes: 2 * 1024 * 1024 * 1024,
            max_nesting_depth: 8,
        }
    }
}

/// The output, matching MarkItDown's `DocumentConverterResult`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DocumentConverterResult {
    /// The converted Markdown.
    pub markdown: String,
    /// The document title, if the format carries one.
    pub title: Option<String>,
}

impl DocumentConverterResult {
    /// A result with Markdown and no title.
    pub fn new(markdown: impl Into<String>) -> Self {
        Self {
            markdown: markdown.into(),
            title: None,
        }
    }
}

/// One input format.
pub trait Converter: Send + Sync {
    /// Whether this converter handles the input described by `info`.
    fn accepts(&self, info: &StreamInfo) -> bool;

    /// Convert the input to Markdown.
    fn convert(
        &self,
        bytes: &[u8],
        info: &StreamInfo,
        options: &ConversionOptions,
    ) -> Result<DocumentConverterResult>;
}
