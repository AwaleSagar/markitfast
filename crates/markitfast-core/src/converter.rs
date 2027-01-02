//! Core converter traits and data types matching Microsoft MarkItDown.

use std::path::Path;
use std::time::Duration;

use crate::Result;
use crate::limits::{
    ArchiveLimits, ConversionContext, DEFAULT_MAX_INPUT_BYTES, DEFAULT_MAX_NESTING_DEPTH,
    DEFAULT_MAX_UNPACKED_BYTES, PdfLimits,
};

/// Priority for converters targeting a specific file format (matches MarkItDown's `0.0`).
pub const PRIORITY_SPECIFIC_FILE_FORMAT: f64 = 0.0;

/// Priority for generic fallback converters such as HTML, ZIP, and plain text (matches MarkItDown's `10.0`).
pub const PRIORITY_GENERIC_FILE_FORMAT: f64 = 10.0;

/// What is known about an input before conversion.
///
/// Mirrors MarkItDown `v0.1.10`'s `StreamInfo` fields (`extension`, `mimetype`,
/// `charset`, `filename`, `local_path`, and `url`).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct StreamInfo {
    /// Lower-case extension including the dot, e.g. `".csv"`.
    pub extension: Option<String>,
    /// MIME type, e.g. `"text/csv"`, if known.
    pub mimetype: Option<String>,
    /// Original file name, if known.
    pub filename: Option<String>,
    /// Text encoding, e.g. `"utf-8"`, if known.
    pub charset: Option<String>,
    /// Local filesystem path, if the input was read from disk.
    pub local_path: Option<String>,
    /// Source URL, if the input was fetched from or associated with a URL.
    pub url: Option<String>,
}

impl StreamInfo {
    /// Build stream info from a file path (extension, file name, and local path).
    pub fn from_path(path: &Path) -> Self {
        Self {
            extension: path
                .extension()
                .map(|e| format!(".{}", e.to_string_lossy().to_lowercase())),
            filename: path.file_name().map(|f| f.to_string_lossy().into_owned()),
            local_path: Some(path.to_string_lossy().into_owned()),
            ..Default::default()
        }
    }

    /// Build stream info from an extension, with or without the leading dot.
    pub fn with_extension(ext: &str) -> Self {
        Self {
            extension: normalize_extension(ext),
            ..Default::default()
        }
    }

    /// Build stream info from a MIME type (optionally containing a `; charset=...` parameter).
    pub fn with_mimetype(mimetype: &str) -> Self {
        let (essence, charset) = parse_mimetype_and_charset(mimetype);
        Self {
            mimetype: essence,
            charset,
            ..Default::default()
        }
    }

    /// Build stream info from a source URL, inferring file name and extension from its path when present.
    pub fn with_url(url_str: &str) -> Self {
        let mut info = Self {
            url: Some(url_str.to_string()),
            ..Default::default()
        };
        if let Ok(parsed) = url::Url::parse(url_str)
            && let Some(segment) = parsed
                .path_segments()
                .and_then(|mut segments| segments.next_back())
                .filter(|s| !s.is_empty())
        {
            let decoded = percent_encoding::percent_decode_str(segment)
                .decode_utf8_lossy()
                .into_owned();
            let path = Path::new(&decoded);
            info.extension = path
                .extension()
                .map(|e| format!(".{}", e.to_string_lossy().to_lowercase()));
            info.filename = Some(decoded);
        }
        info
    }

    /// Return a copy of `self` with every `Some(...)` field from `overlay` applied on top.
    ///
    /// Matches MarkItDown's `StreamInfo.copy_and_update(...)`.
    #[must_use]
    pub fn copy_and_update(&self, overlay: &Self) -> Self {
        Self {
            extension: overlay.extension.clone().or_else(|| self.extension.clone()),
            mimetype: overlay.mimetype.clone().or_else(|| self.mimetype.clone()),
            filename: overlay.filename.clone().or_else(|| self.filename.clone()),
            charset: overlay.charset.clone().or_else(|| self.charset.clone()),
            local_path: overlay
                .local_path
                .clone()
                .or_else(|| self.local_path.clone()),
            url: overlay.url.clone().or_else(|| self.url.clone()),
        }
    }

    /// Return the base MIME type (lowercased, without parameters such as `; charset=...`).
    pub fn mimetype_essence(&self) -> Option<&str> {
        self.mimetype
            .as_deref()
            .and_then(|m| m.split(';').next())
            .map(str::trim)
            .filter(|m| !m.is_empty())
    }
}

/// Normalize an extension string to lowercase with a leading dot.
pub(crate) fn normalize_extension(ext: &str) -> Option<String> {
    let trimmed = ext.trim().trim_start_matches('.');
    if trimmed.is_empty() {
        return None;
    }
    Some(format!(".{}", trimmed.to_lowercase()))
}

/// Split a `Content-Type` / MIME string into its lowercase essence and optional `charset` parameter.
pub(crate) fn parse_mimetype_and_charset(raw: &str) -> (Option<String>, Option<String>) {
    let mut parts = raw.split(';');
    let essence = parts
        .next()
        .map(|s| s.trim().to_lowercase())
        .filter(|s| !s.is_empty());
    let mut charset = None;
    for param in parts {
        if let Some((k, v)) = param.split_once('=')
            && k.trim().eq_ignore_ascii_case("charset")
        {
            let value = v.trim().trim_matches('"').trim_matches('\'');
            if !value.is_empty() {
                charset = Some(value.to_lowercase());
            }
        }
    }
    (essence, charset)
}

/// Limits and switches that apply to every conversion.
#[derive(Debug, Clone)]
pub struct ConversionOptions {
    /// Inputs larger than this are refused while reading.
    pub max_input_bytes: usize,
    /// Upper bound on cumulative bytes unpacked from archives (ZIP, DOCX, ...).
    ///
    /// Combined with [`ArchiveLimits::max_total_bytes`] via `min` so both
    /// legacy options and MarkItDown-style [`ArchiveLimits`] are respected.
    pub max_unpacked_bytes: usize,
    /// Maximum nesting depth for archives inside archives.
    ///
    /// Combined with [`ArchiveLimits::max_depth`] via `min`.
    pub max_nesting_depth: u32,
    /// Optional wall-clock timeout for a conversion.
    pub timeout: Option<Duration>,
    /// Whether to preserve full `data:` URIs for embedded images instead of truncating them.
    pub keep_data_uris: bool,
    /// Optional DOCX style map string (matching MarkItDown's `style_map`).
    pub style_map: Option<String>,
    /// Detailed archive safety limits matching MarkItDown `v0.1.10`.
    pub archive_limits: ArchiveLimits,
    /// Detailed PDF safety limits matching MarkItDown `v0.1.10`.
    pub pdf_limits: PdfLimits,
    /// When `true`, fail instead of falling back on deeply nested HTML.
    pub strict: bool,
    /// Optional prompt override for LLM-generated image descriptions.
    pub llm_prompt: Option<String>,
    /// Optional BCP-47 language hint for audio transcription, OCR, or transcripts.
    pub language: Option<String>,
    /// When `true`, report PDF pages that have no text layer (scanned or
    /// image-only pages that OCR did not recover) in
    /// [`DocumentConverterResult::warnings`].
    ///
    /// Off by default. It never changes the Markdown output.
    pub warn_on_scanned_pages: bool,
    /// When `true`, add Cc, Bcc, the date and attachment names to Outlook `.msg`
    /// output, and show Exchange senders by SMTP address.
    ///
    /// Off by default, so default output stays identical to MarkItDown.
    pub email_details: bool,
}

impl Default for ConversionOptions {
    fn default() -> Self {
        Self {
            max_input_bytes: DEFAULT_MAX_INPUT_BYTES,
            max_unpacked_bytes: DEFAULT_MAX_UNPACKED_BYTES,
            max_nesting_depth: DEFAULT_MAX_NESTING_DEPTH,
            timeout: None,
            keep_data_uris: false,
            style_map: None,
            archive_limits: ArchiveLimits::default(),
            pdf_limits: PdfLimits::default(),
            strict: false,
            llm_prompt: None,
            language: None,
            warn_on_scanned_pages: false,
            email_details: false,
        }
    }
}

impl ConversionOptions {
    /// Return a copy of `self` with [`ArchiveLimits`] replaced and the legacy
    /// `max_unpacked_bytes` / `max_nesting_depth` fields synchronized to match.
    #[must_use]
    pub fn with_archive_limits(mut self, limits: ArchiveLimits) -> Self {
        self.max_unpacked_bytes = limits.max_total_bytes;
        self.max_nesting_depth = limits.max_depth;
        self.archive_limits = limits;
        self
    }

    /// Return a copy of `self` with [`PdfLimits`] replaced.
    #[must_use]
    pub fn with_pdf_limits(mut self, limits: PdfLimits) -> Self {
        self.pdf_limits = limits;
        self
    }

    /// Return a copy of `self` with `timeout` set.
    #[must_use]
    pub fn with_timeout(mut self, timeout: Duration) -> Self {
        self.timeout = Some(timeout);
        self
    }

    /// Return a copy of `self` with `keep_data_uris` set.
    #[must_use]
    pub fn with_keep_data_uris(mut self, keep_data_uris: bool) -> Self {
        self.keep_data_uris = keep_data_uris;
        self
    }

    /// Return a copy of `self` with `language` set.
    #[must_use]
    pub fn with_language(mut self, language: impl Into<String>) -> Self {
        self.language = Some(language.into());
        self
    }

    /// Return a copy of `self` with [`Self::warn_on_scanned_pages`] set.
    #[must_use]
    pub fn with_warn_on_scanned_pages(mut self, warn: bool) -> Self {
        self.warn_on_scanned_pages = warn;
        self
    }

    /// Return a copy of `self` with [`Self::email_details`] set.
    #[must_use]
    pub fn with_email_details(mut self, email_details: bool) -> Self {
        self.email_details = email_details;
        self
    }

    /// Effective cumulative unpacked byte cap across archives.
    ///
    /// Uses [`ArchiveLimits::max_total_bytes`] when [`Self::max_unpacked_bytes`] is left
    /// at its default, or the tighter of the two when [`Self::max_unpacked_bytes`] was
    /// explicitly lowered.
    pub fn effective_max_unpacked_bytes(&self) -> usize {
        if self.max_unpacked_bytes == DEFAULT_MAX_UNPACKED_BYTES {
            self.archive_limits.max_total_bytes
        } else {
            self.max_unpacked_bytes
                .min(self.archive_limits.max_total_bytes)
        }
    }

    /// Effective maximum archive nesting depth.
    ///
    /// Uses [`ArchiveLimits::max_depth`] when [`Self::max_nesting_depth`] is left at its
    /// default (`16`), or the tighter of the two when [`Self::max_nesting_depth`] was
    /// explicitly lowered.
    pub fn effective_max_nesting_depth(&self) -> u32 {
        if self.max_nesting_depth == DEFAULT_MAX_NESTING_DEPTH {
            self.archive_limits.max_depth
        } else {
            self.max_nesting_depth.min(self.archive_limits.max_depth)
        }
    }
}

/// What a [`ConversionWarning`] is about.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum WarningKind {
    /// A PDF page has no usable text layer (scanned or image-only) and OCR
    /// did not recover any text for it.
    ScannedPage,
}

impl WarningKind {
    /// A stable `snake_case` identifier, e.g. `"scanned_page"`.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::ScannedPage => "scanned_page",
        }
    }
}

/// A non-fatal problem found during a conversion.
///
/// Warnings are only collected when an option asks for them, such as
/// [`ConversionOptions::warn_on_scanned_pages`], so default output stays
/// identical to MarkItDown.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct ConversionWarning {
    /// What the warning is about.
    pub kind: WarningKind,
    /// The 1-based page number the warning refers to, if any.
    pub page: Option<usize>,
    /// A human-readable description.
    pub message: String,
}

impl ConversionWarning {
    /// Create a warning.
    pub fn new(kind: WarningKind, page: Option<usize>, message: impl Into<String>) -> Self {
        Self {
            kind,
            page,
            message: message.into(),
        }
    }
}

impl std::fmt::Display for ConversionWarning {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}

/// The output, matching MarkItDown's `DocumentConverterResult`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DocumentConverterResult {
    /// The converted Markdown.
    pub markdown: String,
    /// The document title, if the format carries one.
    pub title: Option<String>,
    /// Non-fatal problems reported during the conversion.
    ///
    /// Empty unless an opt-in option such as
    /// [`ConversionOptions::warn_on_scanned_pages`] is set.
    pub warnings: Vec<ConversionWarning>,
}

impl DocumentConverterResult {
    /// A result with Markdown and no title.
    pub fn new(markdown: impl Into<String>) -> Self {
        Self {
            markdown: markdown.into(),
            title: None,
            warnings: Vec::new(),
        }
    }

    /// A result with Markdown and an optional title.
    pub fn with_title(markdown: impl Into<String>, title: Option<String>) -> Self {
        Self {
            markdown: markdown.into(),
            title,
            warnings: Vec::new(),
        }
    }

    /// Return `self` with `warnings` appended.
    #[must_use]
    pub fn with_warnings(mut self, warnings: impl IntoIterator<Item = ConversionWarning>) -> Self {
        self.warnings.extend(warnings);
        self
    }
}

/// One input format converter.
pub trait Converter: Send + Sync {
    /// Whether this converter handles the input described by `info`.
    fn accepts(&self, info: &StreamInfo) -> bool;

    /// Whether this converter handles `bytes` and `info`.
    ///
    /// Defaults to [`Self::accepts`]. Content-aware converters (such as PDF rejecting
    /// ZIP signatures, RSS inspecting XML roots, or IPYNB checking JSON keys) may
    /// override this to inspect the leading bytes without copying.
    fn accepts_bytes(&self, bytes: &[u8], info: &StreamInfo) -> bool {
        let _ = bytes;
        self.accepts(info)
    }

    /// Dispatch priority. Lower values run first.
    ///
    /// Defaults to [`PRIORITY_SPECIFIC_FILE_FORMAT`] (`0.0`). Generic fallback
    /// converters (HTML, ZIP, plain text) should return [`PRIORITY_GENERIC_FILE_FORMAT`] (`10.0`).
    fn priority(&self) -> f64 {
        PRIORITY_SPECIFIC_FILE_FORMAT
    }

    /// Convert the input to Markdown.
    ///
    /// # Errors
    ///
    /// Returns a [`crate::Error`] if the input is malformed, exceeds safety limits,
    /// or requires a disabled feature.
    fn convert(
        &self,
        bytes: &[u8],
        info: &StreamInfo,
        options: &ConversionOptions,
    ) -> Result<DocumentConverterResult>;

    /// Convert the input using a shared [`ConversionContext`] for cumulative
    /// resource tracking, timeouts, and recursive sub-conversions.
    ///
    /// Defaults to invoking [`Self::convert`] with `ctx.options()`.
    ///
    /// # Errors
    ///
    /// Returns a [`crate::Error`] on failure or resource limit violation.
    fn convert_with_context(
        &self,
        bytes: &[u8],
        info: &StreamInfo,
        ctx: &ConversionContext<'_>,
    ) -> Result<DocumentConverterResult> {
        ctx.check_timeout()?;
        self.convert(bytes, info, ctx.options())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stream_info_copy_and_update_overlays_present_fields() {
        let base = StreamInfo {
            extension: Some(".txt".into()),
            mimetype: Some("text/plain".into()),
            filename: Some("notes.txt".into()),
            charset: None,
            local_path: Some("/tmp/notes.txt".into()),
            url: None,
        };
        let overlay = StreamInfo {
            charset: Some("utf-8".into()),
            url: Some("https://example.com/notes.txt".into()),
            ..Default::default()
        };
        let merged = base.copy_and_update(&overlay);
        assert_eq!(merged.extension.as_deref(), Some(".txt"));
        assert_eq!(merged.charset.as_deref(), Some("utf-8"));
        assert_eq!(merged.local_path.as_deref(), Some("/tmp/notes.txt"));
        assert_eq!(merged.url.as_deref(), Some("https://example.com/notes.txt"));
    }

    #[test]
    fn stream_info_with_url_extracts_filename_and_extension() {
        let info = StreamInfo::with_url("https://example.com/docs/my%20report.PDF?raw=1");
        assert_eq!(info.extension.as_deref(), Some(".pdf"));
        assert_eq!(info.filename.as_deref(), Some("my report.PDF"));
        assert_eq!(
            info.url.as_deref(),
            Some("https://example.com/docs/my%20report.PDF?raw=1")
        );
    }

    #[test]
    fn stream_info_with_mimetype_extracts_charset() {
        let info = StreamInfo::with_mimetype("Text/HTML; charset=\"UTF-8\"");
        assert_eq!(info.mimetype.as_deref(), Some("text/html"));
        assert_eq!(info.charset.as_deref(), Some("utf-8"));
    }
}
