//! Built-in converters and shared converter helpers.
//!
//! The port order is in `docs/PLAN.md`, phase 3, and the exact MarkItDown `v0.1.10`
//! priority order is documented in `docs/COMPATIBILITY_SPEC.md`.

pub mod audio;
mod csv;
pub mod image;
mod plain_text;
pub mod services;

pub use self::csv::CsvConverter;
pub use audio::{AudioConverter, AudioMetadata, AudioTranscriber};
#[cfg(any(feature = "audio", feature = "llm"))]
pub use audio::{WhisperApiConfig, WhisperHttpTranscriber};
pub use image::{ImageCaptioner, ImageConverter, ImageMetadata};
#[cfg(feature = "llm")]
pub use image::{OpenAiVisionCaptioner, OpenAiVisionConfig};
pub use plain_text::PlainTextConverter;
#[cfg(feature = "llm")]
pub use services::HttpYouTubeTranscriptFetcher;
pub use services::{
    BingSerpConverter, ContentUnderstandingClient, ContentUnderstandingConfig,
    ContentUnderstandingContentItem, ContentUnderstandingConverter, ContentUnderstandingFileType,
    ContentUnderstandingModality, ContentUnderstandingRequest, ContentUnderstandingResponse,
    DocumentIntelligenceClient, DocumentIntelligenceConfig, DocumentIntelligenceConverter,
    DocumentIntelligenceFileType, DocumentIntelligenceRequest, DocumentIntelligenceResponse,
    YouTubeCaptionTrack, YouTubeConverter, YouTubeTranscriptFetcher,
};

use crate::{Error, Result};

/// Escape characters that would break a Markdown table cell.
pub(crate) fn escape_cell(s: &str) -> String {
    crate::markdown::escape_table_cell(s)
}

/// Decode `bytes` to UTF-8 text using an optional `charset_hint`, BOM detection,
/// or UTF-8 fallback.
///
/// Strips any leading UTF-8/UTF-16 BOM. When `charset_hint` is supplied, resolves
/// it via `encoding_rs` (or numeric Windows code pages via `codepage`).
///
/// # Errors
///
/// Returns [`Error::Conversion`] if `charset_hint` names an unknown encoding.
pub fn decode_text(bytes: &[u8], charset_hint: Option<&str>) -> Result<String> {
    if bytes.is_empty() {
        return Ok(String::new());
    }

    if let Some(hint) = charset_hint.map(str::trim).filter(|s| !s.is_empty()) {
        let encoding = encoding_rs::Encoding::for_label(hint.as_bytes())
            .or_else(|| {
                hint.strip_prefix("cp")
                    .or_else(|| hint.strip_prefix("CP"))
                    .or_else(|| hint.strip_prefix("windows-"))
                    .and_then(|num| num.parse::<u16>().ok())
                    .and_then(codepage::to_encoding)
            })
            .ok_or_else(|| Error::Conversion(format!("unsupported text charset: {hint}")))?;
        let (cow, _, _) = encoding.decode(bytes);
        return Ok(cow.strip_prefix('\u{FEFF}').unwrap_or(&cow).to_string());
    }

    if let Some((encoding, bom_len)) = encoding_rs::Encoding::for_bom(bytes) {
        let body = bytes.get(bom_len..).unwrap_or(&[]);
        let (cow, _) = encoding.decode_without_bom_handling(body);
        return Ok(cow.into_owned());
    }

    match std::str::from_utf8(bytes) {
        Ok(s) => Ok(s.strip_prefix('\u{FEFF}').unwrap_or(s).to_string()),
        Err(_) => {
            let (cow, _, _) = encoding_rs::UTF_8.decode(bytes);
            Ok(cow.strip_prefix('\u{FEFF}').unwrap_or(&cow).to_string())
        }
    }
}

/// Decode `bytes` using a numeric Windows code page identifier (e.g. `1252`, `1251`, `50220`).
///
/// Falls back to `WINDOWS_1252` when the code page is unknown.
pub fn decode_windows_codepage(bytes: &[u8], cp: u16) -> String {
    let encoding = codepage::to_encoding(cp).unwrap_or(encoding_rs::WINDOWS_1252);
    let (cow, _, _) = encoding.decode(bytes);
    cow.into_owned()
}
