//! Pure-Rust PowerPoint (`.pptx`) converter built on `zip` and streaming `quick-xml`.
//!
//! Follows presentation slide order via `ppt/presentation.xml` and `.rels`, sorts slide
//! shapes by `(top, left)` coordinates (recursing into `<p:grpSp>` groups), renders
//! titles, text frames, tables (`<a:tbl>`), embedded charts (`ppt/charts/chart*.xml`),
//! pictures (including SVG blips) with `keep_data_uris` support, and speaker notes.

use std::collections::HashMap;
use std::fmt::Write as _;
use std::io::Cursor;

use quick_xml::Reader as XmlReader;
use quick_xml::events::{BytesStart, Event};

use crate::archive::{BoundedZipArchive, open_zip_archive, sanitize_archive_path};
use crate::limits::ConversionContext;
use crate::markdown;
use crate::{ConversionOptions, Converter, DocumentConverterResult, Error, Result, StreamInfo};

/// MIME prefix matching OOXML PresentationML packages.
const PPTX_MIME_PREFIX: &str = "application/vnd.openxmlformats-officedocument.presentationml";

/// Maximum nesting depth for `<p:grpSp>` shape groups to guard against hostile XML.
const MAX_GROUP_DEPTH: u32 = 64;

/// Maximum `gridSpan` honored on a PowerPoint table cell.
const MAX_GRID_SPAN: usize = 256;

/// Converter for PowerPoint presentations (`.pptx`).
///
/// Matches Microsoft MarkItDown's `PptxConverter` conventions (`<!-- Slide number: N -->`,
/// `(top, left)` shape ordering, `# ` titles, GFM tables, chart tables, sanitized image
/// links or `data:` URIs, and `### Notes:` speaker notes).
pub struct PptxConverter;

impl Converter for PptxConverter {
    fn accepts(&self, info: &StreamInfo) -> bool {
        if info
            .extension
            .as_deref()
            .is_some_and(|ext| ext.eq_ignore_ascii_case(".pptx"))
        {
            return true;
        }
        if let Some(mime) = info.mimetype_essence() {
            if mime.to_ascii_lowercase().starts_with(PPTX_MIME_PREFIX) {
                return true;
            }
        }
        false
    }

    fn convert(
        &self,
        bytes: &[u8],
        info: &StreamInfo,
        options: &ConversionOptions,
    ) -> Result<DocumentConverterResult> {
        let tracker = crate::ResourceTracker::from_options(options);
        let ctx = ConversionContext::new(options, &tracker, None);
        self.convert_with_context(bytes, info, &ctx)
    }

    fn convert_with_context(
        &self,
        bytes: &[u8],
        _info: &StreamInfo,
        ctx: &ConversionContext<'_>,
    ) -> Result<DocumentConverterResult> {
        ctx.check_timeout()?;
        if bytes.is_empty() {
            return Err(Error::Conversion("empty pptx input".into()));
        }

        let (mut archive, child_ctx) = open_zip_archive(bytes, ctx)?;

        // Parse optional [Content_Types].xml for accurate image MIME types.
        let content_types =
            match archive.read_entry_by_name_case_insensitive("[Content_Types].xml", &child_ctx)? {
                Some(ct_bytes) => parse_content_types(&ct_bytes),
                None => ContentTypes::default(),
            };

        // Locate main presentation part via `_rels/.rels` (default `ppt/presentation.xml`).
        let pres_path = resolve_root_presentation_path(&mut archive, &child_ctx)?;
        let pres_bytes = archive
            .read_entry_by_name_case_insensitive(&pres_path, &child_ctx)?
            .ok_or_else(|| Error::Conversion(format!("pptx missing '{pres_path}'")))?;

        let pres_rels_path = rels_path_for(&pres_path);
        let pres_rels =
            match archive.read_entry_by_name_case_insensitive(&pres_rels_path, &child_ctx)? {
                Some(b) => parse_relationships(&b),
                None => HashMap::new(),
            };

        let slide_rids = parse_presentation_slide_rids(&pres_bytes)?;
        if slide_rids.is_empty() {
            return Ok(DocumentConverterResult::new(""));
        }

        let mut out = String::with_capacity(slide_rids.len().saturating_mul(256));
        let mut slide_num: usize = 0;

        for rid in &slide_rids {
            child_ctx.check_timeout()?;
            let Some(rel) = pres_rels.get(rid) else {
                continue;
            };
            let Some(slide_path) = resolve_ooxml_target(&pres_path, &rel.target) else {
                continue;
            };
            let Some(slide_bytes) =
                archive.read_entry_by_name_case_insensitive(&slide_path, &child_ctx)?
            else {
                continue;
            };

            slide_num += 1;
            if slide_num > 1 {
                out.push('\n');
            }
            let _ = writeln!(out, "\n<!-- Slide number: {slide_num} -->");

            let slide_rels_path = rels_path_for(&slide_path);
            let slide_rels =
                match archive.read_entry_by_name_case_insensitive(&slide_rels_path, &child_ctx)? {
                    Some(b) => parse_relationships(&b),
                    None => HashMap::new(),
                };

            let mut shapes = parse_slide_shapes(&slide_bytes)?;
            sort_shapes(&mut shapes);

            render_shapes(
                &shapes,
                &slide_path,
                &slide_rels,
                &content_types,
                &mut archive,
                &child_ctx,
                &mut out,
            )?;

            // Speaker notes (only if non-empty after trimming).
            if let Some(notes_rel) = slide_rels
                .values()
                .find(|r| r.rel_type.ends_with("/notesSlide"))
            {
                if let Some(notes_path) = resolve_ooxml_target(&slide_path, &notes_rel.target) {
                    if let Some(notes_bytes) =
                        archive.read_entry_by_name_case_insensitive(&notes_path, &child_ctx)?
                    {
                        let notes_text = parse_notes_slide_text(&notes_bytes)?;
                        let trimmed = notes_text.trim();
                        if !trimmed.is_empty() {
                            out.push_str("\n\n### Notes:\n");
                            out.push_str(trimmed);
                            out.push('\n');
                        }
                    }
                }
            }
        }

        Ok(DocumentConverterResult::new(out.trim()))
    }
}

/// Relationship entry parsed from an OOXML `.rels` file.
#[derive(Debug, Clone)]
struct Relationship {
    rel_type: String,
    target: String,
    is_external: bool,
}

/// Parsed `[Content_Types].xml` lookup tables.
#[derive(Debug, Default)]
struct ContentTypes {
    defaults: HashMap<String, String>,
    overrides: HashMap<String, String>,
}

impl ContentTypes {
    fn mime_for_path(&self, archive_path: &str) -> String {
        let lower_part = format!(
            "/{}",
            archive_path.trim_start_matches('/').to_ascii_lowercase()
        );
        if let Some(mime) = self.overrides.get(&lower_part) {
            return mime.clone();
        }
        if let Some((_, ext)) = archive_path.rsplit_once('.') {
            let ext_lower = ext.to_ascii_lowercase();
            if let Some(mime) = self.defaults.get(&ext_lower) {
                return mime.clone();
            }
            return fallback_image_mime(&ext_lower).to_string();
        }
        "application/octet-stream".into()
    }
}

fn fallback_image_mime(ext: &str) -> &'static str {
    match ext {
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "gif" => "image/gif",
        "svg" => "image/svg+xml",
        "webp" => "image/webp",
        "bmp" => "image/bmp",
        "tif" | "tiff" => "image/tiff",
        "emf" => "image/x-emf",
        "wmf" => "image/x-wmf",
        _ => "application/octet-stream",
    }
}

#[derive(Debug)]
struct SlideShape {
    top: Option<i64>,
    left: Option<i64>,
    kind: ShapeKind,
}

#[derive(Debug)]
enum ShapeKind {
    Text {
        is_title: bool,
        text: String,
    },
    Picture {
        name: String,
        descr: String,
        embed_rid: Option<String>,
    },
    Table {
        rows: Vec<Vec<String>>,
    },
    Chart {
        chart_rid: String,
    },
    Group {
        children: Vec<SlideShape>,
    },
}

fn sort_shapes(shapes: &mut [SlideShape]) {
    shapes.sort_by_key(|s| (s.top.unwrap_or(i64::MIN), s.left.unwrap_or(i64::MIN)));
    for shape in shapes.iter_mut() {
        if let ShapeKind::Group { children } = &mut shape.kind {
            sort_shapes(children);
        }
    }
}

fn render_shapes(
    shapes: &[SlideShape],
    slide_path: &str,
    slide_rels: &HashMap<String, Relationship>,
    content_types: &ContentTypes,
    archive: &mut BoundedZipArchive<Cursor<&[u8]>>,
    ctx: &ConversionContext<'_>,
    out: &mut String,
) -> Result<()> {
    for shape in shapes {
        ctx.check_timeout()?;
        match &shape.kind {
            ShapeKind::Text { is_title, text } => {
                if *is_title {
                    let trimmed = text.trim();
                    if !trimmed.is_empty() {
                        let line = markdown::heading(1, trimmed);
                        out.push_str(&line);
                        out.push('\n');
                    }
                } else {
                    let trimmed = text.trim();
                    if !trimmed.is_empty() {
                        out.push_str(text.trim_end());
                        out.push('\n');
                    }
                }
            }
            ShapeKind::Picture {
                name,
                descr,
                embed_rid,
            } => {
                let raw_alt = if !descr.trim().is_empty() {
                    descr.as_str()
                } else {
                    name.as_str()
                };
                let sanitized_alt = markdown::sanitize_alt_text(raw_alt);
                let clean_alt = sanitized_alt
                    .split_whitespace()
                    .collect::<Vec<_>>()
                    .join(" ");
                let src = build_picture_src(
                    name,
                    embed_rid.as_deref(),
                    slide_path,
                    slide_rels,
                    content_types,
                    archive,
                    ctx,
                )?;
                let img = markdown::format_image(&clean_alt, &src, None);
                out.push('\n');
                out.push_str(&img);
                out.push('\n');
            }
            ShapeKind::Table { rows } => {
                if !rows.is_empty() {
                    let table_md = markdown::format_table_rows(rows);
                    if !table_md.is_empty() {
                        out.push_str(&table_md);
                    }
                }
            }
            ShapeKind::Chart { chart_rid } => {
                render_chart_ref(chart_rid, slide_path, slide_rels, archive, ctx, out)?;
            }
            ShapeKind::Group { children } => {
                render_shapes(
                    children,
                    slide_path,
                    slide_rels,
                    content_types,
                    archive,
                    ctx,
                    out,
                )?;
            }
        }
    }
    Ok(())
}

fn build_picture_src(
    shape_name: &str,
    embed_rid: Option<&str>,
    slide_path: &str,
    slide_rels: &HashMap<String, Relationship>,
    content_types: &ContentTypes,
    archive: &mut BoundedZipArchive<Cursor<&[u8]>>,
    ctx: &ConversionContext<'_>,
) -> Result<String> {
    if ctx.options().keep_data_uris {
        if let Some(rid) = embed_rid {
            if let Some(rel) = slide_rels.get(rid) {
                if !rel.is_external {
                    if let Some(img_path) = resolve_ooxml_target(slide_path, &rel.target) {
                        if let Some(img_bytes) =
                            archive.read_entry_by_name_case_insensitive(&img_path, ctx)?
                        {
                            let mime = content_types.mime_for_path(&img_path);
                            return Ok(markdown::format_data_uri(&mime, &img_bytes, true));
                        }
                    }
                }
            }
        }
    }
    let sanitized: String = shape_name
        .chars()
        .filter(|ch| ch.is_alphanumeric() || *ch == '_')
        .collect();
    let stem = if sanitized.is_empty() {
        "Image"
    } else {
        sanitized.as_str()
    };
    Ok(format!("{stem}.jpg"))
}

fn render_chart_ref(
    chart_rid: &str,
    slide_path: &str,
    slide_rels: &HashMap<String, Relationship>,
    archive: &mut BoundedZipArchive<Cursor<&[u8]>>,
    ctx: &ConversionContext<'_>,
    out: &mut String,
) -> Result<()> {
    let chart_bytes = slide_rels
        .get(chart_rid)
        .filter(|r| !r.is_external)
        .and_then(|r| resolve_ooxml_target(slide_path, &r.target))
        .map(|path| archive.read_entry_by_name_case_insensitive(&path, ctx))
        .transpose()?
        .flatten();

    let Some(bytes) = chart_bytes else {
        out.push_str("\n[unsupported chart]\n");
        return Ok(());
    };

    match parse_chart_xml(&bytes) {
        Ok(Some(chart)) => {
            out.push_str("\n### Chart");
            let trimmed_title = chart.title.trim();
            if !trimmed_title.is_empty() {
                out.push_str(": ");
                out.push_str(trimmed_title);
            }
            out.push_str("\n\n");

            let mut headers = Vec::with_capacity(1 + chart.series.len());
            headers.push("Category".to_string());
            for ser in &chart.series {
                headers.push(ser.name.clone());
            }

            let row_count = chart.categories.len().max(
                chart
                    .series
                    .iter()
                    .map(|s| s.values.len())
                    .max()
                    .unwrap_or(0),
            );
            let mut rows = Vec::with_capacity(row_count);
            for r in 0..row_count {
                let mut row = Vec::with_capacity(headers.len());
                let cat = chart
                    .categories
                    .get(r)
                    .cloned()
                    .unwrap_or_else(|| format!("{}", r + 1));
                row.push(cat);
                for ser in &chart.series {
                    let val = ser.values.get(r).cloned().unwrap_or_default();
                    row.push(val);
                }
                rows.push(row);
            }

            out.push_str(&markdown::format_table(&headers, &rows));
        }
        Ok(None) | Err(_) => {
            out.push_str("\n[unsupported chart]\n");
        }
    }
    Ok(())
}

/// Resolve the presentation part path from `_rels/.rels`, defaulting to `ppt/presentation.xml`.
fn resolve_root_presentation_path(
    archive: &mut BoundedZipArchive<Cursor<&[u8]>>,
    ctx: &ConversionContext<'_>,
) -> Result<String> {
    if let Some(rels_bytes) = archive.read_entry_by_name_case_insensitive("_rels/.rels", ctx)? {
        let rels = parse_relationships(&rels_bytes);
        if let Some(rel) = rels
            .values()
            .find(|r| !r.is_external && r.rel_type.ends_with("/officeDocument"))
        {
            if let Some(clean) = sanitize_archive_path(&rel.target) {
                return Ok(clean);
            }
        }
    }
    Ok("ppt/presentation.xml".into())
}

fn rels_path_for(part_path: &str) -> String {
    let trimmed = part_path.trim_start_matches('/');
    match trimmed.rsplit_once('/') {
        Some((dir, file)) => format!("{dir}/_rels/{file}.rels"),
        None => format!("_rels/{trimmed}.rels"),
    }
}

fn resolve_ooxml_target(base_part: &str, target: &str) -> Option<String> {
    let target_norm = target.replace('\\', "/");
    if let Some(stripped) = target_norm.strip_prefix('/') {
        return sanitize_archive_path(stripped);
    }

    let mut stack: Vec<&str> = Vec::new();
    if let Some((dir, _)) = base_part.trim_start_matches('/').rsplit_once('/') {
        for seg in dir.split('/') {
            if !seg.is_empty() && seg != "." {
                stack.push(seg);
            }
        }
    }
    for seg in target_norm.split('/') {
        match seg {
            "" | "." => {}
            ".." => {
                stack.pop()?;
            }
            other => stack.push(other),
        }
    }
    if stack.is_empty() {
        return None;
    }
    let joined = stack.join("/");
    sanitize_archive_path(&joined)
}

fn parse_content_types(bytes: &[u8]) -> ContentTypes {
    let mut ct = ContentTypes::default();
    let mut reader = XmlReader::from_reader(bytes);
    let mut buf = Vec::new();

    loop {
        buf.clear();
        match reader.read_event_into(&mut buf) {
            Ok(Event::Start(ref e)) | Ok(Event::Empty(ref e)) => {
                let local = e.local_name();
                if local.as_ref() == b"Default" {
                    let ext = attr_str(e, b"Extension");
                    let mime = attr_str(e, b"ContentType");
                    if let (Some(ext), Some(mime)) = (ext, mime) {
                        ct.defaults.insert(ext.to_ascii_lowercase(), mime);
                    }
                } else if local.as_ref() == b"Override" {
                    let part = attr_str(e, b"PartName");
                    let mime = attr_str(e, b"ContentType");
                    if let (Some(part), Some(mime)) = (part, mime) {
                        ct.overrides.insert(part.to_ascii_lowercase(), mime);
                    }
                }
            }
            Ok(Event::Eof) | Err(_) => break,
            Ok(_) => {}
        }
    }
    ct
}

fn parse_relationships(bytes: &[u8]) -> HashMap<String, Relationship> {
    let mut map = HashMap::new();
    let mut reader = XmlReader::from_reader(bytes);
    let mut buf = Vec::new();

    loop {
        buf.clear();
        match reader.read_event_into(&mut buf) {
            Ok(Event::Start(ref e)) | Ok(Event::Empty(ref e)) => {
                if e.local_name().as_ref() == b"Relationship" {
                    let id = attr_str(e, b"Id");
                    let target = attr_str(e, b"Target");
                    let rel_type = attr_str(e, b"Type").unwrap_or_default();
                    let is_external = attr_str(e, b"TargetMode")
                        .is_some_and(|m| m.eq_ignore_ascii_case("External"));
                    if let (Some(id), Some(target)) = (id, target) {
                        map.insert(
                            id,
                            Relationship {
                                rel_type,
                                target,
                                is_external,
                            },
                        );
                    }
                }
            }
            Ok(Event::Eof) | Err(_) => break,
            Ok(_) => {}
        }
    }
    map
}

fn parse_presentation_slide_rids(bytes: &[u8]) -> Result<Vec<String>> {
    let mut rids = Vec::new();
    let mut reader = XmlReader::from_reader(bytes);
    let mut buf = Vec::new();
    let mut in_sld_id_lst = false;

    loop {
        buf.clear();
        match reader.read_event_into(&mut buf) {
            Ok(Event::Start(ref e)) => {
                let local = e.local_name();
                if local.as_ref() == b"sldIdLst" {
                    in_sld_id_lst = true;
                } else if in_sld_id_lst && local.as_ref() == b"sldId" {
                    if let Some(rid) = attr_rel_id(e) {
                        rids.push(rid);
                    }
                }
            }
            Ok(Event::Empty(ref e)) => {
                if in_sld_id_lst && e.local_name().as_ref() == b"sldId" {
                    if let Some(rid) = attr_rel_id(e) {
                        rids.push(rid);
                    }
                }
            }
            Ok(Event::End(ref e)) => {
                if e.local_name().as_ref() == b"sldIdLst" {
                    in_sld_id_lst = false;
                }
            }
            Ok(Event::Eof) => break,
            Err(e) => {
                return Err(Error::Conversion(format!(
                    "malformed presentation.xml: {e}"
                )));
            }
            Ok(_) => {}
        }
    }
    Ok(rids)
}

fn parse_slide_shapes(bytes: &[u8]) -> Result<Vec<SlideShape>> {
    let mut reader = XmlReader::from_reader(bytes);
    let mut buf = Vec::new();

    loop {
        buf.clear();
        match reader.read_event_into(&mut buf) {
            Ok(Event::Start(ref e)) => {
                if e.local_name().as_ref() == b"spTree" {
                    return read_shape_container(&mut reader, b"spTree", 0);
                }
            }
            Ok(Event::Eof) => return Ok(Vec::new()),
            Err(e) => return Err(Error::Conversion(format!("malformed slide xml: {e}"))),
            Ok(_) => {}
        }
    }
}

fn read_shape_container(
    reader: &mut XmlReader<&[u8]>,
    end_tag: &[u8],
    group_depth: u32,
) -> Result<Vec<SlideShape>> {
    let mut shapes = Vec::new();
    let mut buf = Vec::new();
    let mut skip_fallback = false;

    loop {
        buf.clear();
        match reader.read_event_into(&mut buf) {
            Ok(Event::Start(ref e)) => {
                let local = e.local_name();
                match local.as_ref() {
                    b"Choice" => {
                        skip_fallback = true;
                    }
                    b"Fallback" if skip_fallback => {
                        skip_element(reader, b"Fallback")?;
                    }
                    b"sp" => {
                        if let Some(shape) = read_sp_element(reader)? {
                            shapes.push(shape);
                        }
                    }
                    b"pic" => {
                        if let Some(shape) = read_pic_element(reader)? {
                            shapes.push(shape);
                        }
                    }
                    b"graphicFrame" => {
                        if let Some(shape) = read_graphic_frame_element(reader)? {
                            shapes.push(shape);
                        }
                    }
                    b"grpSp" => {
                        if group_depth < MAX_GROUP_DEPTH {
                            if let Some(group) = read_group_element(reader, group_depth + 1)? {
                                shapes.push(group);
                            }
                        } else {
                            skip_element(reader, b"grpSp")?;
                        }
                    }
                    _ => {}
                }
            }
            Ok(Event::End(ref e)) => {
                let local = e.local_name();
                if local.as_ref() == b"AlternateContent" {
                    skip_fallback = false;
                } else if local.as_ref() == end_tag {
                    break;
                }
            }
            Ok(Event::Eof) => break,
            Err(e) => return Err(Error::Conversion(format!("malformed slide xml: {e}"))),
            Ok(_) => {}
        }
    }
    Ok(shapes)
}

fn read_group_element(
    reader: &mut XmlReader<&[u8]>,
    group_depth: u32,
) -> Result<Option<SlideShape>> {
    let mut top: Option<i64> = None;
    let mut left: Option<i64> = None;
    let mut children = Vec::new();
    let mut buf = Vec::new();
    let mut in_grp_sp_pr = false;
    let mut in_xfrm = false;
    let mut skip_fallback = false;

    loop {
        buf.clear();
        match reader.read_event_into(&mut buf) {
            Ok(Event::Start(ref e)) => {
                let local = e.local_name();
                match local.as_ref() {
                    b"Choice" => skip_fallback = true,
                    b"Fallback" if skip_fallback => skip_element(reader, b"Fallback")?,
                    b"grpSpPr" => in_grp_sp_pr = true,
                    b"xfrm" if in_grp_sp_pr => in_xfrm = true,
                    b"off" if in_xfrm => {
                        left = attr_i64(e, b"x");
                        top = attr_i64(e, b"y");
                    }
                    b"sp" => {
                        if let Some(s) = read_sp_element(reader)? {
                            children.push(s);
                        }
                    }
                    b"pic" => {
                        if let Some(s) = read_pic_element(reader)? {
                            children.push(s);
                        }
                    }
                    b"graphicFrame" => {
                        if let Some(s) = read_graphic_frame_element(reader)? {
                            children.push(s);
                        }
                    }
                    b"grpSp" => {
                        if group_depth < MAX_GROUP_DEPTH {
                            if let Some(g) = read_group_element(reader, group_depth + 1)? {
                                children.push(g);
                            }
                        } else {
                            skip_element(reader, b"grpSp")?;
                        }
                    }
                    _ => {}
                }
            }
            Ok(Event::Empty(ref e)) => {
                if in_xfrm && e.local_name().as_ref() == b"off" {
                    left = attr_i64(e, b"x");
                    top = attr_i64(e, b"y");
                }
            }
            Ok(Event::End(ref e)) => {
                let local = e.local_name();
                match local.as_ref() {
                    b"AlternateContent" => skip_fallback = false,
                    b"xfrm" => in_xfrm = false,
                    b"grpSpPr" => in_grp_sp_pr = false,
                    b"grpSp" => break,
                    _ => {}
                }
            }
            Ok(Event::Eof) => break,
            Err(e) => return Err(Error::Conversion(format!("malformed group shape xml: {e}"))),
            Ok(_) => {}
        }
    }

    if children.is_empty() {
        return Ok(None);
    }
    Ok(Some(SlideShape {
        top,
        left,
        kind: ShapeKind::Group { children },
    }))
}

fn read_sp_element(reader: &mut XmlReader<&[u8]>) -> Result<Option<SlideShape>> {
    let mut name = String::new();
    let mut descr = String::new();
    let mut has_ph = false;
    let mut ph_type: Option<String> = None;
    let mut ph_idx: Option<String> = None;
    let mut top: Option<i64> = None;
    let mut left: Option<i64> = None;
    let mut text = String::new();
    let mut has_tx_body = false;
    let mut embed_rid: Option<String> = None;

    let mut in_nv_sp_pr = false;
    let mut in_sp_pr = false;
    let mut in_xfrm = false;
    let mut in_blip_fill = false;
    let mut buf = Vec::new();

    loop {
        buf.clear();
        match reader.read_event_into(&mut buf) {
            Ok(Event::Start(ref e)) => {
                let local = e.local_name();
                match local.as_ref() {
                    b"nvSpPr" => in_nv_sp_pr = true,
                    b"cNvPr" if in_nv_sp_pr => {
                        if let Some(n) = attr_str(e, b"name") {
                            name = n;
                        }
                        if let Some(d) = attr_str(e, b"descr") {
                            descr = d;
                        }
                    }
                    b"ph" if in_nv_sp_pr => {
                        has_ph = true;
                        ph_type = attr_str(e, b"type");
                        ph_idx = attr_str(e, b"idx");
                    }
                    b"spPr" => in_sp_pr = true,
                    b"xfrm" if in_sp_pr => in_xfrm = true,
                    b"off" if in_xfrm => {
                        left = attr_i64(e, b"x");
                        top = attr_i64(e, b"y");
                    }
                    b"blipFill" => in_blip_fill = true,
                    b"blip" | b"svgBlip" if in_blip_fill => {
                        if embed_rid.is_none() {
                            embed_rid = attr_by_local(e, b"embed");
                        }
                    }
                    b"txBody" => {
                        has_tx_body = true;
                        text = read_tx_body_text(reader)?;
                    }
                    _ => {}
                }
            }
            Ok(Event::Empty(ref e)) => {
                let local = e.local_name();
                match local.as_ref() {
                    b"cNvPr" if in_nv_sp_pr => {
                        if let Some(n) = attr_str(e, b"name") {
                            name = n;
                        }
                        if let Some(d) = attr_str(e, b"descr") {
                            descr = d;
                        }
                    }
                    b"ph" if in_nv_sp_pr => {
                        has_ph = true;
                        ph_type = attr_str(e, b"type");
                        ph_idx = attr_str(e, b"idx");
                    }
                    b"off" if in_xfrm => {
                        left = attr_i64(e, b"x");
                        top = attr_i64(e, b"y");
                    }
                    b"blip" | b"svgBlip" if in_blip_fill && embed_rid.is_none() => {
                        embed_rid = attr_by_local(e, b"embed");
                    }
                    _ => {}
                }
            }
            Ok(Event::End(ref e)) => {
                let local = e.local_name();
                match local.as_ref() {
                    b"nvSpPr" => in_nv_sp_pr = false,
                    b"xfrm" => in_xfrm = false,
                    b"spPr" => in_sp_pr = false,
                    b"blipFill" => in_blip_fill = false,
                    b"sp" => break,
                    _ => {}
                }
            }
            Ok(Event::Eof) => break,
            Err(e) => return Err(Error::Conversion(format!("malformed shape xml: {e}"))),
            Ok(_) => {}
        }
    }

    // Picture placeholder without text.
    if embed_rid.is_some() && text.trim().is_empty() {
        return Ok(Some(SlideShape {
            top,
            left,
            kind: ShapeKind::Picture {
                name,
                descr,
                embed_rid,
            },
        }));
    }

    if !has_tx_body {
        return Ok(None);
    }

    let is_title = matches!(ph_type.as_deref(), Some("title" | "ctrTitle"))
        || (has_ph
            && ph_type.is_none()
            && matches!(ph_idx.as_deref(), None | Some("0"))
            && name.starts_with("Title"));

    Ok(Some(SlideShape {
        top,
        left,
        kind: ShapeKind::Text { is_title, text },
    }))
}

fn read_pic_element(reader: &mut XmlReader<&[u8]>) -> Result<Option<SlideShape>> {
    let mut name = String::new();
    let mut descr = String::new();
    let mut embed_rid: Option<String> = None;
    let mut top: Option<i64> = None;
    let mut left: Option<i64> = None;

    let mut in_nv_pic_pr = false;
    let mut in_sp_pr = false;
    let mut in_xfrm = false;
    let mut in_blip_fill = false;
    let mut buf = Vec::new();

    loop {
        buf.clear();
        match reader.read_event_into(&mut buf) {
            Ok(Event::Start(ref e)) => {
                let local = e.local_name();
                match local.as_ref() {
                    b"nvPicPr" => in_nv_pic_pr = true,
                    b"cNvPr" if in_nv_pic_pr => {
                        if let Some(n) = attr_str(e, b"name") {
                            name = n;
                        }
                        if let Some(d) = attr_str(e, b"descr") {
                            descr = d;
                        }
                    }
                    b"blipFill" => in_blip_fill = true,
                    b"blip" | b"svgBlip" if in_blip_fill => {
                        if embed_rid.is_none() {
                            embed_rid = attr_by_local(e, b"embed");
                        }
                    }
                    b"spPr" => in_sp_pr = true,
                    b"xfrm" if in_sp_pr => in_xfrm = true,
                    b"off" if in_xfrm => {
                        left = attr_i64(e, b"x");
                        top = attr_i64(e, b"y");
                    }
                    _ => {}
                }
            }
            Ok(Event::Empty(ref e)) => {
                let local = e.local_name();
                match local.as_ref() {
                    b"cNvPr" if in_nv_pic_pr => {
                        if let Some(n) = attr_str(e, b"name") {
                            name = n;
                        }
                        if let Some(d) = attr_str(e, b"descr") {
                            descr = d;
                        }
                    }
                    b"blip" | b"svgBlip" if in_blip_fill => {
                        if embed_rid.is_none() {
                            embed_rid = attr_by_local(e, b"embed");
                        }
                    }
                    b"off" if in_xfrm => {
                        left = attr_i64(e, b"x");
                        top = attr_i64(e, b"y");
                    }
                    _ => {}
                }
            }
            Ok(Event::End(ref e)) => {
                let local = e.local_name();
                match local.as_ref() {
                    b"nvPicPr" => in_nv_pic_pr = false,
                    b"blipFill" => in_blip_fill = false,
                    b"xfrm" => in_xfrm = false,
                    b"spPr" => in_sp_pr = false,
                    b"pic" => break,
                    _ => {}
                }
            }
            Ok(Event::Eof) => break,
            Err(e) => return Err(Error::Conversion(format!("malformed picture xml: {e}"))),
            Ok(_) => {}
        }
    }

    Ok(Some(SlideShape {
        top,
        left,
        kind: ShapeKind::Picture {
            name,
            descr,
            embed_rid,
        },
    }))
}

fn read_graphic_frame_element(reader: &mut XmlReader<&[u8]>) -> Result<Option<SlideShape>> {
    let mut top: Option<i64> = None;
    let mut left: Option<i64> = None;
    let mut table_rows: Option<Vec<Vec<String>>> = None;
    let mut chart_rid: Option<String> = None;

    let mut in_xfrm = false;
    let mut buf = Vec::new();

    loop {
        buf.clear();
        match reader.read_event_into(&mut buf) {
            Ok(Event::Start(ref e)) => {
                let local = e.local_name();
                match local.as_ref() {
                    b"xfrm" => in_xfrm = true,
                    b"off" if in_xfrm => {
                        left = attr_i64(e, b"x");
                        top = attr_i64(e, b"y");
                    }
                    b"tbl" => {
                        table_rows = Some(read_drawingml_table(reader)?);
                    }
                    b"chart" if chart_rid.is_none() => {
                        chart_rid = attr_rel_id(e);
                    }
                    _ => {}
                }
            }
            Ok(Event::Empty(ref e)) => {
                let local = e.local_name();
                match local.as_ref() {
                    b"off" if in_xfrm => {
                        left = attr_i64(e, b"x");
                        top = attr_i64(e, b"y");
                    }
                    b"chart" if chart_rid.is_none() => {
                        chart_rid = attr_rel_id(e);
                    }
                    _ => {}
                }
            }
            Ok(Event::End(ref e)) => {
                let local = e.local_name();
                match local.as_ref() {
                    b"xfrm" => in_xfrm = false,
                    b"graphicFrame" => break,
                    _ => {}
                }
            }
            Ok(Event::Eof) => break,
            Err(e) => {
                return Err(Error::Conversion(format!(
                    "malformed graphicFrame xml: {e}"
                )));
            }
            Ok(_) => {}
        }
    }

    if let Some(rows) = table_rows {
        return Ok(Some(SlideShape {
            top,
            left,
            kind: ShapeKind::Table { rows },
        }));
    }
    if let Some(rid) = chart_rid {
        return Ok(Some(SlideShape {
            top,
            left,
            kind: ShapeKind::Chart { chart_rid: rid },
        }));
    }
    Ok(None)
}

fn read_drawingml_table(reader: &mut XmlReader<&[u8]>) -> Result<Vec<Vec<String>>> {
    let mut rows: Vec<Vec<String>> = Vec::new();
    let mut buf = Vec::new();

    loop {
        buf.clear();
        match reader.read_event_into(&mut buf) {
            Ok(Event::Start(ref e)) => {
                if e.local_name().as_ref() == b"tr" {
                    rows.push(read_drawingml_row(reader)?);
                }
            }
            Ok(Event::End(ref e)) => {
                if e.local_name().as_ref() == b"tbl" {
                    break;
                }
            }
            Ok(Event::Eof) => break,
            Err(e) => return Err(Error::Conversion(format!("malformed table xml: {e}"))),
            Ok(_) => {}
        }
    }
    Ok(rows)
}

fn read_drawingml_row(reader: &mut XmlReader<&[u8]>) -> Result<Vec<String>> {
    let mut cells: Vec<String> = Vec::new();
    let mut buf = Vec::new();

    loop {
        buf.clear();
        match reader.read_event_into(&mut buf) {
            Ok(Event::Start(ref e)) => {
                if e.local_name().as_ref() == b"tc" {
                    let h_merge = attr_bool(e, b"hMerge");
                    let v_merge = attr_bool(e, b"vMerge");
                    let grid_span = attr_usize(e, b"gridSpan")
                        .unwrap_or(1)
                        .clamp(1, MAX_GRID_SPAN);
                    let cell_text = read_drawingml_cell(reader)?;
                    if h_merge || v_merge {
                        cells.push(String::new());
                    } else {
                        cells.push(cell_text.trim().to_string());
                        // Pad extra columns only if spanned cells aren't already represented as hMerge.
                        // In DrawingML, merged cells still appear as `<a:tc hMerge="1"/>`, so we
                        // don't double-pad when gridSpan > 1.
                        let _ = grid_span;
                    }
                }
            }
            Ok(Event::Empty(ref e)) => {
                if e.local_name().as_ref() == b"tc" {
                    cells.push(String::new());
                }
            }
            Ok(Event::End(ref e)) => {
                if e.local_name().as_ref() == b"tr" {
                    break;
                }
            }
            Ok(Event::Eof) => break,
            Err(e) => return Err(Error::Conversion(format!("malformed table row xml: {e}"))),
            Ok(_) => {}
        }
    }
    Ok(cells)
}

fn read_drawingml_cell(reader: &mut XmlReader<&[u8]>) -> Result<String> {
    let mut text = String::new();
    let mut buf = Vec::new();

    loop {
        buf.clear();
        match reader.read_event_into(&mut buf) {
            Ok(Event::Start(ref e)) => {
                if e.local_name().as_ref() == b"txBody" {
                    let body = read_tx_body_text(reader)?;
                    if !text.is_empty() && !body.is_empty() {
                        text.push(' ');
                    }
                    text.push_str(&body);
                }
            }
            Ok(Event::End(ref e)) => {
                if e.local_name().as_ref() == b"tc" {
                    break;
                }
            }
            Ok(Event::Eof) => break,
            Err(e) => return Err(Error::Conversion(format!("malformed table cell xml: {e}"))),
            Ok(_) => {}
        }
    }
    Ok(text)
}

fn read_tx_body_text(reader: &mut XmlReader<&[u8]>) -> Result<String> {
    let mut paragraphs: Vec<String> = Vec::new();
    let mut current_p = String::new();
    let mut in_p = false;
    let mut in_t = false;
    let mut buf = Vec::new();

    loop {
        buf.clear();
        match reader.read_event_into(&mut buf) {
            Ok(Event::Start(ref e)) => {
                let local = e.local_name();
                match local.as_ref() {
                    b"p" => {
                        in_p = true;
                        current_p.clear();
                    }
                    b"t" if in_p => {
                        in_t = true;
                    }
                    b"br" if in_p => {
                        current_p.push('\n');
                    }
                    b"tab" if in_p => {
                        current_p.push('\t');
                    }
                    _ => {}
                }
            }
            Ok(Event::Empty(ref e)) => {
                if in_p {
                    match e.local_name().as_ref() {
                        b"br" => current_p.push('\n'),
                        b"tab" => current_p.push('\t'),
                        _ => {}
                    }
                }
            }
            Ok(ref event @ (Event::Text(_) | Event::GeneralRef(_))) if in_t => {
                let decoded = super::xml_text(event);
                current_p.push_str(&decoded);
            }
            Ok(Event::CData(ref e)) if in_t => {
                current_p.push_str(&String::from_utf8_lossy(e.as_ref()));
            }
            Ok(Event::End(ref e)) => {
                let local = e.local_name();
                match local.as_ref() {
                    b"t" => in_t = false,
                    b"p" => {
                        paragraphs.push(std::mem::take(&mut current_p));
                        in_p = false;
                    }
                    b"txBody" => break,
                    _ => {}
                }
            }
            Ok(Event::Eof) => break,
            Err(e) => return Err(Error::Conversion(format!("malformed txBody xml: {e}"))),
            Ok(_) => {}
        }
    }

    Ok(paragraphs.join("\n"))
}

/// Extract speaker notes text strictly from body placeholder shapes (`<p:ph type="body"/>`).
fn parse_notes_slide_text(bytes: &[u8]) -> Result<String> {
    let mut reader = XmlReader::from_reader(bytes);
    let mut buf = Vec::new();
    let mut out = String::new();

    loop {
        buf.clear();
        match reader.read_event_into(&mut buf) {
            Ok(Event::Start(ref e)) => {
                if e.local_name().as_ref() == b"sp" {
                    if let Some(body) = read_notes_sp_body(&mut reader)? {
                        if !body.trim().is_empty() {
                            if !out.is_empty() {
                                out.push('\n');
                            }
                            out.push_str(&body);
                        }
                    }
                }
            }
            Ok(Event::Eof) => break,
            Err(e) => return Err(Error::Conversion(format!("malformed notesSlide xml: {e}"))),
            Ok(_) => {}
        }
    }

    Ok(out)
}

fn read_notes_sp_body(reader: &mut XmlReader<&[u8]>) -> Result<Option<String>> {
    let mut is_body_placeholder = false;
    let mut body_text: Option<String> = None;
    let mut in_nv_sp_pr = false;
    let mut buf = Vec::new();

    loop {
        buf.clear();
        match reader.read_event_into(&mut buf) {
            Ok(Event::Start(ref e)) => {
                let local = e.local_name();
                match local.as_ref() {
                    b"nvSpPr" => in_nv_sp_pr = true,
                    b"ph" if in_nv_sp_pr => {
                        if attr_str(e, b"type").as_deref() == Some("body") {
                            is_body_placeholder = true;
                        }
                    }
                    b"txBody" => {
                        body_text = Some(read_tx_body_text(reader)?);
                    }
                    _ => {}
                }
            }
            Ok(Event::Empty(ref e)) => {
                if in_nv_sp_pr
                    && e.local_name().as_ref() == b"ph"
                    && attr_str(e, b"type").as_deref() == Some("body")
                {
                    is_body_placeholder = true;
                }
            }
            Ok(Event::End(ref e)) => {
                let local = e.local_name();
                if local.as_ref() == b"nvSpPr" {
                    in_nv_sp_pr = false;
                } else if local.as_ref() == b"sp" {
                    break;
                }
            }
            Ok(Event::Eof) => break,
            Err(e) => return Err(Error::Conversion(format!("malformed notes sp xml: {e}"))),
            Ok(_) => {}
        }
    }

    if is_body_placeholder {
        Ok(body_text)
    } else {
        Ok(None)
    }
}

#[derive(Debug)]
struct ParsedChart {
    title: String,
    categories: Vec<String>,
    series: Vec<ChartSeries>,
}

#[derive(Debug)]
struct ChartSeries {
    name: String,
    values: Vec<String>,
}

fn parse_chart_xml(bytes: &[u8]) -> Result<Option<ParsedChart>> {
    let mut reader = XmlReader::from_reader(bytes);
    let mut buf = Vec::new();

    let mut title = String::new();
    let mut categories: Vec<String> = Vec::new();
    let mut series_list: Vec<ChartSeries> = Vec::new();

    let mut in_chart = false;
    let mut in_plot_area = false;

    loop {
        buf.clear();
        match reader.read_event_into(&mut buf) {
            Ok(Event::Start(ref e)) => {
                let local = e.local_name();
                match local.as_ref() {
                    b"chart" => in_chart = true,
                    b"title" if in_chart && !in_plot_area => {
                        title = read_chart_title(&mut reader)?;
                    }
                    b"plotArea" if in_chart => {
                        in_plot_area = true;
                    }
                    b"ser" if in_plot_area => {
                        let ser_idx = series_list.len() + 1;
                        let (ser, ser_cats) = read_chart_series(&mut reader, ser_idx)?;
                        if categories.is_empty() && !ser_cats.is_empty() {
                            categories = ser_cats;
                        }
                        series_list.push(ser);
                    }
                    _ => {}
                }
            }
            Ok(Event::End(ref e)) => {
                let local = e.local_name();
                if local.as_ref() == b"plotArea" {
                    in_plot_area = false;
                } else if local.as_ref() == b"chart" {
                    in_chart = false;
                }
            }
            Ok(Event::Eof) => break,
            Err(e) => return Err(Error::Conversion(format!("malformed chart xml: {e}"))),
            Ok(_) => {}
        }
    }

    if series_list.is_empty() {
        return Ok(None);
    }

    Ok(Some(ParsedChart {
        title,
        categories,
        series: series_list,
    }))
}

fn read_chart_title(reader: &mut XmlReader<&[u8]>) -> Result<String> {
    let mut out = String::new();
    let mut in_text = false;
    let mut buf = Vec::new();

    loop {
        buf.clear();
        match reader.read_event_into(&mut buf) {
            Ok(Event::Start(ref e)) => {
                let local = e.local_name();
                if local.as_ref() == b"t" || local.as_ref() == b"v" {
                    in_text = true;
                }
            }
            Ok(ref event @ (Event::Text(_) | Event::GeneralRef(_))) if in_text => {
                let decoded = super::xml_text(event);
                out.push_str(&decoded);
            }
            Ok(Event::End(ref e)) => {
                let local = e.local_name();
                if local.as_ref() == b"t" || local.as_ref() == b"v" {
                    in_text = false;
                } else if local.as_ref() == b"title" {
                    break;
                }
            }
            Ok(Event::Eof) => break,
            Err(e) => return Err(Error::Conversion(format!("malformed chart title xml: {e}"))),
            Ok(_) => {}
        }
    }
    Ok(out)
}

fn read_chart_series(
    reader: &mut XmlReader<&[u8]>,
    fallback_idx: usize,
) -> Result<(ChartSeries, Vec<String>)> {
    let mut name = String::new();
    let mut cats: Vec<String> = Vec::new();
    let mut vals: Vec<String> = Vec::new();
    let mut buf = Vec::new();

    loop {
        buf.clear();
        match reader.read_event_into(&mut buf) {
            Ok(Event::Start(ref e)) => {
                let local = e.local_name();
                match local.as_ref() {
                    b"tx" => {
                        let tx_vals = read_chart_points(reader, b"tx", false)?;
                        if let Some(first) = tx_vals.into_iter().find(|s| !s.is_empty()) {
                            name = first;
                        }
                    }
                    b"cat" | b"xVal" => {
                        let end = if local.as_ref() == b"cat" {
                            b"cat".as_slice()
                        } else {
                            b"xVal".as_slice()
                        };
                        cats = read_chart_points(reader, end, false)?;
                    }
                    b"val" | b"yVal" => {
                        let end = if local.as_ref() == b"val" {
                            b"val".as_slice()
                        } else {
                            b"yVal".as_slice()
                        };
                        vals = read_chart_points(reader, end, true)?;
                    }
                    _ => {}
                }
            }
            Ok(Event::End(ref e)) => {
                if e.local_name().as_ref() == b"ser" {
                    break;
                }
            }
            Ok(Event::Eof) => break,
            Err(e) => {
                return Err(Error::Conversion(format!(
                    "malformed chart series xml: {e}"
                )));
            }
            Ok(_) => {}
        }
    }

    if name.trim().is_empty() {
        name = format!("Series {fallback_idx}");
    }

    Ok((ChartSeries { name, values: vals }, cats))
}

/// Read `<c:pt idx="k"><c:v>...</c:v></c:pt>` or direct `<c:v>...</c:v>` values inside a chart element.
fn read_chart_points(
    reader: &mut XmlReader<&[u8]>,
    end_tag: &[u8],
    format_as_float: bool,
) -> Result<Vec<String>> {
    let mut indexed: Vec<(usize, String)> = Vec::new();
    let mut direct_val = String::new();
    let mut current_pt_idx: Option<usize> = None;
    let mut current_v = String::new();
    let mut in_v = false;
    let mut buf = Vec::new();

    loop {
        buf.clear();
        match reader.read_event_into(&mut buf) {
            Ok(Event::Start(ref e)) => {
                let local = e.local_name();
                if local.as_ref() == b"pt" {
                    current_pt_idx = attr_usize(e, b"idx").or(Some(indexed.len()));
                } else if local.as_ref() == b"v" {
                    in_v = true;
                    current_v.clear();
                }
            }
            Ok(ref event @ (Event::Text(_) | Event::GeneralRef(_))) if in_v => {
                let decoded = super::xml_text(event);
                current_v.push_str(&decoded);
            }
            Ok(Event::End(ref e)) => {
                let local = e.local_name();
                if local.as_ref() == b"v" {
                    in_v = false;
                    let formatted = if format_as_float {
                        format_chart_number(&current_v)
                    } else {
                        current_v.clone()
                    };
                    if let Some(idx) = current_pt_idx {
                        indexed.push((idx, formatted));
                    } else if direct_val.is_empty() {
                        direct_val = formatted;
                    }
                } else if local.as_ref() == b"pt" {
                    current_pt_idx = None;
                } else if local.as_ref() == end_tag {
                    break;
                }
            }
            Ok(Event::Eof) => break,
            Err(e) => return Err(Error::Conversion(format!("malformed chart cache xml: {e}"))),
            Ok(_) => {}
        }
    }

    if indexed.is_empty() {
        if direct_val.is_empty() {
            return Ok(Vec::new());
        }
        return Ok(vec![direct_val]);
    }

    let max_idx = indexed
        .iter()
        .map(|(i, _)| *i)
        .max()
        .unwrap_or(0)
        .min(100_000);
    let mut out = vec![String::new(); max_idx + 1];
    for (idx, val) in indexed {
        if let Some(slot) = out.get_mut(idx) {
            if slot.is_empty() {
                *slot = val;
            } else if !val.is_empty() {
                // Multi-level category caches emit multiple `<c:lvl>` elements with the same idx.
                slot.push(' ');
                slot.push_str(&val);
            }
        }
    }
    Ok(out)
}

/// Format chart series numeric values matching python-pptx / MarkItDown (`120` -> `120.0`).
fn format_chart_number(raw: &str) -> String {
    let trimmed = raw.trim();
    if let Ok(v) = trimmed.parse::<f64>() {
        if v.is_finite() {
            let clean = if v == 0.0 { 0.0 } else { v };
            if clean.fract() == 0.0 && clean.abs() < 9_007_199_254_740_992.0 {
                return format!("{clean:.1}");
            }
            return clean.to_string();
        }
    }
    trimmed.to_string()
}

fn skip_element(reader: &mut XmlReader<&[u8]>, target_local: &[u8]) -> Result<()> {
    let mut depth: usize = 1;
    let mut buf = Vec::new();
    while depth > 0 {
        buf.clear();
        match reader.read_event_into(&mut buf) {
            Ok(Event::Start(ref e)) => {
                if e.local_name().as_ref() == target_local {
                    depth += 1;
                }
            }
            Ok(Event::End(ref e)) => {
                if e.local_name().as_ref() == target_local {
                    depth -= 1;
                }
            }
            Ok(Event::Eof) => break,
            Err(e) => return Err(Error::Conversion(format!("malformed xml: {e}"))),
            Ok(_) => {}
        }
    }
    Ok(())
}

fn decode_attr_value(raw: &[u8]) -> String {
    let text = String::from_utf8_lossy(raw);
    quick_xml::escape::unescape(&text)
        .map(std::borrow::Cow::into_owned)
        .unwrap_or_else(|_| text.into_owned())
}

fn attr_str(e: &BytesStart<'_>, key: &[u8]) -> Option<String> {
    for attr in e.attributes().flatten() {
        if attr.key.as_ref() == key {
            return Some(decode_attr_value(attr.value.as_ref()));
        }
    }
    None
}

fn attr_rel_id(e: &BytesStart<'_>) -> Option<String> {
    let mut fallback: Option<String> = None;
    for attr in e.attributes().flatten() {
        let key = attr.key.as_ref();
        if key == b"r:id" || (key.contains(&b':') && attr.key.local_name().as_ref() == b"id") {
            return Some(decode_attr_value(attr.value.as_ref()));
        }
        if key == b"id" && fallback.is_none() {
            fallback = Some(decode_attr_value(attr.value.as_ref()));
        }
    }
    fallback
}

fn attr_by_local(e: &BytesStart<'_>, local: &[u8]) -> Option<String> {
    for attr in e.attributes().flatten() {
        if attr.key.local_name().as_ref() == local {
            return Some(decode_attr_value(attr.value.as_ref()));
        }
    }
    None
}

fn attr_i64(e: &BytesStart<'_>, key: &[u8]) -> Option<i64> {
    attr_str(e, key)?.trim().parse::<i64>().ok()
}

fn attr_usize(e: &BytesStart<'_>, key: &[u8]) -> Option<usize> {
    attr_str(e, key)?.trim().parse::<usize>().ok()
}

fn attr_bool(e: &BytesStart<'_>, key: &[u8]) -> bool {
    matches!(
        attr_str(e, key).as_deref(),
        Some("1" | "true" | "TRUE" | "on")
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolves_relative_ooxml_paths_and_rejects_escape() {
        assert_eq!(
            resolve_ooxml_target("ppt/slides/slide1.xml", "../charts/chart1.xml").as_deref(),
            Some("ppt/charts/chart1.xml")
        );
        assert_eq!(
            resolve_ooxml_target("ppt/presentation.xml", "slides/slide1.xml").as_deref(),
            Some("ppt/slides/slide1.xml")
        );
        assert_eq!(
            resolve_ooxml_target("ppt/slides/slide1.xml", "../../../etc/passwd"),
            None
        );
    }

    #[test]
    fn sorts_shapes_including_negative_and_missing_coordinates() {
        let mut shapes = vec![
            SlideShape {
                top: Some(200),
                left: Some(100),
                kind: ShapeKind::Text {
                    is_title: false,
                    text: "bottom".into(),
                },
            },
            SlideShape {
                top: Some(-50),
                left: Some(0),
                kind: ShapeKind::Text {
                    is_title: false,
                    text: "neg".into(),
                },
            },
            SlideShape {
                top: None,
                left: None,
                kind: ShapeKind::Text {
                    is_title: true,
                    text: "title".into(),
                },
            },
        ];
        sort_shapes(&mut shapes);
        let texts: Vec<&str> = shapes
            .iter()
            .filter_map(|s| match &s.kind {
                ShapeKind::Text { text, .. } => Some(text.as_str()),
                _ => None,
            })
            .collect();
        assert_eq!(texts, vec!["title", "neg", "bottom"]);
    }
}
