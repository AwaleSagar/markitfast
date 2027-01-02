//! Pure-Rust PowerPoint (`.pptx`) converter built on `zip` and streaming `quick-xml`.
//!
//! Follows presentation slide order via `ppt/presentation.xml` and `.rels`, sorts slide
//! shapes by `(top, left)` coordinates (recursing into `<p:grpSp>` groups), renders
//! titles, text frames, tables (`<a:tbl>`), embedded charts (`ppt/charts/chart*.xml`),
//! pictures (including SVG blips) with `keep_data_uris` support, and speaker notes.
//! A placeholder without its own position takes the one on its slide layout or master.

use std::collections::{BTreeMap, HashMap};
use std::fmt::Write as _;
use std::io::Cursor;

use quick_xml::Reader as XmlReader;
use quick_xml::events::{BytesStart, Event};

use super::ooxml::{
    ContentTypes, Relationship, attr_by_local, attr_rel_id, attr_str, parse_content_types,
    parse_relationships, rels_path_for, resolve_ooxml_target, skip_element, trim_string_in_place,
};
use crate::archive::{BoundedZipArchive, open_zip_archive, sanitize_archive_path};
use crate::limits::ConversionContext;
use crate::markdown;
use crate::{ConversionOptions, Converter, DocumentConverterResult, Error, Result, StreamInfo};

/// MIME prefix matching OOXML PresentationML packages.
const PPTX_MIME_PREFIX: &str = "application/vnd.openxmlformats-officedocument.presentationml";

/// Maximum nesting depth for `<p:grpSp>` shape groups to guard against hostile XML.
const MAX_GROUP_DEPTH: u32 = 64;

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
        if let Some(mime) = info.mimetype_essence()
            && mime
                .get(..PPTX_MIME_PREFIX.len())
                .is_some_and(|p| p.eq_ignore_ascii_case(PPTX_MIME_PREFIX))
        {
            return true;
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
        let mut inherited = InheritedPositions::default();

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
            inherited.apply(
                &mut shapes,
                &slide_path,
                &slide_rels,
                &mut archive,
                &child_ctx,
            )?;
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
                && let Some(notes_path) = resolve_ooxml_target(&slide_path, &notes_rel.target)
                && let Some(notes_bytes) =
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

        trim_string_in_place(&mut out);
        Ok(DocumentConverterResult::new(out))
    }
}

#[derive(Debug)]
struct SlideShape {
    top: Option<i64>,
    left: Option<i64>,
    /// Set on slide shapes that may inherit a position.
    placeholder: Option<Placeholder>,
    kind: ShapeKind,
}

/// The `<p:ph>` identity linking a shape to its layout and master.
#[derive(Debug)]
struct Placeholder {
    idx: u32,
    kind: String,
}

impl Placeholder {
    fn from_element(e: &BytesStart<'_>) -> Self {
        Self {
            idx: attr_str(e, b"idx")
                .and_then(|idx| idx.trim().parse().ok())
                .unwrap_or(0),
            kind: attr_str(e, b"type").unwrap_or_else(|| "obj".into()),
        }
    }

    /// The type of the master placeholder that a layout placeholder inherits from.
    fn master_kind(&self) -> &str {
        match self.kind.as_str() {
            "title" | "ctrTitle" => "title",
            kind @ ("dt" | "ftr" | "sldNum") => kind,
            _ => "body",
        }
    }
}

/// `(top, left)` of a shape.
type Position = (Option<i64>, Option<i64>);

/// Placeholder positions of the layouts and masters read so far, so each part is read once.
#[derive(Default)]
struct InheritedPositions {
    /// By layout path, then placeholder `idx`, with master positions already filled in.
    layouts: HashMap<String, HashMap<u32, Position>>,
    /// By master path, then placeholder type.
    masters: HashMap<String, HashMap<String, Position>>,
}

impl InheritedPositions {
    /// Fill in missing positions of placeholders, as `python-pptx` does.
    fn apply(
        &mut self,
        shapes: &mut [SlideShape],
        slide_path: &str,
        slide_rels: &HashMap<String, Relationship>,
        archive: &mut BoundedZipArchive<Cursor<&[u8]>>,
        ctx: &ConversionContext<'_>,
    ) -> Result<()> {
        if !shapes
            .iter()
            .any(|s| s.placeholder.is_some() && (s.top.is_none() || s.left.is_none()))
        {
            return Ok(());
        }
        let Some(layout_path) = related_part(slide_path, slide_rels, "/slideLayout") else {
            return Ok(());
        };
        if !self.layouts.contains_key(&layout_path) {
            let positions = self.read_layout(&layout_path, archive, ctx)?;
            self.layouts.insert(layout_path.clone(), positions);
        }
        let Some(layout) = self.layouts.get(&layout_path) else {
            return Ok(());
        };
        for shape in shapes {
            if let Some(ph) = &shape.placeholder
                && let Some(&(top, left)) = layout.get(&ph.idx)
            {
                shape.top = shape.top.or(top);
                shape.left = shape.left.or(left);
            }
        }
        Ok(())
    }

    fn read_layout(
        &mut self,
        layout_path: &str,
        archive: &mut BoundedZipArchive<Cursor<&[u8]>>,
        ctx: &ConversionContext<'_>,
    ) -> Result<HashMap<u32, Position>> {
        let placeholders = read_part_placeholders(layout_path, archive, ctx)?;
        let rels_path = rels_path_for(layout_path);
        let rels = match archive.read_entry_by_name_case_insensitive(&rels_path, ctx)? {
            Some(b) => parse_relationships(&b),
            None => HashMap::new(),
        };
        let master_path = related_part(layout_path, &rels, "/slideMaster");
        if let Some(path) = &master_path
            && !self.masters.contains_key(path)
        {
            let mut positions = HashMap::new();
            for (ph, position) in read_part_placeholders(path, archive, ctx)? {
                positions.entry(ph.kind).or_insert(position);
            }
            self.masters.insert(path.clone(), positions);
        }
        let master = master_path.and_then(|path| self.masters.get(&path));

        let mut positions = HashMap::new();
        for (ph, (top, left)) in placeholders {
            let (master_top, master_left) = master
                .and_then(|m| m.get(ph.master_kind()))
                .copied()
                .unwrap_or_default();
            positions
                .entry(ph.idx)
                .or_insert((top.or(master_top), left.or(master_left)));
        }
        Ok(positions)
    }
}

/// Resolve the internal part that `source` links to with a relationship type ending in `rel_type`.
fn related_part(
    source: &str,
    rels: &HashMap<String, Relationship>,
    rel_type: &str,
) -> Option<String> {
    rels.values()
        .find(|r| !r.is_external && r.rel_type.ends_with(rel_type))
        .and_then(|r| resolve_ooxml_target(source, &r.target))
}

/// Placeholders and their positions in a layout or master. A missing part has none.
///
/// Positions only affect shape order, so malformed XML just ends the scan.
fn read_part_placeholders(
    path: &str,
    archive: &mut BoundedZipArchive<Cursor<&[u8]>>,
    ctx: &ConversionContext<'_>,
) -> Result<Vec<(Placeholder, Position)>> {
    let mut found = Vec::new();
    let Some(bytes) = archive.read_entry_by_name_case_insensitive(path, ctx)? else {
        return Ok(found);
    };
    let mut reader = XmlReader::from_reader(bytes.as_slice());
    let mut placeholder = None;
    let mut position = Position::default();
    let mut in_xfrm = false;

    loop {
        match reader.read_event() {
            Ok(ref event @ (Event::Start(ref e) | Event::Empty(ref e))) => {
                match e.local_name().as_ref() {
                    b"sp" | b"pic" | b"graphicFrame" => {
                        placeholder = None;
                        position = Position::default();
                    }
                    b"ph" => placeholder = Some(Placeholder::from_element(e)),
                    b"xfrm" => in_xfrm = matches!(event, Event::Start(_)),
                    b"off" if in_xfrm => position = attr_offset(e),
                    _ => {}
                }
            }
            Ok(Event::End(ref e)) => match e.local_name().as_ref() {
                b"xfrm" => in_xfrm = false,
                b"sp" | b"pic" | b"graphicFrame" => {
                    if let Some(ph) = placeholder.take() {
                        found.push((ph, position));
                    }
                }
                _ => {}
            },
            Ok(Event::Eof) | Err(_) => break,
            Ok(_) => {}
        }
    }
    Ok(found)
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
                    let table_md =
                        markdown::format_table_rows_bounded(rows, ctx.tracker().table_budget())?;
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
    if ctx.options().keep_data_uris
        && let Some(rid) = embed_rid
        && let Some(rel) = slide_rels.get(rid)
        && !rel.is_external
        && let Some(img_path) = resolve_ooxml_target(slide_path, &rel.target)
        && let Some(img_bytes) = archive.read_entry_by_name_case_insensitive(&img_path, ctx)?
    {
        let mime = content_types.mime_for_path(&img_path);
        return Ok(markdown::format_data_uri(&mime, &img_bytes, true));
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

            let row_count = chart
                .categories
                .len
                .max(chart.series.iter().map(|s| s.values.len).max().unwrap_or(0));
            // A few bytes per series can name a far-away row, so charge the empty
            // cells before materializing the series x row grid.
            let supplied = chart
                .series
                .iter()
                .map(|s| s.values.points.len())
                .fold(chart.categories.points.len(), usize::saturating_add);
            ctx.tracker().table_budget().charge(
                row_count
                    .saturating_mul(headers.len())
                    .saturating_sub(supplied),
            )?;
            let mut rows = Vec::with_capacity(row_count);
            for r in 0..row_count {
                let mut row = Vec::with_capacity(headers.len());
                let cat = if r < chart.categories.len {
                    chart.categories.get(r)
                } else {
                    format!("{}", r + 1)
                };
                row.push(cat);
                for ser in &chart.series {
                    row.push(ser.values.get(r));
                }
                rows.push(row);
            }

            out.push_str(&markdown::format_table_bounded(
                &headers,
                &rows,
                ctx.tracker().table_budget(),
            )?);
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
            && let Some(clean) = sanitize_archive_path(&rel.target)
        {
            return Ok(clean);
        }
    }
    Ok("ppt/presentation.xml".into())
}

fn parse_presentation_slide_rids(bytes: &[u8]) -> Result<Vec<String>> {
    let mut rids = Vec::new();
    let mut reader = XmlReader::from_reader(bytes);
    let mut in_sld_id_lst = false;

    loop {
        match reader.read_event() {
            Ok(Event::Start(ref e)) => {
                let local = e.local_name();
                if local.as_ref() == b"sldIdLst" {
                    in_sld_id_lst = true;
                } else if in_sld_id_lst
                    && local.as_ref() == b"sldId"
                    && let Some(rid) = rel_id_or_bare_id(e)
                {
                    rids.push(rid);
                }
            }
            Ok(Event::Empty(ref e)) => {
                if in_sld_id_lst
                    && e.local_name().as_ref() == b"sldId"
                    && let Some(rid) = rel_id_or_bare_id(e)
                {
                    rids.push(rid);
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

    loop {
        match reader.read_event() {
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
    let mut skip_fallback = false;

    loop {
        match reader.read_event() {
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
    let mut in_grp_sp_pr = false;
    let mut in_xfrm = false;
    let mut skip_fallback = false;

    loop {
        match reader.read_event() {
            Ok(Event::Start(ref e)) => {
                let local = e.local_name();
                match local.as_ref() {
                    b"Choice" => skip_fallback = true,
                    b"Fallback" if skip_fallback => skip_element(reader, b"Fallback")?,
                    b"grpSpPr" => in_grp_sp_pr = true,
                    b"xfrm" if in_grp_sp_pr => in_xfrm = true,
                    b"off" if in_xfrm => {
                        (top, left) = attr_offset(e);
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
                    (top, left) = attr_offset(e);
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
        placeholder: None,
        kind: ShapeKind::Group { children },
    }))
}

fn read_sp_element(reader: &mut XmlReader<&[u8]>) -> Result<Option<SlideShape>> {
    let mut name = String::new();
    let mut descr = String::new();
    let mut has_ph = false;
    let mut ph_type: Option<String> = None;
    let mut ph_idx: Option<String> = None;
    let mut placeholder: Option<Placeholder> = None;
    let mut top: Option<i64> = None;
    let mut left: Option<i64> = None;
    let mut text = String::new();
    let mut has_tx_body = false;
    let mut embed_rid: Option<String> = None;

    let mut in_nv_sp_pr = false;
    let mut in_sp_pr = false;
    let mut in_xfrm = false;
    let mut in_blip_fill = false;

    loop {
        match reader.read_event() {
            Ok(Event::Start(ref e)) => {
                let local = e.local_name();
                match local.as_ref() {
                    b"nvSpPr" => in_nv_sp_pr = true,
                    b"cNvPr" if in_nv_sp_pr => {
                        read_name_and_descr(e, &mut name, &mut descr);
                    }
                    b"ph" if in_nv_sp_pr => {
                        has_ph = true;
                        placeholder = Some(Placeholder::from_element(e));
                        ph_type = attr_str(e, b"type");
                        ph_idx = attr_str(e, b"idx");
                    }
                    b"spPr" => in_sp_pr = true,
                    b"xfrm" if in_sp_pr => in_xfrm = true,
                    b"off" if in_xfrm => {
                        (top, left) = attr_offset(e);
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
                        read_name_and_descr(e, &mut name, &mut descr);
                    }
                    b"ph" if in_nv_sp_pr => {
                        has_ph = true;
                        placeholder = Some(Placeholder::from_element(e));
                        ph_type = attr_str(e, b"type");
                        ph_idx = attr_str(e, b"idx");
                    }
                    b"off" if in_xfrm => {
                        (top, left) = attr_offset(e);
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
            placeholder,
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
        placeholder,
        kind: ShapeKind::Text { is_title, text },
    }))
}

fn read_pic_element(reader: &mut XmlReader<&[u8]>) -> Result<Option<SlideShape>> {
    let mut name = String::new();
    let mut descr = String::new();
    let mut embed_rid: Option<String> = None;
    let mut top: Option<i64> = None;
    let mut left: Option<i64> = None;
    let mut placeholder: Option<Placeholder> = None;

    let mut in_nv_pic_pr = false;
    let mut in_sp_pr = false;
    let mut in_xfrm = false;
    let mut in_blip_fill = false;

    loop {
        match reader.read_event() {
            Ok(Event::Start(ref e)) => {
                let local = e.local_name();
                match local.as_ref() {
                    b"nvPicPr" => in_nv_pic_pr = true,
                    b"cNvPr" if in_nv_pic_pr => {
                        read_name_and_descr(e, &mut name, &mut descr);
                    }
                    b"ph" if in_nv_pic_pr => placeholder = Some(Placeholder::from_element(e)),
                    b"blipFill" => in_blip_fill = true,
                    b"blip" | b"svgBlip" if in_blip_fill => {
                        if embed_rid.is_none() {
                            embed_rid = attr_by_local(e, b"embed");
                        }
                    }
                    b"spPr" => in_sp_pr = true,
                    b"xfrm" if in_sp_pr => in_xfrm = true,
                    b"off" if in_xfrm => {
                        (top, left) = attr_offset(e);
                    }
                    _ => {}
                }
            }
            Ok(Event::Empty(ref e)) => {
                let local = e.local_name();
                match local.as_ref() {
                    b"cNvPr" if in_nv_pic_pr => {
                        read_name_and_descr(e, &mut name, &mut descr);
                    }
                    b"ph" if in_nv_pic_pr => placeholder = Some(Placeholder::from_element(e)),
                    b"blip" | b"svgBlip" if in_blip_fill => {
                        if embed_rid.is_none() {
                            embed_rid = attr_by_local(e, b"embed");
                        }
                    }
                    b"off" if in_xfrm => {
                        (top, left) = attr_offset(e);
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
        placeholder,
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

    loop {
        match reader.read_event() {
            Ok(Event::Start(ref e)) => {
                let local = e.local_name();
                match local.as_ref() {
                    b"xfrm" => in_xfrm = true,
                    b"off" if in_xfrm => {
                        (top, left) = attr_offset(e);
                    }
                    b"tbl" => {
                        table_rows = Some(read_drawingml_table(reader)?);
                    }
                    b"chart" if chart_rid.is_none() => {
                        chart_rid = rel_id_or_bare_id(e);
                    }
                    _ => {}
                }
            }
            Ok(Event::Empty(ref e)) => {
                let local = e.local_name();
                match local.as_ref() {
                    b"off" if in_xfrm => {
                        (top, left) = attr_offset(e);
                    }
                    b"chart" if chart_rid.is_none() => {
                        chart_rid = rel_id_or_bare_id(e);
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
            placeholder: None,
            kind: ShapeKind::Table { rows },
        }));
    }
    if let Some(rid) = chart_rid {
        return Ok(Some(SlideShape {
            top,
            left,
            placeholder: None,
            kind: ShapeKind::Chart { chart_rid: rid },
        }));
    }
    Ok(None)
}

fn read_drawingml_table(reader: &mut XmlReader<&[u8]>) -> Result<Vec<Vec<String>>> {
    let mut rows: Vec<Vec<String>> = Vec::new();

    loop {
        match reader.read_event() {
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

    loop {
        match reader.read_event() {
            Ok(Event::Start(ref e)) => {
                if e.local_name().as_ref() == b"tc" {
                    // Each cell covered by a merge has its own `a:tc`, so a `gridSpan`
                    // needs no padding. The covered cells render empty.
                    let merged = attr_bool(e, b"hMerge") || attr_bool(e, b"vMerge");
                    let text = read_drawingml_cell(reader)?;
                    cells.push(if merged {
                        String::new()
                    } else {
                        text.trim().to_string()
                    });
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

    loop {
        match reader.read_event() {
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
    let mut out = String::new();
    let mut para_count = 0usize;
    let mut in_p = false;
    let mut in_t = false;

    loop {
        match reader.read_event() {
            Ok(Event::Start(ref e)) => {
                let local = e.local_name();
                match local.as_ref() {
                    b"p" => {
                        if para_count > 0 {
                            out.push('\n');
                        }
                        para_count += 1;
                        in_p = true;
                    }
                    b"t" if in_p => {
                        in_t = true;
                    }
                    // Its `a:tab` children define tab stops; they are not text.
                    b"tabLst" => skip_element(reader, b"tabLst")?,
                    b"br" if in_p => {
                        out.push('\n');
                    }
                    b"tab" if in_p => {
                        out.push('\t');
                    }
                    _ => {}
                }
            }
            Ok(Event::Empty(ref e)) => match e.local_name().as_ref() {
                // A blank line, which `python-pptx` keeps like any other paragraph.
                b"p" => {
                    if para_count > 0 {
                        out.push('\n');
                    }
                    para_count += 1;
                }
                b"br" if in_p => out.push('\n'),
                b"tab" if in_p => out.push('\t'),
                _ => {}
            },
            Ok(ref event @ (Event::Text(_) | Event::GeneralRef(_))) if in_t => {
                let decoded = super::xml_text(event);
                out.push_str(&decoded);
            }
            Ok(Event::CData(ref e)) if in_t => {
                out.push_str(&String::from_utf8_lossy(e.as_ref()));
            }
            Ok(Event::End(ref e)) => {
                let local = e.local_name();
                match local.as_ref() {
                    b"t" => in_t = false,
                    b"p" => {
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

    Ok(out)
}

/// Extract speaker notes text strictly from body placeholder shapes (`<p:ph type="body"/>`).
fn parse_notes_slide_text(bytes: &[u8]) -> Result<String> {
    let mut reader = XmlReader::from_reader(bytes);
    let mut out = String::new();

    loop {
        match reader.read_event() {
            Ok(Event::Start(ref e)) => {
                if e.local_name().as_ref() == b"sp"
                    && let Some(body) = read_notes_sp_body(&mut reader)?
                    && !body.trim().is_empty()
                {
                    if !out.is_empty() {
                        out.push('\n');
                    }
                    out.push_str(&body);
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

    loop {
        match reader.read_event() {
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
    categories: ChartPoints,
    series: Vec<ChartSeries>,
}

#[derive(Debug)]
struct ChartSeries {
    name: String,
    values: ChartPoints,
}

/// Cached chart points by index. Gaps stay unallocated because the index comes from the file.
#[derive(Debug, Default)]
struct ChartPoints {
    /// Number of rows spanned, including gaps.
    len: usize,
    points: BTreeMap<usize, String>,
}

impl ChartPoints {
    fn get(&self, idx: usize) -> String {
        self.points.get(&idx).cloned().unwrap_or_default()
    }
}

fn parse_chart_xml(bytes: &[u8]) -> Result<Option<ParsedChart>> {
    let mut reader = XmlReader::from_reader(bytes);

    let mut title = String::new();
    let mut categories = ChartPoints::default();
    let mut series_list: Vec<ChartSeries> = Vec::new();

    let mut in_chart = false;
    let mut in_plot_area = false;

    loop {
        match reader.read_event() {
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
                        if categories.len == 0 && ser_cats.len > 0 {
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

    loop {
        match reader.read_event() {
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
                } else if matches!(local.as_ref(), b"p" | b"br") {
                    separate_words(&mut out);
                }
            }
            Ok(Event::Empty(ref e)) if e.local_name().as_ref() == b"br" => {
                separate_words(&mut out);
            }
            Ok(Event::Eof) => break,
            Err(e) => return Err(Error::Conversion(format!("malformed chart title xml: {e}"))),
            Ok(_) => {}
        }
    }
    Ok(out)
}

/// End a line of a chart title, which has to stay on one Markdown heading line.
fn separate_words(out: &mut String) {
    if !out.is_empty() && !out.ends_with(char::is_whitespace) {
        out.push(' ');
    }
}

fn read_chart_series(
    reader: &mut XmlReader<&[u8]>,
    fallback_idx: usize,
) -> Result<(ChartSeries, ChartPoints)> {
    let mut name = String::new();
    let mut cats = ChartPoints::default();
    let mut vals = ChartPoints::default();

    loop {
        match reader.read_event() {
            Ok(Event::Start(ref e)) => {
                let local = e.local_name();
                match local.as_ref() {
                    b"tx" => {
                        let tx_vals = read_chart_points(reader, b"tx", false)?;
                        if let Some(first) = tx_vals.points.into_values().find(|s| !s.is_empty()) {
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
) -> Result<ChartPoints> {
    let mut indexed: Vec<(usize, String)> = Vec::new();
    let mut direct_val = String::new();
    let mut current_pt_idx: Option<usize> = None;
    let mut current_v = String::new();
    let mut in_v = false;

    loop {
        match reader.read_event() {
            Ok(Event::Start(ref e)) => {
                let local = e.local_name();
                if local.as_ref() == b"pt" {
                    current_pt_idx = attr_num(e, b"idx").or(Some(indexed.len()));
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
            return Ok(ChartPoints::default());
        }
        return Ok(ChartPoints {
            len: 1,
            points: BTreeMap::from([(0, direct_val)]),
        });
    }

    let max_idx = indexed
        .iter()
        .map(|(i, _)| *i)
        .max()
        .unwrap_or(0)
        .min(100_000);
    let mut points: BTreeMap<usize, String> = BTreeMap::new();
    for (idx, val) in indexed {
        if idx <= max_idx {
            let slot = points.entry(idx).or_default();
            if slot.is_empty() {
                *slot = val;
            } else if !val.is_empty() {
                // Multi-level category caches emit multiple `<c:lvl>` elements with the same idx.
                slot.push(' ');
                slot.push_str(&val);
            }
        }
    }
    Ok(ChartPoints {
        len: max_idx + 1,
        points,
    })
}

/// Format chart series numeric values matching python-pptx / MarkItDown (`120` -> `120.0`).
fn format_chart_number(raw: &str) -> String {
    let trimmed = raw.trim();
    if let Ok(v) = trimmed.parse::<f64>()
        && v.is_finite()
    {
        let clean = if v == 0.0 { 0.0 } else { v };
        if clean.fract() == 0.0 && clean.abs() < 9_007_199_254_740_992.0 {
            return format!("{clean:.1}");
        }
        return clean.to_string();
    }
    trimmed.to_string()
}

/// The prefixed relationship id, else a bare `id`.
fn rel_id_or_bare_id(e: &BytesStart<'_>) -> Option<String> {
    attr_rel_id(e).or_else(|| attr_str(e, b"id"))
}

/// Copy a `<p:cNvPr>` element's `name` and `descr`, where present.
fn read_name_and_descr(e: &BytesStart<'_>, name: &mut String, descr: &mut String) {
    if let Some(n) = attr_str(e, b"name") {
        *name = n;
    }
    if let Some(d) = attr_str(e, b"descr") {
        *descr = d;
    }
}

/// The position given by an `<a:off>` element.
fn attr_offset(e: &BytesStart<'_>) -> Position {
    (attr_num(e, b"y"), attr_num(e, b"x"))
}

fn attr_num<T: std::str::FromStr>(e: &BytesStart<'_>, key: &[u8]) -> Option<T> {
    let attr = e.attributes().flatten().find(|a| a.key.as_ref() == key)?;
    std::str::from_utf8(attr.value.as_ref())
        .ok()?
        .trim()
        .parse()
        .ok()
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
    fn merged_table_cells_render_empty_without_extra_columns() {
        let cell = |attrs: &str, text: &str| {
            format!(
                "<a:tc {attrs}><a:txBody><a:p><a:r><a:t>{text}</a:t></a:r></a:p></a:txBody></a:tc>"
            )
        };
        let xml = format!(
            "<a:tbl><a:tr>{}{}{}</a:tr><a:tr>{}<a:tc/></a:tr></a:tbl>",
            cell(r#"gridSpan="2" rowSpan="2""#, " wide "),
            cell(r#"hMerge="1""#, "hidden"),
            cell("", "plain"),
            cell(r#"vMerge="true""#, "hidden"),
        );
        let mut reader = XmlReader::from_reader(xml.as_bytes());
        let rows = read_drawingml_table(&mut reader).unwrap();
        assert_eq!(rows, [vec!["wide", "", "plain"], vec!["", ""]]);
    }

    #[test]
    fn reads_shape_name_and_offset_from_both_element_forms() {
        for (props, off) in [
            (
                r#"<p:cNvPr name="n" descr="d"/>"#,
                r#"<a:off x=" 1 " y="2"/>"#,
            ),
            (
                r#"<p:cNvPr name="n" descr="d"></p:cNvPr>"#,
                r#"<a:off x=" 1 " y="2"></a:off>"#,
            ),
        ] {
            let xml = format!(
                "<p:pic><p:nvPicPr>{props}</p:nvPicPr><p:spPr><a:xfrm>{off}</a:xfrm></p:spPr></p:pic>"
            );
            let mut reader = XmlReader::from_reader(xml.as_bytes());
            reader.read_event().unwrap();
            let shape = read_pic_element(&mut reader).unwrap().unwrap();
            assert_eq!((shape.top, shape.left), (Some(2), Some(1)));
            assert!(matches!(
                shape.kind,
                ShapeKind::Picture { name, descr, .. } if name == "n" && descr == "d"
            ));
        }
    }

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
                placeholder: None,
                kind: ShapeKind::Text {
                    is_title: false,
                    text: "bottom".into(),
                },
            },
            SlideShape {
                top: Some(-50),
                left: Some(0),
                placeholder: None,
                kind: ShapeKind::Text {
                    is_title: false,
                    text: "neg".into(),
                },
            },
            SlideShape {
                top: None,
                left: None,
                placeholder: None,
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

    #[test]
    fn self_closing_paragraphs_are_blank_lines() {
        let xml = "<p:txBody><a:p/><a:p><a:r><a:t>one</a:t></a:r></a:p><a:p/>\
                   <a:p><a:r><a:t>two</a:t></a:r></a:p></p:txBody>";
        let mut reader = XmlReader::from_reader(xml.as_bytes());
        assert_eq!(read_tx_body_text(&mut reader).unwrap(), "\none\n\ntwo");
    }

    #[test]
    fn chart_title_lines_stay_separate_words() {
        for xml in [
            "<c:title><a:p><a:r><a:t>Sales</a:t></a:r></a:p>\
             <a:p><a:r><a:t>2024</a:t></a:r></a:p></c:title>",
            "<c:title><a:p><a:r><a:t>Sales</a:t></a:r><a:br/>\
             <a:r><a:t>2024</a:t></a:r></a:p></c:title>",
            "<c:title><a:p><a:r><a:t>Sales </a:t></a:r><a:br><a:rPr/></a:br>\
             <a:r><a:t>20</a:t></a:r><a:r><a:t>24</a:t></a:r></a:p></c:title>",
        ] {
            let mut reader = XmlReader::from_reader(xml.as_bytes());
            reader.read_event().unwrap();
            let title = read_chart_title(&mut reader).unwrap();
            assert_eq!(title.trim(), "Sales 2024", "{xml}");
        }
    }

    #[test]
    fn sparse_chart_points_are_limited_before_allocation() {
        // Each tiny series names one far-away point, so every series would grow to 100,001 rows.
        let series =
            r#"<c:ser><c:val><c:pt idx="100000"><c:v>1</c:v></c:pt></c:val></c:ser>"#.repeat(100);
        let chart = format!(
            "<c:chartSpace><c:chart><c:plotArea><c:barChart>{series}</c:barChart></c:plotArea></c:chart></c:chartSpace>"
        );
        let parts = [
            (
                "ppt/presentation.xml",
                r#"<p:presentation><p:sldIdLst><p:sldId id="256" r:id="rId1"/></p:sldIdLst></p:presentation>"#,
            ),
            (
                "ppt/_rels/presentation.xml.rels",
                r#"<Relationships><Relationship Id="rId1" Type="slide" Target="slides/slide1.xml"/></Relationships>"#,
            ),
            (
                "ppt/slides/slide1.xml",
                r#"<p:sld><p:cSld><p:spTree><p:graphicFrame><a:graphic><a:graphicData><c:chart r:id="rId1"/></a:graphicData></a:graphic></p:graphicFrame></p:spTree></p:cSld></p:sld>"#,
            ),
            (
                "ppt/slides/_rels/slide1.xml.rels",
                r#"<Relationships><Relationship Id="rId1" Type="chart" Target="../charts/chart1.xml"/></Relationships>"#,
            ),
            ("ppt/charts/chart1.xml", chart.as_str()),
        ];
        let mut zip = zip::ZipWriter::new(Cursor::new(Vec::new()));
        let stored = zip::write::SimpleFileOptions::default()
            .compression_method(zip::CompressionMethod::Stored);
        for (name, body) in parts {
            zip.start_file(name, stored).unwrap();
            std::io::Write::write_all(&mut zip, body.as_bytes()).unwrap();
        }
        let bytes = zip.finish().unwrap().into_inner();

        let result = PptxConverter.convert(
            &bytes,
            &StreamInfo::with_extension(".pptx"),
            &ConversionOptions::default(),
        );
        // Report only the size on failure: the unbounded output is tens of megabytes.
        match result {
            Err(err @ Error::TablePaddingLimitExceeded { .. }) => assert!(err.is_terminal()),
            Err(err) => panic!("unexpected error: {err:?}"),
            Ok(res) => panic!("produced {} bytes of Markdown", res.markdown.len()),
        }
    }
}
