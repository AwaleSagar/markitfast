//! PDF font, encoding, `/ToUnicode` CMap, glyph-width, and ligature decoding.
//!
//! Supports:
//! - `/ToUnicode` CMap streams (`begincodespacerange`, `beginbfchar`, `beginbfrange`,
//!   multi-code-unit ligatures, and UTF-16BE surrogate pairs).
//! - Built-in PDF encodings (`/WinAnsiEncoding`, `/MacRomanEncoding`, `/StandardEncoding`,
//!   `/PDFDocEncoding`, `/MacExpertEncoding`, `/SymbolEncoding`).
//! - `/Encoding` dictionaries with `/BaseEncoding` and `/Differences` arrays resolved via
//!   an Adobe Glyph List (AGL) and TeX/Computer Modern glyph-name lookup table.
//! - Embedded Type1 `FontFile` ASCII `/Encoding` headers (`dup <code> /<glyph> put`),
//!   essential for LaTeX/arXiv PDFs without `/ToUnicode` maps.
//! - Composite `Type0` / `CIDFont` fonts (`Identity-H`/`Identity-V`, `/W` and `/DW` widths).
//! - Standard 14 AFM width fallbacks (Helvetica, Times, Courier) and ligature expansion
//!   (`ff`, `fi`, `fl`, `ffi`, `ffl`, `st`).

use std::collections::HashMap;
use std::io::Read as _;
use std::sync::Arc;

use encoding_rs::{MACINTOSH, WINDOWS_1252};
use flate2::read::{DeflateDecoder, ZlibDecoder};
use lopdf::{Dictionary, Document, Object, ObjectId, Stream};

use super::lazy::find_subslice;
use crate::Error;
use crate::limits::ResourceTracker;

/// Maximum bytes decompressed when reading a `/ToUnicode` CMap or Type1 `FontFile` header.
const MAX_FONT_STREAM_BYTES: usize = 4 * 1024 * 1024;
/// Maximum entries expanded from a single `bfrange` entry to guard against malicious CMaps.
const MAX_BFRANGE_SPAN: u32 = 65_536;
/// Longest `/ToUnicode` destination in bytes; the PDF specification allows no more.
const MAX_CMAP_DST_BYTES: usize = 512;
/// Estimated memory held by one `/ToUnicode` mapping, excluding its text.
const CMAP_ENTRY_BYTES: u64 = 64;
/// Maximum estimated memory held by all `/ToUnicode` mappings alive at once.
const MAX_LIVE_CMAP_BYTES: u64 = 256 * 1024 * 1024;
/// Maximum estimated `/ToUnicode` bytes built during one conversion, bounding CPU time.
const MAX_TOTAL_CMAP_BYTES: u64 = 4 * 1024 * 1024 * 1024;
/// Number of `/ToUnicode` mappings built between two timeout checks.
const CMAP_TIMEOUT_INTERVAL: u32 = 1024;
/// Maximum bytes scanned from an embedded Type1 `FontFile` stream for its `/Encoding` table.
const MAX_TYPE1_HEADER_SCAN: usize = 16 * 1024;

/// Standard 14 Helvetica ASCII widths (codes 32..=126) in 1/1000 text-space units.
const HELVETICA_WIDTHS: [u16; 95] = [
    278, 278, 355, 556, 556, 889, 667, 191, 333, 333, 389, 584, 278, 333, 278, 278, 556, 556, 556,
    556, 556, 556, 556, 556, 556, 556, 278, 278, 584, 584, 584, 556, 1015, 667, 667, 722, 722, 667,
    611, 778, 722, 278, 500, 667, 556, 833, 722, 778, 667, 778, 722, 667, 611, 722, 667, 944, 667,
    667, 611, 278, 278, 278, 469, 556, 333, 556, 556, 500, 556, 556, 278, 556, 556, 222, 222, 500,
    222, 833, 556, 556, 556, 556, 333, 500, 278, 556, 500, 722, 500, 500, 500, 334, 260, 334, 584,
];

/// Standard 14 Helvetica-Bold ASCII widths (codes 32..=126) in 1/1000 text-space units.
const HELVETICA_BOLD_WIDTHS: [u16; 95] = [
    278, 333, 474, 556, 556, 889, 722, 238, 333, 333, 389, 584, 278, 333, 278, 278, 556, 556, 556,
    556, 556, 556, 556, 556, 556, 556, 333, 333, 584, 584, 584, 611, 975, 722, 722, 722, 722, 667,
    611, 778, 722, 278, 556, 722, 611, 833, 722, 778, 667, 778, 722, 667, 611, 722, 667, 944, 667,
    667, 611, 333, 278, 333, 584, 556, 333, 556, 611, 556, 611, 556, 333, 611, 611, 278, 278, 556,
    278, 889, 611, 611, 611, 611, 389, 556, 333, 611, 556, 778, 556, 556, 500, 389, 280, 389, 584,
];

/// Standard 14 Times-Roman ASCII widths (codes 32..=126) in 1/1000 text-space units.
const TIMES_ROMAN_WIDTHS: [u16; 95] = [
    250, 333, 408, 500, 500, 833, 778, 180, 333, 333, 500, 564, 250, 333, 250, 278, 500, 500, 500,
    500, 500, 500, 500, 500, 500, 500, 278, 278, 564, 564, 564, 444, 921, 722, 667, 667, 722, 611,
    556, 722, 722, 333, 389, 722, 611, 889, 722, 722, 556, 722, 667, 556, 611, 722, 722, 944, 722,
    722, 611, 333, 278, 333, 469, 500, 333, 444, 500, 444, 500, 444, 333, 500, 500, 278, 278, 500,
    278, 778, 500, 500, 500, 500, 333, 389, 278, 500, 500, 722, 500, 500, 444, 480, 200, 480, 541,
];

/// Standard 14 Times-Bold ASCII widths (codes 32..=126) in 1/1000 text-space units.
const TIMES_BOLD_WIDTHS: [u16; 95] = [
    250, 333, 555, 500, 500, 1000, 833, 278, 333, 333, 500, 570, 250, 333, 250, 278, 500, 500, 500,
    500, 500, 500, 500, 500, 500, 500, 333, 333, 570, 570, 570, 500, 930, 722, 667, 722, 722, 667,
    611, 778, 778, 389, 500, 778, 667, 944, 722, 778, 611, 778, 722, 556, 667, 722, 722, 1000, 722,
    722, 667, 333, 278, 333, 581, 500, 333, 500, 556, 444, 556, 444, 333, 500, 556, 278, 333, 556,
    278, 833, 556, 500, 556, 556, 444, 389, 333, 556, 500, 722, 500, 500, 444, 394, 220, 394, 520,
];

/// Parsed representation of a single PDF font dictionary, cached per font `ObjectId`.
#[derive(Debug, Clone)]
pub(crate) struct PdfFont {
    /// Whether the font is bold (from `/BaseFont` or `/FontDescriptor`).
    pub(crate) is_bold: bool,
    /// Whether this is a composite (`Type0`) multi-byte font.
    pub(crate) is_composite: bool,
    /// Whether this composite font uses `Identity-H` or `Identity-V` encoding.
    pub(crate) is_identity_cid: bool,
    /// Parsed `/ToUnicode` CMap, if present (ligatures and control chars pre-expanded).
    to_unicode: Option<ToUnicodeMap>,
    /// Pre-expanded 256-entry single-byte encoding lookup table (includes ASCII/WinAnsi fallback).
    single_byte_map: Vec<Box<str>>,
    /// Per-code glyph widths for simple fonts (0..=255) in 1/1000 text-space units.
    simple_widths: Vec<Option<f64>>,
    /// Per-CID glyph widths for composite fonts.
    cid_widths: HashMap<u16, f64>,
    /// Default glyph width in 1/1000 text-space units.
    default_width: f64,
    /// Width of the space glyph (`0x20`) in 1/1000 text-space units.
    pub(crate) space_width_1000: f64,
    /// Fallback Standard-14 width family when `/Widths` is absent.
    fallback_family: WidthFamily,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum WidthFamily {
    Helvetica,
    HelveticaBold,
    TimesRoman,
    TimesBold,
    Courier,
    Generic,
}

impl Default for PdfFont {
    fn default() -> Self {
        Self::fallback_helvetica()
    }
}

impl PdfFont {
    /// Default fallback font when a content stream emits text before `Tf`.
    pub(crate) fn fallback_helvetica() -> Self {
        Self {
            is_bold: false,
            is_composite: false,
            is_identity_cid: false,
            to_unicode: None,
            single_byte_map: finalize_single_byte_table(build_named_encoding_table(
                BaseEncodingKind::WinAnsi,
            )),
            simple_widths: vec![None; 256],
            cid_widths: HashMap::new(),
            default_width: 500.0,
            space_width_1000: 278.0,
            fallback_family: WidthFamily::Helvetica,
        }
    }

    /// The [`fallback_helvetica`](Self::fallback_helvetica) font, built once per process.
    ///
    /// Every content stream needs a default font; building its 256-entry
    /// encoding table per stream dominated documents with many form XObjects.
    pub(crate) fn shared_fallback_helvetica() -> &'static Self {
        static FALLBACK: std::sync::OnceLock<PdfFont> = std::sync::OnceLock::new();
        FALLBACK.get_or_init(Self::fallback_helvetica)
    }

    /// Parse a PDF `/Font` dictionary into a cached [`PdfFont`].
    ///
    /// # Errors
    ///
    /// Returns an error when the `/ToUnicode` map exceeds `budget` or the deadline passes.
    pub(crate) fn from_dict(
        doc: &Document,
        font_dict: &Dictionary,
        budget: &mut CMapBudget<'_>,
    ) -> crate::Result<Self> {
        let subtype = font_dict
            .get(b"Subtype")
            .ok()
            .and_then(|o| resolve_obj(doc, o))
            .and_then(|o| o.as_name().ok())
            .unwrap_or(b"");
        let is_composite = subtype == b"Type0";
        let is_type3 = subtype == b"Type3";

        let base_font_bytes = font_dict
            .get(b"BaseFont")
            .ok()
            .and_then(|o| resolve_obj(doc, o))
            .and_then(|o| o.as_name().ok())
            .unwrap_or(b"");
        let base_font = String::from_utf8_lossy(base_font_bytes).into_owned();
        let base_lower = base_font.to_ascii_lowercase();

        let descriptor = font_dict
            .get(b"FontDescriptor")
            .ok()
            .and_then(|o| resolve_dict(doc, o));
        let flags = descriptor
            .and_then(|d| d.get(b"Flags").ok())
            .and_then(|o| resolve_obj(doc, o))
            .and_then(|o| o.as_i64().ok())
            .unwrap_or(0);
        let font_weight = descriptor
            .and_then(|d| d.get(b"FontWeight").ok())
            .and_then(|o| resolve_obj(doc, o))
            .and_then(obj_as_f64)
            .unwrap_or(400.0);

        let is_bold = font_weight >= 600.0
            || (flags & (1 << 18)) != 0
            || base_lower.contains("bold")
            || base_lower.contains("black")
            || base_lower.contains("heavy")
            || base_lower.contains("demi")
            || base_lower.contains("cmbx")
            || base_lower.contains("cmssbx")
            || base_lower.contains("cmmib");
        let is_monospace = (flags & 1) != 0
            || base_lower.contains("courier")
            || base_lower.contains("mono")
            || base_lower.contains("cmtt")
            || base_lower.contains("consolas");

        let fallback_family = classify_width_family(&base_lower, is_bold, is_monospace);

        // Parse /ToUnicode CMap if present.
        let to_unicode = font_dict
            .get(b"ToUnicode")
            .ok()
            .and_then(|o| resolve_stream(doc, o))
            .and_then(|stream| decompress_font_stream(stream, MAX_FONT_STREAM_BYTES).ok())
            .map(|bytes| ToUnicodeMap::parse(&bytes, budget))
            .transpose()?
            .filter(|cmap| !cmap.is_empty());

        let is_identity_cid = is_composite
            && font_dict
                .get(b"Encoding")
                .ok()
                .and_then(|o| resolve_obj(doc, o))
                .and_then(|o| o.as_name().ok())
                .is_some_and(|n| n == b"Identity-H" || n == b"Identity-V");

        // Build single-byte encoding table for simple fonts.
        // Skip decompressing embedded Type1 FontFile streams when `/ToUnicode` is already
        // present, since `/ToUnicode` takes precedence for decoding.
        let single_byte_map = build_single_byte_encoding(
            doc,
            font_dict,
            descriptor,
            &base_lower,
            to_unicode.is_none(),
        );

        // Parse glyph widths.
        let mut simple_widths = vec![None; 256];
        let mut cid_widths = HashMap::new();
        let mut default_width = descriptor
            .and_then(|d| d.get(b"MissingWidth").ok())
            .and_then(|o| resolve_obj(doc, o))
            .and_then(obj_as_f64)
            .filter(|&w| w > 0.0)
            .unwrap_or(if is_monospace { 600.0 } else { 500.0 });

        if is_composite {
            if let Some(cid_dict) = first_descendant_font(doc, font_dict) {
                if let Some(dw) = cid_dict
                    .get(b"DW")
                    .ok()
                    .and_then(|o| resolve_obj(doc, o))
                    .and_then(obj_as_f64)
                    && dw > 0.0
                {
                    default_width = dw;
                }
                if let Some(w_arr) = cid_dict
                    .get(b"W")
                    .ok()
                    .and_then(|o| resolve_obj(doc, o))
                    .and_then(|o| o.as_array().ok())
                {
                    parse_cid_widths(doc, w_arr, &mut cid_widths);
                }
            }
        } else {
            let type3_scale = if is_type3 {
                font_dict
                    .get(b"FontMatrix")
                    .ok()
                    .and_then(|o| resolve_obj(doc, o))
                    .and_then(|o| o.as_array().ok())
                    .and_then(|arr| arr.first())
                    .and_then(obj_as_f64)
                    .map(|sx| sx.abs() * 1000.0)
                    .filter(|&s| s > 0.0)
                    .unwrap_or(1.0)
            } else {
                1.0
            };

            let first_char = font_dict
                .get(b"FirstChar")
                .ok()
                .and_then(|o| resolve_obj(doc, o))
                .and_then(|o| o.as_i64().ok())
                .and_then(|v| usize::try_from(v).ok())
                .unwrap_or(0);

            if let Some(widths_arr) = font_dict
                .get(b"Widths")
                .ok()
                .and_then(|o| resolve_obj(doc, o))
                .and_then(|o| o.as_array().ok())
            {
                for (offset, item) in widths_arr.iter().enumerate() {
                    let code = first_char.saturating_add(offset);
                    if code >= 256 {
                        break;
                    }
                    if let Some(w) = resolve_obj(doc, item).and_then(obj_as_f64)
                        && let Some(slot) = simple_widths.get_mut(code)
                    {
                        *slot = Some(w * type3_scale);
                    }
                }
            }
        }

        // Determine representative space width (1/1000 text-space units).
        let space_width_1000 = simple_widths
            .get(0x20)
            .copied()
            .flatten()
            .or_else(|| cid_widths.get(&0x20).copied())
            .filter(|&w| w > 50.0 && w < 1000.0)
            .unwrap_or(match fallback_family {
                WidthFamily::Helvetica | WidthFamily::HelveticaBold | WidthFamily::Generic => 278.0,
                WidthFamily::TimesRoman | WidthFamily::TimesBold => 250.0,
                WidthFamily::Courier => 600.0,
            });

        Ok(Self {
            is_bold,
            is_composite,
            is_identity_cid,
            to_unicode,
            single_byte_map,
            simple_widths,
            cid_widths,
            default_width,
            space_width_1000,
            fallback_family,
        })
    }

    /// Stream decoded glyph runs from a PDF string byte slice directly to `f` without
    /// per-glyph heap allocations.
    ///
    /// Arguments passed to `f`: `(decoded_text, width_1000, is_word_space_code)`.
    pub(crate) fn decode_each<E>(
        &self,
        bytes: &[u8],
        mut f: impl FnMut(&str, f64, bool) -> Result<(), E>,
    ) -> Result<(), E> {
        if bytes.is_empty() {
            return Ok(());
        }

        if let Some(ref cmap) = self.to_unicode {
            return self.decode_with_cmap(bytes, cmap, &mut f);
        }

        if self.is_composite {
            return self.decode_composite_fallback(bytes, &mut f);
        }

        for &b in bytes {
            let text = self.single_byte_str(b);
            let width_1000 = self.width_for_single_byte(b, text);
            f(text, width_1000, b == 0x20)?;
        }
        Ok(())
    }

    fn decode_with_cmap<E>(
        &self,
        bytes: &[u8],
        cmap: &ToUnicodeMap,
        f: &mut impl FnMut(&str, f64, bool) -> Result<(), E>,
    ) -> Result<(), E> {
        let mut i = 0usize;
        let mut utf8_buf = [0u8; 4];
        while i < bytes.len() {
            if let Some((code, consumed, mapped)) = cmap.match_at(bytes, i, self.is_composite) {
                let width_1000 = if consumed == 1 && !self.is_composite {
                    #[expect(
                        clippy::cast_possible_truncation,
                        reason = "consumed == 1 guarantees code fits in u8"
                    )]
                    let b = code as u8;
                    self.width_for_single_byte(b, mapped)
                } else {
                    self.width_for_cid(code, mapped)
                };
                f(mapped, width_1000, consumed == 1 && code == 0x20)?;
                i += consumed;
            } else if self.is_composite && i + 1 < bytes.len() {
                let hi = bytes.get(i).copied().unwrap_or(0);
                let lo = bytes.get(i + 1).copied().unwrap_or(0);
                let cid = u16::from_be_bytes([hi, lo]);
                let text = if self.is_identity_cid {
                    decode_identity_cid_buf(cid, &mut utf8_buf)
                } else {
                    ""
                };
                let width_1000 = self.width_for_cid(u32::from(cid), text);
                f(text, width_1000, false)?;
                i += 2;
            } else {
                let b = bytes.get(i).copied().unwrap_or(0);
                let text = self.single_byte_str(b);
                let width_1000 = self.width_for_single_byte(b, text);
                f(text, width_1000, b == 0x20)?;
                i += 1;
            }
        }
        Ok(())
    }

    fn decode_composite_fallback<E>(
        &self,
        bytes: &[u8],
        f: &mut impl FnMut(&str, f64, bool) -> Result<(), E>,
    ) -> Result<(), E> {
        let mut i = 0usize;
        let mut utf8_buf = [0u8; 4];
        while i + 1 < bytes.len() {
            let hi = bytes.get(i).copied().unwrap_or(0);
            let lo = bytes.get(i + 1).copied().unwrap_or(0);
            let cid = u16::from_be_bytes([hi, lo]);
            let text = decode_identity_cid_buf(cid, &mut utf8_buf);
            let width_1000 = self.width_for_cid(u32::from(cid), text);
            f(text, width_1000, false)?;
            i += 2;
        }
        if i < bytes.len() {
            let b = bytes.get(i).copied().unwrap_or(0);
            let text = self.single_byte_str(b);
            let width_1000 = self.width_for_single_byte(b, text);
            f(text, width_1000, b == 0x20)?;
        }
        Ok(())
    }

    #[inline]
    fn single_byte_str(&self, byte: u8) -> &str {
        self.single_byte_map
            .get(usize::from(byte))
            .map_or("", Box::as_ref)
    }

    fn width_for_single_byte(&self, byte: u8, decoded: &str) -> f64 {
        if let Some(Some(w)) = self.simple_widths.get(usize::from(byte))
            && *w >= 0.0
        {
            return *w;
        }
        fallback_ascii_width(self.fallback_family, decoded, self.default_width)
    }

    fn width_for_cid(&self, code: u32, decoded: &str) -> f64 {
        if let Ok(cid) = u16::try_from(code)
            && let Some(&w) = self.cid_widths.get(&cid)
            && w >= 0.0
        {
            return w;
        }
        fallback_ascii_width(self.fallback_family, decoded, self.default_width)
    }
}

/// Decode a PDF text string (from `/Info /Title`, bookmarks, etc.) using UTF-16BE BOM,
/// UTF-8 BOM, or `PDFDocEncoding`.
#[cfg(test)]
pub(crate) fn decode_pdf_text_string(bytes: &[u8]) -> String {
    if bytes.starts_with(&[0xFE, 0xFF]) {
        let rest = bytes.get(2..).unwrap_or(&[]);
        return decode_utf16be(rest);
    }
    if bytes.starts_with(&[0xEF, 0xBB, 0xBF]) {
        let rest = bytes.get(3..).unwrap_or(&[]);
        return String::from_utf8_lossy(rest).into_owned();
    }
    let mut out = String::with_capacity(bytes.len());
    for &b in bytes {
        if let Some(ch) = decode_pdf_doc_byte(b) {
            out.push(ch);
        } else if (0x20..=0x7E).contains(&b) {
            out.push(char::from(b));
        }
    }
    out
}

/// Expand standard Unicode presentation ligatures and normalize control / NBSP characters.
pub(crate) fn expand_ligatures(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for ch in s.chars() {
        match ch {
            '\u{FB00}' => out.push_str("ff"),
            '\u{FB01}' => out.push_str("fi"),
            '\u{FB02}' => out.push_str("fl"),
            '\u{FB03}' => out.push_str("ffi"),
            '\u{FB04}' => out.push_str("ffl"),
            '\u{FB05}' | '\u{FB06}' => out.push_str("st"),
            '\u{00A0}' => out.push(' '),
            '\0' | '\u{FEFF}' => {}
            c if c.is_control() && !matches!(c, '\t' | '\n' | '\r') => {}
            other => out.push(other),
        }
    }
    out
}

// ---------------------------------------------------------------------------
// ToUnicode CMap parser (panic-free, bounded, handles surrogate pairs)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
struct CodeSpaceRange {
    byte_len: usize,
    lo: u32,
    hi: u32,
}

/// Document-wide budget for expanded `/ToUnicode` mappings.
///
/// A few bytes of `bfrange` can describe 65,536 mappings, so the expansion is
/// limited across all fonts rather than per range.
pub(crate) struct CMapBudget<'a> {
    tracker: &'a ResourceTracker,
    /// Bytes held by fonts cached for the whole document.
    cached: u64,
    /// Bytes held by inline fonts, which are dropped with their page.
    page: u64,
    total: u64,
    until_timeout_check: u32,
    inline_font: bool,
}

impl<'a> CMapBudget<'a> {
    pub(crate) fn new(tracker: &'a ResourceTracker) -> Self {
        Self {
            tracker,
            cached: 0,
            page: 0,
            total: 0,
            until_timeout_check: 0,
            inline_font: false,
        }
    }

    /// Release the inline fonts of the previous page.
    pub(crate) fn start_page(&mut self) {
        self.page = 0;
    }

    /// Charge one mapping whose UTF-16BE destination is `dst_len` bytes long.
    fn charge(&mut self, dst_len: usize) -> crate::Result<()> {
        if self.until_timeout_check == 0 {
            self.tracker.check_timeout()?;
            self.until_timeout_check = CMAP_TIMEOUT_INTERVAL;
        }
        self.until_timeout_check -= 1;

        let text = u64::try_from(dst_len).unwrap_or(u64::MAX).saturating_mul(2);
        let cost = CMAP_ENTRY_BYTES.saturating_add(text);
        let held = if self.inline_font {
            &mut self.page
        } else {
            &mut self.cached
        };
        *held = held.saturating_add(cost);
        self.total = self.total.saturating_add(cost);
        if self.cached.saturating_add(self.page) > MAX_LIVE_CMAP_BYTES
            || self.total > MAX_TOTAL_CMAP_BYTES
        {
            return Err(Error::PdfLimitExceeded(
                "too many /ToUnicode font mappings".into(),
            ));
        }
        Ok(())
    }
}

/// Parsed `/ToUnicode` CMap supporting 1..=4-byte source codes and UTF-16BE targets.
///
/// All stored strings have ligatures and control characters pre-expanded at parse time.
#[derive(Debug, Clone, Default)]
pub(crate) struct ToUnicodeMap {
    codespaces: Vec<CodeSpaceRange>,
    /// Direct O(1) lookup table for 1-byte source codes (0..=255), allocated lazily.
    one_byte: Option<Box<[Option<Box<str>>; 256]>>,
    /// Lookup tables for 2-, 3-, and 4-byte codes indexed by `byte_len - 2` (0..3).
    multi_byte: [HashMap<u32, Box<str>>; 3],
    /// Byte lengths that have at least one mapping, in lookup preference order.
    active_lengths: Vec<usize>,
}

impl ToUnicodeMap {
    /// Returns `true` if the CMap contains no character mappings.
    pub(crate) fn is_empty(&self) -> bool {
        self.one_byte.is_none() && self.multi_byte.iter().all(HashMap::is_empty)
    }

    fn insert_decoded(&mut self, byte_len: usize, code: u32, raw_decoded: &str) {
        if raw_decoded.is_empty() {
            return;
        }
        let expanded: Box<str> = expand_ligatures(raw_decoded).into_boxed_str();
        if byte_len == 1 {
            if let Ok(b) = u8::try_from(code) {
                let table = self
                    .one_byte
                    .get_or_insert_with(|| Box::new(std::array::from_fn(|_| None)));
                if let Some(slot) = table.get_mut(usize::from(b)) {
                    *slot = Some(expanded);
                }
            }
        } else if (2..=4).contains(&byte_len)
            && let Some(map) = self.multi_byte.get_mut(byte_len - 2)
        {
            map.insert(code, expanded);
        }
    }

    #[inline]
    fn get_code(&self, byte_len: usize, code: u32) -> Option<&str> {
        if byte_len == 1 {
            let b = u8::try_from(code).ok()?;
            self.one_byte.as_deref()?.get(usize::from(b))?.as_deref()
        } else {
            self.multi_byte
                .get(byte_len.checked_sub(2)?)?
                .get(&code)
                .map(Box::as_ref)
        }
    }

    /// Parse raw `/ToUnicode` CMap stream bytes.
    ///
    /// Mappings with a destination longer than [`MAX_CMAP_DST_BYTES`] are ignored.
    ///
    /// # Errors
    ///
    /// Returns [`Error::PdfLimitExceeded`] when the mappings exceed `budget`, or
    /// [`Error::Timeout`] when the conversion deadline has passed.
    pub(crate) fn parse(data: &[u8], budget: &mut CMapBudget<'_>) -> crate::Result<Self> {
        let mut cmap = Self::default();
        let tokens = tokenize_cmap(data);
        let mut idx = 0usize;

        while idx < tokens.len() {
            let Some(tok) = tokens.get(idx) else {
                break;
            };
            match tok {
                CMapToken::Word(w) if w == "begincodespacerange" => {
                    idx += 1;
                    while idx + 1 < tokens.len() {
                        if matches!(tokens.get(idx), Some(CMapToken::Word(end)) if end == "endcodespacerange")
                        {
                            idx += 1;
                            break;
                        }
                        if let (Some(CMapToken::Hex(lo_b)), Some(CMapToken::Hex(hi_b))) =
                            (tokens.get(idx), tokens.get(idx + 1))
                        {
                            let byte_len = lo_b.len().min(hi_b.len());
                            if (1..=4).contains(&byte_len) {
                                let lo = bytes_to_u32(lo_b);
                                let hi = bytes_to_u32(hi_b);
                                if lo <= hi {
                                    cmap.codespaces.push(CodeSpaceRange { byte_len, lo, hi });
                                }
                            }
                            idx += 2;
                        } else {
                            idx += 1;
                        }
                    }
                }
                CMapToken::Word(w) if w == "beginbfchar" => {
                    idx += 1;
                    while idx + 1 < tokens.len() {
                        if matches!(tokens.get(idx), Some(CMapToken::Word(end)) if end == "endbfchar")
                        {
                            idx += 1;
                            break;
                        }
                        if let (Some(CMapToken::Hex(src)), Some(CMapToken::Hex(dst))) =
                            (tokens.get(idx), tokens.get(idx + 1))
                        {
                            cmap.insert_hex(src, dst, budget)?;
                            idx += 2;
                        } else {
                            idx += 1;
                        }
                    }
                }
                CMapToken::Word(w) if w == "beginbfrange" => {
                    idx += 1;
                    while idx + 2 < tokens.len() {
                        if matches!(tokens.get(idx), Some(CMapToken::Word(end)) if end == "endbfrange")
                        {
                            idx += 1;
                            break;
                        }
                        let (Some(CMapToken::Hex(lo_b)), Some(CMapToken::Hex(hi_b))) =
                            (tokens.get(idx), tokens.get(idx + 1))
                        else {
                            idx += 1;
                            continue;
                        };
                        let byte_len = lo_b.len();
                        let lo = bytes_to_u32(lo_b);
                        let hi = bytes_to_u32(hi_b);
                        match tokens.get(idx + 2) {
                            Some(CMapToken::Hex(dst_start)) => {
                                if (1..=4).contains(&byte_len)
                                    && lo <= hi
                                    && hi.saturating_sub(lo) < MAX_BFRANGE_SPAN
                                    && dst_start.len() <= MAX_CMAP_DST_BYTES
                                {
                                    let mut cur_dst = dst_start.clone();
                                    for code in lo..=hi {
                                        budget.charge(cur_dst.len())?;
                                        let decoded = decode_utf16be(&cur_dst);
                                        cmap.insert_decoded(byte_len, code, &decoded);
                                        increment_be_bytes(&mut cur_dst);
                                    }
                                }
                                idx += 3;
                            }
                            Some(CMapToken::ArrayStart) => {
                                let mut j = idx + 3;
                                let mut offset = 0u32;
                                while j < tokens.len() {
                                    match tokens.get(j) {
                                        Some(CMapToken::ArrayEnd) => {
                                            j += 1;
                                            break;
                                        }
                                        Some(CMapToken::Hex(dst)) => {
                                            if (1..=4).contains(&byte_len)
                                                && offset < MAX_BFRANGE_SPAN
                                                && let Some(code) = lo.checked_add(offset)
                                                && code <= hi
                                                && dst.len() <= MAX_CMAP_DST_BYTES
                                            {
                                                budget.charge(dst.len())?;
                                                let decoded = decode_utf16be(dst);
                                                cmap.insert_decoded(byte_len, code, &decoded);
                                            }
                                            offset = offset.saturating_add(1);
                                            j += 1;
                                        }
                                        _ => {
                                            j += 1;
                                        }
                                    }
                                }
                                idx = j;
                            }
                            _ => {
                                idx += 1;
                            }
                        }
                    }
                }
                _ => {
                    idx += 1;
                }
            }
        }

        // Determine active byte lengths in order.
        if cmap.one_byte.is_some() {
            cmap.active_lengths.push(1);
        }
        for len in 2..=4 {
            if cmap.multi_byte.get(len - 2).is_some_and(|m| !m.is_empty()) {
                cmap.active_lengths.push(len);
            }
        }
        Ok(cmap)
    }

    fn insert_hex(
        &mut self,
        src: &[u8],
        dst: &[u8],
        budget: &mut CMapBudget<'_>,
    ) -> crate::Result<()> {
        let byte_len = src.len();
        if !(1..=4).contains(&byte_len) || dst.len() > MAX_CMAP_DST_BYTES {
            return Ok(());
        }
        budget.charge(dst.len())?;
        let code = bytes_to_u32(src);
        let decoded = decode_utf16be(dst);
        self.insert_decoded(byte_len, code, &decoded);
        Ok(())
    }

    /// Match the next code at `bytes[pos..]` against codespace ranges and mappings.
    fn match_at(
        &self,
        bytes: &[u8],
        pos: usize,
        prefer_two_byte: bool,
    ) -> Option<(u32, usize, &str)> {
        // First check explicit codespacerange declarations.
        if !self.codespaces.is_empty() {
            for cs in &self.codespaces {
                if pos + cs.byte_len <= bytes.len()
                    && let Some(slice) = bytes.get(pos..pos + cs.byte_len)
                {
                    let code = bytes_to_u32(slice);
                    if code >= cs.lo
                        && code <= cs.hi
                        && let Some(mapped) = self.get_code(cs.byte_len, code)
                    {
                        return Some((code, cs.byte_len, mapped));
                    }
                }
            }
        }

        // Fallback: try active code lengths (prefer 2-byte first for composite fonts).
        if prefer_two_byte {
            for &len in self.active_lengths.iter().rev() {
                if pos + len <= bytes.len()
                    && let Some(slice) = bytes.get(pos..pos + len)
                {
                    let code = bytes_to_u32(slice);
                    if let Some(mapped) = self.get_code(len, code) {
                        return Some((code, len, mapped));
                    }
                }
            }
        } else {
            for &len in &self.active_lengths {
                if pos + len <= bytes.len()
                    && let Some(slice) = bytes.get(pos..pos + len)
                {
                    let code = bytes_to_u32(slice);
                    if let Some(mapped) = self.get_code(len, code) {
                        return Some((code, len, mapped));
                    }
                }
            }
        }
        None
    }
}

#[derive(Debug, Clone)]
enum CMapToken {
    Hex(Vec<u8>),
    Word(String),
    ArrayStart,
    ArrayEnd,
}

fn tokenize_cmap(data: &[u8]) -> Vec<CMapToken> {
    let mut tokens = Vec::new();
    let mut i = 0usize;

    while i < data.len() {
        let Some(&b) = data.get(i) else {
            break;
        };
        if b.is_ascii_whitespace() {
            i += 1;
            continue;
        }
        if b == b'%' {
            while i < data.len() {
                let ch = data.get(i).copied().unwrap_or(b'\n');
                i += 1;
                if ch == b'\n' || ch == b'\r' {
                    break;
                }
            }
            continue;
        }
        if b == b'<' {
            if data.get(i + 1) == Some(&b'<') {
                i += 2;
                continue;
            }
            i += 1;
            let mut hex_nibbles = Vec::new();
            while i < data.len() {
                let ch = data.get(i).copied().unwrap_or(b'>');
                i += 1;
                if ch == b'>' {
                    break;
                }
                if let Some(n) = hex_val(ch) {
                    hex_nibbles.push(n);
                }
            }
            let mut bytes = Vec::with_capacity(hex_nibbles.len().div_ceil(2));
            let mut k = 0usize;
            while k < hex_nibbles.len() {
                let hi = hex_nibbles.get(k).copied().unwrap_or(0);
                let lo = hex_nibbles.get(k + 1).copied().unwrap_or(0);
                bytes.push((hi << 4) | lo);
                k += 2;
            }
            tokens.push(CMapToken::Hex(bytes));
            continue;
        }
        if b == b'>' {
            i += 1;
            continue;
        }
        if b == b'[' {
            tokens.push(CMapToken::ArrayStart);
            i += 1;
            continue;
        }
        if b == b']' {
            tokens.push(CMapToken::ArrayEnd);
            i += 1;
            continue;
        }
        if b == b'(' {
            // Skip literal string safely with balanced parens.
            i += 1;
            let mut depth = 1usize;
            while i < data.len() && depth > 0 {
                let ch = data.get(i).copied().unwrap_or(b')');
                i += 1;
                if ch == b'\\' {
                    i = i.saturating_add(1);
                } else if ch == b'(' {
                    depth += 1;
                } else if ch == b')' {
                    depth -= 1;
                }
            }
            continue;
        }

        let start = i;
        while i < data.len() {
            let ch = data.get(i).copied().unwrap_or(b' ');
            if ch.is_ascii_whitespace()
                || matches!(ch, b'<' | b'>' | b'[' | b']' | b'(' | b')' | b'%')
            {
                break;
            }
            i += 1;
        }
        if let Some(slice) = data.get(start..i)
            && !slice.is_empty()
        {
            tokens.push(CMapToken::Word(String::from_utf8_lossy(slice).into_owned()));
        }
    }

    tokens
}

fn hex_val(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

fn bytes_to_u32(bytes: &[u8]) -> u32 {
    let mut acc = 0u32;
    for &b in bytes.iter().take(4) {
        acc = (acc << 8) | u32::from(b);
    }
    acc
}

fn increment_be_bytes(bytes: &mut [u8]) {
    for b in bytes.iter_mut().rev() {
        let (next, carry) = b.overflowing_add(1);
        *b = next;
        if !carry {
            break;
        }
    }
}

/// Decode big-endian UTF-16 bytes (including surrogate pairs) to a UTF-8 `String`.
pub(crate) fn decode_utf16be(bytes: &[u8]) -> String {
    if bytes.len() == 1 {
        let b = bytes.first().copied().unwrap_or(0);
        return char::from(b).to_string();
    }
    let mut units = Vec::with_capacity(bytes.len() / 2);
    let mut i = 0usize;
    while i + 1 < bytes.len() {
        let hi = bytes.get(i).copied().unwrap_or(0);
        let lo = bytes.get(i + 1).copied().unwrap_or(0);
        units.push(u16::from_be_bytes([hi, lo]));
        i += 2;
    }
    char::decode_utf16(units)
        .filter_map(Result::ok)
        .filter(|&c| c != '\0')
        .collect()
}

fn decode_identity_cid_buf(cid: u16, buf: &mut [u8; 4]) -> &str {
    if cid == 0 {
        return "";
    }
    let Some(ch) = char::from_u32(u32::from(cid)) else {
        return "";
    };
    match ch {
        '\u{FB00}' => "ff",
        '\u{FB01}' => "fi",
        '\u{FB02}' => "fl",
        '\u{FB03}' => "ffi",
        '\u{FB04}' => "ffl",
        '\u{FB05}' | '\u{FB06}' => "st",
        '\u{00A0}' => " ",
        '\0' | '\u{FEFF}' => "",
        c if c.is_control() && !matches!(c, '\t' | '\n' | '\r') => "",
        other => other.encode_utf8(buf),
    }
}

// ---------------------------------------------------------------------------
// Single-byte encoding builder (/Encoding, /Differences, embedded Type1)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum BaseEncodingKind {
    WinAnsi,
    MacRoman,
    Standard,
    PdfDoc,
    Symbol,
}

fn build_single_byte_encoding(
    doc: &Document,
    font_dict: &Dictionary,
    descriptor: Option<&Dictionary>,
    base_lower: &str,
    allow_type1_probe: bool,
) -> Vec<Box<str>> {
    let default_kind = if base_lower.contains("symbol") {
        BaseEncodingKind::Symbol
    } else if base_lower.contains("mac") {
        BaseEncodingKind::MacRoman
    } else {
        BaseEncodingKind::Standard
    };

    let enc_obj = font_dict
        .get(b"Encoding")
        .ok()
        .and_then(|o| resolve_obj(doc, o));

    let mut table = match enc_obj {
        Some(Object::Name(name)) => {
            build_named_encoding_table(named_encoding_kind(name, default_kind))
        }
        Some(Object::Dictionary(enc_dict)) => {
            let base = enc_dict
                .get(b"BaseEncoding")
                .ok()
                .and_then(|o| resolve_obj(doc, o))
                .and_then(|o| o.as_name().ok());
            let mut tbl = match base {
                Some(name) => build_named_encoding_table(named_encoding_kind(name, default_kind)),
                None => if allow_type1_probe {
                    parse_type1_fontfile_encoding(doc, descriptor)
                } else {
                    None
                }
                .unwrap_or_else(|| build_named_encoding_table(default_kind)),
            };
            if let Some(diffs) = enc_dict
                .get(b"Differences")
                .ok()
                .and_then(|o| resolve_obj(doc, o))
                .and_then(|o| o.as_array().ok())
            {
                apply_differences(&mut tbl, diffs);
            }
            tbl
        }
        _ => if allow_type1_probe {
            parse_type1_fontfile_encoding(doc, descriptor)
        } else {
            None
        }
        .unwrap_or_else(|| build_named_encoding_table(default_kind)),
    };

    // Ensure ASCII space maps cleanly if still unset in non-symbol fonts.
    if !base_lower.contains("symbol")
        && !base_lower.contains("cmmi")
        && !base_lower.contains("cmsy")
        && let Some(slot) = table.get_mut(0x20)
        && slot.is_none()
    {
        *slot = Some(" ".to_string());
    }

    finalize_single_byte_table(table)
}

/// Pre-expand ligatures, strip control characters, and bake ASCII/WinAnsi fallbacks
/// into a flat 256-entry lookup table so glyph decoding performs zero allocations.
fn finalize_single_byte_table(table: Vec<Option<String>>) -> Vec<Box<str>> {
    let mut out = Vec::with_capacity(256);
    for b in 0u8..=255u8 {
        let entry = match table.get(usize::from(b)).and_then(Option::as_deref) {
            Some(mapped) => expand_ligatures(mapped),
            None if (0x20..=0x7E).contains(&b) => char::from(b).to_string(),
            None => decode_win_ansi_byte(b)
                .map(|ch| expand_ligatures(&ch.to_string()))
                .unwrap_or_default(),
        };
        out.push(entry.into_boxed_str());
    }
    out
}

fn named_encoding_kind(name: &[u8], fallback: BaseEncodingKind) -> BaseEncodingKind {
    match name {
        b"WinAnsiEncoding" => BaseEncodingKind::WinAnsi,
        b"MacRomanEncoding" | b"MacExpertEncoding" => BaseEncodingKind::MacRoman,
        b"StandardEncoding" => BaseEncodingKind::Standard,
        b"PDFDocEncoding" => BaseEncodingKind::PdfDoc,
        b"SymbolEncoding" => BaseEncodingKind::Symbol,
        _ => fallback,
    }
}

fn build_named_encoding_table(kind: BaseEncodingKind) -> Vec<Option<String>> {
    (0u8..=255u8)
        .map(|b| {
            let ch = match kind {
                BaseEncodingKind::WinAnsi => decode_win_ansi_byte(b),
                BaseEncodingKind::MacRoman => decode_mac_roman_byte(b),
                BaseEncodingKind::Standard => decode_standard_encoding_byte(b),
                BaseEncodingKind::PdfDoc => decode_pdf_doc_byte(b),
                BaseEncodingKind::Symbol => decode_symbol_byte(b),
            };
            ch.map(|c| c.to_string())
        })
        .collect()
}

fn decode_win_ansi_byte(b: u8) -> Option<char> {
    if b < 0x20 {
        return None;
    }
    let slice = [b];
    let (cow, _, _) = WINDOWS_1252.decode(&slice);
    cow.chars().next().filter(|&c| c != '\u{FFFD}')
}

fn decode_mac_roman_byte(b: u8) -> Option<char> {
    if b < 0x20 {
        return None;
    }
    let slice = [b];
    let (cow, _, _) = MACINTOSH.decode(&slice);
    cow.chars().next().filter(|&c| c != '\u{FFFD}')
}

fn decode_pdf_doc_byte(b: u8) -> Option<char> {
    match b {
        0x09 => Some('\t'),
        0x0A => Some('\n'),
        0x0D => Some('\r'),
        0x18 => Some('\u{02D8}'),
        0x19 => Some('\u{02C7}'),
        0x1A => Some('\u{02C6}'),
        0x1B => Some('\u{02D9}'),
        0x1C => Some('\u{02DD}'),
        0x1D => Some('\u{02DB}'),
        0x1E => Some('\u{02DA}'),
        0x1F => Some('\u{02DC}'),
        0x20..=0x7E => Some(char::from(b)),
        0x80 => Some('\u{2022}'),
        0x81 => Some('\u{2020}'),
        0x82 => Some('\u{2021}'),
        0x83 => Some('\u{2026}'),
        0x84 => Some('\u{2014}'),
        0x85 => Some('\u{2013}'),
        0x86 => Some('\u{0192}'),
        0x87 => Some('\u{2044}'),
        0x88 => Some('\u{2039}'),
        0x89 => Some('\u{203A}'),
        0x8A => Some('\u{2212}'),
        0x8B => Some('\u{2030}'),
        0x8C => Some('\u{201E}'),
        0x8D => Some('\u{201C}'),
        0x8E => Some('\u{201D}'),
        0x8F => Some('\u{2018}'),
        0x90 => Some('\u{2019}'),
        0x91 => Some('\u{201A}'),
        0x92 => Some('\u{2122}'),
        0x93 => Some('\u{FB01}'),
        0x94 => Some('\u{FB02}'),
        0x95 => Some('\u{0141}'),
        0x96 => Some('\u{0152}'),
        0x97 => Some('\u{0160}'),
        0x98 => Some('\u{0178}'),
        0x99 => Some('\u{017D}'),
        0x9A => Some('\u{0131}'),
        0x9B => Some('\u{0142}'),
        0x9C => Some('\u{0153}'),
        0x9D => Some('\u{0161}'),
        0x9E => Some('\u{017E}'),
        0xA0 => Some('\u{20AC}'),
        0xA1..=0xFF => char::from_u32(u32::from(b)),
        _ => None,
    }
}

fn decode_standard_encoding_byte(b: u8) -> Option<char> {
    match b {
        0x27 => Some('\u{2019}'),
        0x60 => Some('\u{2018}'),
        0x20..=0x7E => Some(char::from(b)),
        0xA1 => Some('\u{00A1}'),
        0xA2 => Some('\u{00A2}'),
        0xA3 => Some('\u{00A3}'),
        0xA4 => Some('\u{2044}'),
        0xA5 => Some('\u{00A5}'),
        0xA6 => Some('\u{0192}'),
        0xA7 => Some('\u{00A7}'),
        0xA8 => Some('\u{00A4}'),
        0xA9 => Some('\''),
        0xAA => Some('\u{201C}'),
        0xAB => Some('\u{00AB}'),
        0xAC => Some('\u{2039}'),
        0xAD => Some('\u{203A}'),
        0xAE => Some('\u{FB01}'),
        0xAF => Some('\u{FB02}'),
        0xB1 => Some('\u{2013}'),
        0xB2 => Some('\u{2020}'),
        0xB3 => Some('\u{2021}'),
        0xB4 => Some('\u{00B7}'),
        0xB6 => Some('\u{00B6}'),
        0xB7 => Some('\u{2022}'),
        0xB8 => Some('\u{201A}'),
        0xB9 => Some('\u{201E}'),
        0xBA => Some('\u{201D}'),
        0xBB => Some('\u{00BB}'),
        0xBC => Some('\u{2026}'),
        0xBD => Some('\u{2030}'),
        0xBF => Some('\u{00BF}'),
        0xC1 => Some('\u{0060}'),
        0xC2 => Some('\u{00B4}'),
        0xC3 => Some('\u{02C6}'),
        0xC4 => Some('\u{02DC}'),
        0xC5 => Some('\u{00AF}'),
        0xC6 => Some('\u{02D8}'),
        0xC7 => Some('\u{02D9}'),
        0xC8 => Some('\u{00A8}'),
        0xCA => Some('\u{02DA}'),
        0xCB => Some('\u{00B8}'),
        0xCD => Some('\u{02DD}'),
        0xCE => Some('\u{02DB}'),
        0xCF => Some('\u{02C7}'),
        0xD0 => Some('\u{2014}'),
        0xE1 => Some('\u{00C6}'),
        0xE3 => Some('\u{00AA}'),
        0xE8 => Some('\u{0141}'),
        0xE9 => Some('\u{00D8}'),
        0xEA => Some('\u{0152}'),
        0xEB => Some('\u{00BA}'),
        0xF1 => Some('\u{00E6}'),
        0xF5 => Some('\u{0131}'),
        0xF8 => Some('\u{0142}'),
        0xF9 => Some('\u{00F8}'),
        0xFA => Some('\u{0153}'),
        0xFB => Some('\u{00DF}'),
        _ => None,
    }
}

fn decode_symbol_byte(b: u8) -> Option<char> {
    match b {
        0x20 => Some(' '),
        0x21..=0x26 => Some(char::from(b)),
        0x28..=0x2B => Some(char::from(b)),
        0x2C => Some(','),
        0x2D => Some('\u{2212}'),
        0x2E..=0x3F => Some(char::from(b)),
        0x41 => Some('\u{0391}'),
        0x42 => Some('\u{0392}'),
        0x43 => Some('\u{03A7}'),
        0x44 => Some('\u{0394}'),
        0x45 => Some('\u{0395}'),
        0x46 => Some('\u{03A6}'),
        0x47 => Some('\u{0393}'),
        0x48 => Some('\u{0397}'),
        0x49 => Some('\u{0399}'),
        0x4B => Some('\u{039A}'),
        0x4C => Some('\u{039B}'),
        0x4D => Some('\u{039C}'),
        0x4E => Some('\u{039D}'),
        0x4F => Some('\u{039F}'),
        0x50 => Some('\u{03A0}'),
        0x51 => Some('\u{0398}'),
        0x52 => Some('\u{03A1}'),
        0x53 => Some('\u{03A3}'),
        0x54 => Some('\u{03A4}'),
        0x55 => Some('\u{03A5}'),
        0x57 => Some('\u{03A9}'),
        0x58 => Some('\u{039E}'),
        0x59 => Some('\u{03A8}'),
        0x5A => Some('\u{0396}'),
        0x61 => Some('\u{03B1}'),
        0x62 => Some('\u{03B2}'),
        0x63 => Some('\u{03C7}'),
        0x64 => Some('\u{03B4}'),
        0x65 => Some('\u{03B5}'),
        0x66 => Some('\u{03C6}'),
        0x67 => Some('\u{03B3}'),
        0x68 => Some('\u{03B7}'),
        0x69 => Some('\u{03B9}'),
        0x6B => Some('\u{03BA}'),
        0x6C => Some('\u{03BB}'),
        0x6D => Some('\u{03BC}'),
        0x6E => Some('\u{03BD}'),
        0x6F => Some('\u{03BF}'),
        0x70 => Some('\u{03C0}'),
        0x71 => Some('\u{03B8}'),
        0x72 => Some('\u{03C1}'),
        0x73 => Some('\u{03C3}'),
        0x74 => Some('\u{03C4}'),
        0x75 => Some('\u{03C5}'),
        0x77 => Some('\u{03C9}'),
        0x78 => Some('\u{03BE}'),
        0x79 => Some('\u{03C8}'),
        0x7A => Some('\u{03B6}'),
        0xA3 => Some('\u{2264}'),
        0xA5 => Some('\u{221E}'),
        0xAB => Some('\u{2194}'),
        0xAC => Some('\u{2190}'),
        0xAD => Some('\u{2191}'),
        0xAE => Some('\u{2192}'),
        0xAF => Some('\u{2193}'),
        0xB0 => Some('\u{00B0}'),
        0xB1 => Some('\u{00B1}'),
        0xB3 => Some('\u{2265}'),
        0xB4 => Some('\u{00D7}'),
        0xB7 => Some('\u{2022}'),
        0xB8 => Some('\u{00F7}'),
        0xB9 => Some('\u{2260}'),
        0xBB => Some('\u{2248}'),
        0xD7 => Some('\u{22C5}'),
        0xE5 => Some('\u{2211}'),
        _ => None,
    }
}

fn apply_differences(table: &mut [Option<String>], diffs: &[Object]) {
    let mut current_code: usize = 0;
    for item in diffs {
        match item {
            Object::Integer(n) => {
                if let Ok(code) = usize::try_from(*n) {
                    current_code = code;
                }
            }
            Object::Name(glyph_bytes) => {
                if current_code < table.len() {
                    let glyph = String::from_utf8_lossy(glyph_bytes);
                    if let Some(slot) = table.get_mut(current_code) {
                        *slot = glyph_name_to_unicode(&glyph);
                    }
                }
                current_code = current_code.saturating_add(1);
            }
            _ => {}
        }
    }
}

/// Extract `dup <code> /<glyphname> put` entries from an embedded Type1 `FontFile` ASCII header.
///
/// LaTeX/pdfTeX frequently embeds Computer Modern and Nimbus Type1 subsets without
/// `/ToUnicode` or `/Encoding` dictionaries, placing the encoding directly in the Type1 header.
fn parse_type1_fontfile_encoding(
    doc: &Document,
    descriptor: Option<&Dictionary>,
) -> Option<Vec<Option<String>>> {
    let desc = descriptor?;
    let stream = desc
        .get(b"FontFile")
        .ok()
        .and_then(|o| resolve_stream(doc, o))?;
    // Only decompress the leading ASCII header (`Length1` bytes, capped at 16 KiB)
    // instead of decompressing tens of kilobytes of encrypted eexec glyph outlines.
    let ascii_cap = stream
        .dict
        .get(b"Length1")
        .ok()
        .and_then(|o| resolve_obj(doc, o))
        .and_then(|o| o.as_i64().ok())
        .and_then(|v| usize::try_from(v).ok())
        .filter(|&n| n > 0)
        .map_or(MAX_TYPE1_HEADER_SCAN, |n| n.min(MAX_TYPE1_HEADER_SCAN));
    let data = decompress_font_stream(stream, ascii_cap).ok()?;
    let scan_len = data.len().min(ascii_cap);
    let header = data.get(..scan_len)?;
    let enc_pos = find_subslice(header, b"/Encoding")?;
    let slice = header.get(enc_pos..)?;

    // StandardEncoding shortcut inside Type1 font.
    let window = slice.get(..slice.len().min(64)).unwrap_or(slice);
    if find_subslice(window, b"StandardEncoding").is_some() {
        return Some(build_named_encoding_table(BaseEncodingKind::Standard));
    }

    let mut table: Vec<Option<String>> = vec![None; 256];
    let mut found = 0usize;
    let text = String::from_utf8_lossy(slice);
    for line in text.lines() {
        let trimmed = line.trim();
        if trimmed.starts_with("readonly") || trimmed.starts_with("currentfile") {
            break;
        }
        // Expected shape: `dup 65 /A put`
        let mut parts = trimmed.split_whitespace();
        if parts.next() != Some("dup") {
            continue;
        }
        let Some(code_str) = parts.next() else {
            continue;
        };
        let Some(glyph_tok) = parts.next() else {
            continue;
        };
        if parts.next() != Some("put") {
            continue;
        }
        let Ok(code) = code_str.parse::<usize>() else {
            continue;
        };
        if code >= 256 {
            continue;
        }
        let Some(glyph_name) = glyph_tok.strip_prefix('/') else {
            continue;
        };
        if let Some(mapped) = glyph_name_to_unicode(glyph_name)
            && let Some(slot) = table.get_mut(code)
        {
            *slot = Some(mapped);
            found += 1;
        }
    }

    if found > 0 { Some(table) } else { None }
}

// ---------------------------------------------------------------------------
// Adobe Glyph List + TeX / Computer Modern glyph-name lookup
// ---------------------------------------------------------------------------

/// Resolve a PostScript/PDF glyph name (from `/Differences` or Type1 `/Encoding`) to Unicode.
pub(crate) fn glyph_name_to_unicode(name: &str) -> Option<String> {
    if name.is_empty() || name == ".notdef" || name == ".null" {
        return None;
    }

    // Direct lookup first.
    if let Some(s) = lookup_agl_static(name) {
        return Some(s.to_string());
    }

    // Single ASCII printable character (e.g. `A`, `z`, `a`).
    if name.len() == 1 {
        let ch = name.chars().next()?;
        if ch.is_ascii_graphic() {
            return Some(ch.to_string());
        }
    }

    // Strip glyph variant suffix after `.` (e.g. `one.oldstyle`, `A.sc`, `f.alt`).
    if let Some((base, _)) = name.split_once('.')
        && !base.is_empty()
        && let Some(resolved) = glyph_name_to_unicode(base)
    {
        return Some(resolved);
    }

    // Dynamic `uniXXXX` / `uniXXXXYYYY` glyph names (AGL specification).
    if let Some(hex) = name.strip_prefix("uni")
        && hex.len() >= 4
        && hex.len() % 4 == 0
        && hex.bytes().all(|b| b.is_ascii_hexdigit())
    {
        let mut units = Vec::with_capacity(hex.len() / 4);
        let mut pos = 0usize;
        while pos + 4 <= hex.len() {
            if let Some(chunk) = hex.get(pos..pos + 4)
                && let Ok(u) = u16::from_str_radix(chunk, 16)
            {
                units.push(u);
            }
            pos += 4;
        }
        let decoded: String = char::decode_utf16(units).filter_map(Result::ok).collect();
        if !decoded.is_empty() {
            return Some(decoded);
        }
    }

    // Dynamic `uXXXX` / `uXXXXX` glyph names.
    if let Some(hex) = name.strip_prefix('u')
        && (4..=6).contains(&hex.len())
        && hex.bytes().all(|b| b.is_ascii_hexdigit())
        && let Ok(cp) = u32::from_str_radix(hex, 16)
        && let Some(ch) = char::from_u32(cp)
    {
        return Some(ch.to_string());
    }

    // Underscore-joined ligature glyph names (e.g. `f_i`, `f_f_l`, `T_h`).
    if name.contains('_') {
        let mut combined = String::new();
        let mut all_ok = true;
        for part in name.split('_') {
            if let Some(part_str) = glyph_name_to_unicode(part) {
                combined.push_str(&part_str);
            } else {
                all_ok = false;
                break;
            }
        }
        if all_ok && !combined.is_empty() {
            return Some(combined);
        }
    }

    None
}

fn lookup_agl_static(name: &str) -> Option<&'static str> {
    match name {
        // Whitespace & ASCII punctuation
        "space" | "nbspace" | "nonbreakingspace" => Some(" "),
        "exclam" => Some("!"),
        "quotedbl" => Some("\""),
        "numbersign" => Some("#"),
        "dollar" => Some("$"),
        "percent" => Some("%"),
        "ampersand" => Some("&"),
        "quotesingle" => Some("'"),
        "parenleft" | "parenleftbig" | "parenleftBig" | "parenleftbigg" | "parenleftBigg" => {
            Some("(")
        }
        "parenright" | "parenrightbig" | "parenrightBig" | "parenrightbigg" | "parenrightBigg" => {
            Some(")")
        }
        "asterisk" => Some("*"),
        "plus" => Some("+"),
        "comma" => Some(","),
        "hyphen" | "sfthyphen" => Some("-"),
        "period" => Some("."),
        "slash" | "fraction" | "divisionslash" => Some("/"),
        "zero" | "zerooldstyle" => Some("0"),
        "one" | "oneoldstyle" => Some("1"),
        "two" | "twooldstyle" => Some("2"),
        "three" | "threeoldstyle" => Some("3"),
        "four" | "fouroldstyle" => Some("4"),
        "five" | "fiveoldstyle" => Some("5"),
        "six" | "sixoldstyle" => Some("6"),
        "seven" | "sevenoldstyle" => Some("7"),
        "eight" | "eightoldstyle" => Some("8"),
        "nine" | "nineoldstyle" => Some("9"),
        "colon" => Some(":"),
        "semicolon" => Some(";"),
        "less" => Some("<"),
        "equal" => Some("="),
        "greater" => Some(">"),
        "question" => Some("?"),
        "at" => Some("@"),
        "bracketleft" | "bracketleftbig" | "bracketleftBig" => Some("["),
        "backslash" => Some("\\"),
        "bracketright" | "bracketrightbig" | "bracketrightBig" => Some("]"),
        "asciicircum" | "circumflex" => Some("^"),
        "underscore" => Some("_"),
        "grave" => Some("`"),
        "braceleft" | "braceleftbig" | "braceleftBig" => Some("{"),
        "bar" | "brokenbar" => Some("|"),
        "braceright" | "bracerightbig" | "bracerightBig" => Some("}"),
        "asciitilde" | "tilde" => Some("~"),

        // Ligatures
        "ff" => Some("ff"),
        "fi" => Some("fi"),
        "fl" => Some("fl"),
        "ffi" => Some("ffi"),
        "ffl" => Some("ffl"),
        "st" => Some("st"),

        // Typographic quotes, dashes & symbols
        "quoteleft" => Some("\u{2018}"),
        "quoteright" => Some("\u{2019}"),
        "quotesinglbase" => Some("\u{201A}"),
        "quotedblleft" => Some("\u{201C}"),
        "quotedblright" => Some("\u{201D}"),
        "quotedblbase" => Some("\u{201E}"),
        "guilsinglleft" => Some("\u{2039}"),
        "guilsinglright" => Some("\u{203A}"),
        "guillemotleft" => Some("\u{00AB}"),
        "guillemotright" => Some("\u{00BB}"),
        "endash" => Some("\u{2013}"),
        "emdash" => Some("\u{2014}"),
        "bullet" | "periodcentered" => Some("\u{2022}"),
        "ellipsis" => Some("\u{2026}"),
        "dagger" => Some("\u{2020}"),
        "daggerdbl" => Some("\u{2021}"),
        "section" => Some("\u{00A7}"),
        "paragraph" => Some("\u{00B6}"),
        "copyright" => Some("\u{00A9}"),
        "registered" => Some("\u{00AE}"),
        "trademark" => Some("\u{2122}"),
        "degree" => Some("\u{00B0}"),
        "perthousand" => Some("\u{2030}"),
        "Euro" => Some("\u{20AC}"),
        "sterling" => Some("\u{00A3}"),
        "yen" => Some("\u{00A5}"),
        "cent" => Some("\u{00A2}"),
        "currency" => Some("\u{00A4}"),
        "florin" => Some("\u{0192}"),
        "exclamdown" => Some("\u{00A1}"),
        "questiondown" => Some("\u{00BF}"),
        "acute" => Some("\u{00B4}"),
        "dieresis" => Some("\u{00A8}"),
        "cedilla" => Some("\u{00B8}"),
        "macron" => Some("\u{00AF}"),
        "breve" => Some("\u{02D8}"),
        "dotaccent" => Some("\u{02D9}"),
        "ring" => Some("\u{02DA}"),
        "ogonek" => Some("\u{02DB}"),
        "caron" => Some("\u{02C7}"),
        "hungarumlaut" => Some("\u{02DD}"),
        "ordfeminine" => Some("\u{00AA}"),
        "ordmasculine" => Some("\u{00BA}"),
        "onesuperior" => Some("\u{00B9}"),
        "twosuperior" => Some("\u{00B2}"),
        "threesuperior" => Some("\u{00B3}"),
        "onequarter" => Some("\u{00BC}"),
        "onehalf" => Some("\u{00BD}"),
        "threequarters" => Some("\u{00BE}"),
        "logicalnot" => Some("\u{00AC}"),

        // Latin Extended & Accented letters
        "Agrave" => Some("\u{00C0}"),
        "Aacute" => Some("\u{00C1}"),
        "Acircumflex" => Some("\u{00C2}"),
        "Atilde" => Some("\u{00C3}"),
        "Adieresis" => Some("\u{00C4}"),
        "Aring" => Some("\u{00C5}"),
        "AE" => Some("\u{00C6}"),
        "Ccedilla" => Some("\u{00C7}"),
        "Egrave" => Some("\u{00C8}"),
        "Eacute" => Some("\u{00C9}"),
        "Ecircumflex" => Some("\u{00CA}"),
        "Edieresis" => Some("\u{00CB}"),
        "Igrave" => Some("\u{00CC}"),
        "Iacute" => Some("\u{00CD}"),
        "Icircumflex" => Some("\u{00CE}"),
        "Idieresis" => Some("\u{00CF}"),
        "Eth" => Some("\u{00D0}"),
        "Ntilde" => Some("\u{00D1}"),
        "Ograve" => Some("\u{00D2}"),
        "Oacute" => Some("\u{00D3}"),
        "Ocircumflex" => Some("\u{00D4}"),
        "Otilde" => Some("\u{00D5}"),
        "Odieresis" => Some("\u{00D6}"),
        "Oslash" => Some("\u{00D8}"),
        "Ugrave" => Some("\u{00D9}"),
        "Uacute" => Some("\u{00DA}"),
        "Ucircumflex" => Some("\u{00DB}"),
        "Udieresis" => Some("\u{00DC}"),
        "Yacute" => Some("\u{00DD}"),
        "Thorn" => Some("\u{00DE}"),
        "germandbls" => Some("\u{00DF}"),
        "agrave" => Some("\u{00E0}"),
        "aacute" => Some("\u{00E1}"),
        "acircumflex" => Some("\u{00E2}"),
        "atilde" => Some("\u{00E3}"),
        "adieresis" => Some("\u{00E4}"),
        "aring" => Some("\u{00E5}"),
        "ae" => Some("\u{00E6}"),
        "ccedilla" => Some("\u{00E7}"),
        "egrave" => Some("\u{00E8}"),
        "eacute" => Some("\u{00E9}"),
        "ecircumflex" => Some("\u{00EA}"),
        "edieresis" => Some("\u{00EB}"),
        "igrave" => Some("\u{00EC}"),
        "iacute" => Some("\u{00ED}"),
        "icircumflex" => Some("\u{00EE}"),
        "idieresis" => Some("\u{00EF}"),
        "eth" => Some("\u{00F0}"),
        "ntilde" => Some("\u{00F1}"),
        "ograve" => Some("\u{00F2}"),
        "oacute" => Some("\u{00F3}"),
        "ocircumflex" => Some("\u{00F4}"),
        "otilde" => Some("\u{00F5}"),
        "odieresis" => Some("\u{00F6}"),
        "oslash" => Some("\u{00F8}"),
        "ugrave" => Some("\u{00F9}"),
        "uacute" => Some("\u{00FA}"),
        "ucircumflex" => Some("\u{00FB}"),
        "udieresis" => Some("\u{00FC}"),
        "yacute" => Some("\u{00FD}"),
        "thorn" => Some("\u{00FE}"),
        "ydieresis" => Some("\u{00FF}"),
        "Lslash" => Some("\u{0141}"),
        "lslash" => Some("\u{0142}"),
        "OE" => Some("\u{0152}"),
        "oe" => Some("\u{0153}"),
        "Scaron" => Some("\u{0160}"),
        "scaron" => Some("\u{0161}"),
        "Ydieresis" => Some("\u{0178}"),
        "Zcaron" => Some("\u{017D}"),
        "zcaron" => Some("\u{017E}"),
        "dotlessi" => Some("\u{0131}"),
        "dotlessj" => Some("\u{0237}"),
        "Cacute" => Some("\u{0106}"),
        "cacute" => Some("\u{0107}"),
        "Ccaron" => Some("\u{010C}"),
        "ccaron" => Some("\u{010D}"),
        "Sacute" => Some("\u{015A}"),
        "sacute" => Some("\u{015B}"),
        "Zacute" => Some("\u{0179}"),
        "zacute" => Some("\u{017A}"),
        "Zdotaccent" => Some("\u{017B}"),
        "zdotaccent" => Some("\u{017C}"),
        "Nacute" => Some("\u{0143}"),
        "nacute" => Some("\u{0144}"),
        "Aogonek" => Some("\u{0104}"),
        "aogonek" => Some("\u{0105}"),
        "Eogonek" => Some("\u{0118}"),
        "eogonek" => Some("\u{0119}"),
        "Rcaron" => Some("\u{0158}"),
        "rcaron" => Some("\u{0159}"),
        "Ecaron" => Some("\u{011A}"),
        "ecaron" => Some("\u{011B}"),
        "Uring" => Some("\u{016E}"),
        "uring" => Some("\u{016F}"),

        // Math & Greek (common in Computer Modern / arXiv PDFs)
        "minus" => Some("\u{2212}"),
        "plusminus" => Some("\u{00B1}"),
        "multiply" => Some("\u{00D7}"),
        "divide" => Some("\u{00F7}"),
        "asteriskmath" => Some("\u{2217}"),
        "cdot" | "dotmath" => Some("\u{22C5}"),
        "circleplus" => Some("\u{2295}"),
        "circlemultiply" => Some("\u{2297}"),
        "lessequal" => Some("\u{2264}"),
        "greaterequal" => Some("\u{2265}"),
        "notequal" => Some("\u{2260}"),
        "approxequal" => Some("\u{2248}"),
        "equivalence" => Some("\u{2261}"),
        "similar" => Some("\u{223C}"),
        "proportional" => Some("\u{221D}"),
        "infinity" => Some("\u{221E}"),
        "partialdiff" => Some("\u{2202}"),
        "gradient" => Some("\u{2207}"),
        "summation" | "summationdisplay" | "summationtext" => Some("\u{2211}"),
        "product" | "productdisplay" | "producttext" => Some("\u{220F}"),
        "integral" | "integraldisplay" | "integraltext" => Some("\u{222B}"),
        "radical" => Some("\u{221A}"),
        "element" => Some("\u{2208}"),
        "notelement" => Some("\u{2209}"),
        "emptyset" => Some("\u{2205}"),
        "universal" => Some("\u{2200}"),
        "existential" => Some("\u{2203}"),
        "logicaland" => Some("\u{2227}"),
        "logicalor" => Some("\u{2228}"),
        "intersection" => Some("\u{2229}"),
        "union" => Some("\u{222A}"),
        "propersubset" => Some("\u{2282}"),
        "propersuperset" => Some("\u{2283}"),
        "reflexsubset" => Some("\u{2286}"),
        "reflexsuperset" => Some("\u{2287}"),
        "arrowleft" => Some("\u{2190}"),
        "arrowup" => Some("\u{2191}"),
        "arrowright" => Some("\u{2192}"),
        "arrowdown" => Some("\u{2193}"),
        "arrowboth" => Some("\u{2194}"),
        "arrowdblright" => Some("\u{21D2}"),
        "arrowdblleft" => Some("\u{21D0}"),
        "arrowdblboth" => Some("\u{21D4}"),
        "minute" | "prime" => Some("\u{2032}"),
        "second" => Some("\u{2033}"),
        "angleleft" => Some("\u{27E8}"),
        "angleright" => Some("\u{27E9}"),
        "bardbl" => Some("\u{2016}"),
        "Alpha" => Some("\u{0391}"),
        "Beta" => Some("\u{0392}"),
        "Gamma" => Some("\u{0393}"),
        "Delta" => Some("\u{0394}"),
        "Epsilon" => Some("\u{0395}"),
        "Zeta" => Some("\u{0396}"),
        "Eta" => Some("\u{0397}"),
        "Theta" => Some("\u{0398}"),
        "Iota" => Some("\u{0399}"),
        "Kappa" => Some("\u{039A}"),
        "Lambda" => Some("\u{039B}"),
        "Mu" => Some("\u{039C}"),
        "Nu" => Some("\u{039D}"),
        "Xi" => Some("\u{039E}"),
        "Omicron" => Some("\u{039F}"),
        "Pi" => Some("\u{03A0}"),
        "Rho" => Some("\u{03A1}"),
        "Sigma" => Some("\u{03A3}"),
        "Tau" => Some("\u{03A4}"),
        "Upsilon" => Some("\u{03A5}"),
        "Phi" => Some("\u{03A6}"),
        "Chi" => Some("\u{03A7}"),
        "Psi" => Some("\u{03A8}"),
        "Omega" => Some("\u{03A9}"),
        "alpha" => Some("\u{03B1}"),
        "beta" => Some("\u{03B2}"),
        "gamma" => Some("\u{03B3}"),
        "delta" => Some("\u{03B4}"),
        "epsilon" | "epsilon1" => Some("\u{03B5}"),
        "zeta" => Some("\u{03B6}"),
        "eta" => Some("\u{03B7}"),
        "theta" | "theta1" => Some("\u{03B8}"),
        "iota" => Some("\u{03B9}"),
        "kappa" => Some("\u{03BA}"),
        "lambda" => Some("\u{03BB}"),
        "mu" | "micro" => Some("\u{03BC}"),
        "nu" => Some("\u{03BD}"),
        "xi" => Some("\u{03BE}"),
        "omicron" => Some("\u{03BF}"),
        "pi" | "omega1" => Some("\u{03C0}"),
        "rho" => Some("\u{03C1}"),
        "sigma" | "sigma1" => Some("\u{03C3}"),
        "tau" => Some("\u{03C4}"),
        "upsilon" => Some("\u{03C5}"),
        "phi" | "phi1" => Some("\u{03C6}"),
        "chi" => Some("\u{03C7}"),
        "psi" => Some("\u{03C8}"),
        "omega" => Some("\u{03C9}"),
        _ => None,
    }
}

// ---------------------------------------------------------------------------
// Width helpers & PDF dictionary/stream resolution helpers
// ---------------------------------------------------------------------------

fn classify_width_family(base_lower: &str, is_bold: bool, is_monospace: bool) -> WidthFamily {
    if is_monospace {
        return WidthFamily::Courier;
    }
    if base_lower.contains("helvetica")
        || base_lower.contains("arial")
        || base_lower.contains("calibri")
        || base_lower.contains("sans")
    {
        if is_bold {
            return WidthFamily::HelveticaBold;
        }
        return WidthFamily::Helvetica;
    }
    if base_lower.contains("times")
        || base_lower.contains("nimbusrom")
        || base_lower.contains("cmr")
        || base_lower.contains("serif")
    {
        if is_bold {
            return WidthFamily::TimesBold;
        }
        return WidthFamily::TimesRoman;
    }
    WidthFamily::Generic
}

fn fallback_ascii_width(family: WidthFamily, decoded: &str, default_width: f64) -> f64 {
    if family == WidthFamily::Courier {
        return 600.0;
    }
    let table: &[u16; 95] = match family {
        WidthFamily::Helvetica => &HELVETICA_WIDTHS,
        WidthFamily::HelveticaBold => &HELVETICA_BOLD_WIDTHS,
        WidthFamily::TimesRoman => &TIMES_ROMAN_WIDTHS,
        WidthFamily::TimesBold => &TIMES_BOLD_WIDTHS,
        WidthFamily::Courier | WidthFamily::Generic => &HELVETICA_WIDTHS,
    };
    let mut sum = 0.0f64;
    let mut count = 0usize;
    for ch in decoded.chars() {
        count += 1;
        let code = u32::from(ch);
        if (32..=126).contains(&code) {
            let idx = (code - 32) as usize;
            sum += f64::from(table.get(idx).copied().unwrap_or(500));
        } else {
            sum += default_width;
        }
    }
    if count == 0 { default_width } else { sum }
}

fn first_descendant_font<'a>(
    doc: &'a Document,
    font_dict: &'a Dictionary,
) -> Option<&'a Dictionary> {
    let arr = font_dict
        .get(b"DescendantFonts")
        .ok()
        .and_then(|o| resolve_obj(doc, o))
        .and_then(|o| o.as_array().ok())?;
    arr.first().and_then(|o| resolve_dict(doc, o))
}

fn parse_cid_widths(doc: &Document, w_arr: &[Object], out: &mut HashMap<u16, f64>) {
    let mut i = 0usize;
    while i + 1 < w_arr.len() {
        let Some(first) = w_arr
            .get(i)
            .and_then(|o| resolve_obj(doc, o))
            .and_then(|o| o.as_i64().ok())
            .and_then(|v| u16::try_from(v).ok())
        else {
            i += 1;
            continue;
        };
        let Some(second) = w_arr.get(i + 1).and_then(|o| resolve_obj(doc, o)) else {
            break;
        };
        match second {
            Object::Array(widths) => {
                for (offset, item) in widths.iter().enumerate() {
                    if let Ok(off_u16) = u16::try_from(offset)
                        && let Some(cid) = first.checked_add(off_u16)
                        && let Some(w) = resolve_obj(doc, item).and_then(obj_as_f64)
                    {
                        out.insert(cid, w);
                    }
                }
                i += 2;
            }
            Object::Integer(last_i64) => {
                if let (Ok(last), Some(w)) = (
                    u16::try_from(*last_i64),
                    w_arr
                        .get(i + 2)
                        .and_then(|o| resolve_obj(doc, o))
                        .and_then(obj_as_f64),
                ) && first <= last
                    && u32::from(last - first) < MAX_BFRANGE_SPAN
                {
                    for cid in first..=last {
                        out.insert(cid, w);
                    }
                }
                i += 3;
            }
            _ => {
                i += 1;
            }
        }
    }
}

/// Resolve an indirect object reference chain up to a safe depth limit.
pub(crate) fn resolve_obj<'a>(doc: &'a Document, mut obj: &'a Object) -> Option<&'a Object> {
    for _ in 0..16 {
        match obj {
            Object::Reference(id) => {
                obj = doc.objects.get(id)?;
            }
            other => return Some(other),
        }
    }
    None
}

/// Resolve an indirect object reference to a [`Dictionary`].
pub(crate) fn resolve_dict<'a>(doc: &'a Document, obj: &'a Object) -> Option<&'a Dictionary> {
    resolve_obj(doc, obj)?.as_dict().ok()
}

/// Resolve an indirect object reference to a [`Stream`].
pub(crate) fn resolve_stream<'a>(doc: &'a Document, obj: &'a Object) -> Option<&'a Stream> {
    resolve_obj(doc, obj)?.as_stream().ok()
}

/// Extract a numeric PDF object (`Integer` or `Real`) as `f64`.
pub(crate) fn obj_as_f64(obj: &Object) -> Option<f64> {
    match obj {
        Object::Real(v) => Some(f64::from(*v)),
        Object::Integer(v) => {
            #[expect(
                clippy::cast_precision_loss,
                reason = "PDF integer coordinates fit comfortably in f64 precision"
            )]
            let f = *v as f64;
            Some(f)
        }
        _ => None,
    }
}

/// Collect and cache fonts referenced by a PDF `/Resources` dictionary using `Arc`
/// so multi-page documents never clone parsed CMaps or encoding tables.
///
/// # Errors
///
/// Returns an error when font maps exceed `budget` or the deadline passes.
pub(crate) fn resolve_resources_fonts(
    doc: &Document,
    resources: &Dictionary,
    cache: &mut HashMap<ObjectId, Arc<PdfFont>>,
    scope: &mut HashMap<Vec<u8>, Arc<PdfFont>>,
    budget: &mut CMapBudget<'_>,
) -> crate::Result<()> {
    let Some(font_dict) = resources
        .get(b"Font")
        .ok()
        .and_then(|o| resolve_dict(doc, o))
    else {
        return Ok(());
    };

    for (name, val) in font_dict.iter() {
        if scope.contains_key(name) {
            continue;
        }
        match val {
            Object::Reference(id) => {
                if let Some(cached) = cache.get(id) {
                    scope.insert(name.clone(), Arc::clone(cached));
                } else if let Some(dict) = doc.objects.get(id).and_then(|o| o.as_dict().ok()) {
                    budget.inline_font = false;
                    let parsed = Arc::new(PdfFont::from_dict(doc, dict, budget)?);
                    cache.insert(*id, Arc::clone(&parsed));
                    scope.insert(name.clone(), parsed);
                }
            }
            Object::Dictionary(dict) => {
                budget.inline_font = true;
                let parsed = PdfFont::from_dict(doc, dict, budget)?;
                scope.insert(name.clone(), Arc::new(parsed));
            }
            _ => {}
        }
    }
    Ok(())
}

/// Bounded decompression helper for font/CMap streams (`FlateDecode` or raw).
fn decompress_font_stream(stream: &Stream, max_bytes: usize) -> Result<Vec<u8>, ()> {
    let cap = max_bytes.min(MAX_FONT_STREAM_BYTES);
    if !stream.is_compressed() {
        let len = stream.content.len().min(cap);
        return Ok(stream.content.get(..len).unwrap_or(&[]).to_vec());
    }
    let filters = stream.filters().unwrap_or_default();
    if filters.len() == 1
        && (filters.first() == Some(&b"FlateDecode".as_slice())
            || filters.first() == Some(&b"Fl".as_slice()))
    {
        let mut out = Vec::with_capacity(cap.min(8192));
        let limit = u64::try_from(cap).unwrap_or(u64::MAX);
        let read_ok = ZlibDecoder::new(stream.content.as_slice())
            .take(limit)
            .read_to_end(&mut out)
            .is_ok();
        if read_ok && !out.is_empty() {
            return Ok(out);
        }
        out.clear();
        if DeflateDecoder::new(stream.content.as_slice())
            .take(limit)
            .read_to_end(&mut out)
            .is_ok()
            && !out.is_empty()
        {
            return Ok(out);
        }
    }
    stream
        .decompressed_content()
        .map(|mut v| {
            v.truncate(cap);
            v
        })
        .map_err(|_| ())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ConversionOptions;

    fn parse_cmap(src: &[u8]) -> crate::Result<ToUnicodeMap> {
        let tracker = ResourceTracker::from_options(&ConversionOptions::default());
        ToUnicodeMap::parse(src, &mut CMapBudget::new(&tracker))
    }

    #[test]
    fn overlong_cmap_destinations_are_ignored() {
        let longest = "0041".repeat(MAX_CMAP_DST_BYTES / 2);
        let src = format!(
            "beginbfrange <01> <02> <{longest}> <0000> <FFFF> <{longest}0041> endbfrange \
             beginbfchar <03> <{longest}0041> endbfchar"
        );
        let cmap = parse_cmap(src.as_bytes()).unwrap();
        assert_eq!(
            cmap.get_code(1, 1).map(str::len),
            Some(MAX_CMAP_DST_BYTES / 2)
        );
        assert_eq!(cmap.get_code(1, 3), None);
        assert_eq!(cmap.get_code(2, 0), None);
    }

    #[test]
    fn cmap_budget_spans_ranges_and_fonts() {
        let tracker = ResourceTracker::from_options(&ConversionOptions::default());
        let mut budget = CMapBudget::new(&tracker);
        let src = b"beginbfrange <0000> <FFFF> <0000> endbfrange";
        // Typical full-range fonts fit; an unbounded number of them does not.
        for _ in 0..40 {
            ToUnicodeMap::parse(src, &mut budget).unwrap();
        }
        let result = (0..40).try_for_each(|_| ToUnicodeMap::parse(src, &mut budget).map(drop));
        assert!(matches!(result, Err(Error::PdfLimitExceeded(_))));

        // Inline fonts are dropped with their page, so each page starts afresh.
        let mut budget = CMapBudget::new(&tracker);
        budget.inline_font = true;
        for _ in 0..80 {
            budget.start_page();
            ToUnicodeMap::parse(src, &mut budget).unwrap();
        }
    }

    #[test]
    fn cmap_expansion_honours_the_timeout() {
        let options = ConversionOptions::default().with_timeout(std::time::Duration::ZERO);
        let tracker = ResourceTracker::from_options(&options);
        let result = ToUnicodeMap::parse(
            b"beginbfrange <0000> <FFFF> <0041> endbfrange",
            &mut CMapBudget::new(&tracker),
        );
        assert!(matches!(result, Err(Error::Timeout { .. })));
    }

    #[test]
    fn tounicode_cmap_decodes_bfchar_bfrange_and_surrogates() {
        let cmap_src = br#"
/CIDInit /ProcSet findresource begin
12 dict begin
begincmap
1 begincodespacerange
<0000> <FFFF>
endcodespacerange
2 beginbfchar
<0001> <00660069>
<0002> <D835DC52>
endbfchar
2 beginbfrange
<0010> <0012> <0041>
<0020> <0021> [<0058> <0059>]
endbfrange
endcmap
"#;
        let cmap = parse_cmap(cmap_src).unwrap();
        assert_eq!(cmap.match_at(&[0x00, 0x01], 0, true), Some((1, 2, "fi")));
        assert_eq!(cmap.match_at(&[0x00, 0x02], 0, true), Some((2, 2, "𝑒")));
        assert_eq!(cmap.match_at(&[0x00, 0x10], 0, true), Some((0x10, 2, "A")));
        assert_eq!(cmap.match_at(&[0x00, 0x12], 0, true), Some((0x12, 2, "C")));
        assert_eq!(cmap.match_at(&[0x00, 0x20], 0, true), Some((0x20, 2, "X")));
        assert_eq!(cmap.match_at(&[0x00, 0x21], 0, true), Some((0x21, 2, "Y")));
    }

    #[test]
    fn glyph_names_and_ligatures_resolve_cleanly() {
        assert_eq!(glyph_name_to_unicode("fi").as_deref(), Some("fi"));
        assert_eq!(glyph_name_to_unicode("Lslash").as_deref(), Some("Ł"));
        assert_eq!(glyph_name_to_unicode("uni00E9").as_deref(), Some("é"));
        assert_eq!(glyph_name_to_unicode("f_f_l").as_deref(), Some("ffl"));
        assert_eq!(glyph_name_to_unicode("A.sc").as_deref(), Some("A"));
        assert_eq!(expand_ligatures("o\u{FB03}ce \u{FB01}le"), "office file");
    }

    #[test]
    fn type1_header_supplies_encoding() {
        let parse = |header: &[u8]| {
            let mut doc = Document::new();
            let font_file = doc.add_object(Stream::new(Dictionary::new(), header.to_vec()));
            let mut descriptor = Dictionary::new();
            descriptor.set("FontFile", font_file);
            parse_type1_fontfile_encoding(&doc, Some(&descriptor))
        };

        let custom = parse(b"/Encoding 256 array\ndup 65 /B put\nreadonly def\n").unwrap();
        assert_eq!(custom[65].as_deref(), Some("B"));
        let standard = parse(b"/Encoding StandardEncoding def\n").unwrap();
        assert_eq!(standard[65].as_deref(), Some("A"));
        assert!(parse(b"no encoding here").is_none());
    }

    #[test]
    fn pdf_text_string_decodes_utf16be_and_pdfdoc() {
        let utf16 = b"\xFE\xFF\x00H\x00i";
        assert_eq!(decode_pdf_text_string(utf16), "Hi");
        assert_eq!(decode_pdf_text_string(b"Report 2025"), "Report 2025");
    }
}
