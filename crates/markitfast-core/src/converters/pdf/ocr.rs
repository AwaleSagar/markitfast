//! Scanned / image-only PDF page detection and opt-in OCR integration.
//!
//! In the default pure-Rust build (without the `ocr` feature), scanned pages
//! (pages with embedded raster images and little or no extractable text layer)
//! are detected without spawning subprocesses or panicking and degrade cleanly.
//!
//! When the `ocr` Cargo feature is enabled, callers may attach a custom
//! `PdfOcrBackend` to [`super::PdfConverter`] to run OCR on scanned pages.

#[cfg(feature = "ocr")]
use lopdf::{Dictionary, Document, Object};

#[cfg(feature = "ocr")]
use super::fonts::{resolve_dict, resolve_obj, resolve_stream};
#[cfg(feature = "ocr")]
use crate::Result;

/// Maximum non-whitespace extracted characters on a page with high image coverage
/// before it is still treated as a scanned / image-only page (e.g. a lone page number).
const MAX_SCANNED_TEXT_WITH_LARGE_IMAGE: usize = 15;
/// Minimum fraction of the page area covered by images for a sparse-text page
/// (1..15 characters) to be classified as scanned.
const LARGE_IMAGE_COVERAGE_THRESHOLD: f64 = 0.25;

/// Diagnostic summary for a page detected as scanned / image-only.
#[derive(Debug, Clone, PartialEq)]
pub struct ScannedPageInfo {
    /// 1-based page number within the PDF document.
    pub page_number: usize,
    /// Number of raster image XObjects or inline images rendered on the page.
    pub image_count: usize,
    /// Estimated fraction of the page area covered by images (`0.0..=1.0`).
    pub image_coverage: f64,
    /// Number of non-whitespace characters extracted from the text layer.
    pub extracted_chars: usize,
}

/// Returns `true` when a PDF page appears to be a scanned / image-only page.
///
/// A page is classified as scanned when:
/// - it renders at least one image and has zero extractable non-whitespace text, OR
/// - it renders at least one image covering >= 25% of the page area and has fewer
///   than 15 non-whitespace text characters (e.g. an isolated header or page number).
pub(crate) fn is_scanned_page(
    image_count: usize,
    image_coverage: f64,
    non_whitespace_chars: usize,
) -> bool {
    if image_count == 0 {
        return false;
    }
    non_whitespace_chars == 0
        || (non_whitespace_chars < MAX_SCANNED_TEXT_WITH_LARGE_IMAGE
            && image_coverage >= LARGE_IMAGE_COVERAGE_THRESHOLD)
}

/// Raw image payload extracted from a scanned PDF page for opt-in OCR backends.
#[cfg(feature = "ocr")]
#[derive(Debug, Clone)]
pub struct ScannedPageImage {
    /// 1-based page number within the PDF document.
    pub page_number: usize,
    /// Image width in pixels, if declared on the Image XObject.
    pub width: u32,
    /// Image height in pixels, if declared on the Image XObject.
    pub height: u32,
    /// Bits per color component (typically 1 or 8).
    pub bits_per_component: u8,
    /// PDF `/Filter` name (for example `"DCTDecode"` for JPEG or `"FlateDecode"`), if any.
    pub filter: Option<String>,
    /// Encoded or raw stream bytes of the Image XObject.
    pub bytes: Vec<u8>,
}

/// Pluggable OCR backend invoked for scanned PDF pages when the `ocr` feature is enabled.
///
/// Implementations may wrap a local OCR engine, neural model, or remote API without
/// pulling C libraries or subprocesses into `markitfast-core`'s default build.
#[cfg(feature = "ocr")]
pub trait PdfOcrBackend: Send + Sync {
    /// Recognize text from a raster image extracted from a scanned PDF page.
    ///
    /// # Errors
    ///
    /// Returns [`crate::Error`] if OCR recognition fails.
    fn recognize(&self, image: &ScannedPageImage, language: Option<&str>) -> Result<String>;
}

/// Extract Image XObject payloads from a page's `/Resources` chain for opt-in OCR.
#[cfg(feature = "ocr")]
pub(crate) fn extract_page_images(
    doc: &Document,
    resources_chain: &[&Dictionary],
    page_number: usize,
    max_image_bytes: usize,
) -> Vec<ScannedPageImage> {
    let mut images = Vec::new();
    let mut seen_names: Vec<Vec<u8>> = Vec::new();

    for resources in resources_chain {
        let Some(xobjs) = resources
            .get(b"XObject")
            .ok()
            .and_then(|o| resolve_dict(doc, o))
        else {
            continue;
        };

        for (name, val) in xobjs.iter() {
            if seen_names.iter().any(|n| n == name) {
                continue;
            }
            let Some(stream) = resolve_stream(doc, val) else {
                continue;
            };
            let is_image = stream
                .dict
                .get(b"Subtype")
                .ok()
                .and_then(|o| resolve_obj(doc, o))
                .and_then(|o| o.as_name().ok())
                == Some(b"Image");
            if !is_image {
                continue;
            }
            seen_names.push(name.clone());

            if stream.content.len() > max_image_bytes {
                continue;
            }

            let width = stream
                .dict
                .get(b"Width")
                .ok()
                .and_then(|o| resolve_obj(doc, o))
                .and_then(|o| o.as_i64().ok())
                .and_then(|v| u32::try_from(v).ok())
                .unwrap_or(0);
            let height = stream
                .dict
                .get(b"Height")
                .ok()
                .and_then(|o| resolve_obj(doc, o))
                .and_then(|o| o.as_i64().ok())
                .and_then(|v| u32::try_from(v).ok())
                .unwrap_or(0);
            let bits_per_component = stream
                .dict
                .get(b"BitsPerComponent")
                .ok()
                .and_then(|o| resolve_obj(doc, o))
                .and_then(|o| o.as_i64().ok())
                .and_then(|v| u8::try_from(v).ok())
                .unwrap_or(8);
            let filter = extract_first_filter_name(doc, &stream.dict);

            images.push(ScannedPageImage {
                page_number,
                width,
                height,
                bits_per_component,
                filter,
                bytes: stream.content.clone(),
            });
        }
    }

    images
}

#[cfg(feature = "ocr")]
fn extract_first_filter_name(doc: &Document, dict: &Dictionary) -> Option<String> {
    let filter_obj = dict.get(b"Filter").ok().and_then(|o| resolve_obj(doc, o))?;
    match filter_obj {
        Object::Name(n) => Some(String::from_utf8_lossy(n).into_owned()),
        Object::Array(arr) => arr
            .first()
            .and_then(|o| resolve_obj(doc, o))
            .and_then(|o| o.as_name().ok())
            .map(|n| String::from_utf8_lossy(n).into_owned()),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scanned_page_detection_distinguishes_text_and_image_pages() {
        assert!(!is_scanned_page(0, 0.0, 0));
        assert!(is_scanned_page(1, 0.15, 0));
        assert!(is_scanned_page(1, 0.80, 5));
        assert!(!is_scanned_page(1, 0.80, 120));
        assert!(!is_scanned_page(1, 0.05, 10));
    }
}
