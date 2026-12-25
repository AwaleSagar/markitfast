//! OCR backend that runs the built-in, pure-Rust engine.
//!
//! The engine and its models are compiled in, so nothing is installed,
//! downloaded or started. It reads printed Latin-script text; other scripts and
//! JPEG 2000, JBIG2 or two-dimensional Group 3 fax images need another backend.

use markitfast_ocr::decode::{
    DecodeLimits, decode_ccitt_fax, decode_jpeg_with, decode_raw_1bit, decode_raw_gray,
    decode_raw_rgb,
};
use markitfast_ocr::engine::Engine;
use markitfast_ocr::raster::Gray;

use super::ocr::{
    MAX_OCR_IMAGE_BYTES, MAX_OCR_IMAGE_DIMENSION, MAX_OCR_IMAGE_PIXELS, OcrImageFormat,
    PdfOcrBackend, ScannedPageImage, check_image_dimensions,
};
use super::tesseract::tesseract_language;
use crate::{Error, ResourceTracker, Result};

/// Tesseract codes of the languages the engine reads. All use the Latin script.
const LATIN_LANGUAGES: &[&str] = &[
    "afr", "cat", "ces", "cym", "dan", "deu", "eng", "est", "eus", "fin", "fra", "gle", "glg",
    "hrv", "hun", "ind", "isl", "ita", "lat", "lav", "lit", "mlt", "msa", "nld", "nor", "pol",
    "por", "ron", "slk", "slv", "spa", "sqi", "swa", "swe", "tur", "vie",
];

/// [`PdfOcrBackend`] that reads scanned pages with the engine built into markitfast.
///
/// Needs the `ocr-builtin` feature and no external program. Output is Markdown
/// with headings, lists and tables in reading order. Pages turned by 90, 180 or
/// 270 degrees are corrected.
///
/// The engine recognizes every Latin-script language without a hint.
/// [`crate::ConversionOptions::language`] is only checked: a language in another
/// script returns an error that names Tesseract, rather than wrong text.
///
/// ```no_run
/// use std::sync::Arc;
/// use markitfast_core::converters::PdfConverter;
/// use markitfast_core::converters::pdf::BuiltinOcr;
///
/// let pdf = PdfConverter::with_ocr_backend(Arc::new(BuiltinOcr::new()));
/// ```
#[derive(Debug, Clone, Default)]
pub struct BuiltinOcr {
    engine: Engine,
}

impl BuiltinOcr {
    /// Create the backend. Models are loaded when the first page is read.
    pub fn new() -> Self {
        Self::default()
    }

    fn run(
        &self,
        image: &ScannedPageImage,
        language: Option<&str>,
        tracker: Option<&ResourceTracker>,
    ) -> Result<String> {
        if let Some(tracker) = tracker {
            tracker.check_timeout()?;
        }
        if let Some(language) = language.map(str::trim).filter(|l| !l.is_empty()) {
            check_language(language)?;
        }
        if !self.supports(image) {
            return Ok(String::new());
        }

        let gray = decode(image)?;
        let mut expired = || tracker.is_some_and(|t| t.check_timeout().is_err());
        match self.engine.recognize_gray(&gray, Some(&mut expired)) {
            Ok(page) => Ok(page.markdown),
            Err(markitfast_ocr::Error::Cancelled) => {
                // Report the conversion's own timeout error.
                if let Some(tracker) = tracker {
                    tracker.check_timeout()?;
                }
                Err(Error::Conversion("built-in OCR was cancelled".into()))
            }
            Err(error) => Err(ocr_error(image, &error)),
        }
    }
}

impl PdfOcrBackend for BuiltinOcr {
    fn recognize(&self, image: &ScannedPageImage, language: Option<&str>) -> Result<String> {
        self.run(image, language, None)
    }

    fn recognize_bounded(
        &self,
        image: &ScannedPageImage,
        language: Option<&str>,
        tracker: &ResourceTracker,
    ) -> Result<String> {
        self.run(image, language, Some(tracker))
    }

    fn supports(&self, image: &ScannedPageImage) -> bool {
        match image.file_format() {
            Some(OcrImageFormat::Png | OcrImageFormat::Jpeg) => true,
            Some(OcrImageFormat::Tiff) => image.ccitt_k <= 0,
            Some(OcrImageFormat::Jpeg2000) | None => false,
        }
    }
}

/// Reject languages the engine would misread.
fn check_language(language: &str) -> Result<()> {
    let codes = tesseract_language(language)?;
    match codes.split('+').find(|c| !LATIN_LANGUAGES.contains(c)) {
        None => Ok(()),
        Some(code) => Err(Error::Conversion(format!(
            "the built-in OCR engine reads Latin-script languages only, not '{code}'; \
             use the Tesseract backend instead (--ocr=tesseract, or ocr=\"tesseract\" in Python)"
        ))),
    }
}

/// Decode a page image to gray pixels, within the shared OCR image limits.
fn decode(image: &ScannedPageImage) -> Result<Gray> {
    check_image_dimensions(image.width, image.height)?;
    let too_large = |_| Error::Conversion("image dimensions overflow".into());
    let width = usize::try_from(image.width).map_err(too_large)?;
    let height = usize::try_from(image.height).map_err(too_large)?;
    let max_pixels = usize::try_from(MAX_OCR_IMAGE_PIXELS).unwrap_or(usize::MAX);
    let mut limits = DecodeLimits {
        max_dimension: usize::try_from(MAX_OCR_IMAGE_DIMENSION).map_err(too_large)?,
        max_pixels,
        max_bytes: MAX_OCR_IMAGE_BYTES,
    };

    let decoded = match image.filter.as_deref() {
        Some("DCTDecode" | "DCT") => decode_jpeg_with(&image.bytes, Some(image.inverted), &limits),
        // Black runs are always ink, as in `ScannedPageImage::to_image_file`.
        Some("CCITTFaxDecode" | "CCF") => {
            decode_ccitt_fax(&image.bytes, width, height, image.ccitt_k, false, &limits)
        }
        _ => {
            // The PDF layer has already bounded and measured these samples; one
            // sample takes at most two bytes in each of three components.
            limits.max_bytes = max_pixels.saturating_mul(6);
            match (image.color_components, image.bits_per_component) {
                (1, 1) => decode_raw_1bit(&image.bytes, width, height, image.inverted, &limits),
                (3, 8) => decode_raw_rgb(&image.bytes, width, height, &limits),
                (3, 16) => decode_raw_rgb(&high_bytes(&image.bytes), width, height, &limits),
                (1, 8) => decode_raw_gray(&image.bytes, width, height, image.inverted, &limits),
                (1, 16) => {
                    let samples = high_bytes(&image.bytes);
                    decode_raw_gray(&samples, width, height, image.inverted, &limits)
                }
                (_, bits) => {
                    let samples = unpack_gray(&image.bytes, width, bits);
                    decode_raw_gray(&samples, width, height, image.inverted, &limits)
                }
            }
        }
    };
    decoded.map_err(|error| ocr_error(image, &error))
}

/// The most significant byte of each 16-bit sample.
fn high_bytes(samples: &[u8]) -> Vec<u8> {
    samples.iter().step_by(2).copied().collect()
}

/// Expand rows of packed 2- or 4-bit gray samples to one byte per pixel.
fn unpack_gray(packed: &[u8], width: usize, bits: u8) -> Vec<u8> {
    let bits = if bits == 2 { 2u8 } else { 4u8 };
    let max = (1u8 << bits) - 1;
    let per_byte = usize::from(8 / bits);
    let mut out = Vec::with_capacity(packed.len().saturating_mul(per_byte));
    for row in packed.chunks(width.div_ceil(per_byte).max(1)) {
        let samples = row.iter().flat_map(|&byte| {
            (1..=8 / bits).map(move |i| ((byte >> (8 - i * bits)) & max) * (255 / max))
        });
        out.extend(samples.take(width));
    }
    out
}

fn ocr_error(image: &ScannedPageImage, error: &markitfast_ocr::Error) -> Error {
    let message = format!("page {}: built-in OCR failed: {error}", image.page_number);
    match error {
        markitfast_ocr::Error::LimitExceeded { .. } => Error::PdfLimitExceeded(message),
        _ => Error::Conversion(message),
    }
}

#[cfg(test)]
mod tests {
    use std::time::{Duration, Instant};

    use super::*;
    use crate::ConversionOptions;

    fn gray_image(bits: u8, bytes: Vec<u8>, width: u32, height: u32) -> ScannedPageImage {
        ScannedPageImage {
            page_number: 3,
            width,
            height,
            bits_per_component: bits,
            filter: None,
            bytes,
            color_components: 1,
            inverted: false,
            ccitt_k: 0,
        }
    }

    #[test]
    fn latin_languages_pass_and_others_name_tesseract() {
        for language in ["en", "eng", "de-CH", "deu+eng", "pt-BR", "pol"] {
            check_language(language).unwrap();
        }
        for language in ["ru", "chi_sim", "eng+ara", "ja"] {
            let message = check_language(language).unwrap_err().to_string();
            assert!(message.contains("--ocr=tesseract"), "{message}");
        }
        assert!(check_language("--psm 0").is_err());
    }

    #[test]
    fn every_supported_sample_depth_decodes_to_gray() {
        // Two rows of three pixels: black, gray, white; then the reverse.
        let cases = [
            (2, vec![0b0001_1100, 0b1101_0000], [0, 85, 255, 255, 85, 0]),
            (4, vec![0x07, 0xF0, 0xF7, 0x00], [0, 119, 255, 255, 119, 0]),
            (
                8,
                vec![0, 128, 255, 255, 128, 0],
                [0, 128, 255, 255, 128, 0],
            ),
            (
                16,
                vec![0, 9, 128, 9, 255, 9, 255, 9, 128, 9, 0, 9],
                [0, 128, 255, 255, 128, 0],
            ),
        ];
        for (bits, bytes, expected) in cases {
            let mut image = gray_image(bits, bytes, 3, 2);
            assert_eq!(decode(&image).unwrap().as_slice(), expected, "{bits} bits");
            image.inverted = true;
            let flipped = expected.map(|v| 255 - v);
            assert_eq!(decode(&image).unwrap().as_slice(), flipped, "{bits} bits");
        }
        let bilevel = gray_image(1, vec![0b0110_0000, 0b1000_0000], 3, 2);
        assert_eq!(
            decode(&bilevel).unwrap().as_slice(),
            [0, 255, 255, 255, 0, 0]
        );
    }

    #[test]
    fn unreadable_encodings_are_skipped_and_corrupt_images_are_errors() {
        let ocr = BuiltinOcr::new();
        let mut image = gray_image(8, vec![1, 2, 3], 64, 64);
        for filter in ["JPXDecode", "JBIG2Decode"] {
            image.filter = Some(filter.into());
            assert!(!ocr.supports(&image));
            assert_eq!(ocr.recognize(&image, None).unwrap(), "");
        }
        image.filter = Some("DCTDecode".into());
        let message = ocr.recognize(&image, None).unwrap_err().to_string();
        assert!(message.contains("page 3: built-in OCR failed"), "{message}");
        // Samples shorter than the declared size.
        image.filter = None;
        assert!(ocr.recognize(&image, None).is_err());
        image.width = MAX_OCR_IMAGE_DIMENSION + 1;
        assert!(matches!(
            ocr.recognize(&image, None),
            Err(Error::PdfLimitExceeded(_))
        ));
    }

    #[test]
    fn a_deadline_stops_a_page_that_is_being_read() {
        // Random-looking strokes on a large page: far more work than the limit allows.
        let (width, height) = (5000u32, 5000u32);
        let bytes = (0..height)
            .flat_map(|y| {
                (0..width).map(move |x| {
                    let ink = y % 60 < 30 && (x / 7 + y / 11) % 3 == 0;
                    if ink { 0 } else { 255 }
                })
            })
            .collect();
        let image = gray_image(8, bytes, width, height);
        let ocr = BuiltinOcr::new();
        let limit = Duration::from_millis(5);
        let options = ConversionOptions::default().with_timeout(limit);
        let start = Instant::now();
        let error = ocr
            .recognize_bounded(&image, None, &ResourceTracker::from_options(&options))
            .unwrap_err();
        assert!(matches!(error, Error::Timeout { .. }), "{error:?}");
        assert!(start.elapsed() >= limit, "the page was never started");
    }
}
