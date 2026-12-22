//! Fast pure-Rust PDF content stream and vector graphics interpreter.
//!
//! Interprets page and Form XObject content streams directly from byte slices
//! without per-operator heap allocations:
//! - Graphics state stack (`q`/`Q`, `cm`, color tracking to ignore invisible white strokes/fills).
//! - Full text state machine (`BT`/`ET`, `Tf`, `Tm`, `Td`, `TD`, `T*`, `TL`, `Tc`, `Tw`, `Tz`,
//!   `Ts`, `Tj`, `TJ`, `'`, `"`).
//! - Form XObject recursion (`/Do`) guarded by cycle detection and nesting depth limits.
//! - Raster Image XObject (`/Do`) and inline image (`BI`..`ID`..`EI`) detection for scanned pages.
//! - Vector ruling line and rectangle extraction (`m`, `l`, `re`, `h`, `S`, `s`, `f`, `F`, `f*`,
//!   `B`, `b`, `n`) for bordered table detection.
//! - Bounded stream decompression (`FlateDecode`, `ASCIIHexDecode`, `ASCII85Decode`,
//!   `RunLengthDecode`, `LZWDecode`, and PNG/TIFF predictors).

use std::borrow::Cow;
use std::collections::{HashMap, HashSet};
use std::io::Read as _;
use std::sync::Arc;

use flate2::read::{DeflateDecoder, ZlibDecoder};
use lopdf::{Dictionary, Document, Object, ObjectId, Stream};

use super::fonts::{
    CMapBudget, PdfFont, obj_as_f64, resolve_dict, resolve_obj, resolve_resources_fonts,
};
use crate::limits::{ConversionContext, PdfLimits};
use crate::{Error, Result};

/// Maximum graphics state stack depth (`q`/`Q`).
const MAX_GSTATE_DEPTH: usize = 256;
/// Maximum axis-aligned vector segments retained per page to bound work on vector plots.
const MAX_VECTORS_PER_PAGE: usize = 8_000;
/// Maximum thickness (in PDF points) for a filled rectangle to be treated as a ruling line.
const MAX_RULE_THICKNESS_PT: f64 = 4.5;
/// Minimum length (in PDF points) for a vector line segment to count as a table rule.
const MIN_RULE_LENGTH_PT: f64 = 8.0;
/// Periodically check conversion timeout after this many operators.
const TIMEOUT_CHECK_INTERVAL: usize = 2_048;

/// Upright, top-down page box geometry derived from `/CropBox` or `/MediaBox` and `/Rotate`.
#[derive(Debug, Clone, Copy)]
pub(crate) struct PageGeometry {
    pub(crate) bx0: f64,
    pub(crate) by0: f64,
    pub(crate) bx1: f64,
    pub(crate) by1: f64,
    pub(crate) rotate: i64,
    pub(crate) width: f64,
    pub(crate) height: f64,
}

impl PageGeometry {
    /// Construct page geometry from raw PDF box `[x0, y0, x1, y1]` and rotation angle.
    pub(crate) fn new(bx0: f64, by0: f64, bx1: f64, by1: f64, rotate: i64) -> Self {
        let norm_rot = rotate.rem_euclid(360);
        let raw_w = (bx1 - bx0).abs().max(1.0);
        let raw_h = (by1 - by0).abs().max(1.0);
        let (width, height) = if norm_rot == 90 || norm_rot == 270 {
            (raw_h, raw_w)
        } else {
            (raw_w, raw_h)
        };
        Self {
            bx0: bx0.min(bx1),
            by0: by0.min(by1),
            bx1: bx0.max(bx1),
            by1: by0.max(by1),
            rotate: norm_rot,
            width,
            height,
        }
    }

    /// Transform a PDF user-space point into upright top-down page coordinates `(x, y)`.
    pub(crate) fn to_top_down(self, pdf_x: f64, pdf_y: f64) -> (f64, f64) {
        match self.rotate {
            90 => (pdf_y - self.by0, pdf_x - self.bx0),
            180 => (self.bx1 - pdf_x, pdf_y - self.by0),
            270 => (self.by1 - pdf_y, self.bx1 - pdf_x),
            _ => (pdf_x - self.bx0, self.by1 - pdf_y),
        }
    }
}

/// A positioned text span in top-down upright page coordinates.
#[derive(Debug, Clone)]
pub(crate) struct TextSpan {
    /// Decoded UTF-8 text.
    pub(crate) text: String,
    /// Left edge in top-down page coordinates (pt).
    pub(crate) x0: f64,
    /// Top edge in top-down page coordinates (pt).
    pub(crate) y0: f64,
    /// Right edge in top-down page coordinates (pt).
    pub(crate) x1: f64,
    /// Bottom edge in top-down page coordinates (pt).
    pub(crate) y1: f64,
    /// Effective font size in page points.
    pub(crate) font_size: f64,
    /// Estimated single-space width in page points for this span's font.
    pub(crate) space_width_pt: f64,
    /// Whether the font is bold.
    pub(crate) is_bold: bool,
    /// Rotation angle in upright page coordinates (0 = horizontal left-to-right).
    pub(crate) angle_deg: f64,
    /// Original emission sequence index for deterministic tie-breaking.
    pub(crate) order: usize,
}

impl TextSpan {
    /// Vertical center of the span.
    pub(crate) fn y_mid(&self) -> f64 {
        (self.y0 + self.y1) * 0.5
    }

    /// Horizontal center of the span.
    pub(crate) fn x_mid(&self) -> f64 {
        (self.x0 + self.x1) * 0.5
    }

    /// Visual height of the span.
    pub(crate) fn height(&self) -> f64 {
        (self.y1 - self.y0).abs().max(self.font_size.max(1.0))
    }
}

/// An axis-aligned horizontal or vertical ruling line extracted from PDF vector paths.
#[derive(Debug, Clone, Copy)]
pub(crate) struct RulingLine {
    /// Start X (for horizontal, `x0 <= x1`; for vertical, `x0 == x1`).
    pub(crate) x0: f64,
    /// Start Y (for vertical, `y0 <= y1`; for horizontal, `y0 == y1`).
    pub(crate) y0: f64,
    /// End X.
    pub(crate) x1: f64,
    /// End Y.
    pub(crate) y1: f64,
}

/// All extracted text, vector geometry, and image diagnostics for a single PDF page.
#[derive(Debug, Clone)]
pub(crate) struct PageElements {
    /// Upright page geometry.
    pub(crate) geom: PageGeometry,
    /// Positioned text spans.
    pub(crate) spans: Vec<TextSpan>,
    /// Axis-aligned horizontal ruling lines (top-down coordinates).
    pub(crate) h_lines: Vec<RulingLine>,
    /// Axis-aligned vertical ruling lines (top-down coordinates).
    pub(crate) v_lines: Vec<RulingLine>,
    /// Number of raster image XObjects and inline images drawn on this page.
    pub(crate) image_count: usize,
    /// Distinct image streams actually drawn, in paint order, including inside forms.
    #[cfg(feature = "ocr")]
    pub(crate) ocr_images: Vec<ObjectId>,
    /// Estimated fraction of page area covered by rendered images (`0.0..=1.0`).
    pub(crate) image_coverage: f64,
    /// Total non-whitespace characters extracted on this page.
    pub(crate) non_whitespace_chars: usize,
}

impl PageElements {
    /// Some producers rotate a finished page, others counter-rotate its text
    /// for display. Use the frame with more horizontal text for layout.
    fn orient_for_reading(&mut self) {
        let geom = self.geom;
        let rotation = match geom.rotate {
            90 => 90.0,
            180 => 180.0,
            270 => -90.0,
            _ => return,
        };
        let content_angle = |angle: f64| (angle - rotation + 180.0).rem_euclid(360.0) - 180.0;
        let mut displayed = 0;
        let mut original = 0;
        for span in &self.spans {
            if span.angle_deg.abs() <= 20.0 {
                displayed += span.text.chars().count();
            } else if content_angle(span.angle_deg).abs() <= 20.0 {
                original += span.text.chars().count();
            }
        }
        if original <= displayed {
            return;
        }

        // Undo the page rotation for both text and table rules. In top-down
        // coordinates a quarter turn also exchanges horizontal and vertical rules.
        let unrotate = |x: f64, y: f64| match geom.rotate {
            90 => (y, geom.width - x),
            180 => (geom.width - x, geom.height - y),
            _ => (geom.height - y, x),
        };
        let bounds = |x0, y0, x1, y1| {
            let (ax, ay) = unrotate(x0, y0);
            let (bx, by) = unrotate(x1, y1);
            (ax.min(bx), ay.min(by), ax.max(bx), ay.max(by))
        };
        for s in &mut self.spans {
            (s.x0, s.y0, s.x1, s.y1) = bounds(s.x0, s.y0, s.x1, s.y1);
            s.angle_deg = content_angle(s.angle_deg);
        }
        for line in self.h_lines.iter_mut().chain(&mut self.v_lines) {
            (line.x0, line.y0, line.x1, line.y1) = bounds(line.x0, line.y0, line.x1, line.y1);
        }
        if geom.rotate != 180 {
            std::mem::swap(&mut self.h_lines, &mut self.v_lines);
        }
        self.geom = PageGeometry::new(geom.bx0, geom.by0, geom.bx1, geom.by1, 0);
    }
}

/// 2D affine transformation matrix `[a, b, c, d, e, f]` matching PDF row-vector convention.
#[derive(Debug, Clone, Copy)]
struct Matrix {
    a: f64,
    b: f64,
    c: f64,
    d: f64,
    e: f64,
    f: f64,
}

impl Matrix {
    const IDENTITY: Self = Self {
        a: 1.0,
        b: 0.0,
        c: 0.0,
        d: 1.0,
        e: 0.0,
        f: 0.0,
    };

    fn translate(tx: f64, ty: f64) -> Self {
        Self {
            a: 1.0,
            b: 0.0,
            c: 0.0,
            d: 1.0,
            e: tx,
            f: ty,
        }
    }

    fn mul(self, rhs: Self) -> Self {
        Self {
            a: self.a * rhs.a + self.b * rhs.c,
            b: self.a * rhs.b + self.b * rhs.d,
            c: self.c * rhs.a + self.d * rhs.c,
            d: self.c * rhs.b + self.d * rhs.d,
            e: self.e * rhs.a + self.f * rhs.c + rhs.e,
            f: self.e * rhs.b + self.f * rhs.d + rhs.f,
        }
    }

    fn transform_point(self, x: f64, y: f64) -> (f64, f64) {
        (
            self.a * x + self.c * y + self.e,
            self.b * x + self.d * y + self.f,
        )
    }
}

#[derive(Debug, Clone)]
struct GraphicsState {
    ctm: Matrix,
    active_font: Option<Arc<PdfFont>>,
    font_size: f64,
    char_space: f64,
    word_space: f64,
    horiz_scale: f64,
    leading: f64,
    text_rise: f64,
    stroke_white: bool,
    fill_white: bool,
}

impl Default for GraphicsState {
    fn default() -> Self {
        Self {
            ctm: Matrix::IDENTITY,
            active_font: None,
            font_size: 12.0,
            char_space: 0.0,
            word_space: 0.0,
            horiz_scale: 1.0,
            leading: 0.0,
            text_rise: 0.0,
            stroke_white: false,
            fill_white: false,
        }
    }
}

#[derive(Debug, Clone, Copy)]
enum PathSeg {
    Line(f64, f64, f64, f64),
    Rect(f64, f64, f64, f64),
}

/// Operand parsed from a PDF content stream.
#[derive(Debug, Clone)]
enum Operand<'a> {
    Number(f64),
    Name(Cow<'a, [u8]>),
    Str(Cow<'a, [u8]>),
    ArrayRange { start: usize, len: usize },
    Other,
}

impl Operand<'_> {
    fn as_f64(&self) -> Option<f64> {
        match self {
            Self::Number(v) => Some(*v),
            _ => None,
        }
    }
}

/// Shared document-level limits and counters across all pages of a PDF conversion.
pub(crate) struct ExtractionBudget<'a> {
    pub(crate) pdf_limits: PdfLimits,
    pub(crate) max_stream_bytes: usize,
    pub(crate) max_xobject_depth: u32,
    pub(crate) unpacked_stream_bytes: usize,
    pub(crate) total_chars: usize,
    pub(crate) cmaps: CMapBudget<'a>,
    pub(crate) ctx: &'a ConversionContext<'a>,
}

impl ExtractionBudget<'_> {
    pub(crate) fn charge_stream_bytes(&mut self, bytes: usize) -> Result<()> {
        let next = self.unpacked_stream_bytes.saturating_add(bytes);
        if next > self.max_stream_bytes {
            return Err(Error::PdfLimitExceeded(format!(
                "decompressed stream size exceeds {}-byte limit",
                self.max_stream_bytes
            )));
        }
        self.unpacked_stream_bytes = next;
        Ok(())
    }
}

/// Extract positioned text spans, ruling lines, and image diagnostics from one page.
///
/// # Errors
///
/// Returns [`Error::PdfLimitExceeded`] or [`Error::Timeout`] if safety limits are exceeded.
pub(crate) fn extract_page_elements(
    doc: &Document,
    content_bytes: &[u8],
    resources_chain: &[&Dictionary],
    geom: PageGeometry,
    font_cache: &mut HashMap<ObjectId, Arc<PdfFont>>,
    budget: &mut ExtractionBudget<'_>,
) -> Result<PageElements> {
    let mut font_scope: HashMap<Vec<u8>, Arc<PdfFont>> = HashMap::new();
    budget.cmaps.start_page();
    for res in resources_chain {
        resolve_resources_fonts(doc, res, font_cache, &mut font_scope, &mut budget.cmaps)?;
    }

    let mut state = InterpreterState {
        doc,
        geom,
        font_cache,
        budget,
        gstate: GraphicsState::default(),
        gstack: Vec::with_capacity(16),
        in_text: false,
        tm: Matrix::IDENTITY,
        tlm: Matrix::IDENTITY,
        path_segs: Vec::new(),
        cur_pt: None,
        subpath_start: None,
        spans: Vec::new(),
        h_lines: Vec::new(),
        v_lines: Vec::new(),
        image_count: 0,
        #[cfg(feature = "ocr")]
        ocr_images: Vec::new(),
        image_area_sum: 0.0,
        non_whitespace_chars: 0,
        page_chars: 0,
        op_count: 0,
        visited_xobjects: HashSet::new(),
    };

    state.interpret_stream(content_bytes, resources_chain, &font_scope, 0)?;

    let page_area = (geom.width * geom.height).max(1.0);
    let image_coverage = (state.image_area_sum / page_area).clamp(0.0, 1.0);

    let mut page = PageElements {
        geom,
        spans: state.spans,
        h_lines: state.h_lines,
        v_lines: state.v_lines,
        image_count: state.image_count,
        #[cfg(feature = "ocr")]
        ocr_images: state.ocr_images,
        image_coverage,
        non_whitespace_chars: state.non_whitespace_chars,
    };
    page.orient_for_reading();
    Ok(page)
}

struct InterpreterState<'doc, 'b, 'ctx> {
    doc: &'doc Document,
    geom: PageGeometry,
    font_cache: &'b mut HashMap<ObjectId, Arc<PdfFont>>,
    budget: &'b mut ExtractionBudget<'ctx>,
    gstate: GraphicsState,
    gstack: Vec<GraphicsState>,
    in_text: bool,
    tm: Matrix,
    tlm: Matrix,
    path_segs: Vec<PathSeg>,
    cur_pt: Option<(f64, f64)>,
    subpath_start: Option<(f64, f64)>,
    spans: Vec<TextSpan>,
    h_lines: Vec<RulingLine>,
    v_lines: Vec<RulingLine>,
    image_count: usize,
    #[cfg(feature = "ocr")]
    ocr_images: Vec<ObjectId>,
    image_area_sum: f64,
    non_whitespace_chars: usize,
    page_chars: usize,
    op_count: usize,
    visited_xobjects: HashSet<ObjectId>,
}

impl<'doc> InterpreterState<'doc, '_, '_> {
    fn interpret_stream(
        &mut self,
        data: &[u8],
        resources_chain: &[&'doc Dictionary],
        font_scope: &HashMap<Vec<u8>, Arc<PdfFont>>,
        xobj_depth: u32,
    ) -> Result<()> {
        let mut operands: Vec<Operand<'_>> = Vec::with_capacity(16);
        let mut array_scratch: Vec<Operand<'_>> = Vec::with_capacity(64);
        let mut run_text = String::with_capacity(128);
        let mut pos = 0usize;
        let default_font = PdfFont::shared_fallback_helvetica();

        while pos < data.len() {
            skip_ws_and_comments(data, &mut pos);
            let Some(&b) = data.get(pos) else {
                break;
            };

            match b {
                b'(' => {
                    let s = read_literal_string(data, &mut pos);
                    operands.push(Operand::Str(s));
                }
                b'<' => {
                    if data.get(pos + 1) == Some(&b'<') {
                        skip_inline_dict(data, &mut pos);
                        operands.push(Operand::Other);
                    } else {
                        let s = read_hex_string(data, &mut pos);
                        operands.push(Operand::Str(Cow::Owned(s)));
                    }
                }
                b'[' => {
                    let start = array_scratch.len();
                    read_array_into(data, &mut pos, &mut array_scratch);
                    let len = array_scratch.len().saturating_sub(start);
                    operands.push(Operand::ArrayRange { start, len });
                }
                b'/' => {
                    let name = read_name(data, &mut pos);
                    operands.push(Operand::Name(name));
                }
                b'0'..=b'9' | b'+' | b'-' | b'.' => {
                    if let Some(num) = read_number(data, &mut pos) {
                        operands.push(Operand::Number(num));
                    } else {
                        let tok = read_bareword(data, &mut pos);
                        if !tok.is_empty() {
                            self.execute_operator(
                                tok,
                                &operands,
                                &array_scratch,
                                &mut run_text,
                                resources_chain,
                                font_scope,
                                default_font,
                                xobj_depth,
                            )?;
                            operands.clear();
                            array_scratch.clear();
                        }
                    }
                }
                b'>' | b']' | b')' => {
                    // Stray closing delimiter in malformed stream: skip safely.
                    pos += 1;
                }
                _ => {
                    let tok = read_bareword(data, &mut pos);
                    if tok.is_empty() {
                        pos += 1;
                        continue;
                    }
                    if tok == b"true" || tok == b"false" || tok == b"null" {
                        operands.push(Operand::Other);
                    } else if tok == b"BI" {
                        self.record_image_bbox();
                        skip_inline_image(data, &mut pos);
                        operands.clear();
                        array_scratch.clear();
                    } else {
                        self.op_count += 1;
                        if self.op_count.is_multiple_of(TIMEOUT_CHECK_INTERVAL) {
                            self.budget.ctx.check_timeout()?;
                        }
                        self.execute_operator(
                            tok,
                            &operands,
                            &array_scratch,
                            &mut run_text,
                            resources_chain,
                            font_scope,
                            default_font,
                            xobj_depth,
                        )?;
                        operands.clear();
                        array_scratch.clear();
                    }
                }
            }
        }
        Ok(())
    }

    #[expect(
        clippy::too_many_arguments,
        reason = "interpreter passes reusable scratch buffers to avoid per-operator allocations"
    )]
    fn execute_operator(
        &mut self,
        op: &[u8],
        operands: &[Operand<'_>],
        array_scratch: &[Operand<'_>],
        run_text: &mut String,
        resources_chain: &[&'doc Dictionary],
        font_scope: &HashMap<Vec<u8>, Arc<PdfFont>>,
        default_font: &PdfFont,
        xobj_depth: u32,
    ) -> Result<()> {
        match op {
            // Graphics state
            b"q" => {
                if self.gstack.len() < MAX_GSTATE_DEPTH {
                    self.gstack.push(self.gstate.clone());
                }
            }
            b"Q" => {
                if let Some(prev) = self.gstack.pop() {
                    self.gstate = prev;
                }
            }
            b"cm" => {
                if let Some(m) = operands_to_matrix(operands) {
                    self.gstate.ctm = m.mul(self.gstate.ctm);
                }
            }
            // Color tracking (to filter out pure-white background rects/lines)
            b"g" => {
                if let Some(gray) = last_f64(operands, 0) {
                    self.gstate.fill_white = gray >= 0.97;
                }
            }
            b"G" => {
                if let Some(gray) = last_f64(operands, 0) {
                    self.gstate.stroke_white = gray >= 0.97;
                }
            }
            b"rg" => {
                if let (Some(r), Some(g), Some(b)) = (
                    last_f64(operands, 2),
                    last_f64(operands, 1),
                    last_f64(operands, 0),
                ) {
                    self.gstate.fill_white = r >= 0.97 && g >= 0.97 && b >= 0.97;
                }
            }
            b"RG" => {
                if let (Some(r), Some(g), Some(b)) = (
                    last_f64(operands, 2),
                    last_f64(operands, 1),
                    last_f64(operands, 0),
                ) {
                    self.gstate.stroke_white = r >= 0.97 && g >= 0.97 && b >= 0.97;
                }
            }
            b"k" => {
                if let (Some(c), Some(m), Some(y), Some(k)) = (
                    last_f64(operands, 3),
                    last_f64(operands, 2),
                    last_f64(operands, 1),
                    last_f64(operands, 0),
                ) {
                    self.gstate.fill_white = c <= 0.03 && m <= 0.03 && y <= 0.03 && k <= 0.03;
                }
            }
            b"K" => {
                if let (Some(c), Some(m), Some(y), Some(k)) = (
                    last_f64(operands, 3),
                    last_f64(operands, 2),
                    last_f64(operands, 1),
                    last_f64(operands, 0),
                ) {
                    self.gstate.stroke_white = c <= 0.03 && m <= 0.03 && y <= 0.03 && k <= 0.03;
                }
            }

            // Text object & state operators
            b"BT" => {
                self.in_text = true;
                self.tm = Matrix::IDENTITY;
                self.tlm = Matrix::IDENTITY;
            }
            b"ET" => {
                self.in_text = false;
            }
            b"Tf" => {
                if operands.len() >= 2
                    && let (Some(Operand::Name(name)), Some(size)) = (
                        operands.get(operands.len() - 2),
                        operands.last().and_then(Operand::as_f64),
                    )
                {
                    self.gstate.active_font = font_scope.get(name.as_ref()).cloned();
                    self.gstate.font_size = size;
                }
            }
            b"Tc" => {
                if let Some(v) = last_f64(operands, 0) {
                    self.gstate.char_space = v;
                }
            }
            b"Tw" => {
                if let Some(v) = last_f64(operands, 0) {
                    self.gstate.word_space = v;
                }
            }
            b"Tz" => {
                if let Some(v) = last_f64(operands, 0) {
                    self.gstate.horiz_scale = v / 100.0;
                }
            }
            b"TL" => {
                if let Some(v) = last_f64(operands, 0) {
                    self.gstate.leading = v;
                }
            }
            b"Ts" => {
                if let Some(v) = last_f64(operands, 0) {
                    self.gstate.text_rise = v;
                }
            }
            b"Tm" => {
                if let Some(m) = operands_to_matrix(operands) {
                    self.tm = m;
                    self.tlm = m;
                }
            }
            b"Td" => {
                if let (Some(tx), Some(ty)) = (last_f64(operands, 1), last_f64(operands, 0)) {
                    self.tlm = Matrix::translate(tx, ty).mul(self.tlm);
                    self.tm = self.tlm;
                }
            }
            b"TD" => {
                if let (Some(tx), Some(ty)) = (last_f64(operands, 1), last_f64(operands, 0)) {
                    self.gstate.leading = -ty;
                    self.tlm = Matrix::translate(tx, ty).mul(self.tlm);
                    self.tm = self.tlm;
                }
            }
            b"T*" => {
                self.tlm = Matrix::translate(0.0, -self.gstate.leading).mul(self.tlm);
                self.tm = self.tlm;
            }

            // Text showing operators
            b"Tj" => {
                if let Some(Operand::Str(bytes)) = operands.last() {
                    let font = self.gstate.active_font.clone();
                    let font_ref = font.as_deref().unwrap_or(default_font);
                    self.emit_text_bytes(bytes.as_ref(), font_ref, run_text)?;
                }
            }
            b"TJ" => {
                if let Some(Operand::ArrayRange { start, len }) = operands.last()
                    && let Some(items) = array_scratch.get(*start..start.saturating_add(*len))
                {
                    let font = self.gstate.active_font.clone();
                    let font_ref = font.as_deref().unwrap_or(default_font);
                    self.emit_tj_array(items, font_ref, run_text)?;
                }
            }
            b"'" => {
                self.tlm = Matrix::translate(0.0, -self.gstate.leading).mul(self.tlm);
                self.tm = self.tlm;
                if let Some(Operand::Str(bytes)) = operands.last() {
                    let font = self.gstate.active_font.clone();
                    let font_ref = font.as_deref().unwrap_or(default_font);
                    self.emit_text_bytes(bytes.as_ref(), font_ref, run_text)?;
                }
            }
            b"\"" => {
                if operands.len() >= 3
                    && let (Some(aw), Some(ac), Some(Operand::Str(bytes))) = (
                        operands.get(operands.len() - 3).and_then(Operand::as_f64),
                        operands.get(operands.len() - 2).and_then(Operand::as_f64),
                        operands.last(),
                    )
                {
                    self.gstate.word_space = aw;
                    self.gstate.char_space = ac;
                    self.tlm = Matrix::translate(0.0, -self.gstate.leading).mul(self.tlm);
                    self.tm = self.tlm;
                    let font = self.gstate.active_font.clone();
                    let font_ref = font.as_deref().unwrap_or(default_font);
                    self.emit_text_bytes(bytes.as_ref(), font_ref, run_text)?;
                }
            }

            // XObject invocation (/Do): Form XObjects & Image XObjects
            b"Do" => {
                if let Some(Operand::Name(name)) = operands.last() {
                    self.invoke_xobject(name.as_ref(), resources_chain, font_scope, xobj_depth)?;
                }
            }

            // Path construction operators
            b"m" => {
                if let (Some(x), Some(y)) = (last_f64(operands, 1), last_f64(operands, 0)) {
                    self.cur_pt = Some((x, y));
                    self.subpath_start = Some((x, y));
                }
            }
            b"l" => {
                if let (Some(x), Some(y)) = (last_f64(operands, 1), last_f64(operands, 0)) {
                    if let Some((px, py)) = self.cur_pt {
                        self.path_segs.push(PathSeg::Line(px, py, x, y));
                    }
                    self.cur_pt = Some((x, y));
                }
            }
            b"c" => {
                if let (Some(x), Some(y)) = (last_f64(operands, 1), last_f64(operands, 0)) {
                    self.cur_pt = Some((x, y));
                }
            }
            b"v" | b"y" => {
                if let (Some(x), Some(y)) = (last_f64(operands, 1), last_f64(operands, 0)) {
                    self.cur_pt = Some((x, y));
                }
            }
            b"h" => {
                if let (Some((cx, cy)), Some((sx, sy))) = (self.cur_pt, self.subpath_start) {
                    self.path_segs.push(PathSeg::Line(cx, cy, sx, sy));
                    self.cur_pt = Some((sx, sy));
                }
            }
            b"re" => {
                if let (Some(x), Some(y), Some(w), Some(h)) = (
                    last_f64(operands, 3),
                    last_f64(operands, 2),
                    last_f64(operands, 1),
                    last_f64(operands, 0),
                ) {
                    self.path_segs.push(PathSeg::Rect(x, y, w, h));
                    self.cur_pt = Some((x, y));
                    self.subpath_start = Some((x, y));
                }
            }

            // Path painting operators
            b"S" => self.flush_path(true, false, false),
            b"s" => self.flush_path(true, false, true),
            b"f" | b"F" | b"f*" => self.flush_path(false, true, false),
            b"B" | b"B*" => self.flush_path(true, true, false),
            b"b" | b"b*" => self.flush_path(true, true, true),
            b"n" => {
                self.path_segs.clear();
                self.cur_pt = None;
                self.subpath_start = None;
            }
            _ => {}
        }
        Ok(())
    }

    fn emit_tj_array(
        &mut self,
        items: &[Operand<'_>],
        font: &PdfFont,
        run_text: &mut String,
    ) -> Result<()> {
        run_text.clear();
        let mut run_start_tm = self.tm;
        let mut has_run = false;

        let space_jump_threshold = (font.space_width_1000 * 0.50).clamp(135.0, 220.0);

        for item in items {
            match item {
                Operand::Str(bytes) => {
                    self.process_decoded_into_run(
                        bytes.as_ref(),
                        font,
                        run_text,
                        &mut run_start_tm,
                        &mut has_run,
                    )?;
                }
                Operand::Number(adj) => {
                    // Positive adjustment shifts left (tighter kerning); negative shifts right.
                    let shift_right_1000 = -*adj;
                    if shift_right_1000 >= space_jump_threshold && has_run {
                        self.flush_text_run(run_text, run_start_tm, self.tm, font)?;
                        has_run = false;
                    } else if shift_right_1000 <= -300.0 && has_run {
                        // Large backward jump: flush so coordinates stay monotonic.
                        self.flush_text_run(run_text, run_start_tm, self.tm, font)?;
                        has_run = false;
                    }
                    let tx = (-*adj / 1000.0) * self.gstate.font_size * self.gstate.horiz_scale;
                    self.tm = Matrix::translate(tx, 0.0).mul(self.tm);
                }
                _ => {}
            }
        }

        if has_run {
            self.flush_text_run(run_text, run_start_tm, self.tm, font)?;
        }
        Ok(())
    }

    fn emit_text_bytes(
        &mut self,
        bytes: &[u8],
        font: &PdfFont,
        run_text: &mut String,
    ) -> Result<()> {
        run_text.clear();
        let mut run_start_tm = self.tm;
        let mut has_run = false;
        self.process_decoded_into_run(bytes, font, run_text, &mut run_start_tm, &mut has_run)?;
        if has_run {
            self.flush_text_run(run_text, run_start_tm, self.tm, font)?;
        }
        Ok(())
    }

    fn process_decoded_into_run(
        &mut self,
        bytes: &[u8],
        font: &PdfFont,
        run_text: &mut String,
        run_start_tm: &mut Matrix,
        has_run: &mut bool,
    ) -> Result<()> {
        let mut consecutive_spaces = 0usize;

        font.decode_each(bytes, |text, width_1000, is_word_space_code| {
            let is_space = !text.is_empty() && text.trim().is_empty();
            let advance = ((width_1000 / 1000.0) * self.gstate.font_size
                + self.gstate.char_space
                + if is_word_space_code {
                    self.gstate.word_space
                } else {
                    0.0
                })
                * self.gstate.horiz_scale;

            if is_space {
                consecutive_spaces += 1;
                if consecutive_spaces >= 2 {
                    // Multi-space runs often separate borderless table columns: split span.
                    if *has_run {
                        self.flush_text_run(run_text, *run_start_tm, self.tm, font)?;
                        *has_run = false;
                    }
                    self.tm = Matrix::translate(advance, 0.0).mul(self.tm);
                    return Ok(());
                }
                if !*has_run {
                    self.tm = Matrix::translate(advance, 0.0).mul(self.tm);
                    return Ok(());
                }
                run_text.push(' ');
                self.tm = Matrix::translate(advance, 0.0).mul(self.tm);
                return Ok(());
            }

            consecutive_spaces = 0;
            if !text.is_empty() {
                let n_chars = text.chars().count();
                self.page_chars = self.page_chars.saturating_add(n_chars);
                if self.page_chars > self.budget.pdf_limits.max_chars_per_page {
                    return Err(Error::PdfLimitExceeded(format!(
                        "per-page character limit exceeded ({})",
                        self.budget.pdf_limits.max_chars_per_page
                    )));
                }
                self.budget.total_chars = self.budget.total_chars.saturating_add(n_chars);
                if self.budget.total_chars > self.budget.pdf_limits.max_total_chars {
                    return Err(Error::PdfLimitExceeded(format!(
                        "total character limit exceeded ({})",
                        self.budget.pdf_limits.max_total_chars
                    )));
                }
                if !*has_run {
                    *run_start_tm = self.tm;
                    *has_run = true;
                }
                run_text.push_str(text);
            }
            self.tm = Matrix::translate(advance, 0.0).mul(self.tm);
            Ok(())
        })
    }

    fn flush_text_run(
        &mut self,
        run_text: &mut String,
        start_tm: Matrix,
        end_tm: Matrix,
        font: &PdfFont,
    ) -> Result<()> {
        let trimmed = run_text.trim();
        if trimmed.is_empty() {
            run_text.clear();
            return Ok(());
        }

        let non_ws = trimmed.chars().filter(|c| !c.is_whitespace()).count();
        self.non_whitespace_chars = self.non_whitespace_chars.saturating_add(non_ws);

        // Compute rendered positions through Text Matrix * CTM.
        let trm_start = Matrix::translate(0.0, self.gstate.text_rise)
            .mul(start_tm)
            .mul(self.gstate.ctm);
        let trm_end = Matrix::translate(0.0, self.gstate.text_rise)
            .mul(end_tm)
            .mul(self.gstate.ctm);

        // Effective rendered font size (scaling of vertical unit vector in text space).
        let (p0x, p0y) = trm_start.transform_point(0.0, 0.0);
        let (p1x, p1y) = trm_start.transform_point(0.0, self.gstate.font_size);
        let eff_fs = ((p1x - p0x).hypot(p1y - p0y)).max(1.0);

        let (ex, ey) = trm_end.transform_point(0.0, 0.0);
        let (sx_td, sy_td) = self.geom.to_top_down(p0x, p0y);
        let (ex_td, ey_td) = self.geom.to_top_down(ex, ey);
        let (tx_td, ty_td) = self.geom.to_top_down(p1x, p1y);

        // Orientation angle in top-down screen space (0 = horizontal left-to-right).
        let (rx, ry) = trm_start.transform_point(1.0, 0.0);
        let (rx_td, ry_td) = self.geom.to_top_down(rx, ry);
        let angle_deg = (ry_td - sy_td).atan2(rx_td - sx_td).to_degrees();

        let (mut x0, mut x1) = (sx_td.min(ex_td), sx_td.max(ex_td));
        // Typical ascent is ~0.82 * font_size above baseline, descent ~0.20 below.
        let (y0, y1) = if angle_deg.abs() <= 20.0 {
            let top = sy_td.min(ty_td);
            let bottom = sy_td + eff_fs * 0.22;
            (top.min(bottom), top.max(bottom))
        } else {
            // A vertical baseline needs the font height on the X axis
            // when it becomes horizontal in the reading frame.
            x0 = x0.min(tx_td);
            x1 = x1.max(tx_td);
            (sy_td.min(ey_td).min(ty_td), sy_td.max(ey_td).max(ty_td))
        };

        let space_width_pt =
            (font.space_width_1000 / 1000.0) * eff_fs * self.gstate.horiz_scale.abs().max(0.2);

        let order = self.spans.len();
        self.spans.push(TextSpan {
            text: trimmed.to_string(),
            x0,
            y0,
            x1: x1.max(x0 + eff_fs * 0.2),
            y1: y1.max(y0 + eff_fs * 0.5),
            font_size: eff_fs,
            space_width_pt,
            is_bold: font.is_bold,
            angle_deg,
            order,
        });

        run_text.clear();
        Ok(())
    }

    fn invoke_xobject(
        &mut self,
        name: &[u8],
        resources_chain: &[&'doc Dictionary],
        parent_fonts: &HashMap<Vec<u8>, Arc<PdfFont>>,
        xobj_depth: u32,
    ) -> Result<()> {
        let mut found: Option<(Option<ObjectId>, &'doc Stream)> = None;
        for res in resources_chain {
            let Some(xobjs) = res
                .get(b"XObject")
                .ok()
                .and_then(|o| resolve_dict(self.doc, o))
            else {
                continue;
            };
            if let Ok(obj) = xobjs.get(name) {
                match obj {
                    Object::Reference(id) => {
                        if let Some(stream) =
                            self.doc.objects.get(id).and_then(|o| o.as_stream().ok())
                        {
                            found = Some((Some(*id), stream));
                            break;
                        }
                    }
                    Object::Stream(stream) => {
                        found = Some((None, stream));
                        break;
                    }
                    _ => {}
                }
            }
        }

        let Some((obj_id, stream)) = found else {
            return Ok(());
        };

        let subtype = stream
            .dict
            .get(b"Subtype")
            .ok()
            .and_then(|o| resolve_obj(self.doc, o))
            .and_then(|o| o.as_name().ok())
            .unwrap_or(b"");

        if subtype == b"Image" {
            // A resource dictionary may be shared across pages. Only a Do
            // operation selects an image for this page, even inside a Form.
            #[cfg(feature = "ocr")]
            if let Some(id) = obj_id
                && self.ocr_images.len() < super::ocr::MAX_OCR_IMAGES_PER_PAGE
                && !self.ocr_images.contains(&id)
                && super::ocr::is_ocr_candidate(self.doc, &stream.dict)
            {
                self.ocr_images.push(id);
            }
            self.record_image_bbox();
            return Ok(());
        }

        if subtype != b"Form" {
            return Ok(());
        }

        if xobj_depth >= self.budget.max_xobject_depth {
            return Err(Error::NestingDepthExceeded {
                limit: self.budget.max_xobject_depth,
            });
        }
        if let Some(id) = obj_id
            && !self.visited_xobjects.insert(id)
        {
            return Ok(());
        }

        let form_bytes = decompress_stream_bounded(self.doc, stream, self.budget)?;
        let saved_gstate = self.gstate.clone();
        let saved_in_text = self.in_text;
        let saved_tm = self.tm;
        let saved_tlm = self.tlm;

        if let Some(mat_arr) = stream
            .dict
            .get(b"Matrix")
            .ok()
            .and_then(|o| resolve_obj(self.doc, o))
            .and_then(|o| o.as_array().ok())
            && let Some(form_mat) = pdf_array_to_matrix(self.doc, mat_arr)
        {
            self.gstate.ctm = form_mat.mul(self.gstate.ctm);
        }

        let mut child_chain: Vec<&'doc Dictionary> = Vec::with_capacity(resources_chain.len() + 1);
        let mut owned_fonts: Option<HashMap<Vec<u8>, Arc<PdfFont>>> = None;
        if let Some(form_res) = stream
            .dict
            .get(b"Resources")
            .ok()
            .and_then(|o| resolve_dict(self.doc, o))
        {
            child_chain.push(form_res);
            // Form's own fonts shadow parent fonts of the same name; avoid cloning
            // `parent_fonts` when the Form declares no local `/Font` entries.
            if form_res.has(b"Font") {
                let mut local_fonts = HashMap::new();
                resolve_resources_fonts(
                    self.doc,
                    form_res,
                    self.font_cache,
                    &mut local_fonts,
                    &mut self.budget.cmaps,
                )?;
                if !local_fonts.is_empty() {
                    let mut merged = parent_fonts.clone();
                    merged.extend(local_fonts);
                    owned_fonts = Some(merged);
                }
            }
        }
        child_chain.extend_from_slice(resources_chain);
        let effective_fonts = owned_fonts.as_ref().unwrap_or(parent_fonts);

        let res = self.interpret_stream(&form_bytes, &child_chain, effective_fonts, xobj_depth + 1);

        self.gstate = saved_gstate;
        self.in_text = saved_in_text;
        self.tm = saved_tm;
        self.tlm = saved_tlm;
        if let Some(id) = obj_id {
            self.visited_xobjects.remove(&id);
        }

        res
    }

    fn record_image_bbox(&mut self) {
        self.image_count = self.image_count.saturating_add(1);
        let c = self.gstate.ctm;
        let corners = [
            c.transform_point(0.0, 0.0),
            c.transform_point(1.0, 0.0),
            c.transform_point(1.0, 1.0),
            c.transform_point(0.0, 1.0),
        ];
        let mut min_x = f64::INFINITY;
        let mut max_x = f64::NEG_INFINITY;
        let mut min_y = f64::INFINITY;
        let mut max_y = f64::NEG_INFINITY;
        for (px, py) in corners {
            let (tx, ty) = self.geom.to_top_down(px, py);
            min_x = min_x.min(tx);
            max_x = max_x.max(tx);
            min_y = min_y.min(ty);
            max_y = max_y.max(ty);
        }
        let w = (max_x.min(self.geom.width) - min_x.max(0.0)).max(0.0);
        let h = (max_y.min(self.geom.height) - min_y.max(0.0)).max(0.0);
        self.image_area_sum += w * h;
    }

    fn flush_path(&mut self, stroke: bool, fill: bool, close: bool) {
        if close && let (Some((cx, cy)), Some((sx, sy))) = (self.cur_pt, self.subpath_start) {
            self.path_segs.push(PathSeg::Line(cx, cy, sx, sy));
        }

        let allow_stroke = stroke && !self.gstate.stroke_white;
        let allow_fill = fill && !self.gstate.fill_white;
        let total_vecs = self.h_lines.len() + self.v_lines.len();

        if (allow_stroke || allow_fill) && total_vecs < MAX_VECTORS_PER_PAGE {
            let segs = std::mem::take(&mut self.path_segs);
            for seg in segs {
                if self.h_lines.len() + self.v_lines.len() >= MAX_VECTORS_PER_PAGE {
                    break;
                }
                match seg {
                    PathSeg::Line(x0, y0, x1, y1) if allow_stroke => {
                        self.push_transformed_line(x0, y0, x1, y1);
                    }
                    PathSeg::Rect(x, y, w, h) => {
                        let (ax, ay) = self.gstate.ctm.transform_point(x, y);
                        let (bx, by) = self.gstate.ctm.transform_point(x + w, y + h);
                        let (tx0, ty0) = self.geom.to_top_down(ax, ay);
                        let (tx1, ty1) = self.geom.to_top_down(bx, by);
                        let (rx0, rx1) = (tx0.min(tx1), tx0.max(tx1));
                        let (ry0, ry1) = (ty0.min(ty1), ty0.max(ty1));
                        let rw = rx1 - rx0;
                        let rh = ry1 - ry0;

                        if allow_fill && rh <= MAX_RULE_THICKNESS_PT && rw >= MIN_RULE_LENGTH_PT {
                            let ym = (ry0 + ry1) * 0.5;
                            self.h_lines.push(RulingLine {
                                x0: rx0,
                                y0: ym,
                                x1: rx1,
                                y1: ym,
                            });
                        } else if allow_fill
                            && rw <= MAX_RULE_THICKNESS_PT
                            && rh >= MIN_RULE_LENGTH_PT
                        {
                            let xm = (rx0 + rx1) * 0.5;
                            self.v_lines.push(RulingLine {
                                x0: xm,
                                y0: ry0,
                                x1: xm,
                                y1: ry1,
                            });
                        } else if allow_stroke
                            && rw >= MIN_RULE_LENGTH_PT
                            && rh >= MIN_RULE_LENGTH_PT
                        {
                            // Stroked rectangle -> 4 border lines (skip full-page frame).
                            let is_page_frame =
                                rw > self.geom.width * 0.96 && rh > self.geom.height * 0.96;
                            if !is_page_frame {
                                self.h_lines.push(RulingLine {
                                    x0: rx0,
                                    y0: ry0,
                                    x1: rx1,
                                    y1: ry0,
                                });
                                self.h_lines.push(RulingLine {
                                    x0: rx0,
                                    y0: ry1,
                                    x1: rx1,
                                    y1: ry1,
                                });
                                self.v_lines.push(RulingLine {
                                    x0: rx0,
                                    y0: ry0,
                                    x1: rx0,
                                    y1: ry1,
                                });
                                self.v_lines.push(RulingLine {
                                    x0: rx1,
                                    y0: ry0,
                                    x1: rx1,
                                    y1: ry1,
                                });
                            }
                        }
                    }
                    PathSeg::Line(_, _, _, _) => {}
                }
            }
        } else {
            self.path_segs.clear();
        }

        self.cur_pt = None;
        self.subpath_start = None;
    }

    fn push_transformed_line(&mut self, x0: f64, y0: f64, x1: f64, y1: f64) {
        let (ax, ay) = self.gstate.ctm.transform_point(x0, y0);
        let (bx, by) = self.gstate.ctm.transform_point(x1, y1);
        let (tx0, ty0) = self.geom.to_top_down(ax, ay);
        let (tx1, ty1) = self.geom.to_top_down(bx, by);
        let dx = (tx1 - tx0).abs();
        let dy = (ty1 - ty0).abs();
        if dy <= 1.5 && dx >= MIN_RULE_LENGTH_PT {
            let ym = (ty0 + ty1) * 0.5;
            self.h_lines.push(RulingLine {
                x0: tx0.min(tx1),
                y0: ym,
                x1: tx0.max(tx1),
                y1: ym,
            });
        } else if dx <= 1.5 && dy >= MIN_RULE_LENGTH_PT {
            let xm = (tx0 + tx1) * 0.5;
            self.v_lines.push(RulingLine {
                x0: xm,
                y0: ty0.min(ty1),
                x1: xm,
                y1: ty0.max(ty1),
            });
        }
    }
}

// ---------------------------------------------------------------------------
// Bounded stream decompression (Flate, ASCIIHex, ASCII85, RunLength, LZW)
// ---------------------------------------------------------------------------

/// Decompress a PDF stream safely under `budget`'s unpacked byte cap.
///
/// # Errors
///
/// Returns [`Error::PdfLimitExceeded`] if decompressed output exceeds the byte budget.
pub(crate) fn decompress_stream_bounded(
    doc: &Document,
    stream: &Stream,
    budget: &mut ExtractionBudget<'_>,
) -> Result<Vec<u8>> {
    if !stream.is_compressed() {
        budget.charge_stream_bytes(stream.content.len())?;
        return Ok(stream.content.clone());
    }

    let filters = extract_filters(doc, &stream.dict);
    let parms_list = extract_decode_parms(doc, &stream.dict);
    if filters.is_empty() {
        budget.charge_stream_bytes(stream.content.len())?;
        return Ok(stream.content.clone());
    }

    let mut data: Cow<'_, [u8]> = Cow::Borrowed(stream.content.as_slice());
    for (idx, filter) in filters.iter().enumerate() {
        let remaining = budget
            .max_stream_bytes
            .saturating_sub(budget.unpacked_stream_bytes);
        let parms = parms_list.get(idx).copied().flatten();
        let next = match filter.as_slice() {
            b"FlateDecode" | b"Fl" => {
                let raw = decompress_flate_bounded(data.as_ref(), remaining)?;
                apply_predictor(raw, parms, remaining)?
            }
            b"ASCIIHexDecode" | b"AHx" => decode_ascii_hex(data.as_ref(), remaining)?,
            b"ASCII85Decode" | b"A85" => decode_ascii85(data.as_ref(), remaining)?,
            b"RunLengthDecode" | b"RL" => decode_run_length(data.as_ref(), remaining)?,
            b"LZWDecode" | b"LZW" => {
                // Delegate LZW to lopdf only when the single-filter stream is bounded.
                if filters.len() == 1 {
                    let dec = stream.decompressed_content().unwrap_or_default();
                    if dec.len() > remaining {
                        return Err(Error::PdfLimitExceeded(format!(
                            "decompressed stream size exceeds {}-byte limit",
                            budget.max_stream_bytes
                        )));
                    }
                    dec
                } else {
                    data.into_owned()
                }
            }
            _ => {
                // Unsupported image/stream filter for text content: return empty safely.
                return Ok(Vec::new());
            }
        };
        data = Cow::Owned(next);
    }

    let out = data.into_owned();
    budget.charge_stream_bytes(out.len())?;
    Ok(out)
}

fn extract_filters(doc: &Document, dict: &Dictionary) -> Vec<Vec<u8>> {
    let Some(obj) = dict.get(b"Filter").ok().and_then(|o| resolve_obj(doc, o)) else {
        return Vec::new();
    };
    match obj {
        Object::Name(n) => vec![n.clone()],
        Object::Array(arr) => arr
            .iter()
            .filter_map(|item| resolve_obj(doc, item)?.as_name().ok().map(<[u8]>::to_vec))
            .collect(),
        _ => Vec::new(),
    }
}

fn extract_decode_parms<'a>(
    doc: &'a Document,
    dict: &'a Dictionary,
) -> Vec<Option<&'a Dictionary>> {
    let Some(obj) = dict
        .get(b"DecodeParms")
        .ok()
        .and_then(|o| resolve_obj(doc, o))
    else {
        return Vec::new();
    };
    match obj {
        Object::Dictionary(d) => vec![Some(d)],
        Object::Array(arr) => arr
            .iter()
            .map(|item| resolve_obj(doc, item).and_then(|o| o.as_dict().ok()))
            .collect(),
        _ => Vec::new(),
    }
}

fn decompress_flate_bounded(input: &[u8], limit: usize) -> Result<Vec<u8>> {
    if input.is_empty() {
        return Ok(Vec::new());
    }
    let take_cap = u64::try_from(limit).unwrap_or(u64::MAX).saturating_add(1);

    let mut out = Vec::with_capacity(input.len().saturating_mul(2).min(64 * 1024));
    let res = ZlibDecoder::new(input).take(take_cap).read_to_end(&mut out);
    if out.len() > limit {
        return Err(Error::PdfLimitExceeded(format!(
            "flate stream exceeds {limit}-byte limit"
        )));
    }
    if res.is_ok() || !out.is_empty() {
        return Ok(out);
    }

    // Fallback: some PDF generators emit raw deflate streams without zlib header.
    out.clear();
    let _ = DeflateDecoder::new(input)
        .take(take_cap)
        .read_to_end(&mut out);
    if out.len() > limit {
        return Err(Error::PdfLimitExceeded(format!(
            "flate stream exceeds {limit}-byte limit"
        )));
    }
    Ok(out)
}

fn decode_ascii_hex(input: &[u8], limit: usize) -> Result<Vec<u8>> {
    let mut out = Vec::with_capacity((input.len() / 2).min(limit));
    let mut high: Option<u8> = None;
    for &b in input {
        if b == b'>' {
            break;
        }
        if b.is_ascii_whitespace() {
            continue;
        }
        let val = match b {
            b'0'..=b'9' => b - b'0',
            b'a'..=b'f' => b - b'a' + 10,
            b'A'..=b'F' => b - b'A' + 10,
            _ => continue,
        };
        if let Some(hi) = high.take() {
            if out.len() >= limit {
                return Err(Error::PdfLimitExceeded(format!(
                    "ASCIIHex stream exceeds {limit}-byte limit"
                )));
            }
            out.push((hi << 4) | val);
        } else {
            high = Some(val);
        }
    }
    if let Some(hi) = high
        && out.len() < limit
    {
        out.push(hi << 4);
    }
    Ok(out)
}

fn decode_ascii85(input: &[u8], limit: usize) -> Result<Vec<u8>> {
    let mut out = Vec::with_capacity(input.len().min(limit));
    let mut acc: u64 = 0;
    let mut count = 0usize;
    let mut i = 0usize;

    while i < input.len() {
        let b = input.get(i).copied().unwrap_or(b' ');
        i += 1;
        if b == b'~' && input.get(i) == Some(&b'>') {
            break;
        }
        if b.is_ascii_whitespace() {
            continue;
        }
        if b == b'z' && count == 0 {
            if out.len().saturating_add(4) > limit {
                return Err(Error::PdfLimitExceeded(format!(
                    "ASCII85 stream exceeds {limit}-byte limit"
                )));
            }
            out.extend_from_slice(&[0, 0, 0, 0]);
            continue;
        }
        if !(b'!'..=b'u').contains(&b) {
            break;
        }
        acc = acc.saturating_mul(85).saturating_add(u64::from(b - b'!'));
        count += 1;
        if count == 5 {
            if out.len().saturating_add(4) > limit {
                return Err(Error::PdfLimitExceeded(format!(
                    "ASCII85 stream exceeds {limit}-byte limit"
                )));
            }
            let word = u32::try_from(acc).unwrap_or(u32::MAX);
            out.extend_from_slice(&word.to_be_bytes());
            acc = 0;
            count = 0;
        }
    }
    if count >= 2 {
        for _ in count..5 {
            acc = acc.saturating_mul(85).saturating_add(84);
        }
        let word = u32::try_from(acc).unwrap_or(u32::MAX);
        let bytes = word.to_be_bytes();
        let take = count - 1;
        if out.len().saturating_add(take) > limit {
            return Err(Error::PdfLimitExceeded(format!(
                "ASCII85 stream exceeds {limit}-byte limit"
            )));
        }
        if let Some(slice) = bytes.get(..take) {
            out.extend_from_slice(slice);
        }
    }
    Ok(out)
}

fn decode_run_length(input: &[u8], limit: usize) -> Result<Vec<u8>> {
    let mut out = Vec::new();
    let mut i = 0usize;
    while i < input.len() {
        let len_byte = input.get(i).copied().unwrap_or(128);
        i += 1;
        if len_byte == 128 {
            break;
        } else if len_byte < 128 {
            let count = usize::from(len_byte) + 1;
            let end = i.saturating_add(count).min(input.len());
            let slice = input.get(i..end).unwrap_or(&[]);
            if out.len().saturating_add(slice.len()) > limit {
                return Err(Error::PdfLimitExceeded(format!(
                    "RunLength stream exceeds {limit}-byte limit"
                )));
            }
            out.extend_from_slice(slice);
            i = end;
        } else {
            let count = 257usize.saturating_sub(usize::from(len_byte));
            let val = input.get(i).copied().unwrap_or(0);
            i += 1;
            if out.len().saturating_add(count) > limit {
                return Err(Error::PdfLimitExceeded(format!(
                    "RunLength stream exceeds {limit}-byte limit"
                )));
            }
            out.resize(out.len() + count, val);
        }
    }
    Ok(out)
}

fn apply_predictor(data: Vec<u8>, parms: Option<&Dictionary>, limit: usize) -> Result<Vec<u8>> {
    let Some(dict) = parms else {
        return Ok(data);
    };
    let predictor = dict
        .get(b"Predictor")
        .ok()
        .and_then(|o| o.as_i64().ok())
        .unwrap_or(1);
    if !(10..=15).contains(&predictor) {
        return Ok(data);
    }

    let columns = dict
        .get(b"Columns")
        .ok()
        .and_then(|o| o.as_i64().ok())
        .and_then(|v| usize::try_from(v).ok())
        .unwrap_or(1)
        .max(1);
    let colors = dict
        .get(b"Colors")
        .ok()
        .and_then(|o| o.as_i64().ok())
        .and_then(|v| usize::try_from(v).ok())
        .unwrap_or(1)
        .max(1);
    let bpc = dict
        .get(b"BitsPerComponent")
        .ok()
        .and_then(|o| o.as_i64().ok())
        .and_then(|v| usize::try_from(v).ok())
        .unwrap_or(8)
        .max(1);

    let bpp = (colors.saturating_mul(bpc)).div_ceil(8).max(1);
    let row_len = (columns.saturating_mul(colors).saturating_mul(bpc)).div_ceil(8);
    let stride = row_len.saturating_add(1);
    if row_len == 0 || stride <= 1 {
        return Ok(data);
    }

    let mut out = Vec::with_capacity(data.len().min(limit));
    let mut prev_row = vec![0u8; row_len];
    let mut cur_row = vec![0u8; row_len];

    let mut offset = 0usize;
    while offset < data.len() {
        let filter_type = data.get(offset).copied().unwrap_or(0);
        offset += 1;
        let avail = data.len().saturating_sub(offset).min(row_len);
        if avail == 0 {
            break;
        }
        cur_row.fill(0);
        for i in 0..avail {
            let raw = data.get(offset + i).copied().unwrap_or(0);
            let left = if i >= bpp {
                cur_row.get(i - bpp).copied().unwrap_or(0)
            } else {
                0
            };
            let up = prev_row.get(i).copied().unwrap_or(0);
            let up_left = if i >= bpp {
                prev_row.get(i - bpp).copied().unwrap_or(0)
            } else {
                0
            };
            let decoded = match filter_type {
                0 => raw,
                1 => raw.wrapping_add(left),
                2 => raw.wrapping_add(up),
                3 => {
                    let avg = (u16::from(left) + u16::from(up)) / 2;
                    #[expect(
                        clippy::cast_possible_truncation,
                        reason = "average of two u8 values always fits in u8"
                    )]
                    let avg_u8 = avg as u8;
                    raw.wrapping_add(avg_u8)
                }
                4 => raw.wrapping_add(paeth_predictor(left, up, up_left)),
                _ => raw,
            };
            if let Some(slot) = cur_row.get_mut(i) {
                *slot = decoded;
            }
        }
        if out.len().saturating_add(avail) > limit {
            return Err(Error::PdfLimitExceeded(format!(
                "predicted stream exceeds {limit}-byte limit"
            )));
        }
        if let Some(slice) = cur_row.get(..avail) {
            out.extend_from_slice(slice);
        }
        prev_row.copy_from_slice(&cur_row);
        offset += avail;
    }

    Ok(out)
}

fn paeth_predictor(a: u8, b: u8, c: u8) -> u8 {
    let ia = i32::from(a);
    let ib = i32::from(b);
    let ic = i32::from(c);
    let p = ia + ib - ic;
    let pa = (p - ia).abs();
    let pb = (p - ib).abs();
    let pc = (p - ic).abs();
    if pa <= pb && pa <= pc {
        a
    } else if pb <= pc {
        b
    } else {
        c
    }
}

// ---------------------------------------------------------------------------
// Content stream lexer helpers (zero panic, zero slice indexing)
// ---------------------------------------------------------------------------

fn is_pdf_ws(b: u8) -> bool {
    matches!(b, 0x00 | b'\t' | b'\n' | 0x0C | b'\r' | b' ')
}

fn is_pdf_delim(b: u8) -> bool {
    matches!(
        b,
        b'(' | b')' | b'<' | b'>' | b'[' | b']' | b'{' | b'}' | b'/' | b'%'
    )
}

fn skip_ws_and_comments(data: &[u8], pos: &mut usize) {
    while let Some(&b) = data.get(*pos) {
        if is_pdf_ws(b) {
            *pos += 1;
        } else if b == b'%' {
            *pos += 1;
            while let Some(&c) = data.get(*pos) {
                *pos += 1;
                if c == b'\n' || c == b'\r' {
                    break;
                }
            }
        } else {
            break;
        }
    }
}

fn read_literal_string<'a>(data: &'a [u8], pos: &mut usize) -> Cow<'a, [u8]> {
    // Skip opening '('
    *pos = pos.saturating_add(1);
    let start = *pos;

    // Fast path: borrow directly from `data` when the string has no escapes or nested parens.
    let mut scan = start;
    while let Some(&b) = data.get(scan) {
        match b {
            b')' => {
                *pos = scan + 1;
                return Cow::Borrowed(data.get(start..scan).unwrap_or(&[]));
            }
            b'(' | b'\\' => break,
            _ => scan += 1,
        }
    }
    if scan >= data.len() {
        *pos = scan;
        return Cow::Borrowed(data.get(start..scan).unwrap_or(&[]));
    }

    let mut out = Vec::with_capacity(scan.saturating_sub(start).saturating_add(16));
    if let Some(prefix) = data.get(start..scan) {
        out.extend_from_slice(prefix);
    }
    *pos = scan;
    let mut depth = 1usize;

    while let Some(&b) = data.get(*pos) {
        *pos += 1;
        match b {
            b'(' => {
                depth += 1;
                out.push(b'(');
            }
            b')' => {
                depth -= 1;
                if depth == 0 {
                    break;
                }
                out.push(b')');
            }
            b'\\' => {
                let Some(&esc) = data.get(*pos) else {
                    break;
                };
                *pos += 1;
                match esc {
                    b'n' => out.push(b'\n'),
                    b'r' => out.push(b'\r'),
                    b't' => out.push(b'\t'),
                    b'b' => out.push(0x08),
                    b'f' => out.push(0x0C),
                    b'(' | b')' | b'\\' => out.push(esc),
                    b'\r' => {
                        if data.get(*pos) == Some(&b'\n') {
                            *pos += 1;
                        }
                    }
                    b'\n' => {}
                    b'0'..=b'7' => {
                        let mut val = u16::from(esc - b'0');
                        for _ in 0..2 {
                            if let Some(&oct) = data.get(*pos)
                                && (b'0'..=b'7').contains(&oct)
                            {
                                val = val * 8 + u16::from(oct - b'0');
                                *pos += 1;
                                continue;
                            }
                            break;
                        }
                        #[expect(
                            clippy::cast_possible_truncation,
                            reason = "PDF octal escapes wrap modulo 256 per ISO 32000-1"
                        )]
                        out.push(val as u8);
                    }
                    other => out.push(other),
                }
            }
            other => out.push(other),
        }
    }
    Cow::Owned(out)
}

fn read_hex_string(data: &[u8], pos: &mut usize) -> Vec<u8> {
    let mut out = Vec::new();
    // Skip opening '<'
    *pos = pos.saturating_add(1);
    let mut hi: Option<u8> = None;

    while let Some(&b) = data.get(*pos) {
        *pos += 1;
        if b == b'>' {
            break;
        }
        let nibble = match b {
            b'0'..=b'9' => b - b'0',
            b'a'..=b'f' => b - b'a' + 10,
            b'A'..=b'F' => b - b'A' + 10,
            _ => continue,
        };
        if let Some(h) = hi.take() {
            out.push((h << 4) | nibble);
        } else {
            hi = Some(nibble);
        }
    }
    if let Some(h) = hi {
        out.push(h << 4);
    }
    out
}

fn read_name<'a>(data: &'a [u8], pos: &mut usize) -> Cow<'a, [u8]> {
    // Skip leading '/'
    *pos = pos.saturating_add(1);
    let start = *pos;

    // Fast path: borrow directly from `data` when the name has no `#xx` escapes.
    let mut scan = start;
    while let Some(&b) = data.get(scan) {
        if is_pdf_ws(b) || is_pdf_delim(b) {
            *pos = scan;
            return Cow::Borrowed(data.get(start..scan).unwrap_or(&[]));
        }
        if b == b'#' {
            break;
        }
        scan += 1;
    }
    if scan >= data.len() {
        *pos = scan;
        return Cow::Borrowed(data.get(start..scan).unwrap_or(&[]));
    }

    let mut out = Vec::with_capacity(scan.saturating_sub(start).saturating_add(8));
    if let Some(prefix) = data.get(start..scan) {
        out.extend_from_slice(prefix);
    }
    *pos = scan;
    while let Some(&b) = data.get(*pos) {
        if is_pdf_ws(b) || is_pdf_delim(b) {
            break;
        }
        if b == b'#'
            && let (Some(&h1), Some(&h2)) = (data.get(*pos + 1), data.get(*pos + 2))
            && let (Some(n1), Some(n2)) = (hex_nibble(h1), hex_nibble(h2))
        {
            out.push((n1 << 4) | n2);
            *pos += 3;
            continue;
        }
        out.push(b);
        *pos += 1;
    }
    Cow::Owned(out)
}

fn hex_nibble(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

/// Exact powers of ten for the [`read_number`] fast path.
const EXACT_POW10: [f64; 16] = [
    1e0, 1e1, 1e2, 1e3, 1e4, 1e5, 1e6, 1e7, 1e8, 1e9, 1e10, 1e11, 1e12, 1e13, 1e14, 1e15,
];

/// Most digits the fast path accumulates: `10^15 < 2^53`, so the mantissa is exact.
const FAST_PATH_MAX_DIGITS: usize = EXACT_POW10.len() - 1;

fn read_number(data: &[u8], pos: &mut usize) -> Option<f64> {
    let start = *pos;
    let mut i = start;
    let negative = match data.get(i) {
        Some(b'-') => {
            i += 1;
            true
        }
        Some(b'+') => {
            i += 1;
            false
        }
        _ => false,
    };
    let mut has_dot = false;
    let mut mantissa: u64 = 0;
    let mut digits = 0usize;
    let mut frac_digits = 0usize;
    while let Some(&b) = data.get(i) {
        if b.is_ascii_digit() {
            digits += 1;
            if digits <= FAST_PATH_MAX_DIGITS {
                mantissa = mantissa * 10 + u64::from(b - b'0');
            }
            if has_dot {
                frac_digits += 1;
            }
            i += 1;
        } else if b == b'.' && !has_dot {
            has_dot = true;
            i += 1;
        } else {
            break;
        }
    }
    if digits == 0 {
        return None;
    }
    // Ensure token ends at whitespace or delimiter.
    if let Some(&next) = data.get(i)
        && !is_pdf_ws(next)
        && !is_pdf_delim(next)
    {
        return None;
    }
    // Clinger's fast path: an exact integer mantissa below 2^53 divided by an
    // exact power of ten is correctly rounded, so it equals `str::parse::<f64>`.
    let fast = if digits <= FAST_PATH_MAX_DIGITS {
        EXACT_POW10.get(frac_digits).map(|&scale| {
            // Exact: the mantissa is below 10^15 < 2^53.
            let value = mantissa as f64 / scale;
            if negative { -value } else { value }
        })
    } else {
        None
    };
    let val = match fast {
        Some(v) => v,
        None => {
            let slice = data.get(start..i)?;
            std::str::from_utf8(slice).ok()?.parse::<f64>().ok()?
        }
    };
    *pos = i;
    Some(val)
}

fn read_bareword<'a>(data: &'a [u8], pos: &mut usize) -> &'a [u8] {
    let start = *pos;
    while let Some(&b) = data.get(*pos) {
        if is_pdf_ws(b) || is_pdf_delim(b) {
            break;
        }
        *pos += 1;
    }
    data.get(start..*pos).unwrap_or(&[])
}

fn read_array_into<'a>(data: &'a [u8], pos: &mut usize, items: &mut Vec<Operand<'a>>) {
    // Skip opening '['
    *pos = pos.saturating_add(1);
    let mut depth_guard = 0usize;

    while *pos < data.len() {
        skip_ws_and_comments(data, pos);
        let Some(&b) = data.get(*pos) else {
            break;
        };
        if b == b']' {
            *pos += 1;
            break;
        }
        depth_guard += 1;
        if depth_guard > 100_000 {
            break;
        }
        match b {
            b'(' => items.push(Operand::Str(read_literal_string(data, pos))),
            b'<' => {
                if data.get(*pos + 1) == Some(&b'<') {
                    skip_inline_dict(data, pos);
                } else {
                    items.push(Operand::Str(Cow::Owned(read_hex_string(data, pos))));
                }
            }
            b'/' => items.push(Operand::Name(read_name(data, pos))),
            b'[' => {
                // Nested array (rare in content streams): skip safely.
                skip_nested_array(data, pos);
            }
            b'0'..=b'9' | b'+' | b'-' | b'.' => {
                if let Some(num) = read_number(data, pos) {
                    items.push(Operand::Number(num));
                } else {
                    let _ = read_bareword(data, pos);
                }
            }
            _ => {
                let tok = read_bareword(data, pos);
                if tok.is_empty() {
                    *pos += 1;
                }
            }
        }
    }
}

fn skip_nested_array(data: &[u8], pos: &mut usize) {
    *pos = pos.saturating_add(1);
    let mut depth = 1usize;
    while *pos < data.len() && depth > 0 {
        skip_ws_and_comments(data, pos);
        let Some(&b) = data.get(*pos) else {
            break;
        };
        match b {
            b'[' => {
                depth += 1;
                *pos += 1;
            }
            b']' => {
                depth -= 1;
                *pos += 1;
            }
            b'(' => {
                let _ = read_literal_string(data, pos);
            }
            b'<' => {
                let _ = read_hex_string(data, pos);
            }
            _ => {
                *pos += 1;
            }
        }
    }
}

fn skip_inline_dict(data: &[u8], pos: &mut usize) {
    *pos = pos.saturating_add(2);
    let mut depth = 1usize;
    while *pos < data.len() && depth > 0 {
        let Some(&b) = data.get(*pos) else {
            break;
        };
        if b == b'<' && data.get(*pos + 1) == Some(&b'<') {
            depth += 1;
            *pos += 2;
        } else if b == b'>' && data.get(*pos + 1) == Some(&b'>') {
            depth -= 1;
            *pos += 2;
        } else if b == b'(' {
            let _ = read_literal_string(data, pos);
        } else {
            *pos += 1;
        }
    }
}

fn skip_inline_image(data: &[u8], pos: &mut usize) {
    // Advance past `ID` token.
    while *pos < data.len() {
        skip_ws_and_comments(data, pos);
        let Some(&b) = data.get(*pos) else {
            return;
        };
        if b == b'(' {
            let _ = read_literal_string(data, pos);
        } else if b == b'<' {
            let _ = read_hex_string(data, pos);
        } else {
            let word = read_bareword(data, pos);
            if word == b"ID" {
                break;
            }
            if word.is_empty() {
                *pos += 1;
            }
        }
    }
    // Skip single whitespace byte following `ID`, then scan for whitespace + `EI` + whitespace/EOF.
    if *pos < data.len() {
        *pos += 1;
    }
    while *pos + 2 <= data.len() {
        if data.get(*pos) == Some(&b'E') && data.get(*pos + 1) == Some(&b'I') {
            let prev_ok = *pos == 0 || data.get(*pos - 1).copied().is_some_and(is_pdf_ws);
            let next_ok = data
                .get(*pos + 2)
                .copied()
                .is_none_or(|c| is_pdf_ws(c) || is_pdf_delim(c));
            if prev_ok && next_ok {
                *pos += 2;
                return;
            }
        }
        *pos += 1;
    }
    *pos = data.len();
}

fn last_f64(operands: &[Operand<'_>], rev_idx: usize) -> Option<f64> {
    let idx = operands.len().checked_sub(rev_idx + 1)?;
    operands.get(idx)?.as_f64()
}

fn operands_to_matrix(operands: &[Operand<'_>]) -> Option<Matrix> {
    if operands.len() < 6 {
        return None;
    }
    Some(Matrix {
        a: last_f64(operands, 5)?,
        b: last_f64(operands, 4)?,
        c: last_f64(operands, 3)?,
        d: last_f64(operands, 2)?,
        e: last_f64(operands, 1)?,
        f: last_f64(operands, 0)?,
    })
}

fn pdf_array_to_matrix(doc: &Document, arr: &[Object]) -> Option<Matrix> {
    if arr.len() < 6 {
        return None;
    }
    let vals: Vec<f64> = arr
        .iter()
        .take(6)
        .filter_map(|o| resolve_obj(doc, o).and_then(obj_as_f64))
        .collect();
    if vals.len() < 6 {
        return None;
    }
    Some(Matrix {
        a: vals.first().copied()?,
        b: vals.get(1).copied()?,
        c: vals.get(2).copied()?,
        d: vals.get(3).copied()?,
        e: vals.get(4).copied()?,
        f: vals.get(5).copied()?,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn read_number_respects_token_boundaries() {
        for input in ["", "-", "+.", ".", "1.2.3", "1e3", "2cm", "3é"] {
            let mut pos = 0;
            assert_eq!(read_number(input.as_bytes(), &mut pos), None);
            assert_eq!(pos, 0);
        }
        for tail in ["", "/", "]", "\n", "%comment"] {
            let token = format!("q -.25{tail}");
            let mut pos = 2;
            assert_eq!(read_number(token.as_bytes(), &mut pos), Some(-0.25));
            assert_eq!(pos, 6);
        }
    }

    #[test]
    fn read_number_matches_std_parse_bit_for_bit() {
        let mut cases: Vec<String> = [
            "0",
            "-0",
            "+0",
            "0.",
            ".5",
            "-.5",
            "+.25",
            "5.",
            "-0.0",
            "1",
            "-1",
            "612",
            "792",
            "0.1",
            "0.2",
            "0.3",
            "1.1",
            "-12.75",
            "3.14159",
            "0.000001",
            "123456789012345",
            "1234567890123456",
            "12345678901234567890",
            "0.1234567890123456789",
            "9007199254740993",
            "-999999999999999.9",
            "00000000000000001.5",
            "1e5",
        ]
        .iter()
        .map(|s| (*s).to_string())
        .collect();
        // Deterministic spread of mantissas and decimal positions.
        let mut seed: u64 = 0x9E37_79B9_7F4A_7C15;
        for _ in 0..20_000 {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            let digits = format!(
                "{}",
                seed % 10_u64.pow(u32::try_from(seed % 19).unwrap() + 1)
            );
            let dot = usize::try_from(seed >> 40).unwrap() % (digits.len() + 1);
            let sign = ["", "-", "+"][usize::try_from(seed >> 60).unwrap() % 3];
            cases.push(format!("{sign}{}.{}", &digits[..dot], &digits[dot..]));
        }
        for case in &cases {
            let bytes = format!("{case} ");
            let mut pos = 0;
            let got = read_number(bytes.as_bytes(), &mut pos);
            let want = case.parse::<f64>().ok().filter(|_| {
                case.bytes()
                    .all(|b| b.is_ascii_digit() || b"+-.".contains(&b))
            });
            assert_eq!(
                got.map(f64::to_bits),
                want.map(f64::to_bits),
                "case {case:?}"
            );
            if got.is_some() {
                assert_eq!(pos, case.len(), "case {case:?}");
            }
        }
    }

    #[test]
    fn literal_and_hex_string_lexer_handles_escapes_and_nested_parens() {
        let mut pos = 0;
        let lit = read_literal_string(br"(Hello (World)\n\101)", &mut pos);
        assert_eq!(lit.as_ref(), b"Hello (World)\nA");

        let mut hpos = 0;
        let hex = read_hex_string(b"<48656C6C6F>", &mut hpos);
        assert_eq!(hex, b"Hello");
    }

    #[test]
    fn ascii85_and_asciihex_decoders_work() {
        assert_eq!(decode_ascii_hex(b"4869>", 64).unwrap(), b"Hi");
        assert_eq!(
            decode_ascii85(b"87cURD]j7BEbo80~>", 64).unwrap(),
            b"Hello world!"
        );
        assert_eq!(decode_ascii85(b"z~>", 64).unwrap(), &[0, 0, 0, 0]);
    }

    #[test]
    fn page_geometry_transforms_rotations_to_top_down() {
        let g0 = PageGeometry::new(0.0, 0.0, 612.0, 792.0, 0);
        assert_eq!(g0.to_top_down(72.0, 720.0), (72.0, 72.0));

        let g90 = PageGeometry::new(0.0, 0.0, 612.0, 792.0, 90);
        assert_eq!(g90.width, 792.0);
        assert_eq!(g90.height, 612.0);
        assert_eq!(g90.to_top_down(0.0, 0.0), (0.0, 0.0));
    }
}
