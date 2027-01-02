//! Built-in converters and shared converter helpers.
//!
//! The port order is in `docs/PLAN.md`, phase 3, and the exact MarkItDown `v0.1.10`
//! priority order is documented in `docs/COMPATIBILITY_SPEC.md`.

pub mod audio;
mod csv;
mod docx;
mod epub;
pub mod html;
pub mod image;
mod ipynb;
mod json;
mod media;
mod msg;
mod ooxml;
#[cfg(feature = "pdf")]
pub mod pdf;
mod plain_text;
mod pptx;
mod rss;
pub mod services;
mod wikipedia;
mod xlsx;
mod xml;
mod zip_archive;

pub use self::audio::{AudioConverter, AudioMetadata, AudioTranscriber};
#[cfg(any(feature = "audio", feature = "llm"))]
pub use self::audio::{WhisperApiConfig, WhisperHttpTranscriber};
pub use self::csv::CsvConverter;
pub use self::docx::DocxConverter;
pub use self::epub::EpubConverter;
pub use self::html::HtmlConverter;
pub use self::image::{ImageCaptioner, ImageConverter, ImageMetadata};
#[cfg(feature = "llm")]
pub use self::image::{OpenAiVisionCaptioner, OpenAiVisionConfig};
pub use self::ipynb::IpynbConverter;
pub use self::json::JsonConverter;
pub use self::msg::OutlookMsgConverter;
#[cfg(feature = "pdf")]
pub use self::pdf::PdfConverter;
#[cfg(all(feature = "pdf", feature = "ocr"))]
pub use self::pdf::{TesseractOcr, VisionOcrBackend};
pub use self::plain_text::PlainTextConverter;
pub use self::pptx::PptxConverter;
pub use self::rss::RssConverter;
#[cfg(feature = "llm")]
pub use self::services::HttpYouTubeTranscriptFetcher;
pub use self::services::{
    BingSerpConverter, ContentUnderstandingClient, ContentUnderstandingConfig,
    ContentUnderstandingContentItem, ContentUnderstandingConverter, ContentUnderstandingFileType,
    ContentUnderstandingModality, ContentUnderstandingRequest, ContentUnderstandingResponse,
    DocumentIntelligenceClient, DocumentIntelligenceConfig, DocumentIntelligenceConverter,
    DocumentIntelligenceFileType, DocumentIntelligenceRequest, DocumentIntelligenceResponse,
    YouTubeCaptionTrack, YouTubeConverter, YouTubeTranscriptFetcher,
};
pub use self::wikipedia::WikipediaConverter;
pub use self::xlsx::{XlsConverter, XlsxConverter};
pub use self::xml::XmlConverter;
pub use self::zip_archive::ZipConverter;

use crate::{Error, Result};

/// Resolve a charset hint: a WHATWG label, a Python codec name such as
/// `utf-16-le` or `euc_kr` (the CLI and Python package pass those through), or
/// a numeric Windows code page.
pub(crate) fn encoding_for_hint(hint: &str) -> Option<&'static encoding_rs::Encoding> {
    let lookup = |label: &str| encoding_rs::Encoding::for_label(label.as_bytes());
    lookup(hint).or_else(|| {
        let name = hint.to_ascii_lowercase().replace('_', "-");
        let label = match name.as_str() {
            "utf-8-sig" => "utf-8",
            "utf-16-le" => "utf-16le",
            "utf-16-be" => "utf-16be",
            "latin-1" => "latin1",
            "iso2022-jp" => "iso-2022-jp",
            "mac-roman" => "macintosh",
            other => other,
        };
        lookup(label).or_else(|| {
            name.strip_prefix("cp")
                .or_else(|| name.strip_prefix("windows-"))
                .and_then(|num| num.parse::<u16>().ok())
                .and_then(codepage::to_encoding)
        })
    })
}

/// Decode `bytes` to UTF-8 text using an optional `charset_hint`, BOM detection,
/// or UTF-8 detection. Bytes that are not UTF-8 use the encoding named by an XML
/// declaration, falling back to CP932 and Windows-1252 detection.
///
/// Strips any leading UTF-8/UTF-16 BOM. When `charset_hint` is supplied, resolves
/// it as a WHATWG label, a Python codec name or a numeric Windows code page.
///
/// # Errors
///
/// Returns [`Error::Conversion`] if `charset_hint` names an unknown encoding.
pub fn decode_text(bytes: &[u8], charset_hint: Option<&str>) -> Result<String> {
    if bytes.is_empty() {
        return Ok(String::new());
    }

    if let Some(hint) = charset_hint.map(str::trim).filter(|s| !s.is_empty()) {
        let encoding = encoding_for_hint(hint)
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
        Err(err) => {
            let encoding = crate::detect::legacy_charset(bytes, err.valid_up_to())
                .map_or(encoding_rs::WINDOWS_1252, |(_, encoding)| encoding);
            Ok(encoding.decode(bytes).0.into_owned())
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

/// Decode the two events used for XML character data. Resolve only predefined
/// and numeric references, never entities declared in untrusted documents.
fn xml_text<'a>(event: &'a quick_xml::events::Event<'_>) -> std::borrow::Cow<'a, str> {
    use quick_xml::events::Event;
    use std::borrow::Cow;
    match event {
        Event::Text(text) => String::from_utf8_lossy(text),
        Event::GeneralRef(entity) => {
            if let Ok(Some(ch)) = entity.resolve_char_ref() {
                return Cow::Owned(ch.to_string());
            }
            let name = String::from_utf8_lossy(entity);
            match quick_xml::escape::resolve_xml_entity(&name) {
                Some(text) => Cow::Borrowed(text),
                None => Cow::Owned(format!("&{name};")),
            }
        }
        _ => Cow::Borrowed(""),
    }
}
