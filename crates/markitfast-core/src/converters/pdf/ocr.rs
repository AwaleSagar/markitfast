//! Scanned / image-only PDF page detection and opt-in OCR integration.
//!
//! In the default pure-Rust build (without the `ocr` feature), scanned pages
//! (pages with embedded raster images and little or no extractable text layer)
//! are detected without spawning subprocesses or panicking and degrade cleanly.
//! [`crate::ConversionOptions::warn_on_scanned_pages`] reports them.
//!
//! When the `ocr` Cargo feature is enabled, callers may attach a
//! `PdfOcrBackend` to [`super::PdfConverter`] to run OCR on scanned pages.
//! Two backends ship: `TesseractOcr` runs the `tesseract` command, and
//! `VisionOcrBackend` sends the page image to any
//! [`crate::converters::ImageCaptioner`], such as the
//! OpenAI-compatible vision client behind the `llm` feature.

#[cfg(feature = "ocr")]
use std::io::Write as _;
#[cfg(feature = "ocr")]
use std::sync::Arc;

#[cfg(feature = "ocr")]
use lopdf::{Dictionary, Document, Object};

#[cfg(feature = "ocr")]
use super::content::{ExtractionBudget, decompress_stream_bounded};
#[cfg(feature = "ocr")]
use super::fonts::{obj_as_f64, resolve_dict, resolve_obj, resolve_stream};
#[cfg(feature = "ocr")]
use crate::converters::image::ImageCaptioner;
#[cfg(feature = "ocr")]
use crate::{Error, ResourceTracker, Result, StreamInfo};

/// Maximum non-whitespace extracted characters on a page with high image coverage
/// before it is still treated as a scanned / image-only page (e.g. a lone page number).
const MAX_SCANNED_TEXT_WITH_LARGE_IMAGE: usize = 15;
/// Minimum fraction of the page area covered by images for a sparse-text page
/// (1..15 characters) to be classified as scanned.
const LARGE_IMAGE_COVERAGE_THRESHOLD: f64 = 0.25;

/// Largest width or height, in pixels, of an image handed to OCR. Leptonica,
/// which Tesseract uses to read images, refuses larger dimensions.
#[cfg(feature = "ocr")]
pub const MAX_OCR_IMAGE_DIMENSION: u32 = 32_767;
/// Largest pixel count (width × height) of an image handed to OCR (128 megapixels,
/// enough for an A3 page scanned at 600 DPI).
#[cfg(feature = "ocr")]
pub const MAX_OCR_IMAGE_PIXELS: u64 = 128 * 1024 * 1024;
/// Maximum encoded Image XObject bytes copied for OCR per image.
#[cfg(feature = "ocr")]
pub const MAX_OCR_IMAGE_BYTES: usize = 32 * 1024 * 1024;
/// Images on a page beyond this count are not sent to OCR.
#[cfg(feature = "ocr")]
pub const MAX_OCR_IMAGES_PER_PAGE: usize = 32;
/// Images narrower or shorter than this (icons, bullets, rules) are not sent to OCR.
#[cfg(feature = "ocr")]
const MIN_OCR_IMAGE_DIMENSION: u32 = 16;
/// 8-bit images whose larger side is below this are doubled before Tesseract
/// reads them: low-resolution scans recognise much better at twice the size.
#[cfg(feature = "ocr")]
const UPSCALE_BELOW_DIMENSION: u32 = 1200;
/// Default instruction sent with each page image by [`VisionOcrBackend`].
#[cfg(feature = "ocr")]
pub const DEFAULT_OCR_PROMPT: &str = "Transcribe all text in this scanned page image. \
Return only the transcribed text as Markdown, in reading order, without commentary.";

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

/// The warning text for a scanned page that produced no OCR text.
pub(crate) fn scanned_page_message(
    info: &ScannedPageInfo,
    ocr_attempted: bool,
    unsupported: &[String],
) -> String {
    let page = info.page_number;
    let mut message = if info.extracted_chars == 0 {
        format!("page {page}: no text layer (scanned or image-only page)")
    } else {
        let chars = info.extracted_chars;
        format!("page {page}: looks scanned (only {chars} characters in the text layer)")
    };
    if ocr_attempted {
        message.push_str("; OCR recognized no text");
        if !unsupported.is_empty() {
            let list = unsupported.join(", ");
            message.push_str(&format!(" (unsupported image encoding: {list})"));
        }
    } else {
        message.push_str("; enable OCR to extract its text");
    }
    message
}

/// Image file formats an OCR engine can read from a [`ScannedPageImage`].
#[cfg(feature = "ocr")]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum OcrImageFormat {
    /// PNG, built from decoded grayscale or RGB samples.
    Png,
    /// JPEG, passed through from a `DCTDecode` image.
    Jpeg,
    /// JPEG 2000, passed through from a `JPXDecode` image.
    Jpeg2000,
    /// TIFF wrapping a `CCITTFaxDecode` (Group 3 or 4 fax) image.
    Tiff,
}

#[cfg(feature = "ocr")]
impl OcrImageFormat {
    /// The usual file extension, including the dot.
    pub fn extension(self) -> &'static str {
        match self {
            Self::Png => ".png",
            Self::Jpeg => ".jpg",
            Self::Jpeg2000 => ".jp2",
            Self::Tiff => ".tif",
        }
    }

    /// The MIME type.
    pub fn mime_type(self) -> &'static str {
        match self {
            Self::Png => "image/png",
            Self::Jpeg => "image/jpeg",
            Self::Jpeg2000 => "image/jp2",
            Self::Tiff => "image/tiff",
        }
    }
}

/// A standalone image file built from a [`ScannedPageImage`].
#[cfg(feature = "ocr")]
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OcrImageFile {
    /// The file format of [`Self::bytes`].
    pub format: OcrImageFormat,
    /// The encoded file.
    pub bytes: Vec<u8>,
}

/// Image payload extracted from a scanned PDF page for opt-in OCR backends.
///
/// When [`Self::filter`] is `None`, [`Self::bytes`] holds exactly
/// `height` rows of decoded samples (each row padded to a whole byte). Otherwise
/// it holds the stream encoded with that filter, for example JPEG data for
/// `"DCTDecode"`. [`Self::to_image_file`] turns either into a file OCR engines read.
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
    /// PDF `/Filter` name still applied to [`Self::bytes`] (for example
    /// `"DCTDecode"` for JPEG), or `None` for decoded samples.
    pub filter: Option<String>,
    /// Encoded or decoded image bytes (see [`Self::filter`]).
    pub bytes: Vec<u8>,
    /// Color components per pixel: 1 (gray), 3 (RGB), 4 (CMYK), or 0 when the
    /// color space is not supported (for example `/Indexed`).
    pub color_components: u8,
    /// `true` when the image's `/Decode` array inverts a one-component image.
    pub inverted: bool,
    /// The CCITT `/K` parameter (`< 0` Group 4, `0` Group 3 1-D, `> 0` Group 3 2-D).
    pub ccitt_k: i64,
}

#[cfg(feature = "ocr")]
impl ScannedPageImage {
    /// The format [`Self::to_image_file`] produces, or `None` when the image
    /// encoding or color space is not supported (for example `JBIG2Decode`).
    pub fn file_format(&self) -> Option<OcrImageFormat> {
        match self.filter.as_deref() {
            None => {
                let bpc = self.bits_per_component;
                let supported = match self.color_components {
                    1 => matches!(bpc, 1 | 2 | 4 | 8 | 16),
                    3 => matches!(bpc, 8 | 16),
                    _ => false,
                };
                supported.then_some(OcrImageFormat::Png)
            }
            Some("DCTDecode" | "DCT") => Some(OcrImageFormat::Jpeg),
            Some("JPXDecode") => Some(OcrImageFormat::Jpeg2000),
            Some("CCITTFaxDecode" | "CCF") => Some(OcrImageFormat::Tiff),
            Some(_) => None,
        }
    }

    /// Encode the image as a standalone file (PNG, JPEG, JPEG 2000 or TIFF).
    ///
    /// Returns `Ok(None)` when [`Self::file_format`] is `None`.
    ///
    /// # Errors
    ///
    /// Returns [`Error::PdfLimitExceeded`] if the image exceeds
    /// [`MAX_OCR_IMAGE_DIMENSION`] or [`MAX_OCR_IMAGE_PIXELS`], or
    /// [`Error::Conversion`] if decoded samples are shorter than the declared size.
    pub fn to_image_file(&self) -> Result<Option<OcrImageFile>> {
        self.encode(false)
    }

    /// Like [`Self::to_image_file`], doubling small 8-bit images when `upscale` is set.
    pub(crate) fn encode(&self, upscale: bool) -> Result<Option<OcrImageFile>> {
        let Some(format) = self.file_format() else {
            return Ok(None);
        };
        check_image_dimensions(self.width, self.height)?;
        let bytes = match format {
            OcrImageFormat::Jpeg | OcrImageFormat::Jpeg2000 => self.bytes.clone(),
            OcrImageFormat::Tiff => encode_ccitt_tiff(self)?,
            OcrImageFormat::Png => encode_png(self, upscale)?,
        };
        Ok(Some(OcrImageFile { format, bytes }))
    }

    /// Bytes in one row of decoded samples.
    fn row_bytes(&self) -> Option<usize> {
        row_bytes(self.width, self.color_components, self.bits_per_component)
    }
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

    /// Recognize text while honouring the conversion's deadline in `tracker`.
    ///
    /// The converter calls this method. The default checks the deadline and
    /// calls [`Self::recognize`]; backends that block (subprocesses, network
    /// calls) should override it and stop when [`ResourceTracker::deadline`] passes.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Timeout`] if the deadline has passed, or the error from
    /// [`Self::recognize`].
    fn recognize_bounded(
        &self,
        image: &ScannedPageImage,
        language: Option<&str>,
        tracker: &ResourceTracker,
    ) -> Result<String> {
        tracker.check_timeout()?;
        self.recognize(image, language)
    }
}

/// OCR backend that asks a vision model, through any [`ImageCaptioner`], to
/// transcribe each scanned page image.
///
/// With the `llm` feature, wrap an `OpenAiVisionCaptioner`
/// to use an OpenAI-compatible endpoint. Page images are sent as PNG or JPEG;
/// JPEG 2000 and fax images are skipped because vision APIs do not accept them.
#[cfg(feature = "ocr")]
#[derive(Clone)]
pub struct VisionOcrBackend {
    captioner: Arc<dyn ImageCaptioner>,
    prompt: String,
}

#[cfg(feature = "ocr")]
impl std::fmt::Debug for VisionOcrBackend {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("VisionOcrBackend")
            .field("prompt", &self.prompt)
            .finish_non_exhaustive()
    }
}

#[cfg(feature = "ocr")]
impl VisionOcrBackend {
    /// Create a backend that transcribes pages with `captioner` and [`DEFAULT_OCR_PROMPT`].
    pub fn new(captioner: Arc<dyn ImageCaptioner>) -> Self {
        Self {
            captioner,
            prompt: DEFAULT_OCR_PROMPT.to_string(),
        }
    }

    /// Return `self` with a custom transcription prompt.
    #[must_use]
    pub fn with_prompt(mut self, prompt: impl Into<String>) -> Self {
        self.prompt = prompt.into();
        self
    }

    /// The transcription prompt.
    pub fn prompt(&self) -> &str {
        &self.prompt
    }
}

#[cfg(feature = "ocr")]
impl PdfOcrBackend for VisionOcrBackend {
    fn recognize(&self, image: &ScannedPageImage, language: Option<&str>) -> Result<String> {
        let Some(file) = image.to_image_file()? else {
            return Ok(String::new());
        };
        if !matches!(file.format, OcrImageFormat::Png | OcrImageFormat::Jpeg) {
            return Ok(String::new());
        }
        let info = StreamInfo::with_mimetype(file.format.mime_type());
        let prompt = match language.map(str::trim).filter(|l| !l.is_empty()) {
            Some(language) => format!("{} The text language is {language}.", self.prompt),
            None => self.prompt.clone(),
        };
        Ok(self
            .captioner
            .caption(&file.bytes, &info, &prompt)?
            .unwrap_or_default())
    }
}

/// Bytes in one row of `width` pixels with `components` × `bpc` bits each.
#[cfg(feature = "ocr")]
fn row_bytes(width: u32, components: u8, bpc: u8) -> Option<usize> {
    let bits = u64::from(width)
        .checked_mul(u64::from(components))?
        .checked_mul(u64::from(bpc))?;
    usize::try_from(bits.div_ceil(8)).ok()
}

/// Reject images too large for OCR before anything is decoded or allocated.
#[cfg(feature = "ocr")]
fn check_image_dimensions(width: u32, height: u32) -> Result<()> {
    if width > MAX_OCR_IMAGE_DIMENSION || height > MAX_OCR_IMAGE_DIMENSION {
        return Err(Error::PdfLimitExceeded(format!(
            "image {width}x{height} exceeds the {MAX_OCR_IMAGE_DIMENSION}-pixel OCR dimension limit"
        )));
    }
    if u64::from(width) * u64::from(height) > MAX_OCR_IMAGE_PIXELS {
        return Err(Error::PdfLimitExceeded(format!(
            "image {width}x{height} exceeds the {MAX_OCR_IMAGE_PIXELS}-pixel OCR limit"
        )));
    }
    Ok(())
}

/// Encode decoded gray or RGB samples as a PNG, optionally doubled in size.
#[cfg(feature = "ocr")]
fn encode_png(image: &ScannedPageImage, upscale: bool) -> Result<Vec<u8>> {
    let row_len = image
        .row_bytes()
        .ok_or_else(|| Error::Conversion("image row size overflows".into()))?;
    let height = usize::try_from(image.height)
        .map_err(|_| Error::Conversion("image height overflows".into()))?;
    let expected = row_len
        .checked_mul(height)
        .ok_or_else(|| Error::Conversion("image size overflows".into()))?;
    let samples = image.bytes.get(..expected).ok_or_else(|| {
        Error::Conversion(format!(
            "image data is {} bytes, expected {expected}",
            image.bytes.len()
        ))
    })?;

    let bpc = image.bits_per_component;
    let invert = image.inverted && image.color_components == 1;
    let scale: u32 =
        if upscale && bpc == 8 && image.width.max(image.height) < UPSCALE_BELOW_DIMENSION {
            2
        } else {
            1
        };
    let out_width = image.width * scale;
    let out_height = image.height * scale;
    let pixel_bytes = usize::from(image.color_components);

    let mut encoder = flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::fast());
    let mut out_row = Vec::with_capacity(row_len.saturating_mul(2).saturating_add(1));
    for row in samples.chunks_exact(row_len) {
        out_row.clear();
        out_row.push(0); // PNG filter type: None.
        if scale == 2 {
            for pixel in row.chunks_exact(pixel_bytes) {
                out_row.extend_from_slice(pixel);
                out_row.extend_from_slice(pixel);
            }
        } else {
            out_row.extend_from_slice(row);
        }
        if invert {
            for byte in out_row.iter_mut().skip(1) {
                *byte = !*byte;
            }
        }
        for _ in 0..scale {
            encoder.write_all(&out_row)?;
        }
    }
    let idat = encoder.finish()?;

    let color_type: u8 = if image.color_components == 3 { 2 } else { 0 };
    let mut ihdr = Vec::with_capacity(13);
    ihdr.extend_from_slice(&out_width.to_be_bytes());
    ihdr.extend_from_slice(&out_height.to_be_bytes());
    ihdr.extend_from_slice(&[bpc, color_type, 0, 0, 0]);

    let mut png = Vec::with_capacity(idat.len().saturating_add(64));
    png.extend_from_slice(b"\x89PNG\r\n\x1a\n");
    write_png_chunk(&mut png, b"IHDR", &ihdr)?;
    write_png_chunk(&mut png, b"IDAT", &idat)?;
    write_png_chunk(&mut png, b"IEND", &[])?;
    Ok(png)
}

#[cfg(feature = "ocr")]
fn write_png_chunk(out: &mut Vec<u8>, kind: &[u8; 4], data: &[u8]) -> Result<()> {
    let len = u32::try_from(data.len())
        .map_err(|_| Error::Conversion("png chunk exceeds 4 GiB".into()))?;
    out.extend_from_slice(&len.to_be_bytes());
    out.extend_from_slice(kind);
    out.extend_from_slice(data);
    let mut crc = flate2::Crc::new();
    crc.update(kind);
    crc.update(data);
    out.extend_from_slice(&crc.sum().to_be_bytes());
    Ok(())
}

/// Wrap CCITT Group 3 or 4 fax data in a single-strip little-endian TIFF.
#[cfg(feature = "ocr")]
fn encode_ccitt_tiff(image: &ScannedPageImage) -> Result<Vec<u8>> {
    let data_len = u32::try_from(image.bytes.len())
        .map_err(|_| Error::Conversion("fax image exceeds 4 GiB".into()))?;
    let group4 = image.ccitt_k < 0;
    // TIFF field types: 3 = SHORT, 4 = LONG.
    let mut entries: Vec<(u16, u16, u32)> = vec![
        (256, 4, image.width),
        (257, 4, image.height),
        (258, 3, 1),
        (259, 3, if group4 { 4 } else { 3 }),
        // WhiteIsZero: fax decoders emit white runs as 0 bits.
        (262, 3, 0),
        (273, 4, 0), // StripOffsets, filled in below.
        (277, 3, 1),
        (278, 4, image.height),
        (279, 4, data_len),
    ];
    if !group4 {
        // T4Options: bit 0 set for two-dimensional (K > 0) coding.
        entries.push((292, 4, u32::from(image.ccitt_k > 0)));
    }
    let count = u16::try_from(entries.len())
        .map_err(|_| Error::Conversion("too many tiff entries".into()))?;
    let ifd_len = 2 + entries.len() * 12 + 4;
    let data_offset = u32::try_from(8 + ifd_len)
        .map_err(|_| Error::Conversion("tiff header overflows".into()))?;
    for entry in &mut entries {
        if entry.0 == 273 {
            entry.2 = data_offset;
        }
    }

    let mut tiff = Vec::with_capacity(8 + ifd_len + image.bytes.len());
    tiff.extend_from_slice(b"II*\0");
    tiff.extend_from_slice(&8u32.to_le_bytes());
    tiff.extend_from_slice(&count.to_le_bytes());
    for (tag, kind, value) in entries {
        tiff.extend_from_slice(&tag.to_le_bytes());
        tiff.extend_from_slice(&kind.to_le_bytes());
        tiff.extend_from_slice(&1u32.to_le_bytes());
        if kind == 3 {
            let short = u16::try_from(value)
                .map_err(|_| Error::Conversion("tiff value overflows".into()))?;
            tiff.extend_from_slice(&short.to_le_bytes());
            tiff.extend_from_slice(&[0, 0]);
        } else {
            tiff.extend_from_slice(&value.to_le_bytes());
        }
    }
    tiff.extend_from_slice(&0u32.to_le_bytes());
    tiff.extend_from_slice(&image.bytes);
    Ok(tiff)
}

/// Extract the Image XObjects in a page's `/Resources` chain for opt-in OCR.
///
/// Limits are checked before any bytes are copied or decoded: each image must
/// fit [`MAX_OCR_IMAGE_DIMENSION`], [`MAX_OCR_IMAGE_PIXELS`] and
/// [`MAX_OCR_IMAGE_BYTES`], and decoded samples must fit the PDF stream budget.
///
/// # Errors
///
/// Returns [`Error::PdfLimitExceeded`] if an image exceeds a limit.
#[cfg(feature = "ocr")]
pub(crate) fn extract_page_images(
    doc: &Document,
    resources_chain: &[&Dictionary],
    page_number: usize,
    budget: &ExtractionBudget<'_>,
) -> Result<Vec<ScannedPageImage>> {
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
            let dict = &stream.dict;
            if dict_name(doc, dict, b"Subtype") != Some(b"Image") {
                continue;
            }
            seen_names.push(name.clone());
            if images.len() >= MAX_OCR_IMAGES_PER_PAGE {
                return Ok(images);
            }
            budget.ctx.check_timeout()?;

            let width = dict_u32(doc, dict, b"Width").unwrap_or(0);
            let height = dict_u32(doc, dict, b"Height").unwrap_or(0);
            if width < MIN_OCR_IMAGE_DIMENSION || height < MIN_OCR_IMAGE_DIMENSION {
                continue;
            }
            check_image_dimensions(width, height)?;
            if stream.content.len() > MAX_OCR_IMAGE_BYTES {
                return Err(Error::PdfLimitExceeded(format!(
                    "page {page_number} image stream exceeds the {MAX_OCR_IMAGE_BYTES}-byte OCR limit"
                )));
            }

            let image_mask = dict_bool(doc, dict, b"ImageMask");
            let bits_per_component = if image_mask {
                1
            } else {
                dict_i64(doc, dict, b"BitsPerComponent")
                    .and_then(|v| u8::try_from(v).ok())
                    .unwrap_or(8)
            };
            let color_components = if image_mask {
                1
            } else {
                dict.get(b"ColorSpace")
                    .ok()
                    .map_or(0, |cs| color_space_components(doc, cs))
            };
            let inverted = decode_is_inverted(doc, dict);
            let filters = filter_names(doc, dict);

            let mut image = ScannedPageImage {
                page_number,
                width,
                height,
                bits_per_component,
                filter: filters.last().cloned(),
                bytes: Vec::new(),
                color_components,
                inverted,
                ccitt_k: 0,
            };

            let codec = matches!(
                image.filter.as_deref(),
                Some("DCTDecode" | "DCT" | "JPXDecode" | "CCITTFaxDecode" | "CCF" | "JBIG2Decode")
            );
            if codec {
                // Image codecs are passed through; only a lone codec filter is supported.
                if filters.len() == 1 {
                    if matches!(image.filter.as_deref(), Some("CCITTFaxDecode" | "CCF")) {
                        image.ccitt_k = ccitt_k(doc, dict);
                    }
                    image.bytes.clone_from(&stream.content);
                }
                images.push(image);
                continue;
            }

            image.filter = None;
            let supported_samples = image.file_format().is_some();
            let expected = image
                .row_bytes()
                .and_then(|row| row.checked_mul(usize::try_from(height).ok()?));
            match expected {
                Some(expected) if supported_samples => {
                    // Each image is decoded under its own cap rather than the shared
                    // text budget, so long scanned documents do not exhaust it; the
                    // decoded buffer is dropped after the page.
                    if expected > budget.max_stream_bytes {
                        return Err(Error::PdfLimitExceeded(format!(
                            "page {page_number} image needs {expected} decoded bytes, over the {}-byte limit",
                            budget.max_stream_bytes
                        )));
                    }
                    let mut image_budget = ExtractionBudget {
                        pdf_limits: budget.pdf_limits,
                        max_stream_bytes: expected.saturating_add(row_padding(expected)),
                        max_xobject_depth: budget.max_xobject_depth,
                        unpacked_stream_bytes: 0,
                        total_chars: 0,
                        ctx: budget.ctx,
                    };
                    let mut decoded = decompress_stream_bounded(doc, stream, &mut image_budget)
                        .unwrap_or_default();
                    if decoded.len() >= expected {
                        decoded.truncate(expected);
                        image.bytes = decoded;
                    } else {
                        // Unsupported filter chain or truncated data: report it by name.
                        image.filter = Some(
                            filters
                                .first()
                                .cloned()
                                .unwrap_or_else(|| "truncated data".into()),
                        );
                    }
                }
                _ => {
                    image.filter = filters.first().cloned();
                    image.bytes.clone_from(&stream.content);
                }
            }
            images.push(image);
        }
    }

    Ok(images)
}

/// Slack allowed past the declared sample size: some writers pad the last row.
#[cfg(feature = "ocr")]
fn row_padding(expected: usize) -> usize {
    (expected / 64).clamp(64, 64 * 1024)
}

#[cfg(feature = "ocr")]
fn dict_name<'a>(doc: &'a Document, dict: &'a Dictionary, key: &[u8]) -> Option<&'a [u8]> {
    dict.get(key)
        .ok()
        .and_then(|o| resolve_obj(doc, o))
        .and_then(|o| o.as_name().ok())
}

#[cfg(feature = "ocr")]
fn dict_i64(doc: &Document, dict: &Dictionary, key: &[u8]) -> Option<i64> {
    dict.get(key)
        .ok()
        .and_then(|o| resolve_obj(doc, o))
        .and_then(|o| o.as_i64().ok())
}

#[cfg(feature = "ocr")]
fn dict_u32(doc: &Document, dict: &Dictionary, key: &[u8]) -> Option<u32> {
    dict_i64(doc, dict, key).and_then(|v| u32::try_from(v).ok())
}

#[cfg(feature = "ocr")]
fn dict_bool(doc: &Document, dict: &Dictionary, key: &[u8]) -> bool {
    dict.get(key)
        .ok()
        .and_then(|o| resolve_obj(doc, o))
        .and_then(|o| o.as_bool().ok())
        .unwrap_or(false)
}

/// The `/Filter` chain as names, in application order.
#[cfg(feature = "ocr")]
fn filter_names(doc: &Document, dict: &Dictionary) -> Vec<String> {
    let Some(filter_obj) = dict.get(b"Filter").ok().and_then(|o| resolve_obj(doc, o)) else {
        return Vec::new();
    };
    let name = |o: &Object| {
        resolve_obj(doc, o)
            .and_then(|o| o.as_name().ok())
            .map(|n| String::from_utf8_lossy(n).into_owned())
    };
    match filter_obj {
        Object::Name(n) => vec![String::from_utf8_lossy(n).into_owned()],
        Object::Array(arr) => arr.iter().filter_map(name).collect(),
        _ => Vec::new(),
    }
}

/// Color components of a `/ColorSpace`, or 0 when it is not gray, RGB or CMYK.
#[cfg(feature = "ocr")]
fn color_space_components(doc: &Document, color_space: &Object) -> u8 {
    let Some(resolved) = resolve_obj(doc, color_space) else {
        return 0;
    };
    let family = match resolved {
        Object::Name(n) => n.as_slice(),
        Object::Array(arr) => match arr.first().and_then(|o| resolve_obj(doc, o)) {
            Some(Object::Name(n)) => n.as_slice(),
            _ => return 0,
        },
        _ => return 0,
    };
    match family {
        b"DeviceGray" | b"CalGray" | b"G" => 1,
        b"DeviceRGB" | b"CalRGB" | b"RGB" => 3,
        b"DeviceCMYK" | b"CMYK" => 4,
        b"ICCBased" => {
            let n = resolved
                .as_array()
                .ok()
                .and_then(|arr| arr.get(1))
                .and_then(|o| resolve_stream(doc, o))
                .and_then(|s| dict_i64(doc, &s.dict, b"N"));
            match n {
                Some(1) => 1,
                Some(3) => 3,
                Some(4) => 4,
                _ => 0,
            }
        }
        _ => 0,
    }
}

/// Whether `/Decode` is `[1 0]`, inverting a one-component image.
#[cfg(feature = "ocr")]
fn decode_is_inverted(doc: &Document, dict: &Dictionary) -> bool {
    let Some(arr) = dict
        .get(b"Decode")
        .ok()
        .and_then(|o| resolve_obj(doc, o))
        .and_then(|o| o.as_array().ok())
    else {
        return false;
    };
    let value = |i: usize| {
        arr.get(i)
            .and_then(|o| resolve_obj(doc, o))
            .and_then(obj_as_f64)
    };
    matches!((value(0), value(1)), (Some(a), Some(b)) if a > b)
}

/// The CCITT `/K` parameter from `/DecodeParms` (default 0).
#[cfg(feature = "ocr")]
fn ccitt_k(doc: &Document, dict: &Dictionary) -> i64 {
    let parms = dict
        .get(b"DecodeParms")
        .ok()
        .and_then(|o| resolve_obj(doc, o));
    let parms = match parms {
        Some(Object::Dictionary(d)) => Some(d),
        Some(Object::Array(arr)) => arr.first().and_then(|o| resolve_dict(doc, o)),
        _ => None,
    };
    parms.and_then(|d| dict_i64(doc, d, b"K")).unwrap_or(0)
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

    #[test]
    fn scanned_page_messages_name_the_page_and_the_remedy() {
        let mut info = ScannedPageInfo {
            page_number: 3,
            image_count: 1,
            image_coverage: 0.9,
            extracted_chars: 0,
        };
        assert_eq!(
            scanned_page_message(&info, false, &[]),
            "page 3: no text layer (scanned or image-only page); enable OCR to extract its text"
        );
        info.extracted_chars = 4;
        assert_eq!(
            scanned_page_message(&info, true, &["JBIG2Decode".to_string()]),
            "page 3: looks scanned (only 4 characters in the text layer); OCR recognized no text \
             (unsupported image encoding: JBIG2Decode)"
        );
    }

    #[cfg(feature = "ocr")]
    fn gray_image(width: u32, height: u32, bytes: Vec<u8>) -> ScannedPageImage {
        ScannedPageImage {
            page_number: 1,
            width,
            height,
            bits_per_component: 8,
            filter: None,
            bytes,
            color_components: 1,
            inverted: false,
            ccitt_k: 0,
        }
    }

    #[cfg(feature = "ocr")]
    #[test]
    fn png_encoding_writes_valid_chunks_and_upscales_small_images() {
        let image = gray_image(2, 2, vec![0, 255, 255, 0]);
        let file = image.to_image_file().unwrap().unwrap();
        assert_eq!(file.format, OcrImageFormat::Png);
        assert!(file.bytes.starts_with(b"\x89PNG\r\n\x1a\n"));
        assert_eq!(&file.bytes[12..16], b"IHDR");
        assert_eq!(
            u32::from_be_bytes(file.bytes[16..20].try_into().unwrap()),
            2
        );
        assert!(file.bytes.ends_with(&[0xAE, 0x42, 0x60, 0x82]), "IEND CRC");

        let doubled = image.encode(true).unwrap().unwrap();
        assert_eq!(
            u32::from_be_bytes(doubled.bytes[16..20].try_into().unwrap()),
            4
        );
        assert_eq!(
            u32::from_be_bytes(doubled.bytes[20..24].try_into().unwrap()),
            4
        );
    }

    #[cfg(feature = "ocr")]
    #[test]
    fn short_sample_data_is_an_error_not_a_panic() {
        let image = gray_image(4, 4, vec![0; 3]);
        assert!(matches!(image.to_image_file(), Err(Error::Conversion(_))));
    }

    #[cfg(feature = "ocr")]
    #[test]
    fn oversized_images_are_rejected_before_encoding() {
        let image = gray_image(MAX_OCR_IMAGE_DIMENSION + 1, 1, Vec::new());
        assert!(matches!(
            image.to_image_file(),
            Err(Error::PdfLimitExceeded(_))
        ));
        let image = gray_image(20_000, 20_000, Vec::new());
        assert!(matches!(
            image.to_image_file(),
            Err(Error::PdfLimitExceeded(_))
        ));
    }

    #[cfg(feature = "ocr")]
    #[test]
    fn codecs_map_to_file_formats() {
        let mut image = gray_image(16, 16, vec![0xFF, 0xD8, 0xFF]);
        image.filter = Some("DCTDecode".into());
        let file = image.to_image_file().unwrap().unwrap();
        assert_eq!(file.format, OcrImageFormat::Jpeg);
        assert_eq!(file.bytes, vec![0xFF, 0xD8, 0xFF]);

        image.filter = Some("JBIG2Decode".into());
        assert_eq!(image.file_format(), None);
        assert!(image.to_image_file().unwrap().is_none());

        image.filter = None;
        image.color_components = 0;
        assert_eq!(image.file_format(), None);
    }

    #[cfg(feature = "ocr")]
    #[test]
    fn ccitt_images_become_single_strip_tiffs() {
        let mut image = gray_image(1728, 2200, vec![1, 2, 3]);
        image.bits_per_component = 1;
        image.filter = Some("CCITTFaxDecode".into());
        image.ccitt_k = -1;
        let file = image.to_image_file().unwrap().unwrap();
        assert_eq!(file.format, OcrImageFormat::Tiff);
        assert!(file.bytes.starts_with(b"II*\0"));
        assert!(file.bytes.ends_with(&[1, 2, 3]));
        // Nine entries: header (8) + count (2) + 9 * 12 + next IFD (4) = 122.
        assert_eq!(file.bytes.len(), 122 + 3);
        // Compression (tag 259) is the fourth entry and holds 4 (Group 4).
        let entry = 10 + 3 * 12;
        assert_eq!(&file.bytes[entry..entry + 2], &259u16.to_le_bytes());
        assert_eq!(&file.bytes[entry + 8..entry + 10], &4u16.to_le_bytes());
    }
}
