//! Lazy on-demand PDF cross-reference and object loader.
//!
//! `lopdf::Document::load_mem` eagerly parses every indirect object and copies every
//! stream in a PDF file (including thousands of graphic transparency groups, embedded
//! raster images, link annotations, and font binary outlines). For complex real-world
//! PDFs like arXiv papers (e.g. *Attention Is All You Need* with 5,957 objects and
//! 2,555 tiny graphic Form XObjects), eager loading dominates conversion latency.
//!
//! This module parses only the cross-reference table/stream and trailer, then loads
//! strictly the objects reachable from `/Root -> /Pages` (page dictionaries, `/Contents`,
//! `/Resources` fonts, `/ToUnicode` CMaps, and text-bearing Form XObjects) into a
//! standard [`lopdf::Document`]. If a document is encrypted, uses an unusual xref
//! structure, or fails lazy parsing for any reason, [`try_load_reachable`] returns
//! `None` so the caller falls back cleanly to [`lopdf::Document::load_mem`].

use std::collections::{HashMap, HashSet};
use std::io::Read as _;

use flate2::read::{DeflateDecoder, ZlibDecoder};
use lopdf::{Dictionary, Document, Object, ObjectId, Stream, StringFormat};

/// Maximum `/Prev` or `/XRefStm` hops followed when parsing incremental xref chains.
const MAX_XREF_CHAIN_HOPS: usize = 32;
/// Maximum recursion depth when parsing a single PDF object (nested arrays/dicts).
const MAX_OBJ_PARSE_DEPTH: usize = 48;
/// Maximum decompressed size of an `/XRef` or `/ObjStm` stream (16 MiB).
const MAX_META_STREAM_BYTES: usize = 16 * 1024 * 1024;
/// Maximum decompressed bytes read from an `/ObjStm` object count sanity cap.
const MAX_OBJSTM_OBJECTS: usize = 100_000;

#[derive(Debug, Clone, Copy)]
enum XrefLoc {
    Normal(usize),
    Compressed { stm_num: u32 },
}

struct LazyLoader<'a> {
    bytes: &'a [u8],
    xref: HashMap<u32, XrefLoc>,
    objstm_cache: HashMap<u32, HashMap<u32, Object>>,
    doc: Document,
    loaded: HashSet<ObjectId>,
    traversed_resources: HashSet<ObjectId>,
    traversed_fonts: HashSet<ObjectId>,
    keep_image_bytes: bool,
}

/// Attempt to lazily load only the page/text/font/table-relevant objects from `bytes`
/// into a [`lopdf::Document`].
///
/// Returns `None` on encrypted PDFs or non-standard xref layouts so the caller can
/// fall back to [`lopdf::Document::load_mem`].
pub(crate) fn try_load_reachable(
    bytes: &[u8],
    max_depth: u32,
    keep_image_bytes: bool,
) -> Option<Document> {
    let pdf_offset = find_pdf_header_offset(bytes)?;
    let slice = bytes.get(pdf_offset..)?;

    let startxref = find_startxref(slice)?;
    let (xref, trailer) = parse_xref_chain(slice, startxref)?;

    // Delegate encrypted documents to lopdf's full decrypt path.
    if trailer.has(b"Encrypt") {
        return None;
    }

    let root_id = trailer.get(b"Root").ok()?.as_reference().ok()?;
    let mut doc = Document::new();
    doc.version = parse_pdf_version(slice).unwrap_or_else(|| "1.4".to_string());
    doc.trailer = trailer;

    let mut loader = LazyLoader {
        bytes: slice,
        xref,
        objstm_cache: HashMap::new(),
        doc,
        loaded: HashSet::new(),
        traversed_resources: HashSet::new(),
        traversed_fonts: HashSet::new(),
        keep_image_bytes,
    };

    // Load optional /Info dict for metadata helpers.
    if let Ok(info_id) = loader
        .doc
        .trailer
        .get(b"Info")
        .and_then(Object::as_reference)
    {
        let _ = loader.load_object(info_id, true);
    }

    // Load Catalog -> Pages tree -> Page contents, fonts, and relevant XObjects.
    loader.load_object(root_id, true)?;
    let pages_id = loader
        .doc
        .objects
        .get(&root_id)
        .and_then(|o| o.as_dict().ok())
        .and_then(|d| d.get(b"Pages").ok())
        .and_then(|o| o.as_reference().ok())?;

    let mut active_pages = HashSet::new();
    loader.load_pages_tree(pages_id, 0, max_depth, &mut active_pages)?;

    Some(loader.doc)
}

impl LazyLoader<'_> {
    fn load_object(&mut self, id: ObjectId, keep_stream_bytes: bool) -> Option<()> {
        if !self.loaded.insert(id) {
            return Some(());
        }
        let loc = *self.xref.get(&id.0)?;
        let obj = match loc {
            XrefLoc::Normal(off) => self.parse_indirect_at(off, keep_stream_bytes)?,
            XrefLoc::Compressed { stm_num } => self.load_from_objstm(stm_num, id.0)?,
        };
        self.doc.objects.insert(id, obj);
        Some(())
    }

    /// Return a copy of one object from an object stream.
    ///
    /// The cached object stays in place because the same object may be needed
    /// again, for example as the indirect `/Length` of a later stream.
    fn load_from_objstm(&mut self, stm_num: u32, target_num: u32) -> Option<Object> {
        if !self.objstm_cache.contains_key(&stm_num) {
            let Some(&XrefLoc::Normal(off)) = self.xref.get(&stm_num) else {
                return None;
            };
            let stm_obj = self.parse_indirect_at(off, true)?;
            let Ok(stream) = stm_obj.as_stream() else {
                return None;
            };
            let n = stream
                .dict
                .get(b"N")
                .ok()
                .and_then(|o| o.as_i64().ok())
                .and_then(|v| usize::try_from(v).ok())?;
            let first = stream
                .dict
                .get(b"First")
                .ok()
                .and_then(|o| o.as_i64().ok())
                .and_then(|v| usize::try_from(v).ok())?;
            if n > MAX_OBJSTM_OBJECTS {
                return None;
            }
            let data = decompress_meta_stream(stream)?;
            let mut map = HashMap::with_capacity(n);
            let mut pos = 0usize;
            let mut pairs: Vec<(u32, usize)> = Vec::with_capacity(n);
            for _ in 0..n {
                skip_ws(data.as_slice(), &mut pos);
                let obj_num = parse_uint_token(&data, &mut pos)?;
                skip_ws(data.as_slice(), &mut pos);
                let rel_off = parse_uint_token(&data, &mut pos)?;
                pairs.push((u32::try_from(obj_num).ok()?, rel_off));
            }
            for (obj_num, rel_off) in pairs {
                let start = first.saturating_add(rel_off);
                if start < data.len() {
                    let mut obj_pos = start;
                    if let Some(obj) = parse_object(&data, &mut obj_pos, 0) {
                        map.insert(obj_num, obj);
                    }
                }
            }
            self.objstm_cache.insert(stm_num, map);
        }
        self.objstm_cache
            .get(&stm_num)
            .and_then(|m| m.get(&target_num))
            .cloned()
    }

    fn parse_indirect_at(&mut self, offset: usize, keep_stream_bytes: bool) -> Option<Object> {
        let mut pos = offset;
        skip_ws(self.bytes, &mut pos);
        let _num = parse_uint_token(self.bytes, &mut pos)?;
        skip_ws(self.bytes, &mut pos);
        let _gen = parse_uint_token(self.bytes, &mut pos)?;
        skip_ws(self.bytes, &mut pos);
        if self.bytes.get(pos..pos + 3) != Some(b"obj") {
            return None;
        }
        pos += 3;
        skip_ws(self.bytes, &mut pos);
        let obj = parse_object(self.bytes, &mut pos, 0)?;
        skip_ws(self.bytes, &mut pos);

        if let Object::Dictionary(dict) = obj {
            if self.bytes.get(pos..pos + 6) == Some(b"stream") {
                pos += 6;
                if self.bytes.get(pos) == Some(&b'\r') {
                    pos += 1;
                }
                if self.bytes.get(pos) == Some(&b'\n') {
                    pos += 1;
                }
                let is_image =
                    dict.get(b"Subtype").ok().and_then(|o| o.as_name().ok()) == Some(b"Image");
                if !keep_stream_bytes || (is_image && !self.keep_image_bytes) {
                    return Some(Object::Stream(Stream::new(dict, Vec::new())));
                }
                let stream_len = self.resolve_stream_length(&dict)?;
                let end = pos.checked_add(stream_len)?;
                let content = self.bytes.get(pos..end)?.to_vec();
                return Some(Object::Stream(Stream::new(dict, content)));
            }
            return Some(Object::Dictionary(dict));
        }

        Some(obj)
    }

    fn resolve_stream_length(&mut self, dict: &Dictionary) -> Option<usize> {
        match dict.get(b"Length").ok()? {
            Object::Integer(n) => usize::try_from(*n).ok(),
            Object::Reference(len_id) => {
                let id = *len_id;
                let loc = *self.xref.get(&id.0)?;
                let obj = match loc {
                    XrefLoc::Normal(off) => self.parse_indirect_at(off, false)?,
                    XrefLoc::Compressed { stm_num } => self.load_from_objstm(stm_num, id.0)?,
                };
                obj.as_i64().ok().and_then(|v| usize::try_from(v).ok())
            }
            _ => None,
        }
    }

    fn load_pages_tree(
        &mut self,
        node_id: ObjectId,
        depth: u32,
        max_depth: u32,
        active: &mut HashSet<ObjectId>,
    ) -> Option<()> {
        if depth > max_depth || !active.insert(node_id) {
            // Let the main page walker produce the exact NestingDepthExceeded / cyclic error.
            return None;
        }
        self.load_object(node_id, true)?;

        let dict_clone = self
            .doc
            .objects
            .get(&node_id)
            .and_then(|o| o.as_dict().ok())
            .cloned()?;

        // Load inherited page boxes / resources if stored indirectly on this node.
        for key in [b"MediaBox".as_slice(), b"CropBox".as_slice()] {
            if let Ok(Object::Reference(box_id)) = dict_clone.get(key) {
                let _ = self.load_object(*box_id, false);
            }
        }
        if let Ok(res_obj) = dict_clone.get(b"Resources") {
            self.load_resources_obj(res_obj, 0, max_depth);
        }

        let node_type = dict_clone
            .get(b"Type")
            .ok()
            .and_then(|o| o.as_name().ok())
            .unwrap_or(b"");

        if node_type == b"Page" {
            if let Ok(contents_obj) = dict_clone.get(b"Contents") {
                self.load_contents_obj(contents_obj);
            }
        } else if let Ok(kids_obj) = dict_clone.get(b"Kids") {
            let kids_arr = match kids_obj {
                Object::Array(a) => Some(a.clone()),
                Object::Reference(arr_id) => {
                    self.load_object(*arr_id, false)?;
                    self.doc
                        .objects
                        .get(arr_id)
                        .and_then(|o| o.as_array().ok())
                        .cloned()
                }
                _ => None,
            };
            if let Some(kids) = kids_arr {
                for kid in kids {
                    if let Ok(kid_id) = kid.as_reference() {
                        self.load_pages_tree(kid_id, depth + 1, max_depth, active)?;
                    }
                }
            }
        }

        active.remove(&node_id);
        Some(())
    }

    fn load_contents_obj(&mut self, obj: &Object) {
        match obj {
            Object::Reference(id) => {
                if self.load_object(*id, true).is_some()
                    && let Some(Object::Array(arr)) = self.doc.objects.get(id).cloned()
                {
                    for item in arr {
                        if let Ok(sid) = item.as_reference() {
                            let _ = self.load_object(sid, true);
                        }
                    }
                }
            }
            Object::Array(arr) => {
                for item in arr {
                    if let Ok(sid) = item.as_reference() {
                        let _ = self.load_object(sid, true);
                    }
                }
            }
            _ => {}
        }
    }

    fn load_resources_obj(&mut self, obj: &Object, xobj_depth: u32, max_depth: u32) {
        let res_dict = match obj {
            Object::Dictionary(d) => Some(d.clone()),
            Object::Reference(id) => {
                if !self.traversed_resources.insert(*id) {
                    return;
                }
                if self.load_object(*id, false).is_none() {
                    return;
                }
                self.doc
                    .objects
                    .get(id)
                    .and_then(|o| o.as_dict().ok())
                    .cloned()
            }
            _ => None,
        };
        let Some(res) = res_dict else {
            return;
        };

        // Load /Font dictionary entries.
        if let Ok(font_obj) = res.get(b"Font") {
            let font_map = match font_obj {
                Object::Dictionary(d) => Some(d.clone()),
                Object::Reference(id) => {
                    let _ = self.load_object(*id, false);
                    self.doc
                        .objects
                        .get(id)
                        .and_then(|o| o.as_dict().ok())
                        .cloned()
                }
                _ => None,
            };
            if let Some(fmap) = font_map {
                for (_, fval) in fmap.iter() {
                    self.load_font_obj(fval);
                }
            }
        }

        // Load /XObject entries (Images: metadata only unless OCR enabled; Forms: skip pure
        // graphic transparency groups that declare explicit Resources with no Font or XObject!).
        if xobj_depth <= max_depth
            && let Ok(xobj_obj) = res.get(b"XObject")
        {
            let xmap = match xobj_obj {
                Object::Dictionary(d) => Some(d.clone()),
                Object::Reference(id) => {
                    let _ = self.load_object(*id, false);
                    self.doc
                        .objects
                        .get(id)
                        .and_then(|o| o.as_dict().ok())
                        .cloned()
                }
                _ => None,
            };
            if let Some(xm) = xmap {
                for (_, xval) in xm.iter() {
                    self.load_xobject_entry(xval, xobj_depth, max_depth);
                }
            }
        }
    }

    fn load_font_obj(&mut self, obj: &Object) {
        let fdict = match obj {
            Object::Dictionary(d) => Some(d.clone()),
            Object::Reference(id) => {
                if !self.traversed_fonts.insert(*id) {
                    return;
                }
                let _ = self.load_object(*id, false);
                self.doc
                    .objects
                    .get(id)
                    .and_then(|o| o.as_dict().ok())
                    .cloned()
            }
            _ => None,
        };
        let Some(fd) = fdict else {
            return;
        };

        let has_tounicode = if let Ok(Object::Reference(tu_id)) = fd.get(b"ToUnicode") {
            self.load_object(*tu_id, true).is_some()
        } else {
            fd.has(b"ToUnicode")
        };

        let mut needs_type1_fontfile = !has_tounicode;
        if let Ok(enc_obj) = fd.get(b"Encoding") {
            match enc_obj {
                Object::Name(_) => {
                    needs_type1_fontfile = false;
                }
                Object::Reference(eid) => {
                    if self.load_object(*eid, false).is_some() {
                        if let Some(ed) = self.doc.objects.get(eid).and_then(|o| o.as_dict().ok()) {
                            if ed.has(b"BaseEncoding") {
                                needs_type1_fontfile = false;
                            }
                            if let Ok(Object::Reference(did)) = ed.get(b"Differences") {
                                let _ = self.load_object(*did, false);
                            }
                        } else if self
                            .doc
                            .objects
                            .get(eid)
                            .and_then(|o| o.as_name().ok())
                            .is_some()
                        {
                            needs_type1_fontfile = false;
                        }
                    }
                }
                Object::Dictionary(ed) => {
                    if ed.has(b"BaseEncoding") {
                        needs_type1_fontfile = false;
                    }
                    if let Ok(Object::Reference(did)) = ed.get(b"Differences") {
                        let _ = self.load_object(*did, false);
                    }
                }
                _ => {}
            }
        }

        if let Ok(Object::Reference(wid)) = fd.get(b"Widths") {
            let _ = self.load_object(*wid, false);
        }

        if let Ok(Object::Reference(fd_id)) = fd.get(b"FontDescriptor")
            && self.load_object(*fd_id, false).is_some()
            && needs_type1_fontfile
            && let Some(Object::Reference(ff_id)) = self
                .doc
                .objects
                .get(fd_id)
                .and_then(|o| o.as_dict().ok())
                .and_then(|d| d.get(b"FontFile").ok())
                .cloned()
        {
            let _ = self.load_object(ff_id, true);
        }

        // Composite Type0 -> DescendantFonts -> CIDFont (/W, /DW, /FontDescriptor).
        if let Ok(desc_obj) = fd.get(b"DescendantFonts") {
            let desc_arr = match desc_obj {
                Object::Array(a) => Some(a.clone()),
                Object::Reference(aid) => {
                    let _ = self.load_object(*aid, false);
                    self.doc
                        .objects
                        .get(aid)
                        .and_then(|o| o.as_array().ok())
                        .cloned()
                }
                _ => None,
            };
            if let Some(arr) = desc_arr {
                for item in arr {
                    if let Ok(cid_id) = item.as_reference()
                        && self.load_object(cid_id, false).is_some()
                        && let Some(cid_dict) = self
                            .doc
                            .objects
                            .get(&cid_id)
                            .and_then(|o| o.as_dict().ok())
                            .cloned()
                    {
                        if let Ok(Object::Reference(wid)) = cid_dict.get(b"W") {
                            let _ = self.load_object(*wid, false);
                        }
                        if let Ok(Object::Reference(fd_id)) = cid_dict.get(b"FontDescriptor") {
                            let _ = self.load_object(*fd_id, false);
                        }
                    }
                }
            }
        }
    }

    fn load_xobject_entry(&mut self, obj: &Object, xobj_depth: u32, max_depth: u32) {
        let Ok(xid) = obj.as_reference() else {
            return;
        };
        if self.loaded.contains(&xid) {
            return;
        }
        // Peek at dictionary header without copying stream payload first when possible.
        let Some(&loc) = self.xref.get(&xid.0) else {
            return;
        };
        if let XrefLoc::Normal(off) = loc
            && is_non_text_graphic_form(self.bytes, off)
        {
            // Pure graphic/transparency Form XObject (like 2,555 attention heatmap rects):
            // skip completely without loading its stream or /Group objects!
            return;
        }
        if self.load_object(xid, true).is_none() {
            return;
        }
        let Some(stream_dict) = self
            .doc
            .objects
            .get(&xid)
            .and_then(|o| o.as_stream().ok())
            .map(|s| s.dict.clone())
        else {
            return;
        };
        let is_form = stream_dict
            .get(b"Subtype")
            .ok()
            .and_then(|o| o.as_name().ok())
            == Some(b"Form");
        if is_form && let Ok(res_obj) = stream_dict.get(b"Resources") {
            self.load_resources_obj(res_obj, xobj_depth + 1, max_depth);
        }
    }
}

/// Fast O(1) header check identifying tiny pure-graphic Form XObjects (such as PDF
/// transparency-group vector patches) that declare an inline `/Resources` dictionary
/// containing neither `/Font` nor `/XObject` and no text operators.
fn is_non_text_graphic_form(bytes: &[u8], offset: usize) -> bool {
    let window = bytes
        .get(offset..offset.saturating_add(512).min(bytes.len()))
        .unwrap_or(&[]);
    if find_subslice(window, b"/Subtype").is_none() || find_subslice(window, b"/Form").is_none() {
        return false;
    }
    // Only skip when /Resources is an inline dict (<< ... >>) right in this object header
    // and clearly contains only ExtGState / ColorSpace / Pattern without /Font or /XObject,
    // AND /Filter is absent and the short uncompressed stream has no `BT` operator.
    let Some(res_pos) = find_subslice(window, b"/Resources") else {
        return false;
    };
    let after_res = window.get(res_pos + 10..).unwrap_or(&[]);
    let trimmed = trim_leading_ws(after_res);
    if !trimmed.starts_with(b"<<") {
        return false;
    }
    if find_subslice(window, b"/Font").is_some()
        || find_subslice(window, b"/XObject").is_some()
        || find_subslice(window, b"/Filter").is_some()
    {
        return false;
    }
    // Check uncompressed body inside the same 512-byte window: if we see `endstream` and no `BT`,
    // this Form XObject draws zero text and zero nested XObjects.
    if let Some(stm_pos) = find_subslice(window, b"stream") {
        let after_stm = window.get(stm_pos + 6..).unwrap_or(&[]);
        if let Some(end_pos) = find_subslice(after_stm, b"endstream") {
            let body = after_stm.get(..end_pos).unwrap_or(&[]);
            if find_subslice(body, b"BT").is_none()
                && find_subslice(body, b"Do").is_none()
                && find_subslice(body, b" S").is_none()
                && find_subslice(body, b"\nS").is_none()
            {
                return true;
            }
        }
    }
    false
}

// ---------------------------------------------------------------------------
// XRef table & XRef stream parsing
// ---------------------------------------------------------------------------

fn find_pdf_header_offset(bytes: &[u8]) -> Option<usize> {
    find_subslice(crate::detect::pdf_header_window(bytes), b"%PDF-")
}

fn parse_pdf_version(bytes: &[u8]) -> Option<String> {
    let rest = bytes.strip_prefix(b"%PDF-")?;
    let end = rest
        .iter()
        .position(|&b| b == b'\r' || b == b'\n' || b == b' ')
        .unwrap_or(rest.len().min(8));
    let ver = std::str::from_utf8(rest.get(..end)?).ok()?.trim();
    (!ver.is_empty()).then(|| ver.to_string())
}

fn find_startxref(bytes: &[u8]) -> Option<usize> {
    let tail_start = bytes.len().saturating_sub(2048);
    let tail = bytes.get(tail_start..)?;
    let pos = rfind_subslice(tail, b"startxref")?;
    let mut cursor = tail_start + pos + b"startxref".len();
    skip_ws(bytes, &mut cursor);
    parse_uint_token(bytes, &mut cursor)
}

fn parse_xref_chain(
    bytes: &[u8],
    first_offset: usize,
) -> Option<(HashMap<u32, XrefLoc>, Dictionary)> {
    let mut xref: HashMap<u32, XrefLoc> = HashMap::new();
    let mut primary_trailer: Option<Dictionary> = None;
    let mut seen_offsets: HashSet<usize> = HashSet::new();
    let mut pending = vec![first_offset];

    for _ in 0..MAX_XREF_CHAIN_HOPS {
        let Some(off) = pending.pop() else {
            break;
        };
        if off >= bytes.len() || !seen_offsets.insert(off) {
            continue;
        }
        let mut pos = off;
        skip_ws(bytes, &mut pos);

        let trailer = if bytes.get(pos..pos + 4) == Some(b"xref") {
            pos += 4;
            parse_ascii_xref_section(bytes, &mut pos, &mut xref)?
        } else {
            parse_xref_stream_section(bytes, off, &mut xref)?
        };

        if let Ok(prev) = trailer.get(b"Prev").and_then(Object::as_i64)
            && let Ok(prev_off) = usize::try_from(prev)
        {
            pending.push(prev_off);
        }
        if let Ok(xstm) = trailer.get(b"XRefStm").and_then(Object::as_i64)
            && let Ok(xstm_off) = usize::try_from(xstm)
        {
            pending.push(xstm_off);
        }
        if primary_trailer.is_none() {
            primary_trailer = Some(trailer);
        }
    }

    let trailer = primary_trailer?;
    if xref.is_empty() {
        return None;
    }
    Some((xref, trailer))
}

fn parse_ascii_xref_section(
    bytes: &[u8],
    pos: &mut usize,
    xref: &mut HashMap<u32, XrefLoc>,
) -> Option<Dictionary> {
    loop {
        skip_ws(bytes, pos);
        if bytes.get(*pos..*pos + 7) == Some(b"trailer") {
            *pos += 7;
            skip_ws(bytes, pos);
            let Object::Dictionary(dict) = parse_object(bytes, pos, 0)? else {
                return None;
            };
            return Some(dict);
        }
        let first_id = u32::try_from(parse_uint_token(bytes, pos)?).ok()?;
        skip_ws(bytes, pos);
        let count = parse_uint_token(bytes, pos)?;
        if count > 500_000 {
            return None;
        }
        for i in 0..count {
            skip_ws(bytes, pos);
            let entry_off = parse_uint_token(bytes, pos)?;
            skip_ws(bytes, pos);
            let _gen = parse_uint_token(bytes, pos)?;
            skip_ws(bytes, pos);
            let kind = bytes.get(*pos).copied()?;
            *pos += 1;
            if kind == b'n'
                && let Ok(i_u32) = u32::try_from(i)
                && let Some(id) = first_id.checked_add(i_u32)
            {
                // Newer xref sections (parsed first) take precedence over /Prev sections.
                xref.entry(id).or_insert(XrefLoc::Normal(entry_off));
            }
        }
    }
}

fn parse_xref_stream_section(
    bytes: &[u8],
    offset: usize,
    xref: &mut HashMap<u32, XrefLoc>,
) -> Option<Dictionary> {
    let mut pos = offset;
    skip_ws(bytes, &mut pos);
    let _num = parse_uint_token(bytes, &mut pos)?;
    skip_ws(bytes, &mut pos);
    let _gen = parse_uint_token(bytes, &mut pos)?;
    skip_ws(bytes, &mut pos);
    if bytes.get(pos..pos + 3) != Some(b"obj") {
        return None;
    }
    pos += 3;
    skip_ws(bytes, &mut pos);
    let Object::Dictionary(dict) = parse_object(bytes, &mut pos, 0)? else {
        return None;
    };
    if dict.get(b"Type").ok().and_then(|o| o.as_name().ok()) != Some(b"XRef") {
        return None;
    }
    skip_ws(bytes, &mut pos);
    if bytes.get(pos..pos + 6) != Some(b"stream") {
        return None;
    }
    pos += 6;
    if bytes.get(pos) == Some(&b'\r') {
        pos += 1;
    }
    if bytes.get(pos) == Some(&b'\n') {
        pos += 1;
    }
    let len = dict
        .get(b"Length")
        .ok()
        .and_then(|o| o.as_i64().ok())
        .and_then(|v| usize::try_from(v).ok())?;
    let end = pos.checked_add(len)?;
    let content = bytes.get(pos..end)?.to_vec();
    let stream = Stream::new(dict.clone(), content);
    let data = decompress_meta_stream(&stream)?;

    let w_arr = dict.get(b"W").ok()?.as_array().ok()?;
    if w_arr.len() != 3 {
        return None;
    }
    let w0 = usize::try_from(w_arr.first()?.as_i64().ok()?).ok()?;
    let w1 = usize::try_from(w_arr.get(1)?.as_i64().ok()?).ok()?;
    let w2 = usize::try_from(w_arr.get(2)?.as_i64().ok()?).ok()?;
    let entry_size = w0.checked_add(w1)?.checked_add(w2)?;
    if entry_size == 0 || w0 > 8 || w1 > 8 || w2 > 8 {
        return None;
    }

    let size = dict
        .get(b"Size")
        .ok()
        .and_then(|o| o.as_i64().ok())
        .and_then(|v| usize::try_from(v).ok())?;
    let ranges: Vec<(u32, usize)> =
        if let Ok(idx_arr) = dict.get(b"Index").and_then(Object::as_array) {
            let mut out = Vec::new();
            let mut k = 0usize;
            while k + 1 < idx_arr.len() {
                let start = u32::try_from(idx_arr.get(k)?.as_i64().ok()?).ok()?;
                let cnt = usize::try_from(idx_arr.get(k + 1)?.as_i64().ok()?).ok()?;
                out.push((start, cnt));
                k += 2;
            }
            out
        } else {
            vec![(0, size)]
        };

    let mut cursor = 0usize;
    for (start_id, cnt) in ranges {
        for i in 0..cnt {
            if cursor + entry_size > data.len() {
                break;
            }
            let f0 = if w0 == 0 {
                1u64
            } else {
                read_be_u64(data.get(cursor..cursor + w0)?)
            };
            let f1 = read_be_u64(data.get(cursor + w0..cursor + w0 + w1)?);
            let _f2 = read_be_u64(data.get(cursor + w0 + w1..cursor + entry_size)?);
            cursor += entry_size;

            let Ok(i_u32) = u32::try_from(i) else {
                continue;
            };
            let Some(obj_id) = start_id.checked_add(i_u32) else {
                continue;
            };
            match f0 {
                1 => {
                    if let Ok(off) = usize::try_from(f1) {
                        xref.entry(obj_id).or_insert(XrefLoc::Normal(off));
                    }
                }
                2 => {
                    if let Ok(stm_num) = u32::try_from(f1) {
                        xref.entry(obj_id)
                            .or_insert(XrefLoc::Compressed { stm_num });
                    }
                }
                _ => {}
            }
        }
    }

    Some(dict)
}

fn read_be_u64(slice: &[u8]) -> u64 {
    let mut acc = 0u64;
    for &b in slice {
        acc = (acc << 8) | u64::from(b);
    }
    acc
}

fn decompress_meta_stream(stream: &Stream) -> Option<Vec<u8>> {
    if !stream.is_compressed() {
        return Some(stream.content.clone());
    }
    let filter_name = match stream.dict.get(b"Filter").ok()? {
        Object::Name(n) => n.as_slice(),
        Object::Array(a) if a.len() == 1 => a.first()?.as_name().ok()?,
        _ => return stream.decompressed_content().ok(),
    };
    if filter_name != b"FlateDecode" && filter_name != b"Fl" {
        return stream.decompressed_content().ok();
    }
    let limit = u64::try_from(MAX_META_STREAM_BYTES).unwrap_or(u64::MAX);
    let mut out = Vec::new();
    let ok = ZlibDecoder::new(stream.content.as_slice())
        .take(limit)
        .read_to_end(&mut out)
        .is_ok();
    if !ok || out.is_empty() {
        out.clear();
        DeflateDecoder::new(stream.content.as_slice())
            .take(limit)
            .read_to_end(&mut out)
            .ok()?;
    }
    if let Ok(Object::Dictionary(parms)) = stream.dict.get(b"DecodeParms") {
        let predictor = parms
            .get(b"Predictor")
            .ok()
            .and_then(|o| o.as_i64().ok())
            .unwrap_or(1);
        if (10..=15).contains(&predictor) {
            return decode_png_predictor(&out, parms);
        }
    }
    Some(out)
}

fn decode_png_predictor(data: &[u8], parms: &Dictionary) -> Option<Vec<u8>> {
    let columns = parms
        .get(b"Columns")
        .ok()
        .and_then(|o| o.as_i64().ok())
        .and_then(|v| usize::try_from(v).ok())
        .unwrap_or(1)
        .max(1);
    let colors = parms
        .get(b"Colors")
        .ok()
        .and_then(|o| o.as_i64().ok())
        .and_then(|v| usize::try_from(v).ok())
        .unwrap_or(1)
        .max(1);
    let bpc = parms
        .get(b"BitsPerComponent")
        .ok()
        .and_then(|o| o.as_i64().ok())
        .and_then(|v| usize::try_from(v).ok())
        .unwrap_or(8)
        .max(1);
    let bpp = (colors.saturating_mul(bpc)).div_ceil(8).max(1);
    let row_len = (columns.saturating_mul(colors).saturating_mul(bpc)).div_ceil(8);
    if row_len == 0 {
        return Some(data.to_vec());
    }

    let mut out = Vec::with_capacity(data.len());
    let mut prev = vec![0u8; row_len];
    let mut cur = vec![0u8; row_len];
    let mut off = 0usize;

    while off < data.len() {
        let ftype = data.get(off).copied().unwrap_or(0);
        off += 1;
        let avail = data.len().saturating_sub(off).min(row_len);
        if avail == 0 {
            break;
        }
        cur.fill(0);
        for i in 0..avail {
            let raw = data.get(off + i).copied().unwrap_or(0);
            let left = if i >= bpp {
                cur.get(i - bpp).copied().unwrap_or(0)
            } else {
                0
            };
            let up = prev.get(i).copied().unwrap_or(0);
            let up_left = if i >= bpp {
                prev.get(i - bpp).copied().unwrap_or(0)
            } else {
                0
            };
            let val = match ftype {
                0 => raw,
                1 => raw.wrapping_add(left),
                2 => raw.wrapping_add(up),
                3 => {
                    #[expect(
                        clippy::cast_possible_truncation,
                        reason = "average of two u8 values fits in u8"
                    )]
                    let avg = ((u16::from(left) + u16::from(up)) / 2) as u8;
                    raw.wrapping_add(avg)
                }
                4 => {
                    let ia = i32::from(left);
                    let ib = i32::from(up);
                    let ic = i32::from(up_left);
                    let p = ia + ib - ic;
                    let pa = (p - ia).abs();
                    let pb = (p - ib).abs();
                    let pc = (p - ic).abs();
                    let pred = if pa <= pb && pa <= pc {
                        left
                    } else if pb <= pc {
                        up
                    } else {
                        up_left
                    };
                    raw.wrapping_add(pred)
                }
                _ => raw,
            };
            if let Some(slot) = cur.get_mut(i) {
                *slot = val;
            }
        }
        if let Some(slice) = cur.get(..avail) {
            out.extend_from_slice(slice);
        }
        prev.copy_from_slice(&cur);
        off += avail;
    }
    Some(out)
}

// ---------------------------------------------------------------------------
// Fast recursive-descent PDF object parser (no nom/nom_locate overhead)
// ---------------------------------------------------------------------------

fn parse_object(bytes: &[u8], pos: &mut usize, depth: usize) -> Option<Object> {
    if depth > MAX_OBJ_PARSE_DEPTH {
        return None;
    }
    skip_ws(bytes, pos);
    let &b = bytes.get(*pos)?;
    match b {
        b'<' => {
            if bytes.get(*pos + 1) == Some(&b'<') {
                parse_dict(bytes, pos, depth + 1).map(Object::Dictionary)
            } else {
                Some(Object::String(
                    parse_hex_string(bytes, pos),
                    StringFormat::Hexadecimal,
                ))
            }
        }
        b'(' => Some(Object::String(
            parse_literal_string(bytes, pos),
            StringFormat::Literal,
        )),
        b'[' => parse_array(bytes, pos, depth + 1).map(Object::Array),
        b'/' => Some(Object::Name(parse_name(bytes, pos))),
        b'0'..=b'9' | b'+' | b'-' | b'.' => parse_number_or_ref(bytes, pos),
        b't' if bytes.get(*pos..*pos + 4) == Some(b"true") => {
            *pos += 4;
            Some(Object::Boolean(true))
        }
        b'f' if bytes.get(*pos..*pos + 5) == Some(b"false") => {
            *pos += 5;
            Some(Object::Boolean(false))
        }
        b'n' if bytes.get(*pos..*pos + 4) == Some(b"null") => {
            *pos += 4;
            Some(Object::Null)
        }
        _ => None,
    }
}

fn parse_dict(bytes: &[u8], pos: &mut usize, depth: usize) -> Option<Dictionary> {
    *pos = pos.checked_add(2)?; // skip "<<"
    let mut dict = Dictionary::new();
    loop {
        skip_ws(bytes, pos);
        if bytes.get(*pos..*pos + 2) == Some(b">>") {
            *pos += 2;
            return Some(dict);
        }
        if bytes.get(*pos) != Some(&b'/') {
            return None;
        }
        let key = parse_name(bytes, pos);
        let val = parse_object(bytes, pos, depth)?;
        dict.set(key, val);
    }
}

fn parse_array(bytes: &[u8], pos: &mut usize, depth: usize) -> Option<Vec<Object>> {
    *pos = pos.checked_add(1)?; // skip '['
    let mut arr = Vec::new();
    loop {
        skip_ws(bytes, pos);
        if bytes.get(*pos) == Some(&b']') {
            *pos += 1;
            return Some(arr);
        }
        arr.push(parse_object(bytes, pos, depth)?);
    }
}

fn parse_number_or_ref(bytes: &[u8], pos: &mut usize) -> Option<Object> {
    let start = *pos;
    let mut i = start;
    let has_sign = matches!(bytes.get(i), Some(b'+' | b'-'));
    if has_sign {
        i += 1;
    }
    let mut is_real = false;
    while let Some(&b) = bytes.get(i) {
        if b.is_ascii_digit() {
            i += 1;
        } else if b == b'.' && !is_real {
            is_real = true;
            i += 1;
        } else {
            break;
        }
    }
    let tok = std::str::from_utf8(bytes.get(start..i)?).ok()?;
    *pos = i;

    if is_real {
        let val = tok.parse::<f32>().ok()?;
        return Some(Object::Real(val));
    }

    let first_int = tok.parse::<i64>().ok()?;
    if !has_sign && first_int >= 0 {
        // Speculatively check for indirect reference `<num> <gen> R`.
        let saved = *pos;
        skip_ws(bytes, pos);
        if let Some(gen_num) = parse_uint_token(bytes, pos) {
            skip_ws(bytes, pos);
            if bytes.get(*pos) == Some(&b'R') {
                let next_delim = bytes
                    .get(*pos + 1)
                    .copied()
                    .is_none_or(|c| is_pdf_ws(c) || is_pdf_delim(c));
                if next_delim
                    && let (Ok(id_num), Ok(id_gen)) =
                        (u32::try_from(first_int), u16::try_from(gen_num))
                {
                    *pos += 1;
                    return Some(Object::Reference((id_num, id_gen)));
                }
            }
        }
        *pos = saved;
    }
    Some(Object::Integer(first_int))
}

fn parse_name(bytes: &[u8], pos: &mut usize) -> Vec<u8> {
    *pos = pos.saturating_add(1); // skip '/'
    let mut out = Vec::new();
    while let Some(&b) = bytes.get(*pos) {
        if is_pdf_ws(b) || is_pdf_delim(b) {
            break;
        }
        if b == b'#'
            && let (Some(&h1), Some(&h2)) = (bytes.get(*pos + 1), bytes.get(*pos + 2))
            && let (Some(n1), Some(n2)) = (hex_nibble(h1), hex_nibble(h2))
        {
            out.push((n1 << 4) | n2);
            *pos += 3;
            continue;
        }
        out.push(b);
        *pos += 1;
    }
    out
}

fn parse_literal_string(bytes: &[u8], pos: &mut usize) -> Vec<u8> {
    *pos = pos.saturating_add(1); // skip '('
    let mut out = Vec::new();
    let mut depth = 1usize;
    while let Some(&b) = bytes.get(*pos) {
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
                let Some(&esc) = bytes.get(*pos) else {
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
                        if bytes.get(*pos) == Some(&b'\n') {
                            *pos += 1;
                        }
                    }
                    b'\n' => {}
                    b'0'..=b'7' => {
                        let mut val = u16::from(esc - b'0');
                        for _ in 0..2 {
                            if let Some(&oct) = bytes.get(*pos)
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
                            reason = "PDF octal escapes wrap modulo 256"
                        )]
                        out.push(val as u8);
                    }
                    other => out.push(other),
                }
            }
            other => out.push(other),
        }
    }
    out
}

fn parse_hex_string(bytes: &[u8], pos: &mut usize) -> Vec<u8> {
    *pos = pos.saturating_add(1); // skip '<'
    let mut out = Vec::new();
    let mut hi: Option<u8> = None;
    while let Some(&b) = bytes.get(*pos) {
        *pos += 1;
        if b == b'>' {
            break;
        }
        let Some(nib) = hex_nibble(b) else {
            continue;
        };
        if let Some(h) = hi.take() {
            out.push((h << 4) | nib);
        } else {
            hi = Some(nib);
        }
    }
    if let Some(h) = hi {
        out.push(h << 4);
    }
    out
}

fn parse_uint_token(bytes: &[u8], pos: &mut usize) -> Option<usize> {
    let start = *pos;
    let mut val = 0usize;
    let mut digits = 0usize;
    while let Some(&b) = bytes.get(*pos) {
        if b.is_ascii_digit() {
            val = val.checked_mul(10)?.checked_add(usize::from(b - b'0'))?;
            digits += 1;
            *pos += 1;
        } else {
            break;
        }
    }
    if digits == 0 {
        *pos = start;
        return None;
    }
    Some(val)
}

fn skip_ws(bytes: &[u8], pos: &mut usize) {
    while let Some(&b) = bytes.get(*pos) {
        if is_pdf_ws(b) {
            *pos += 1;
        } else if b == b'%' {
            *pos += 1;
            while let Some(&c) = bytes.get(*pos) {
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

fn trim_leading_ws(mut s: &[u8]) -> &[u8] {
    while let Some((&b, rest)) = s.split_first() {
        if is_pdf_ws(b) {
            s = rest;
        } else {
            break;
        }
    }
    s
}

/// Whether `b` is a PDF white-space byte.
pub(super) fn is_pdf_ws(b: u8) -> bool {
    matches!(b, 0x00 | b'\t' | b'\n' | 0x0C | b'\r' | b' ')
}

/// Whether `b` is a PDF delimiter byte.
pub(super) fn is_pdf_delim(b: u8) -> bool {
    matches!(
        b,
        b'(' | b')' | b'<' | b'>' | b'[' | b']' | b'{' | b'}' | b'/' | b'%'
    )
}

/// Value of an ASCII hex digit.
pub(super) fn hex_nibble(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

/// First position of `needle` in `haystack`; `None` for an empty needle.
pub(super) fn find_subslice(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    let (&first, rest) = needle.split_first()?;
    let last_start = haystack.len().checked_sub(needle.len())?;
    // Scan for the first byte, then compare the remainder: much cheaper than
    // a slice comparison at every window.
    let mut start = 0usize;
    while start <= last_start {
        let candidates = haystack.get(start..=last_start)?;
        start += candidates.iter().position(|&b| b == first)?;
        if haystack.get(start + 1..start + needle.len()) == Some(rest) {
            return Some(start);
        }
        start += 1;
    }
    None
}

fn rfind_subslice(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    if needle.is_empty() || needle.len() > haystack.len() {
        return None;
    }
    haystack.windows(needle.len()).rposition(|w| w == needle)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn naive_find(haystack: &[u8], needle: &[u8]) -> Option<usize> {
        if needle.is_empty() || needle.len() > haystack.len() {
            return None;
        }
        haystack.windows(needle.len()).position(|w| w == needle)
    }

    #[test]
    fn byte_classes_follow_the_pdf_syntax() {
        for b in *b"\0\t\n\x0C\r " {
            assert!(is_pdf_ws(b) && !is_pdf_delim(b), "{b}");
        }
        for b in *b"()<>[]{}/%" {
            assert!(is_pdf_delim(b) && !is_pdf_ws(b), "{b}");
        }
        // Vertical tab and `#` are regular characters in PDF.
        for b in *b"\x0B#a0" {
            assert!(!is_pdf_ws(b) && !is_pdf_delim(b), "{b}");
        }
        let digits: Vec<_> = b"09afAF".iter().map(|&b| hex_nibble(b)).collect();
        assert_eq!(digits, [0, 9, 10, 15, 10, 15].map(Some));
        assert_eq!(hex_nibble(b'g'), None);
    }

    #[test]
    fn find_subslice_matches_naive_search() {
        let hay = b"<< /Subtype /Form /Resources << /ExtGState 5 0 R >> >> stream\nq 1 0 0 1 0 0 cm S\nendstream SS";
        let needles: [&[u8]; 12] = [
            b"",
            b"/",
            b"/Form",
            b"/Font",
            b"stream",
            b"endstream",
            b" S",
            b"\nS",
            b"SS",
            b"S",
            b"<<",
            b"not present at all and longer than nothing",
        ];
        for start in 0..hay.len() {
            let h = &hay[start..];
            for n in needles {
                assert_eq!(find_subslice(h, n), naive_find(h, n), "{start} {n:?}");
            }
        }
        assert_eq!(find_subslice(b"", b"a"), None);
        assert_eq!(find_subslice(b"aaab", b"aab"), Some(1));
        assert_eq!(find_subslice(b"ab", b"ab"), Some(0));
    }
}
