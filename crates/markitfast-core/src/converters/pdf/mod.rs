//! Pure-Rust local PDF converter (`PdfConverter`).
//!
//! Converts PDF documents into clean Markdown with:
//! - Full font & encoding decoding (`/ToUnicode` CMaps, `/Encoding` + `/Differences`,
//!   embedded Type1 headers, `Type0`/CIDFont, Adobe Glyph List, ligature expansion).
//! - Fast content stream & vector graphics interpreter (`q`/`Q`, `cm`, `BT`/`ET`, `Tj`/`TJ`,
//!   Form XObjects with cycle & depth guards, ruling line & rectangle extraction).
//! - Spatial layout analysis with 2- and 3-column reading-order reconstruction,
//!   paragraph & list reconstruction, soft-hyphen de-hyphenation, and MasterFormat
//!   partial numbering merging.
//! - Bordered (vector-ruled) and borderless / mixed prose+table GFM table extraction.
//! - Scanned / image-only page detection, opt-in warnings
//!   ([`crate::ConversionOptions::warn_on_scanned_pages`]), and opt-in OCR behind the
//!   `ocr` feature (`TesseractOcr`, `VisionOcrBackend`, or a custom `PdfOcrBackend`).
//! - Strict enforcement of [`crate::PdfLimits`], timeouts, ZIP-header rejection, and
//!   bounded stream decompression.

mod content;
mod fonts;
mod layout;
mod lazy;
pub mod ocr;
mod tables;
#[cfg(feature = "ocr")]
mod tesseract;

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use lopdf::{Dictionary, Document, Object, ObjectId};

use self::content::{
    ExtractionBudget, PageGeometry, decompress_stream_bounded, extract_page_elements,
};
use self::fonts::{PdfFont, decode_pdf_text_string, obj_as_f64, resolve_dict, resolve_obj};
use self::layout::{RenderOptions, merge_partial_numbering_lines, render_blocks};
#[cfg(feature = "ocr")]
pub use self::ocr::{
    DEFAULT_OCR_PROMPT, OcrImageFile, OcrImageFormat, PdfOcrBackend, ScannedPageImage,
    VisionOcrBackend,
};
use self::ocr::{ScannedPageInfo, is_scanned_page, scanned_page_message};
use self::tables::build_page_blocks;
#[cfg(feature = "ocr")]
pub use self::tesseract::TesseractOcr;
use crate::converter::{
    ConversionOptions, ConversionWarning, Converter, DocumentConverterResult,
    PRIORITY_SPECIFIC_FILE_FORMAT, StreamInfo, WarningKind,
};
use crate::limits::{ConversionContext, ResourceTracker};
use crate::{Error, Result};

/// Maximum PDF pages traversed before stopping (prevents pathological page-tree explosions).
const MAX_PDF_PAGES: usize = 50_000;
/// Maximum decompressed bytes per PDF conversion when reading content streams.
const MAX_PDF_STREAM_BYTES: usize = 256 * 1024 * 1024;
/// Upper bound on PDF page-tree and Form XObject recursion depth.
const MAX_PDF_RECURSION_DEPTH: u32 = 64;
/// Maximum images sent to an OCR backend across one document.
#[cfg(feature = "ocr")]
const MAX_OCR_IMAGES_PER_DOCUMENT: usize = 10_000;

/// What [`PdfConverter::convert_internal`] produces.
struct PdfOutput {
    markdown: String,
    scanned: Vec<ScannedPageInfo>,
    warnings: Vec<ConversionWarning>,
}

/// Text recognized on one scanned page.
#[cfg(feature = "ocr")]
struct PageOcr {
    text: String,
    /// Filters of images on the page that could not be turned into an image file.
    unsupported: Vec<String>,
}

/// Pure-Rust local PDF-to-Markdown converter.
///
/// Mirrors Microsoft MarkItDown `v0.1.10`'s `PdfConverter` interface (including
/// rejecting ZIP archives renamed to `.pdf` and enforcing [`crate::PdfLimits`])
/// while adding pure-Rust multi-column reading order and bordered/borderless
/// table extraction.
#[derive(Default)]
pub struct PdfConverter {
    #[cfg(feature = "ocr")]
    ocr_backend: Option<Arc<dyn PdfOcrBackend>>,
}

impl std::fmt::Debug for PdfConverter {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PdfConverter").finish_non_exhaustive()
    }
}

impl PdfConverter {
    /// Create a default pure-Rust `PdfConverter`.
    pub fn new() -> Self {
        Self::default()
    }

    /// Create a `PdfConverter` configured with an opt-in [`PdfOcrBackend`] for scanned pages.
    #[cfg(feature = "ocr")]
    pub fn with_ocr_backend(backend: Arc<dyn PdfOcrBackend>) -> Self {
        Self {
            ocr_backend: Some(backend),
        }
    }

    /// Inspect a PDF document and report any pages detected as scanned / image-only.
    ///
    /// # Errors
    ///
    /// Returns [`Error::PdfLimitExceeded`], [`Error::Timeout`], [`Error::NestingDepthExceeded`],
    /// or [`Error::Conversion`] if the PDF is invalid or exceeds configured limits.
    pub fn inspect_scanned_pages(
        &self,
        bytes: &[u8],
        options: &ConversionOptions,
    ) -> Result<Vec<ScannedPageInfo>> {
        let tracker = ResourceTracker::from_options(options);
        let ctx = ConversionContext::new(options, &tracker, None);
        Ok(self.convert_internal(bytes, &ctx)?.scanned)
    }

    fn convert_internal(&self, bytes: &[u8], ctx: &ConversionContext<'_>) -> Result<PdfOutput> {
        let options = ctx.options();
        let pdf_limits = options.pdf_limits;
        pdf_limits.validate()?;
        ctx.check_timeout()?;

        if bytes.len() > pdf_limits.max_input_bytes {
            return Err(Error::PdfLimitExceeded(format!(
                "input size {} exceeds {}-byte limit",
                bytes.len(),
                pdf_limits.max_input_bytes
            )));
        }

        if bytes.is_empty() {
            return Err(Error::Conversion("empty pdf input".into()));
        }

        if has_zip_magic(bytes) {
            return Err(Error::Conversion(
                "zip archive payload is not a valid pdf".into(),
            ));
        }

        let max_depth = options
            .effective_max_nesting_depth()
            .clamp(1, MAX_PDF_RECURSION_DEPTH);

        #[cfg(feature = "ocr")]
        let keep_image_bytes = self.ocr_backend.is_some();
        #[cfg(not(feature = "ocr"))]
        let keep_image_bytes = false;

        let mut doc = match lazy::try_load_reachable(bytes, max_depth, keep_image_bytes) {
            Some(lazy_doc) => lazy_doc,
            None => Document::load_mem(bytes)
                .map_err(|e| Error::Conversion(format!("invalid pdf document: {e}")))?,
        };

        if doc.is_encrypted() && doc.decrypt("").is_err() {
            return Err(Error::Conversion(
                "encrypted pdf requires a password".into(),
            ));
        }

        let pages = collect_page_ids(&doc, max_depth)?;

        // If the PDF parsed with no catalog/pages and no objects, treat as malformed.
        if pages.is_empty() && doc.catalog().is_err() {
            return Err(Error::Conversion(
                "malformed pdf: missing document catalog".into(),
            ));
        }

        let max_stream_bytes = options
            .effective_max_unpacked_bytes()
            .min(MAX_PDF_STREAM_BYTES);
        let mut budget = ExtractionBudget {
            pdf_limits,
            max_stream_bytes,
            max_xobject_depth: max_depth,
            unpacked_stream_bytes: 0,
            total_chars: 0,
            ctx,
        };
        let mut font_cache: HashMap<ObjectId, Arc<PdfFont>> = HashMap::new();
        let mut page_outputs: Vec<String> = Vec::with_capacity(pages.len());
        let mut scanned_pages: Vec<ScannedPageInfo> = Vec::new();
        let mut warnings: Vec<ConversionWarning> = Vec::new();
        let mut output_chars = 0usize;
        #[cfg(feature = "ocr")]
        let mut ocr_images = 0usize;

        for (zero_idx, page_id) in pages.into_iter().enumerate() {
            ctx.check_timeout()?;
            let page_num = zero_idx + 1;

            let geom = resolve_page_geometry(&doc, page_id, max_depth);
            let resources_chain = collect_page_resources(&doc, page_id, max_depth);
            let content_bytes = read_page_content_bounded(&doc, page_id, &mut budget)?;

            let elements = extract_page_elements(
                &doc,
                &content_bytes,
                &resources_chain,
                geom,
                &mut font_cache,
                &mut budget,
            )?;

            if is_scanned_page(
                elements.image_count,
                elements.image_coverage,
                elements.non_whitespace_chars,
            ) {
                let info = ScannedPageInfo {
                    page_number: page_num,
                    image_count: elements.image_count,
                    image_coverage: elements.image_coverage,
                    extracted_chars: elements.non_whitespace_chars,
                };
                #[cfg(not(feature = "ocr"))]
                let (ocr_attempted, unsupported): (bool, Vec<String>) = (false, Vec::new());

                #[cfg(feature = "ocr")]
                let (ocr_attempted, unsupported) = match self.ocr_backend {
                    Some(ref backend) => {
                        let page = run_page_ocr(
                            &doc,
                            &elements.ocr_images,
                            page_num,
                            backend.as_ref(),
                            options.language.as_deref(),
                            &mut budget,
                            &mut ocr_images,
                        )?;
                        let text = page.text.trim();
                        if !text.is_empty() {
                            let page_md = merge_partial_numbering_lines(text);
                            output_chars = output_chars.saturating_add(page_md.chars().count());
                            if output_chars > pdf_limits.max_output_chars {
                                return Err(Error::PdfLimitExceeded(format!(
                                    "output size exceeds {}-char limit",
                                    pdf_limits.max_output_chars
                                )));
                            }
                            page_outputs.push(page_md);
                            scanned_pages.push(info);
                            continue;
                        }
                        (true, page.unsupported)
                    }
                    None => (false, Vec::new()),
                };

                // Unrecovered scanned pages are only reported when asked, so
                // default output and behaviour match MarkItDown.
                if options.warn_on_scanned_pages {
                    warnings.push(ConversionWarning::new(
                        WarningKind::ScannedPage,
                        Some(page_num),
                        scanned_page_message(&info, ocr_attempted, &unsupported),
                    ));
                }
                scanned_pages.push(info);

                // Without OCR text, scanned pages degrade cleanly without panics,
                // C libraries, or subprocesses.
                if elements.non_whitespace_chars == 0 {
                    continue;
                }
            }

            let blocks = build_page_blocks(&elements);
            let rendered = render_blocks(&blocks, RenderOptions::default());
            let cleaned = merge_partial_numbering_lines(&rendered);
            let trimmed = cleaned.trim();
            if !trimmed.is_empty() {
                output_chars = output_chars.saturating_add(trimmed.chars().count());
                if output_chars > pdf_limits.max_output_chars {
                    return Err(Error::PdfLimitExceeded(format!(
                        "output size exceeds {}-char limit",
                        pdf_limits.max_output_chars
                    )));
                }
                page_outputs.push(trimmed.to_string());
            }
        }

        let joined = page_outputs.join("\n\n");
        if joined.chars().count() > pdf_limits.max_output_chars {
            return Err(Error::PdfLimitExceeded(format!(
                "output size exceeds {}-char limit",
                pdf_limits.max_output_chars
            )));
        }

        // Extract `/Info /Title` cleanly if needed by future metadata callers (kept unused for
        // DocumentConverterResult::title to stay compatible with MarkItDown v0.1.10's title=None).
        let _info_title = extract_info_title(&doc);

        Ok(PdfOutput {
            markdown: joined,
            scanned: scanned_pages,
            warnings,
        })
    }
}

impl Converter for PdfConverter {
    fn accepts(&self, info: &StreamInfo) -> bool {
        info.extension.as_deref() == Some(".pdf")
            || matches!(
                info.mimetype_essence(),
                Some("application/pdf" | "application/x-pdf")
            )
    }

    fn accepts_bytes(&self, bytes: &[u8], info: &StreamInfo) -> bool {
        // Explicitly reject ZIP headers (e.g. a DOCX/ZIP renamed to .pdf),
        // matching MarkItDown v0.1.10's `has_zip_header` guard.
        if has_zip_magic(bytes) {
            return false;
        }
        self.accepts(info)
    }

    fn priority(&self) -> f64 {
        PRIORITY_SPECIFIC_FILE_FORMAT
    }

    fn convert(
        &self,
        bytes: &[u8],
        _info: &StreamInfo,
        options: &ConversionOptions,
    ) -> Result<DocumentConverterResult> {
        let tracker = ResourceTracker::from_options(options);
        let ctx = ConversionContext::new(options, &tracker, None);
        let output = self.convert_internal(bytes, &ctx)?;
        Ok(DocumentConverterResult::new(output.markdown).with_warnings(output.warnings))
    }

    fn convert_with_context(
        &self,
        bytes: &[u8],
        _info: &StreamInfo,
        ctx: &ConversionContext<'_>,
    ) -> Result<DocumentConverterResult> {
        let output = self.convert_internal(bytes, ctx)?;
        Ok(DocumentConverterResult::new(output.markdown).with_warnings(output.warnings))
    }
}

/// Returns `true` if `bytes` begins with a ZIP magic signature (`PK\x03\x04`, `05\x06`, `07\x08`).
fn has_zip_magic(bytes: &[u8]) -> bool {
    bytes.starts_with(b"PK\x03\x04")
        || bytes.starts_with(b"PK\x05\x06")
        || bytes.starts_with(b"PK\x07\x08")
}

/// Extract `/Info /Title` from the PDF trailer, if present and non-empty.
pub(crate) fn extract_info_title(doc: &Document) -> Option<String> {
    let info_dict = doc
        .trailer
        .get(b"Info")
        .ok()
        .and_then(|o| resolve_dict(doc, o))?;
    let title_bytes = info_dict
        .get(b"Title")
        .ok()
        .and_then(|o| resolve_obj(doc, o))
        .and_then(|o| o.as_str().ok())?;
    let decoded = decode_pdf_text_string(title_bytes);
    let trimmed = decoded.trim();
    if trimmed.is_empty() || trimmed == "(anonymous)" || trimmed == "(unspecified)" {
        None
    } else {
        Some(trimmed.to_string())
    }
}

/// Traverse the PDF `/Pages` tree in page order with cycle detection and depth guard.
fn collect_page_ids(doc: &Document, max_depth: u32) -> Result<Vec<ObjectId>> {
    let Ok(catalog) = doc.catalog() else {
        return Ok(Vec::new());
    };
    let Ok(pages_root_id) = catalog.get(b"Pages").and_then(Object::as_reference) else {
        return Ok(Vec::new());
    };

    let mut out = Vec::new();
    let mut active_ancestors = HashSet::new();
    walk_pages_node(
        doc,
        pages_root_id,
        0,
        max_depth,
        &mut active_ancestors,
        &mut out,
    )?;
    Ok(out)
}

fn walk_pages_node(
    doc: &Document,
    node_id: ObjectId,
    depth: u32,
    max_depth: u32,
    active_ancestors: &mut HashSet<ObjectId>,
    out: &mut Vec<ObjectId>,
) -> Result<()> {
    if depth > max_depth {
        return Err(Error::NestingDepthExceeded { limit: max_depth });
    }
    if out.len() >= MAX_PDF_PAGES {
        return Err(Error::PdfLimitExceeded(format!(
            "page count exceeds {MAX_PDF_PAGES}-page limit"
        )));
    }
    if !active_ancestors.insert(node_id) {
        return Err(Error::Conversion("cyclic pdf page tree detected".into()));
    }

    if let Some(dict) = doc.objects.get(&node_id).and_then(|o| o.as_dict().ok()) {
        let node_type = dict
            .get(b"Type")
            .ok()
            .and_then(|o| resolve_obj(doc, o))
            .and_then(|o| o.as_name().ok())
            .unwrap_or(b"");

        if node_type == b"Page" {
            out.push(node_id);
        } else if let Some(kids) = dict
            .get(b"Kids")
            .ok()
            .and_then(|o| resolve_obj(doc, o))
            .and_then(|o| o.as_array().ok())
        {
            for kid in kids {
                if let Ok(kid_id) = kid.as_reference() {
                    walk_pages_node(doc, kid_id, depth + 1, max_depth, active_ancestors, out)?;
                }
            }
        }
    }

    active_ancestors.remove(&node_id);
    Ok(())
}

/// Resolve a page's `/CropBox` (or `/MediaBox`) and `/Rotate`, inheriting along `/Parent`.
fn resolve_page_geometry(doc: &Document, page_id: ObjectId, max_depth: u32) -> PageGeometry {
    let mut crop_box: Option<[f64; 4]> = None;
    let mut media_box: Option<[f64; 4]> = None;
    let mut rotate: Option<i64> = None;

    let mut cur_id = Some(page_id);
    let mut seen = HashSet::new();
    let mut steps = 0u32;

    while let Some(id) = cur_id {
        if steps > max_depth || !seen.insert(id) {
            break;
        }
        steps += 1;
        let Some(dict) = doc.objects.get(&id).and_then(|o| o.as_dict().ok()) else {
            break;
        };
        if crop_box.is_none() {
            crop_box = extract_rect_box(doc, dict, b"CropBox");
        }
        if media_box.is_none() {
            media_box = extract_rect_box(doc, dict, b"MediaBox");
        }
        if rotate.is_none() {
            rotate = dict
                .get(b"Rotate")
                .ok()
                .and_then(|o| resolve_obj(doc, o))
                .and_then(|o| o.as_i64().ok());
        }
        if crop_box.is_some() && rotate.is_some() {
            break;
        }
        cur_id = dict.get(b"Parent").ok().and_then(|o| o.as_reference().ok());
    }

    let rect = crop_box.or(media_box).unwrap_or([0.0, 0.0, 612.0, 792.0]);
    PageGeometry::new(rect[0], rect[1], rect[2], rect[3], rotate.unwrap_or(0))
}

fn extract_rect_box(doc: &Document, dict: &Dictionary, key: &[u8]) -> Option<[f64; 4]> {
    let arr = dict
        .get(key)
        .ok()
        .and_then(|o| resolve_obj(doc, o))
        .and_then(|o| o.as_array().ok())?;
    if arr.len() < 4 {
        return None;
    }
    let x0 = resolve_obj(doc, arr.first()?).and_then(obj_as_f64)?;
    let y0 = resolve_obj(doc, arr.get(1)?).and_then(obj_as_f64)?;
    let x1 = resolve_obj(doc, arr.get(2)?).and_then(obj_as_f64)?;
    let y1 = resolve_obj(doc, arr.get(3)?).and_then(obj_as_f64)?;
    Some([x0, y0, x1, y1])
}

/// Collect `/Resources` dictionaries from a page and its `/Parent` chain (nearest first).
fn collect_page_resources(doc: &Document, page_id: ObjectId, max_depth: u32) -> Vec<&Dictionary> {
    let mut chain = Vec::new();
    let mut seen = HashSet::new();
    let mut cur_id = Some(page_id);
    let mut steps = 0u32;

    while let Some(id) = cur_id {
        if steps > max_depth || !seen.insert(id) {
            break;
        }
        steps += 1;
        let Some(dict) = doc.objects.get(&id).and_then(|o| o.as_dict().ok()) else {
            break;
        };
        if let Some(res_dict) = dict
            .get(b"Resources")
            .ok()
            .and_then(|o| resolve_dict(doc, o))
        {
            chain.push(res_dict);
        }
        cur_id = dict.get(b"Parent").ok().and_then(|o| o.as_reference().ok());
    }
    chain
}

/// Read and decompress all `/Contents` streams for `page_id` under `budget`, inserting a
/// newline separator between concatenated streams so adjacent tokens never fuse.
fn read_page_content_bounded(
    doc: &Document,
    page_id: ObjectId,
    budget: &mut ExtractionBudget<'_>,
) -> Result<Vec<u8>> {
    let Some(page_dict) = doc.objects.get(&page_id).and_then(|o| o.as_dict().ok()) else {
        return Ok(Vec::new());
    };
    let Ok(contents_obj) = page_dict.get(b"Contents") else {
        return Ok(Vec::new());
    };
    let Some(resolved) = resolve_obj(doc, contents_obj) else {
        return Ok(Vec::new());
    };

    match resolved {
        Object::Stream(stream) => decompress_stream_bounded(doc, stream, budget),
        Object::Array(arr) => {
            let mut combined = Vec::new();
            for item in arr {
                if let Some(Object::Stream(stream)) = resolve_obj(doc, item) {
                    let part = decompress_stream_bounded(doc, stream, budget)?;
                    if !combined.is_empty() {
                        combined.push(b'\n');
                    }
                    combined.extend_from_slice(&part);
                }
            }
            Ok(combined)
        }
        _ => Ok(Vec::new()),
    }
}

/// Run `backend` on the images of one scanned page, enforcing per-page and
/// per-document limits and the conversion deadline.
#[cfg(feature = "ocr")]
fn run_page_ocr(
    doc: &Document,
    image_ids: &[ObjectId],
    page_number: usize,
    backend: &dyn PdfOcrBackend,
    language: Option<&str>,
    budget: &mut ExtractionBudget<'_>,
    ocr_images: &mut usize,
) -> Result<PageOcr> {
    let mut parts = Vec::new();
    let mut unsupported = Vec::new();
    let mut page_chars = 0usize;

    for id in image_ids {
        budget.ctx.check_timeout()?;
        *ocr_images = ocr_images.saturating_add(1);
        if *ocr_images > MAX_OCR_IMAGES_PER_DOCUMENT {
            return Err(Error::PdfLimitExceeded(format!(
                "ocr image count exceeds {MAX_OCR_IMAGES_PER_DOCUMENT}-image limit"
            )));
        }
        // Decode one image at a time so a page cannot retain dozens of large buffers.
        let img = ocr::extract_image(doc, *id, page_number, budget)?;
        if img.file_format().is_none()
            && let Some(filter) = img.filter.as_deref()
            && !unsupported.iter().any(|f: &String| f == filter)
        {
            unsupported.push(filter.to_string());
        }
        let text = backend.recognize_bounded(&img, language, budget.ctx.tracker())?;
        budget.ctx.check_timeout()?;
        let trimmed = text.trim();
        if trimmed.is_empty() {
            continue;
        }
        let n = trimmed.chars().count();
        page_chars = page_chars.saturating_add(n);
        if page_chars > budget.pdf_limits.max_chars_per_page {
            return Err(Error::PdfLimitExceeded(format!(
                "page character count exceeds {}-char limit",
                budget.pdf_limits.max_chars_per_page
            )));
        }
        budget.total_chars = budget.total_chars.saturating_add(n);
        if budget.total_chars > budget.pdf_limits.max_total_chars {
            return Err(Error::PdfLimitExceeded(format!(
                "total character count exceeds {}-char limit",
                budget.pdf_limits.max_total_chars
            )));
        }
        parts.push(trimmed.to_string());
    }

    Ok(PageOcr {
        text: parts.join("\n\n"),
        unsupported,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn accepts_pdf_and_rejects_zip_header_renamed_to_pdf() {
        let conv = PdfConverter::new();
        let pdf_info = StreamInfo::with_extension(".pdf");
        assert!(conv.accepts(&pdf_info));
        assert!(conv.accepts(&StreamInfo::with_mimetype("application/pdf")));
        assert!(conv.accepts(&StreamInfo::with_mimetype("application/x-pdf")));
        assert!(!conv.accepts(&StreamInfo::with_extension(".txt")));

        assert!(conv.accepts_bytes(b"%PDF-1.7\n", &pdf_info));
        assert!(!conv.accepts_bytes(b"PK\x03\x04fake-zip", &pdf_info));
        assert!(!conv.accepts_bytes(b"PK\x05\x06empty-zip", &pdf_info));
        assert!(!conv.accepts_bytes(b"PK\x07\x08spanned-zip", &pdf_info));
    }
}
