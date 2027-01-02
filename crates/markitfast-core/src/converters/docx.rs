//! Pure-Rust Word (`.docx`) converter built on `zip` and streaming `quick-xml`.
//!
//! Parses WordprocessingML packages directly without intermediate HTML DOM round-trips,
//! respecting [`crate::ArchiveLimits`], cumulative [`crate::ResourceTracker`] budgets,
//! timeouts, `options.keep_data_uris`, and Mammoth-compatible `options.style_map` rules.
//! Supports headings, inline styles, nested lists via `numbering.xml`, hyperlinks,
//! embedded images, tables with header rows and merged/multiline cells, footnotes,
//! endnotes, comments, and OMML (`<m:oMath>` / `<m:oMathPara>`) equations.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::fmt::Write as _;

use quick_xml::Reader as XmlReader;
use quick_xml::events::{BytesStart, Event};

use super::ooxml::{
    ContentTypes, Relationship, attr_by_local, attr_rel_id, attr_str, parse_content_types,
    parse_relationships, rels_path_for, resolve_ooxml_target, skip_element, trim_string_in_place,
};
use crate::archive::{open_zip_archive, sanitize_archive_path};
use crate::limits::ConversionContext;
use crate::markdown::{self, ListMarker};
use crate::{ConversionOptions, Converter, DocumentConverterResult, Error, Result, StreamInfo};

/// MIME type for OOXML WordprocessingML documents.
const DOCX_MIME: &str = "application/vnd.openxmlformats-officedocument.wordprocessingml.document";

/// Maximum `basedOn` style inheritance hops before stopping cycle traversal.
const MAX_STYLE_INHERITANCE_DEPTH: usize = 16;

/// Maximum nested `<w:tbl>` depth inside table cells.
const MAX_TABLE_DEPTH: u32 = 16;

/// Maximum `w:gridSpan` honored for a single table cell.
const MAX_GRID_SPAN: usize = 256;

/// Maximum OMML recursion depth for hostile deeply nested equations.
const MAX_OMML_DEPTH: u32 = 64;

/// Maximum recursion depth for `<w:sdt>` / `<w:ins>` containers inside paragraphs.
const MAX_INLINE_DEPTH: u32 = 64;

/// Converter for Microsoft Word documents (`.docx`).
///
/// Matches Microsoft MarkItDown's `DocxConverter` Markdown output while streaming XML
/// directly in pure Rust with full archive bomb and timeout protection.
pub struct DocxConverter;

impl Converter for DocxConverter {
    fn accepts(&self, info: &StreamInfo) -> bool {
        if info
            .extension
            .as_deref()
            .is_some_and(|ext| ext.eq_ignore_ascii_case(".docx"))
        {
            return true;
        }
        if let Some(mime) = info.mimetype_essence()
            && mime
                .get(..DOCX_MIME.len())
                .is_some_and(|p| p.eq_ignore_ascii_case(DOCX_MIME))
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
            return Err(Error::Conversion("empty docx input".into()));
        }

        let package = load_docx_package(bytes, ctx)?;
        let doc_path = package.document_path();
        let doc_bytes = package
            .get_part(&doc_path)
            .ok_or_else(|| Error::Conversion(format!("docx missing '{doc_path}'")))?;

        let content_types = package
            .get_part("[Content_Types].xml")
            .map(parse_content_types)
            .unwrap_or_default();

        let rels_path = rels_path_for(&doc_path);
        let doc_rels = package
            .get_part(&rels_path)
            .map(parse_relationships)
            .unwrap_or_default();

        let styles =
            resolve_related_part(&package, &doc_path, &doc_rels, "/styles", "word/styles.xml")
                .map(parse_styles)
                .unwrap_or_default();

        let numbering = resolve_related_part(
            &package,
            &doc_path,
            &doc_rels,
            "/numbering",
            "word/numbering.xml",
        )
        .map(parse_numbering)
        .unwrap_or_default();

        // Build Mammoth-compatible style map: embedded `mammoth/style-map` overridden by caller options.
        let mut style_map = StyleMap::default();
        if let Some(embedded) = package.get_part("mammoth/style-map") {
            let text = String::from_utf8_lossy(embedded);
            style_map.apply_rules(&text);
        }
        if let Some(caller_map) = ctx.options().style_map.as_deref() {
            style_map.apply_rules(caller_map);
        }

        let footnotes_bytes = resolve_related_part(
            &package,
            &doc_path,
            &doc_rels,
            "/footnotes",
            "word/footnotes.xml",
        );
        let endnotes_bytes = resolve_related_part(
            &package,
            &doc_path,
            &doc_rels,
            "/endnotes",
            "word/endnotes.xml",
        );
        let comments_bytes = resolve_related_part(
            &package,
            &doc_path,
            &doc_rels,
            "/comments",
            "word/comments.xml",
        );

        let resolved_styles = build_resolved_styles(&styles, &style_map);

        let mut state = RenderState {
            package: &package,
            doc_path: &doc_path,
            rels: &doc_rels,
            content_types: &content_types,
            resolved_styles: &resolved_styles,
            numbering: &numbering,
            style_map: &style_map,
            ctx,
            list_tracker: ListTracker::default(),
            footnotes_cited: Vec::new(),
            footnotes_index: HashMap::new(),
            endnotes_cited: Vec::new(),
            endnotes_index: HashMap::new(),
            comments_cited: Vec::new(),
            comments_index: HashMap::new(),
            fields: Vec::new(),
            field_link: None,
            text_boxes: Vec::new(),
            in_text_box: false,
        };

        let mut out = String::with_capacity(doc_bytes.len() / 4);
        render_document_xml(doc_bytes, &mut state, &mut out)?;

        // Append referenced footnotes, endnotes, and comments (if enabled).
        if !state.footnotes_cited.is_empty()
            && let Some(fn_bytes) = footnotes_bytes
        {
            let fn_map = parse_notes_map(fn_bytes, b"footnote", &mut state)?;
            append_notes_section(&state.footnotes_cited, &fn_map, "footnote", &mut out);
        }
        if !state.endnotes_cited.is_empty()
            && let Some(en_bytes) = endnotes_bytes
        {
            let en_map = parse_notes_map(en_bytes, b"endnote", &mut state)?;
            append_notes_section(&state.endnotes_cited, &en_map, "endnote", &mut out);
        }
        if style_map.include_comments
            && !state.comments_cited.is_empty()
            && let Some(cm_bytes) = comments_bytes
        {
            let cm_map = parse_notes_map(cm_bytes, b"comment", &mut state)?;
            append_comments_section(&state.comments_cited, &cm_map, &mut out);
        }

        trim_string_in_place(&mut out);
        Ok(DocumentConverterResult::new(out))
    }
}

/// Validated, case-insensitively indexed subset of a `.docx` ZIP package.
struct DocxPackage {
    parts: HashMap<String, Vec<u8>>,
}

impl DocxPackage {
    fn get_part(&self, path: &str) -> Option<&[u8]> {
        let key = normalize_part_key(path);
        self.parts.get(&key).map(Vec::as_slice)
    }

    fn document_path(&self) -> String {
        if let Some(rels_bytes) = self.get_part("_rels/.rels") {
            let rels = parse_relationships(rels_bytes);
            if let Some(rel) = rels
                .values()
                .find(|r| !r.is_external && r.rel_type.ends_with("/officeDocument"))
                && let Some(clean) = sanitize_archive_path(&rel.target)
            {
                return clean;
            }
        }
        "word/document.xml".into()
    }
}

/// Read needed XML/rels parts (plus media when `keep_data_uris` is enabled) through
/// [`open_zip_archive`], while validating archive safety limits on skipped entries
/// without allocating entry buffers.
fn load_docx_package(bytes: &[u8], ctx: &ConversionContext<'_>) -> Result<DocxPackage> {
    let (mut archive, child_ctx) = open_zip_archive(bytes, ctx)?;
    let keep_media = child_ctx.options().keep_data_uris;
    let entry_names = archive.entry_names();
    let mut parts = HashMap::new();

    for (idx, raw_name) in entry_names.iter().enumerate() {
        let key = normalize_part_key(raw_name);
        let should_keep = key == "[content_types].xml"
            || key == "_rels/.rels"
            || key == "mammoth/style-map"
            || key.ends_with(".rels")
            || is_docx_xml_part(&key)
            || (keep_media && key.contains("/media/"));
        if should_keep {
            let entry = archive.read_entry_by_index(idx, &child_ctx)?;
            if !entry.is_dir {
                parts.insert(key, entry.bytes);
            }
        } else {
            archive.validate_entry_by_index(idx, &child_ctx)?;
        }
    }

    Ok(DocxPackage { parts })
}

fn is_docx_xml_part(key: &str) -> bool {
    key.ends_with(".xml")
        && !key.contains("/theme/")
        && !key.ends_with("/fonttable.xml")
        && !key.ends_with("/settings.xml")
        && !key.ends_with("/websettings.xml")
        && !key.starts_with("docprops/")
}

fn normalize_part_key(path: &str) -> String {
    path.replace('\\', "/")
        .trim_start_matches('/')
        .to_ascii_lowercase()
}

fn resolve_related_part<'a>(
    package: &'a DocxPackage,
    doc_path: &str,
    rels: &HashMap<String, Relationship>,
    rel_suffix: &str,
    fallback_path: &str,
) -> Option<&'a [u8]> {
    if let Some(rel) = rels
        .values()
        .find(|r| !r.is_external && r.rel_type.ends_with(rel_suffix))
        && let Some(resolved) = resolve_ooxml_target(doc_path, &rel.target)
        && let Some(bytes) = package.get_part(&resolved)
    {
        return Some(bytes);
    }
    package.get_part(fallback_path)
}

#[derive(Debug, Clone, Default)]
struct StyleDef {
    name: String,
    based_on: Option<String>,
    outline_lvl: Option<u8>,
    num_id: Option<String>,
    ilvl: Option<usize>,
    bold: Option<bool>,
    italic: Option<bool>,
    underline: Option<bool>,
    strike: Option<bool>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ParagraphTarget {
    Heading(u8),
    Blockquote,
    CodeBlock,
    Paragraph,
    Ignore,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum UnderlineMode {
    HtmlU,
    Bold,
    Italic,
    Plain,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RunStyleTarget {
    Code,
    Bold,
    Italic,
    Strike,
    Underline,
    Sup,
    Sub,
    Ignore,
}

#[derive(Debug, Clone)]
struct StyleMap {
    paragraph_rules: HashMap<String, ParagraphTarget>,
    run_rules: HashMap<String, RunStyleTarget>,
    underline_mode: UnderlineMode,
    include_comments: bool,
}

impl Default for StyleMap {
    fn default() -> Self {
        Self {
            paragraph_rules: HashMap::new(),
            run_rules: HashMap::new(),
            underline_mode: UnderlineMode::HtmlU,
            include_comments: false,
        }
    }
}

impl StyleMap {
    fn apply_rules(&mut self, raw: &str) {
        for raw_line in raw.lines() {
            let line = raw_line.trim();
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            let Some((lhs_raw, rhs_raw)) = line.split_once("=>") else {
                continue;
            };
            let lhs = lhs_raw.trim();
            let rhs = rhs_raw.trim();
            let rhs_clean = rhs.split(':').next().unwrap_or(rhs).trim();

            if lhs.eq_ignore_ascii_case("comment-reference") {
                self.include_comments = rhs_clean != "!";
                continue;
            }
            if lhs.eq_ignore_ascii_case("u") {
                self.underline_mode = match rhs_clean.to_ascii_lowercase().as_str() {
                    "u" => UnderlineMode::HtmlU,
                    "strong" | "b" => UnderlineMode::Bold,
                    "em" | "i" => UnderlineMode::Italic,
                    _ => UnderlineMode::Plain,
                };
                continue;
            }
            if let Some(style_name) = extract_style_name_selector(lhs, "p") {
                let target = match rhs_clean.to_ascii_lowercase().as_str() {
                    "h1" => Some(ParagraphTarget::Heading(1)),
                    "h2" => Some(ParagraphTarget::Heading(2)),
                    "h3" => Some(ParagraphTarget::Heading(3)),
                    "h4" => Some(ParagraphTarget::Heading(4)),
                    "h5" => Some(ParagraphTarget::Heading(5)),
                    "h6" => Some(ParagraphTarget::Heading(6)),
                    "blockquote" => Some(ParagraphTarget::Blockquote),
                    "pre" => Some(ParagraphTarget::CodeBlock),
                    "p" => Some(ParagraphTarget::Paragraph),
                    "!" => Some(ParagraphTarget::Ignore),
                    _ => None,
                };
                if let Some(t) = target {
                    self.paragraph_rules
                        .insert(style_name.to_ascii_lowercase(), t);
                }
                continue;
            }
            if let Some(style_name) = extract_style_name_selector(lhs, "r") {
                let target = match rhs_clean.to_ascii_lowercase().as_str() {
                    "code" => Some(RunStyleTarget::Code),
                    "strong" | "b" => Some(RunStyleTarget::Bold),
                    "em" | "i" => Some(RunStyleTarget::Italic),
                    "s" | "del" | "strike" => Some(RunStyleTarget::Strike),
                    "u" => Some(RunStyleTarget::Underline),
                    "sup" => Some(RunStyleTarget::Sup),
                    "sub" => Some(RunStyleTarget::Sub),
                    "!" => Some(RunStyleTarget::Ignore),
                    _ => None,
                };
                if let Some(t) = target {
                    self.run_rules.insert(style_name.to_ascii_lowercase(), t);
                }
            }
        }
    }
}

fn extract_style_name_selector(lhs: &str, element: &str) -> Option<String> {
    let rest = lhs.strip_prefix(element)?.trim_start();
    let inner = rest.strip_prefix('[')?.strip_suffix(']')?.trim();
    let (key, val) = inner.split_once('=')?;
    if !key.trim().eq_ignore_ascii_case("style-name") {
        return None;
    }
    let unquoted = val.trim().trim_matches('\'').trim_matches('"').to_string();
    if unquoted.is_empty() {
        None
    } else {
        Some(unquoted)
    }
}

#[derive(Debug, Clone, Default)]
struct LevelDef {
    is_ordered: bool,
    start: usize,
}

#[derive(Debug, Default)]
struct NumberingDefs {
    abstract_nums: HashMap<String, HashMap<usize, LevelDef>>,
    nums: HashMap<String, NumMapping>,
}

#[derive(Debug, Clone)]
struct NumMapping {
    abstract_id: String,
    start_overrides: HashMap<usize, usize>,
}

impl NumberingDefs {
    fn level_info(&self, num_id: &str, ilvl: usize) -> LevelDef {
        if let Some(mapping) = self.nums.get(num_id)
            && let Some(levels) = self.abstract_nums.get(&mapping.abstract_id)
            && let Some(lvl) = levels.get(&ilvl)
        {
            let start = mapping
                .start_overrides
                .get(&ilvl)
                .copied()
                .unwrap_or(lvl.start);
            return LevelDef {
                is_ordered: lvl.is_ordered,
                start,
            };
        }
        LevelDef {
            is_ordered: false,
            start: 1,
        }
    }
}

#[derive(Debug, Default)]
struct ListTracker {
    /// Counters per `numId`, ordered by level, so that restarting the deeper levels
    /// of one list never scans the others.
    counters: HashMap<String, BTreeMap<usize, usize>>,
    last_list: Option<(String, bool)>,
}

impl ListTracker {
    fn next_marker(
        &mut self,
        num_id: &str,
        ilvl: usize,
        defs: &NumberingDefs,
    ) -> (ListMarker, bool) {
        let info = defs.level_info(num_id, ilvl);
        // Reset counters for deeper levels of the same list in place.
        if let Some(levels) = self.counters.get_mut(num_id) {
            while levels.last_key_value().is_some_and(|(&lvl, _)| lvl > ilvl) {
                levels.pop_last();
            }
        }

        let marker = if info.is_ordered {
            let entry = self
                .counters
                .entry(num_id.to_string())
                .or_default()
                .entry(ilvl)
                .and_modify(|c| *c += 1)
                .or_insert(info.start.max(1));
            ListMarker::Ordered(*entry)
        } else {
            ListMarker::Unordered
        };

        let switched_list = match &self.last_list {
            None => true,
            Some((prev_id, prev_ordered)) => {
                *prev_ordered != info.is_ordered || (ilvl == 0 && prev_id != num_id)
            }
        };
        self.last_list = Some((num_id.to_string(), info.is_ordered));
        (marker, switched_list)
    }

    fn end_list(&mut self) {
        self.last_list = None;
    }
}

/// Flattened, pre-resolved style metadata computed once from `styles.xml` and `StyleMap`.
#[derive(Debug, Clone, Default)]
struct ResolvedStyle<'s> {
    paragraph_target: Option<ParagraphTarget>,
    /// Borrowed: many styles may inherit one arbitrarily long `numId`.
    num_id: Option<&'s str>,
    ilvl: Option<usize>,
    char_target: Option<RunStyleTarget>,
    is_code: bool,
    bold: bool,
    italic: bool,
    underline: bool,
    strike: bool,
}

fn build_resolved_styles<'s>(
    styles: &'s HashMap<String, StyleDef>,
    style_map: &StyleMap,
) -> HashMap<String, ResolvedStyle<'s>> {
    let mut resolved = HashMap::with_capacity(styles.len());
    let has_para_rules = !style_map.paragraph_rules.is_empty();
    let has_run_rules = !style_map.run_rules.is_empty();

    for (sid, def) in styles {
        // 1. Style-map paragraph override along `basedOn` chain.
        let mut mapped_target: Option<ParagraphTarget> = None;
        if has_para_rules {
            let mut cur = Some(sid.as_str());
            for _ in 0..MAX_STYLE_INHERITANCE_DEPTH {
                let Some(id) = cur else { break };
                if let Some(t) = style_map.paragraph_rules.get(&id.to_ascii_lowercase()) {
                    mapped_target = Some(*t);
                    break;
                }
                let Some(d) = styles.get(id) else { break };
                if !d.name.is_empty()
                    && let Some(t) = style_map.paragraph_rules.get(&d.name.to_ascii_lowercase())
                {
                    mapped_target = Some(*t);
                    break;
                }
                cur = d.based_on.as_deref();
            }
        }

        // 2. Heading level along `basedOn` chain (if no style-map override).
        let paragraph_target = if mapped_target.is_some() {
            mapped_target
        } else {
            let mut heading_lvl: Option<u8> = None;
            let mut cur = Some(sid.as_str());
            for _ in 0..MAX_STYLE_INHERITANCE_DEPTH {
                let Some(id) = cur else { break };
                if let Some(lvl) = heading_level_from_name(id) {
                    heading_lvl = Some(lvl);
                    break;
                }
                if let Some(d) = styles.get(id) {
                    if let Some(lvl) = heading_level_from_name(&d.name) {
                        heading_lvl = Some(lvl);
                        break;
                    }
                    if let Some(outline) = d.outline_lvl
                        && outline < 6
                    {
                        heading_lvl = Some(outline + 1);
                        break;
                    }
                    cur = d.based_on.as_deref();
                } else {
                    break;
                }
            }
            heading_lvl.map(ParagraphTarget::Heading)
        };

        // 3. Numbering along `basedOn` chain.
        let mut found_num: Option<&'s str> = None;
        let mut found_ilvl: Option<usize> = None;
        {
            let mut cur = Some(sid.as_str());
            for _ in 0..MAX_STYLE_INHERITANCE_DEPTH {
                let Some(id) = cur else { break };
                let Some(d) = styles.get(id) else { break };
                if found_num.is_none() {
                    found_num = d.num_id.as_deref();
                }
                if found_ilvl.is_none() {
                    found_ilvl = d.ilvl;
                }
                if found_num.is_some() && found_ilvl.is_some() {
                    break;
                }
                cur = d.based_on.as_deref();
            }
        }

        // 4. Character style rules.
        let lower_id = sid.to_ascii_lowercase();
        let lower_name = def.name.to_ascii_lowercase();
        let char_target = if has_run_rules {
            style_map
                .run_rules
                .get(&lower_name)
                .or_else(|| style_map.run_rules.get(&lower_id))
                .copied()
        } else {
            None
        };
        let is_code = is_code_style_name(&lower_id) || is_code_style_name(&lower_name);

        resolved.insert(
            sid.clone(),
            ResolvedStyle {
                paragraph_target,
                num_id: found_num,
                ilvl: found_ilvl,
                char_target,
                is_code,
                bold: def.bold == Some(true),
                italic: def.italic == Some(true),
                underline: def.underline == Some(true),
                strike: def.strike == Some(true),
            },
        );
    }

    resolved
}

struct RenderState<'a> {
    package: &'a DocxPackage,
    doc_path: &'a str,
    rels: &'a HashMap<String, Relationship>,
    content_types: &'a ContentTypes,
    resolved_styles: &'a HashMap<String, ResolvedStyle<'a>>,
    numbering: &'a NumberingDefs,
    style_map: &'a StyleMap,
    ctx: &'a ConversionContext<'a>,
    list_tracker: ListTracker,
    footnotes_cited: Vec<String>,
    footnotes_index: HashMap<String, usize>,
    endnotes_cited: Vec<String>,
    endnotes_index: HashMap<String, usize>,
    comments_cited: Vec<String>,
    comments_index: HashMap<String, usize>,
    /// Open complex fields: the instructions read so far, until `separate`.
    fields: Vec<Option<String>>,
    field_link: Option<FieldLink>,
    /// Rendered text boxes waiting for their anchoring paragraph to end.
    text_boxes: Vec<String>,
    in_text_box: bool,
}

impl<'a> RenderState<'a> {
    fn resolve_paragraph_target(
        &self,
        style_id: Option<&str>,
        direct_outline: Option<u8>,
    ) -> ParagraphTarget {
        if let Some(sid) = style_id {
            if let Some(res) = self.resolved_styles.get(sid) {
                if let Some(target) = res.paragraph_target {
                    return target;
                }
            } else {
                if !self.style_map.paragraph_rules.is_empty()
                    && let Some(target) = self
                        .style_map
                        .paragraph_rules
                        .get(&sid.to_ascii_lowercase())
                {
                    return *target;
                }
                if let Some(lvl) = heading_level_from_name(sid) {
                    return ParagraphTarget::Heading(lvl);
                }
            }
        }
        if let Some(outline) = direct_outline
            && outline < 6
        {
            return ParagraphTarget::Heading(outline + 1);
        }
        ParagraphTarget::Paragraph
    }

    fn resolve_style_numbering(&self, style_id: &str) -> (Option<&'a str>, Option<usize>) {
        match self.resolved_styles.get(style_id) {
            Some(res) => (res.num_id, res.ilvl),
            None => (None, None),
        }
    }

    fn resolve_char_style(&self, r_style: &str, style: &mut RunStyle) {
        if let Some(res) = self.resolved_styles.get(r_style) {
            if let Some(target) = res.char_target {
                apply_run_style_target(target, style);
                return;
            }
            if res.is_code {
                style.code = true;
            }
            if res.bold {
                style.bold = true;
            }
            if res.italic {
                style.italic = true;
            }
            if res.underline {
                style.underline = true;
            }
            if res.strike {
                style.strike = true;
            }
            return;
        }

        let lower_id = r_style.to_ascii_lowercase();
        if let Some(target) = self.style_map.run_rules.get(&lower_id) {
            apply_run_style_target(*target, style);
            return;
        }
        if is_code_style_name(&lower_id) {
            style.code = true;
        }
    }

    fn cite_footnote(&mut self, id: &str) -> usize {
        if let Some(&num) = self.footnotes_index.get(id) {
            return num;
        }
        let owned = id.to_string();
        self.footnotes_cited.push(owned.clone());
        let num = self.footnotes_cited.len();
        self.footnotes_index.insert(owned, num);
        num
    }

    fn cite_endnote(&mut self, id: &str) -> usize {
        if let Some(&num) = self.endnotes_index.get(id) {
            return num;
        }
        let owned = id.to_string();
        self.endnotes_cited.push(owned.clone());
        let num = self.endnotes_cited.len();
        self.endnotes_index.insert(owned, num);
        num
    }

    fn cite_comment(&mut self, id: &str) -> usize {
        if let Some(&num) = self.comments_index.get(id) {
            return num;
        }
        let owned = id.to_string();
        self.comments_cited.push(owned.clone());
        let num = self.comments_cited.len();
        self.comments_index.insert(owned, num);
        num
    }
}

fn apply_run_style_target(target: RunStyleTarget, style: &mut RunStyle) {
    match target {
        RunStyleTarget::Code => style.code = true,
        RunStyleTarget::Bold => style.bold = true,
        RunStyleTarget::Italic => style.italic = true,
        RunStyleTarget::Strike => style.strike = true,
        RunStyleTarget::Underline => style.underline = true,
        RunStyleTarget::Sup => style.vert_align = VertAlign::Sup,
        RunStyleTarget::Sub => style.vert_align = VertAlign::Sub,
        RunStyleTarget::Ignore => style.ignore = true,
    }
}

fn heading_level_from_name(name: &str) -> Option<u8> {
    let trimmed = name.trim();
    if !trimmed
        .get(..7)
        .is_some_and(|p| p.eq_ignore_ascii_case("heading"))
    {
        return None;
    }
    let rest = trimmed.get(7..)?;
    let level = rest.trim().parse::<u8>().ok()?;
    if (1..=6).contains(&level) {
        Some(level)
    } else {
        None
    }
}

fn is_code_style_name(lower: &str) -> bool {
    matches!(
        lower,
        "code" | "codechar" | "inlinecode" | "verbatimchar" | "htmlcode" | "sourcecode"
    )
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
enum VertAlign {
    #[default]
    Baseline,
    Sup,
    Sub,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
struct RunStyle {
    bold: bool,
    italic: bool,
    underline: bool,
    strike: bool,
    code: bool,
    vert_align: VertAlign,
    ignore: bool,
}

#[derive(Debug, Clone)]
enum InlinePiece {
    StyledText {
        style: RunStyle,
        text: String,
    },
    Raw(String),
    /// Where the result of a `HYPERLINK` field begins.
    FieldStart,
}

/// The `HYPERLINK` field whose result is being collected.
struct FieldLink {
    /// Nesting depth of the field, counting from 1.
    depth: usize,
    /// Index of its [`InlinePiece::FieldStart`] marker.
    start: usize,
    href: String,
}

fn push_inline_text(pieces: &mut Vec<InlinePiece>, style: RunStyle, text: &str) {
    if text.is_empty() || style.ignore {
        return;
    }
    if let Some(InlinePiece::StyledText {
        style: prev_style,
        text: prev_text,
    }) = pieces.last_mut()
        && *prev_style == style
    {
        prev_text.push_str(text);
        return;
    }
    pieces.push(InlinePiece::StyledText {
        style,
        text: text.to_string(),
    });
}

fn render_inline_pieces(pieces: &[InlinePiece], underline_mode: UnderlineMode) -> String {
    let est_len: usize = pieces
        .iter()
        .map(|p| match p {
            InlinePiece::Raw(s) | InlinePiece::StyledText { text: s, .. } => s.len(),
            InlinePiece::FieldStart => 0,
        })
        .sum();
    let mut out = String::with_capacity(est_len);
    for piece in pieces {
        match piece {
            InlinePiece::Raw(raw) => out.push_str(raw),
            InlinePiece::StyledText { style, text } => {
                write_styled_span(text, *style, underline_mode, &mut out);
            }
            InlinePiece::FieldStart => {}
        }
    }
    out
}

fn write_styled_span(text: &str, style: RunStyle, underline_mode: UnderlineMode, out: &mut String) {
    if text.is_empty() || style.ignore {
        return;
    }

    if style.code {
        out.push_str(&markdown::inline_code(text));
        return;
    }

    let mut eff_bold = style.bold;
    let mut eff_italic = style.italic;
    let mut use_html_u = false;

    if style.underline {
        match underline_mode {
            UnderlineMode::HtmlU => use_html_u = true,
            UnderlineMode::Bold => eff_bold = true,
            UnderlineMode::Italic => eff_italic = true,
            UnderlineMode::Plain => {}
        }
    }

    // Preserve pure-whitespace underlined runs as plain whitespace without empty `<u> </u>` tags,
    // matching MarkItDown's `test_docx_underlined_whitespace_is_preserved`.
    let has_emphasis = eff_bold || eff_italic || style.strike || use_html_u;
    let (lead, core, trail) = if has_emphasis {
        split_outer_whitespace(text)
    } else {
        ("", text, "")
    };

    if core.is_empty() {
        out.push_str(text);
        return;
    }

    out.push_str(lead);
    match style.vert_align {
        VertAlign::Sup => out.push_str("<sup>"),
        VertAlign::Sub => out.push_str("<sub>"),
        VertAlign::Baseline => {}
    }
    match (eff_bold, eff_italic) {
        (true, true) => out.push_str("***"),
        (true, false) => out.push_str("**"),
        (false, true) => out.push('*'),
        (false, false) => {}
    }
    if use_html_u {
        out.push_str("<u>");
    }
    if style.strike {
        out.push_str("~~");
    }

    out.push_str(core);

    if style.strike {
        out.push_str("~~");
    }
    if use_html_u {
        out.push_str("</u>");
    }
    match (eff_bold, eff_italic) {
        (true, true) => out.push_str("***"),
        (true, false) => out.push_str("**"),
        (false, true) => out.push('*'),
        (false, false) => {}
    }
    match style.vert_align {
        VertAlign::Sup => out.push_str("</sup>"),
        VertAlign::Sub => out.push_str("</sub>"),
        VertAlign::Baseline => {}
    }
    out.push_str(trail);
}

fn split_outer_whitespace(s: &str) -> (&str, &str, &str) {
    let trimmed_start = s.trim_start();
    let lead_len = s.len().saturating_sub(trimmed_start.len());
    let core = trimmed_start.trim_end();
    let core_end = lead_len + core.len();
    let lead = s.get(..lead_len).unwrap_or("");
    let trail = s.get(core_end..).unwrap_or("");
    (lead, core, trail)
}

fn render_document_xml(bytes: &[u8], state: &mut RenderState<'_>, out: &mut String) -> Result<()> {
    let mut reader = XmlReader::from_reader(bytes);

    loop {
        match reader.read_event() {
            Ok(Event::Start(ref e)) => {
                if e.local_name().as_ref() == b"body" {
                    render_block_container(&mut reader, b"body", state, out, 0)?;
                    break;
                }
            }
            Ok(Event::Eof) => break,
            Err(e) => {
                return Err(Error::Conversion(format!(
                    "malformed word/document.xml: {e}"
                )));
            }
            Ok(_) => {}
        }
    }
    Ok(())
}

fn render_block_container(
    reader: &mut XmlReader<&[u8]>,
    end_tag: &[u8],
    state: &mut RenderState<'_>,
    out: &mut String,
    table_depth: u32,
) -> Result<()> {
    let mut skip_fallback = false;

    loop {
        state.ctx.check_timeout()?;
        match reader.read_event() {
            Ok(Event::Start(ref e)) => {
                let local = e.local_name();
                match local.as_ref() {
                    b"Choice" => skip_fallback = true,
                    b"Fallback" if skip_fallback => skip_element(reader, b"Fallback")?,
                    b"p" => {
                        let para = read_paragraph(reader, state, 0)?;
                        emit_paragraph(&para, state, out);
                        for text_box in std::mem::take(&mut state.text_boxes) {
                            state.list_tracker.end_list();
                            ensure_blank_line(out);
                            out.push_str(&text_box);
                            out.push('\n');
                        }
                    }
                    b"tbl" => {
                        state.list_tracker.end_list();
                        if table_depth < MAX_TABLE_DEPTH {
                            let table_md = read_table(reader, state, table_depth + 1)?;
                            if !table_md.is_empty() {
                                ensure_blank_line(out);
                                out.push_str(&table_md);
                            }
                        } else {
                            skip_element(reader, b"tbl")?;
                        }
                    }
                    // `<w:sdtContent>` needs no arm: reading on, without
                    // recursing, picks up its blocks at any nesting depth.
                    b"oMathPara" if e.name().as_ref().contains(&b':') => {
                        state.list_tracker.end_list();
                        let mut math_pieces = Vec::new();
                        read_omml_para(reader, &mut math_pieces)?;
                        let rendered =
                            render_inline_pieces(&math_pieces, state.style_map.underline_mode);
                        let trimmed = rendered.trim();
                        if !trimmed.is_empty() {
                            ensure_blank_line(out);
                            out.push_str(trimmed);
                            out.push('\n');
                        }
                    }
                    b"oMath" if e.name().as_ref().contains(&b':') => {
                        state.list_tracker.end_list();
                        let latex = read_omml_element(reader, b"oMath", 0)?;
                        let trimmed = latex.trim();
                        if !trimmed.is_empty() {
                            ensure_blank_line(out);
                            let _ = writeln!(out, "${trimmed}$");
                        }
                    }
                    b"oMathPara" | b"oMath" => {
                        let tag = local.as_ref().to_vec();
                        skip_element(reader, &tag)?;
                    }
                    // `moveFrom` holds the old copy of a tracked move.
                    b"del" | b"moveFrom" => {
                        let tag = local.as_ref().to_vec();
                        skip_element(reader, &tag)?;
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
            Err(e) => return Err(Error::Conversion(format!("malformed docx body xml: {e}"))),
            Ok(_) => {}
        }
    }
    Ok(())
}

#[derive(Debug)]
struct ParsedParagraph {
    style_id: Option<String>,
    outline_lvl: Option<u8>,
    num_id: Option<String>,
    ilvl: Option<usize>,
    content: String,
}

fn read_paragraph(
    reader: &mut XmlReader<&[u8]>,
    state: &mut RenderState<'_>,
    depth: u32,
) -> Result<ParsedParagraph> {
    let mut style_id: Option<String> = None;
    let mut outline_lvl: Option<u8> = None;
    let mut num_id: Option<String> = None;
    let mut ilvl: Option<usize> = None;
    let mut pieces: Vec<InlinePiece> = Vec::new();
    let mut skip_fallback = false;

    loop {
        match reader.read_event() {
            Ok(Event::Start(ref e)) => {
                let local = e.local_name();
                match local.as_ref() {
                    b"Choice" => skip_fallback = true,
                    b"Fallback" if skip_fallback => skip_element(reader, b"Fallback")?,
                    b"pPr" => {
                        read_paragraph_props(
                            reader,
                            &mut style_id,
                            &mut outline_lvl,
                            &mut num_id,
                            &mut ilvl,
                        )?;
                    }
                    b"r" => {
                        read_run(reader, state, &mut pieces)?;
                    }
                    b"hyperlink" => {
                        let rid = attr_rel_id(e);
                        let anchor = attr_by_local(e, b"anchor");
                        read_hyperlink(
                            reader,
                            state,
                            rid.as_deref(),
                            anchor.as_deref(),
                            &mut pieces,
                            depth + 1,
                        )?;
                    }
                    b"oMathPara" => {
                        read_omml_para(reader, &mut pieces)?;
                    }
                    b"oMath" => {
                        let latex = read_omml_element(reader, b"oMath", 0)?;
                        let trimmed = latex.trim();
                        if !trimmed.is_empty() {
                            pieces.push(InlinePiece::Raw(format!("${trimmed}$")));
                        }
                    }
                    b"ins" | b"smartTag" | b"sdt" | b"sdtContent" => {
                        if depth < MAX_INLINE_DEPTH {
                            let tag = local.as_ref().to_vec();
                            read_inline_wrapper(reader, &tag, state, &mut pieces, depth + 1)?;
                        } else {
                            let tag = local.as_ref().to_vec();
                            skip_element(reader, &tag)?;
                        }
                    }
                    b"del" | b"moveFrom" => {
                        let tag = local.as_ref().to_vec();
                        skip_element(reader, &tag)?;
                    }
                    _ => {}
                }
            }
            Ok(Event::End(ref e)) => {
                let local = e.local_name();
                if local.as_ref() == b"AlternateContent" {
                    skip_fallback = false;
                } else if local.as_ref() == b"p" {
                    break;
                }
            }
            Ok(Event::Eof) => break,
            Err(e) => return Err(Error::Conversion(format!("malformed paragraph xml: {e}"))),
            Ok(_) => {}
        }
    }

    // A field that runs past its paragraph links only its first part.
    close_field_link(state, &mut pieces);
    state.field_link = None;

    let content = render_inline_pieces(&pieces, state.style_map.underline_mode);
    Ok(ParsedParagraph {
        style_id,
        outline_lvl,
        num_id,
        ilvl,
        content,
    })
}

fn read_inline_wrapper(
    reader: &mut XmlReader<&[u8]>,
    end_tag: &[u8],
    state: &mut RenderState<'_>,
    pieces: &mut Vec<InlinePiece>,
    depth: u32,
) -> Result<()> {
    let mut skip_fallback = false;

    loop {
        match reader.read_event() {
            Ok(Event::Start(ref e)) => {
                let local = e.local_name();
                match local.as_ref() {
                    b"Choice" => skip_fallback = true,
                    b"Fallback" if skip_fallback => skip_element(reader, b"Fallback")?,
                    b"r" => read_run(reader, state, pieces)?,
                    b"hyperlink" if depth >= MAX_INLINE_DEPTH => {
                        skip_element(reader, b"hyperlink")?;
                    }
                    b"hyperlink" => {
                        let rid = attr_rel_id(e);
                        let anchor = attr_by_local(e, b"anchor");
                        read_hyperlink(
                            reader,
                            state,
                            rid.as_deref(),
                            anchor.as_deref(),
                            pieces,
                            depth + 1,
                        )?;
                    }
                    b"oMathPara" => {
                        read_omml_para(reader, pieces)?;
                    }
                    b"oMath" => {
                        let latex = read_omml_element(reader, b"oMath", 0)?;
                        let trimmed = latex.trim();
                        if !trimmed.is_empty() {
                            pieces.push(InlinePiece::Raw(format!("${trimmed}$")));
                        }
                    }
                    b"del" | b"moveFrom" | b"sdtPr" => {
                        let tag = local.as_ref().to_vec();
                        skip_element(reader, &tag)?;
                    }
                    b"ins" | b"smartTag" | b"sdt" | b"sdtContent" => {
                        let tag = local.as_ref().to_vec();
                        if depth < MAX_INLINE_DEPTH {
                            read_inline_wrapper(reader, &tag, state, pieces, depth + 1)?;
                        } else {
                            skip_element(reader, &tag)?;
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
            Err(e) => return Err(Error::Conversion(format!("malformed inline xml: {e}"))),
            Ok(_) => {}
        }
    }
    Ok(())
}

fn read_paragraph_props(
    reader: &mut XmlReader<&[u8]>,
    style_id: &mut Option<String>,
    outline_lvl: &mut Option<u8>,
    num_id: &mut Option<String>,
    ilvl: &mut Option<usize>,
) -> Result<()> {
    let mut in_num_pr = false;

    loop {
        match reader.read_event() {
            Ok(Event::Start(ref e)) => {
                let local = e.local_name();
                match local.as_ref() {
                    b"pStyle" => *style_id = attr_by_local(e, b"val"),
                    b"outlineLvl" => {
                        *outline_lvl = attr_by_local(e, b"val").and_then(|v| v.parse::<u8>().ok());
                    }
                    b"numPr" => in_num_pr = true,
                    b"numId" if in_num_pr => *num_id = attr_by_local(e, b"val"),
                    b"ilvl" if in_num_pr => {
                        *ilvl = attr_by_local(e, b"val").and_then(|v| v.parse::<usize>().ok());
                    }
                    b"rPr" => skip_element(reader, b"rPr")?,
                    // Holds the properties from before a tracked change.
                    b"pPrChange" => skip_element(reader, b"pPrChange")?,
                    _ => {}
                }
            }
            Ok(Event::Empty(ref e)) => {
                let local = e.local_name();
                match local.as_ref() {
                    b"pStyle" => *style_id = attr_by_local(e, b"val"),
                    b"outlineLvl" => {
                        *outline_lvl = attr_by_local(e, b"val").and_then(|v| v.parse::<u8>().ok());
                    }
                    b"numId" if in_num_pr => *num_id = attr_by_local(e, b"val"),
                    b"ilvl" if in_num_pr => {
                        *ilvl = attr_by_local(e, b"val").and_then(|v| v.parse::<usize>().ok());
                    }
                    _ => {}
                }
            }
            Ok(Event::End(ref e)) => {
                let local = e.local_name();
                if local.as_ref() == b"numPr" {
                    in_num_pr = false;
                } else if local.as_ref() == b"pPr" {
                    break;
                }
            }
            Ok(Event::Eof) => break,
            Err(e) => return Err(Error::Conversion(format!("malformed pPr xml: {e}"))),
            Ok(_) => {}
        }
    }
    Ok(())
}

/// Characters of the Symbol font from 0x20 to 0x7E, following Adobe's encoding.
/// `\0` marks a code without a Unicode character.
const SYMBOL_FONT_LOW: &str = concat!(
    " !∀#∃%&∋()∗+,−./0123456789:;<=>?",
    "≅ΑΒΧΔΕΦΓΗΙϑΚΛΜΝΟΠΘΡΣΤΥςΩΞΨΖ[∴]⊥_",
    "\0αβχδεφγηιϕκλμνοπθρστυϖωξψζ{|}∼",
);

/// Characters of the Symbol font from 0xA0, laid out as [`SYMBOL_FONT_LOW`].
const SYMBOL_FONT_HIGH: &str = concat!(
    "€ϒ′≤⁄∞ƒ♣♦♥♠↔←↑→↓",
    "°±″≥×∝∂•÷≠≡≈…\0\0↵",
    "ℵℑℜ℘⊗⊕∅∩∪⊃⊇⊄⊂⊆∈∉",
    "∠∇®©™∏√⋅¬∧∨⇔⇐⇑⇒⇓",
    "◊〈®©™∑\0\0\0\0\0\0\0\0\0\0",
    "\0〉∫⌠\0⌡",
);

/// Add the character of a `w:sym` element. As in mammoth, one that has no known
/// Unicode equivalent is dropped. Only the Symbol font is mapped.
fn push_symbol(e: &BytesStart<'_>, style: RunStyle, pieces: &mut Vec<InlinePiece>) {
    if attr_by_local(e, b"font").as_deref() != Some("Symbol") {
        return;
    }
    let Some(code) = attr_by_local(e, b"char").and_then(|c| u32::from_str_radix(&c, 16).ok())
    else {
        return;
    };
    // Word may move symbol font codes into the private use area at U+F000.
    let code = match code {
        0xF000..=0xF0FF => code - 0xF000,
        _ => code,
    };
    let (table, first) = match code {
        0x20..=0x7E => (SYMBOL_FONT_LOW, 0x20),
        0xA0..=0xFF => (SYMBOL_FONT_HIGH, 0xA0),
        _ => return,
    };
    let symbol = usize::try_from(code - first)
        .ok()
        .and_then(|index| table.chars().nth(index));
    if let Some(symbol) = symbol.filter(|&c| c != '\0') {
        push_inline_text(pieces, style, symbol.encode_utf8(&mut [0; 4]));
    }
}

fn read_run(
    reader: &mut XmlReader<&[u8]>,
    state: &mut RenderState<'_>,
    pieces: &mut Vec<InlinePiece>,
) -> Result<()> {
    let mut style = RunStyle::default();
    let mut in_t = false;
    // Output counts at `<mc:Choice>`, to tell whether it produced anything.
    let mut choice_start: Option<(usize, usize)> = None;

    loop {
        match reader.read_event() {
            Ok(Event::Start(ref e)) => {
                let local = e.local_name();
                match local.as_ref() {
                    b"Choice" => choice_start = Some((pieces.len(), state.text_boxes.len())),
                    // The fallback repeats the choice, so read it only if that gave nothing.
                    b"Fallback"
                        if choice_start.is_some_and(|start| {
                            start != (pieces.len(), state.text_boxes.len())
                        }) =>
                    {
                        skip_element(reader, b"Fallback")?;
                    }
                    b"rPr" => read_run_props(reader, state, &mut style)?,
                    b"t" => in_t = true,
                    b"tab" => push_inline_text(pieces, style, " "),
                    b"br" | b"cr" => push_inline_text(pieces, style, "\n"),
                    b"noBreakHyphen" => push_inline_text(pieces, style, "-"),
                    b"sym" => push_symbol(e, style, pieces),
                    b"drawing" => {
                        if let Some(img_md) = read_drawing_image(reader, b"drawing", state)? {
                            pieces.push(InlinePiece::Raw(img_md));
                        }
                    }
                    b"pict" => {
                        if let Some(img_md) = read_drawing_image(reader, b"pict", state)? {
                            pieces.push(InlinePiece::Raw(img_md));
                        }
                    }
                    b"footnoteReference" => {
                        handle_footnote_ref(e, state, pieces);
                    }
                    b"endnoteReference" => {
                        handle_endnote_ref(e, state, pieces);
                    }
                    b"commentReference" => {
                        handle_comment_ref(e, state, pieces);
                    }
                    b"fldChar" => handle_field_char(e, state, pieces),
                    b"instrText" => read_field_code(reader, state)?,
                    b"delText" => skip_element(reader, b"delText")?,
                    _ => {}
                }
            }
            Ok(Event::Empty(ref e)) => {
                let local = e.local_name();
                match local.as_ref() {
                    b"tab" => push_inline_text(pieces, style, " "),
                    b"br" | b"cr" => push_inline_text(pieces, style, "\n"),
                    b"noBreakHyphen" => push_inline_text(pieces, style, "-"),
                    b"sym" => push_symbol(e, style, pieces),
                    b"footnoteReference" => handle_footnote_ref(e, state, pieces),
                    b"endnoteReference" => handle_endnote_ref(e, state, pieces),
                    b"commentReference" => handle_comment_ref(e, state, pieces),
                    b"fldChar" => handle_field_char(e, state, pieces),
                    _ => {}
                }
            }
            Ok(ref event @ (Event::Text(_) | Event::GeneralRef(_))) if in_t => {
                let decoded = super::xml_text(event);
                push_inline_text(pieces, style, &decoded);
            }
            Ok(Event::CData(ref e)) if in_t => {
                let text = String::from_utf8_lossy(e.as_ref());
                push_inline_text(pieces, style, &text);
            }
            Ok(Event::End(ref e)) => {
                let local = e.local_name();
                if local.as_ref() == b"t" {
                    in_t = false;
                } else if local.as_ref() == b"r" {
                    break;
                }
            }
            Ok(Event::Eof) => break,
            Err(e) => return Err(Error::Conversion(format!("malformed run xml: {e}"))),
            Ok(_) => {}
        }
    }
    Ok(())
}

/// Track a complex field (`begin`, instructions, `separate`, result, `end`).
fn handle_field_char(
    e: &BytesStart<'_>,
    state: &mut RenderState<'_>,
    pieces: &mut Vec<InlinePiece>,
) {
    match attr_by_local(e, b"fldCharType").as_deref() {
        Some("begin") => state.fields.push(Some(String::new())),
        Some("separate") => {
            let code = state.fields.last_mut().and_then(Option::take);
            if state.field_link.is_none()
                && let Some(href) = code.as_deref().and_then(field_hyperlink)
            {
                state.field_link = Some(FieldLink {
                    depth: state.fields.len(),
                    start: pieces.len(),
                    href,
                });
                pieces.push(InlinePiece::FieldStart);
            }
        }
        Some("end") => {
            let depth = state.fields.len();
            if state.fields.pop().is_some()
                && state
                    .field_link
                    .as_ref()
                    .is_some_and(|link| link.depth == depth)
            {
                close_field_link(state, pieces);
            }
        }
        _ => {}
    }
}

/// Append `<w:instrText>` to the field that is still reading its instructions.
fn read_field_code(reader: &mut XmlReader<&[u8]>, state: &mut RenderState<'_>) -> Result<()> {
    loop {
        match reader.read_event() {
            Ok(ref event @ (Event::Text(_) | Event::GeneralRef(_))) => {
                if let Some(Some(code)) = state.fields.last_mut() {
                    code.push_str(&super::xml_text(event));
                }
            }
            Ok(Event::End(ref e)) if e.local_name().as_ref() == b"instrText" => break,
            Ok(Event::Eof) => break,
            Err(e) => return Err(Error::Conversion(format!("malformed field code xml: {e}"))),
            Ok(_) => {}
        }
    }
    Ok(())
}

/// The destination of a `HYPERLINK` field instruction, if it has a safe one.
fn field_hyperlink(code: &str) -> Option<String> {
    let mut args = Vec::new();
    let mut chars = code.chars().peekable();
    while let Some(first) = chars.next() {
        if first.is_whitespace() {
            continue;
        }
        let quoted = first == '"';
        let mut arg = String::new();
        if quoted {
            while let Some(ch) = chars.next() {
                match ch {
                    '"' => break,
                    '\\' => arg.extend(chars.next()),
                    other => arg.push(other),
                }
            }
        } else {
            arg.push(first);
            while let Some(ch) = chars.next_if(|&c| !c.is_whitespace() && c != '"') {
                arg.push(ch);
            }
        }
        args.push((quoted, arg));
    }

    let mut args = args.into_iter();
    if !args.next()?.1.eq_ignore_ascii_case("HYPERLINK") {
        return None;
    }
    let mut url = String::new();
    let mut anchor = String::new();
    while let Some((quoted, arg)) = args.next() {
        match arg.as_str() {
            "\\l" if !quoted => anchor = args.next()?.1,
            // Screen tip and target frame take a value that is not the destination.
            "\\o" | "\\t" if !quoted => {
                args.next();
            }
            switch if !quoted && switch.starts_with('\\') => {}
            _ if url.is_empty() => url = arg,
            _ => {}
        }
    }
    if !anchor.is_empty() {
        url.push('#');
        url.push_str(&anchor);
    }
    markdown::is_allowed_link_scheme(&url).then_some(url)
}

/// Turn everything after the open field's marker into a link.
fn close_field_link(state: &mut RenderState<'_>, pieces: &mut Vec<InlinePiece>) {
    let Some(start) = state.field_link.as_ref().map(|link| link.start) else {
        return;
    };
    // The marker may live in another list, such as outside a `<w:hyperlink>`.
    if !matches!(pieces.get(start), Some(InlinePiece::FieldStart)) {
        return;
    }
    if let Some(link) = state.field_link.take() {
        let inner = pieces.split_off(start);
        let text = render_inline_pieces(&inner, state.style_map.underline_mode);
        push_link(&text, &link.href, pieces);
    }
}

/// Push `text` linked to `url`, keeping its outer whitespace outside the link.
fn push_link(text: &str, url: &str, pieces: &mut Vec<InlinePiece>) {
    let (lead, core, trail) = split_outer_whitespace(text);
    if core.is_empty() {
        pieces.push(InlinePiece::Raw(text.to_string()));
    } else {
        let link = markdown::format_link(core, url, None);
        pieces.push(InlinePiece::Raw(format!("{lead}{link}{trail}")));
    }
}

fn handle_footnote_ref(
    e: &BytesStart<'_>,
    state: &mut RenderState<'_>,
    pieces: &mut Vec<InlinePiece>,
) {
    if let Some(id) = attr_by_local(e, b"id")
        && id.parse::<i64>().is_ok_and(|n| n > 0)
    {
        let num = state.cite_footnote(&id);
        pieces.push(InlinePiece::Raw(format!("[[{num}]](#footnote-{id})")));
    }
}

fn handle_endnote_ref(
    e: &BytesStart<'_>,
    state: &mut RenderState<'_>,
    pieces: &mut Vec<InlinePiece>,
) {
    if let Some(id) = attr_by_local(e, b"id")
        && id.parse::<i64>().is_ok_and(|n| n > 0)
    {
        let num = state.cite_endnote(&id);
        pieces.push(InlinePiece::Raw(format!("[[{num}]](#endnote-{id})")));
    }
}

fn handle_comment_ref(
    e: &BytesStart<'_>,
    state: &mut RenderState<'_>,
    pieces: &mut Vec<InlinePiece>,
) {
    if !state.style_map.include_comments {
        return;
    }
    if let Some(id) = attr_by_local(e, b"id") {
        let num = state.cite_comment(&id);
        pieces.push(InlinePiece::Raw(format!("[[{num}]](#comment-{id})")));
    }
}

fn read_run_props(
    reader: &mut XmlReader<&[u8]>,
    state: &RenderState<'_>,
    style: &mut RunStyle,
) -> Result<()> {
    loop {
        match reader.read_event() {
            // Holds the properties from before a tracked change.
            Ok(Event::Start(ref e)) if e.local_name().as_ref() == b"rPrChange" => {
                skip_element(reader, b"rPrChange")?;
            }
            Ok(Event::Start(ref e)) | Ok(Event::Empty(ref e)) => {
                apply_run_prop_tag(e, state, style);
            }
            Ok(Event::End(ref e)) => {
                if e.local_name().as_ref() == b"rPr" {
                    break;
                }
            }
            Ok(Event::Eof) => break,
            Err(e) => return Err(Error::Conversion(format!("malformed rPr xml: {e}"))),
            Ok(_) => {}
        }
    }
    Ok(())
}

fn apply_run_prop_tag(e: &BytesStart<'_>, state: &RenderState<'_>, style: &mut RunStyle) {
    match e.local_name().as_ref() {
        b"rStyle" => {
            if let Some(val) = attr_by_local(e, b"val") {
                state.resolve_char_style(&val, style);
            }
        }
        b"b" => {
            style.bold = toggle_val_enabled(e);
        }
        b"i" => {
            style.italic = toggle_val_enabled(e);
        }
        b"strike" | b"dstrike" => {
            if toggle_val_enabled(e) {
                style.strike = true;
            }
        }
        b"u" => {
            let val = attr_by_local(e, b"val");
            style.underline = !matches!(
                val.as_deref().map(str::to_ascii_lowercase).as_deref(),
                Some("none" | "false" | "0")
            );
        }
        b"vertAlign" => {
            if let Some(val) = attr_by_local(e, b"val") {
                if val.eq_ignore_ascii_case("superscript") {
                    style.vert_align = VertAlign::Sup;
                } else if val.eq_ignore_ascii_case("subscript") {
                    style.vert_align = VertAlign::Sub;
                }
            }
        }
        _ => {}
    }
}

fn toggle_val_enabled(e: &BytesStart<'_>) -> bool {
    match attr_by_local(e, b"val") {
        None => true,
        Some(v) => !matches!(
            v.to_ascii_lowercase().as_str(),
            "0" | "false" | "off" | "none"
        ),
    }
}

fn read_hyperlink(
    reader: &mut XmlReader<&[u8]>,
    state: &mut RenderState<'_>,
    rid: Option<&str>,
    anchor: Option<&str>,
    pieces: &mut Vec<InlinePiece>,
    depth: u32,
) -> Result<()> {
    let mut inner_pieces = Vec::new();
    read_inline_wrapper(reader, b"hyperlink", state, &mut inner_pieces, depth)?;
    close_field_link(state, &mut inner_pieces);
    let inner_text = render_inline_pieces(&inner_pieces, state.style_map.underline_mode);
    if inner_text.is_empty() {
        return Ok(());
    }

    let rel = rid.and_then(|id| state.rels.get(id));
    if let Some(rel) = rel {
        // Many links can name one long target.
        state
            .ctx
            .tracker()
            .record_referenced_bytes(rel.target.len())?;
    }
    let href: Option<String> = rel
        .map(|rel| rel.target.clone())
        .or_else(|| anchor.filter(|a| !a.is_empty()).map(|a| format!("#{a}")));

    if let Some(url) = href
        && markdown::is_allowed_link_scheme(&url)
    {
        push_link(&inner_text, &url, pieces);
        return Ok(());
    }

    pieces.push(InlinePiece::Raw(inner_text));
    Ok(())
}

/// Extract embedded image metadata from `<w:drawing>` or `<w:pict>`.
///
/// Linked-only external images (`r:link` without `r:embed`) are skipped, matching MarkItDown's
/// `rlink.docx` behavior.
fn read_drawing_image(
    reader: &mut XmlReader<&[u8]>,
    end_tag: &[u8],
    state: &mut RenderState<'_>,
) -> Result<Option<String>> {
    let mut descr = String::new();
    let mut title = String::new();
    let mut embed_rid: Option<String> = None;

    loop {
        match reader.read_event() {
            Ok(Event::Start(ref e)) if e.local_name().as_ref() == b"txbxContent" => {
                read_text_box(reader, state)?;
            }
            Ok(Event::Start(ref e)) | Ok(Event::Empty(ref e)) => {
                let local = e.local_name();
                match local.as_ref() {
                    b"docPr" | b"cNvPr" => {
                        if descr.is_empty()
                            && let Some(d) = attr_str(e, b"descr")
                        {
                            descr = d;
                        }
                        if title.is_empty()
                            && let Some(t) = attr_str(e, b"title")
                        {
                            title = t;
                        }
                    }
                    b"blip" | b"svgBlip" => {
                        if embed_rid.is_none() {
                            embed_rid = attr_by_local(e, b"embed");
                        }
                    }
                    b"imagedata" => {
                        if embed_rid.is_none() {
                            embed_rid = attr_rel_id(e);
                        }
                        if title.is_empty()
                            && let Some(t) = attr_by_local(e, b"title")
                        {
                            title = t;
                        }
                    }
                    _ => {}
                }
            }
            Ok(Event::End(ref e)) => {
                if e.local_name().as_ref() == end_tag {
                    break;
                }
            }
            Ok(Event::Eof) => break,
            Err(e) => return Err(Error::Conversion(format!("malformed drawing xml: {e}"))),
            Ok(_) => {}
        }
    }

    let Some(rid) = embed_rid else {
        return Ok(None);
    };
    let Some(rel) = state.rels.get(&rid) else {
        return Ok(None);
    };
    if rel.is_external {
        return Ok(None);
    }
    let Some(img_path) = resolve_ooxml_target(state.doc_path, &rel.target) else {
        return Ok(None);
    };

    let mime = state.content_types.mime_for_path(&img_path);
    let keep_data_uris = state.ctx.options().keep_data_uris;
    let img_bytes: &[u8] = if keep_data_uris {
        match state.package.get_part(&img_path) {
            Some(bytes) => bytes,
            None => return Ok(None),
        }
    } else {
        &[]
    };
    // Many drawings can name one image, target path or content type.
    state.ctx.tracker().record_referenced_bytes(
        rel.target
            .len()
            .saturating_add(mime.len())
            .saturating_add(img_bytes.len()),
    )?;
    let uri = markdown::format_data_uri(&mime, img_bytes, keep_data_uris);

    let alt = if !descr.trim().is_empty() {
        descr.trim()
    } else {
        title.trim()
    };
    Ok(Some(markdown::format_image(alt, &uri, None)))
}

/// Render `<w:txbxContent>` apart from the surrounding list and field state.
fn read_text_box(reader: &mut XmlReader<&[u8]>, state: &mut RenderState<'_>) -> Result<()> {
    // Word does not nest text boxes; refusing to also bounds the recursion.
    if state.in_text_box {
        return skip_element(reader, b"txbxContent");
    }
    state.in_text_box = true;
    let pending = std::mem::take(&mut state.text_boxes);
    let list_tracker = std::mem::take(&mut state.list_tracker);
    let fields = std::mem::take(&mut state.fields);
    let field_link = state.field_link.take();

    let mut text = String::new();
    let result = render_block_container(reader, b"txbxContent", state, &mut text, 0);

    state.in_text_box = false;
    state.text_boxes = pending;
    state.list_tracker = list_tracker;
    state.fields = fields;
    state.field_link = field_link;
    let text = text.trim();
    if !text.is_empty() {
        state.text_boxes.push(text.to_string());
    }
    result
}

fn emit_paragraph(para: &ParsedParagraph, state: &mut RenderState<'_>, out: &mut String) {
    let target = state.resolve_paragraph_target(para.style_id.as_deref(), para.outline_lvl);
    if target == ParagraphTarget::Ignore {
        return;
    }

    let trimmed = para.content.trim();
    if trimmed.is_empty() {
        return;
    }

    // Check explicit list numbering (direct `<w:numPr>` or inherited from style).
    let (resolved_num_id, resolved_ilvl) = if para.num_id.is_some() {
        (para.num_id.as_deref(), para.ilvl)
    } else if let Some(sid) = para.style_id.as_deref() {
        state.resolve_style_numbering(sid)
    } else {
        (None, None)
    };

    let is_list_item = matches!(target, ParagraphTarget::Paragraph)
        && resolved_num_id.is_some_and(|id| !id.is_empty() && id != "0");

    if is_list_item && let Some(num_id) = resolved_num_id {
        let depth = resolved_ilvl.unwrap_or(0).min(16);
        let (marker, switched) = state
            .list_tracker
            .next_marker(num_id, depth, state.numbering);
        if switched {
            ensure_blank_line(out);
        } else if !out.is_empty() && !out.ends_with('\n') {
            out.push('\n');
        }
        out.push_str(&markdown::list_item(depth, marker, trimmed));
        out.push('\n');
        return;
    }

    state.list_tracker.end_list();

    match target {
        ParagraphTarget::Heading(level) => {
            let line = markdown::heading(level, trimmed);
            if !line.is_empty() {
                ensure_blank_line(out);
                out.push_str(&line);
                out.push('\n');
            }
        }
        ParagraphTarget::Blockquote => {
            ensure_blank_line(out);
            out.push_str(&markdown::blockquote(trimmed));
            out.push('\n');
        }
        ParagraphTarget::CodeBlock => {
            ensure_blank_line(out);
            out.push_str(&markdown::code_fence(trimmed, None));
            out.push('\n');
        }
        ParagraphTarget::Paragraph => {
            ensure_blank_line(out);
            out.push_str(trimmed);
            out.push('\n');
        }
        ParagraphTarget::Ignore => {}
    }
}

fn read_table(
    reader: &mut XmlReader<&[u8]>,
    state: &mut RenderState<'_>,
    table_depth: u32,
) -> Result<String> {
    let mut rows: Vec<(bool, Vec<String>)> = Vec::new();
    // Grid columns that have a cell a vertical merge can continue.
    let mut columns: HashSet<usize> = HashSet::new();

    loop {
        state.ctx.check_timeout()?;
        match reader.read_event() {
            Ok(Event::Start(ref e)) => {
                if e.local_name().as_ref() == b"tr" {
                    let row = read_table_row(reader, state, table_depth, &mut columns)?;
                    if !row.1.is_empty() {
                        rows.push(row);
                    }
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

    if rows.is_empty() {
        return Ok(String::new());
    }

    let max_cols = rows.iter().map(|(_, r)| r.len()).max().unwrap_or(0);
    if max_cols == 0 {
        return Ok(String::new());
    }

    let first_is_header = rows.first().is_some_and(|(is_hdr, _)| *is_hdr);
    if first_is_header {
        let mut all_rows: Vec<Vec<String>> = rows.into_iter().map(|(_, cells)| cells).collect();
        if let Some((first, rest)) = all_rows.split_first_mut() {
            return markdown::format_table_bounded(first, rest, state.ctx.tracker().table_budget());
        }
        return Ok(String::new());
    }

    // Matching MarkItDown (Mammoth + markdownify): tables without `<w:tblHeader/>` emit an
    // empty GFM header row so all data rows remain body rows.
    let empty_header = vec![String::new(); max_cols];
    let body_rows: Vec<Vec<String>> = rows.into_iter().map(|(_, cells)| cells).collect();
    markdown::format_table_bounded(
        &empty_header,
        &body_rows,
        state.ctx.tracker().table_budget(),
    )
}

fn read_table_row(
    reader: &mut XmlReader<&[u8]>,
    state: &mut RenderState<'_>,
    table_depth: u32,
    columns: &mut HashSet<usize>,
) -> Result<(bool, Vec<String>)> {
    let mut is_header = false;
    let mut cells: Vec<String> = Vec::new();
    let mut in_tr_pr = false;

    loop {
        match reader.read_event() {
            Ok(Event::Start(ref e)) => {
                let local = e.local_name();
                match local.as_ref() {
                    b"trPr" => in_tr_pr = true,
                    b"trPrChange" => skip_element(reader, b"trPrChange")?,
                    b"del" if in_tr_pr => return skip_deleted_row(reader),
                    b"tblHeader" if in_tr_pr => {
                        if toggle_val_enabled(e) {
                            is_header = true;
                        }
                    }
                    b"tc" => {
                        // `cells` is padded for spans, so its length is the grid column.
                        let column = cells.len();
                        let (span, cell_text) =
                            read_table_cell(reader, state, table_depth, columns.contains(&column))?;
                        columns.insert(column);
                        cells.push(cell_text);
                        for _ in 1..span {
                            cells.push(String::new());
                        }
                    }
                    _ => {}
                }
            }
            Ok(Event::Empty(ref e)) => {
                if in_tr_pr {
                    match e.local_name().as_ref() {
                        b"del" => return skip_deleted_row(reader),
                        b"tblHeader" if toggle_val_enabled(e) => is_header = true,
                        _ => {}
                    }
                }
            }
            Ok(Event::End(ref e)) => {
                let local = e.local_name();
                if local.as_ref() == b"trPr" {
                    in_tr_pr = false;
                } else if local.as_ref() == b"tr" {
                    break;
                }
            }
            Ok(Event::Eof) => break,
            Err(e) => return Err(Error::Conversion(format!("malformed table row xml: {e}"))),
            Ok(_) => {}
        }
    }

    Ok((is_header, cells))
}

/// Drop the rest of a row that a tracked change deleted, as mammoth does.
/// A row without cells is left out of the table.
fn skip_deleted_row(reader: &mut XmlReader<&[u8]>) -> Result<(bool, Vec<String>)> {
    skip_element(reader, b"tr")?;
    Ok((false, Vec::new()))
}

fn read_table_cell(
    reader: &mut XmlReader<&[u8]>,
    state: &mut RenderState<'_>,
    table_depth: u32,
    has_cell_above: bool,
) -> Result<(usize, String)> {
    let mut grid_span: usize = 1;
    let mut is_vmerge_continue = false;
    let mut parts: Vec<String> = Vec::new();
    let mut in_tc_pr = false;

    loop {
        match reader.read_event() {
            Ok(Event::Start(ref e)) => {
                let local = e.local_name();
                match local.as_ref() {
                    b"tcPr" => in_tc_pr = true,
                    b"tcPrChange" => skip_element(reader, b"tcPrChange")?,
                    b"gridSpan" if in_tc_pr => {
                        if let Some(n) =
                            attr_by_local(e, b"val").and_then(|v| v.parse::<usize>().ok())
                        {
                            grid_span = n.clamp(1, MAX_GRID_SPAN);
                        }
                    }
                    b"vMerge" if in_tc_pr => {
                        let val = attr_by_local(e, b"val");
                        is_vmerge_continue = !matches!(val.as_deref(), Some("restart"));
                    }
                    // Word hides a cell merged into the one above, and mammoth
                    // drops it. `tcPr` comes first, so nothing in it is read.
                    tag @ (b"p" | b"tbl") if is_vmerge_continue && has_cell_above => {
                        skip_element(reader, tag)?;
                    }
                    b"p" => {
                        let para = read_paragraph(reader, state, 0)?;
                        let t = para.content.trim();
                        if !t.is_empty() {
                            parts.push(t.to_string());
                        }
                        parts.append(&mut state.text_boxes);
                    }
                    b"tbl" => {
                        if table_depth < MAX_TABLE_DEPTH {
                            let nested = read_table(reader, state, table_depth + 1)?;
                            let t = nested.trim();
                            if !t.is_empty() {
                                parts.push(t.to_string());
                            }
                        } else {
                            skip_element(reader, b"tbl")?;
                        }
                    }
                    _ => {}
                }
            }
            Ok(Event::Empty(ref e)) => {
                if in_tc_pr {
                    let local = e.local_name();
                    if local.as_ref() == b"gridSpan" {
                        if let Some(n) =
                            attr_by_local(e, b"val").and_then(|v| v.parse::<usize>().ok())
                        {
                            grid_span = n.clamp(1, MAX_GRID_SPAN);
                        }
                    } else if local.as_ref() == b"vMerge" {
                        let val = attr_by_local(e, b"val");
                        is_vmerge_continue = !matches!(val.as_deref(), Some("restart"));
                    }
                }
            }
            Ok(Event::End(ref e)) => {
                let local = e.local_name();
                if local.as_ref() == b"tcPr" {
                    in_tc_pr = false;
                } else if local.as_ref() == b"tc" {
                    break;
                }
            }
            Ok(Event::Eof) => break,
            Err(e) => return Err(Error::Conversion(format!("malformed table cell xml: {e}"))),
            Ok(_) => {}
        }
    }

    Ok((grid_span, parts.join(" ")))
}

// ---------------------------------------------------------------------------
// OMML (<m:oMath> / <m:oMathPara>) -> LaTeX conversion
// ---------------------------------------------------------------------------

fn read_omml_para(reader: &mut XmlReader<&[u8]>, pieces: &mut Vec<InlinePiece>) -> Result<()> {
    let mut emitted_any = false;
    let mut fallback = String::new();

    loop {
        match reader.read_event() {
            Ok(Event::Start(ref e)) => match e.local_name().as_ref() {
                b"oMath" => {
                    let latex = read_omml_element(reader, b"oMath", 0)?;
                    let trimmed = latex.trim();
                    if !trimmed.is_empty() {
                        pieces.push(InlinePiece::Raw(format!("$${trimmed}$$")));
                        emitted_any = true;
                    }
                }
                b"oMathParaPr" => skip_element(reader, b"oMathParaPr")?,
                // Tracked deletions and move sources, dropped as in body text.
                tag @ (b"del" | b"moveFrom") => skip_element(reader, tag)?,
                b"r" => fallback.push_str(&read_omml_run(reader)?),
                _ => {}
            },
            Ok(Event::End(ref e)) => {
                if e.local_name().as_ref() == b"oMathPara" {
                    break;
                }
            }
            Ok(Event::Eof) | Err(_) => break,
            Ok(_) => {}
        }
    }

    if !emitted_any {
        let trimmed = fallback.trim();
        if !trimmed.is_empty() {
            pieces.push(InlinePiece::Raw(format!("$${trimmed}$$")));
        }
    }
    Ok(())
}

fn read_omml_element(reader: &mut XmlReader<&[u8]>, end_tag: &[u8], depth: u32) -> Result<String> {
    if depth >= MAX_OMML_DEPTH {
        skip_element(reader, end_tag)?;
        return Ok(String::new());
    }

    let mut out = String::new();

    loop {
        match reader.read_event() {
            Ok(Event::Start(ref e)) => {
                let local = e.local_name();
                match local.as_ref() {
                    b"r" => out.push_str(&read_omml_run(reader)?),
                    // Tracked deletions and move sources, dropped as in body text.
                    tag @ (b"del" | b"moveFrom") => skip_element(reader, tag)?,
                    b"f" => out.push_str(&read_omml_fraction(reader, depth + 1)?),
                    b"sSup" => {
                        out.push_str(&read_omml_script(reader, b"sSup", true, false, depth + 1)?);
                    }
                    b"sSub" => {
                        out.push_str(&read_omml_script(reader, b"sSub", false, true, depth + 1)?);
                    }
                    b"sSubSup" => {
                        out.push_str(&read_omml_script(
                            reader,
                            b"sSubSup",
                            true,
                            true,
                            depth + 1,
                        )?);
                    }
                    b"sPre" => out.push_str(&read_omml_pre_script(reader, depth + 1)?),
                    b"rad" => out.push_str(&read_omml_radical(reader, depth + 1)?),
                    b"d" => out.push_str(&read_omml_delimiter(reader, depth + 1)?),
                    b"nary" => out.push_str(&read_omml_nary(reader, depth + 1)?),
                    b"func" => out.push_str(&read_omml_func(reader, depth + 1)?),
                    b"acc" => out.push_str(&read_omml_accent(reader, depth + 1)?),
                    b"bar" => out.push_str(&read_omml_bar(reader, depth + 1)?),
                    b"limLow" => {
                        out.push_str(&read_omml_limit(reader, b"limLow", false, depth + 1)?);
                    }
                    b"limUpp" => {
                        out.push_str(&read_omml_limit(reader, b"limUpp", true, depth + 1)?);
                    }
                    b"groupChr" => out.push_str(&read_omml_group_chr(reader, depth + 1)?),
                    b"m" => out.push_str(&read_omml_matrix(reader, depth + 1)?),
                    b"eqArr" => out.push_str(&read_omml_eq_arr(reader, depth + 1)?),
                    b"oMath" | b"e" | b"box" | b"borderBox" | b"phant" => {
                        let tag = local.as_ref().to_vec();
                        out.push_str(&read_omml_element(reader, &tag, depth + 1)?);
                    }
                    b"rPr" | b"ctrlPr" | b"oMathParaPr" | b"argPr" | b"boxPr" | b"borderBoxPr"
                    | b"phantPr" => {
                        let tag = local.as_ref().to_vec();
                        skip_element(reader, &tag)?;
                    }
                    _ => {}
                }
            }
            Ok(Event::End(ref e)) => {
                if e.local_name().as_ref() == end_tag {
                    break;
                }
            }
            Ok(Event::Eof) => break,
            Err(_) => break,
            Ok(_) => {}
        }
    }
    Ok(out)
}

fn read_omml_run(reader: &mut XmlReader<&[u8]>) -> Result<String> {
    let mut out = String::new();
    let mut in_t = false;
    // Spans events: an entity such as `&amp;` arrives on its own.
    let mut last = None;

    loop {
        match reader.read_event() {
            Ok(Event::Start(ref e)) => {
                if e.local_name().as_ref() == b"t" {
                    in_t = true;
                }
            }
            Ok(ref event @ (Event::Text(_) | Event::GeneralRef(_))) if in_t => {
                let decoded = super::xml_text(event);
                for ch in decoded.chars() {
                    // Literal text, escaped as markitdown does.
                    if matches!(ch, '{' | '}' | '_' | '^' | '#' | '&' | '$' | '%' | '~')
                        && last != Some('\\')
                    {
                        out.push('\\');
                    }
                    out.push(normalize_math_char(ch));
                    last = Some(ch);
                }
            }
            Ok(Event::End(ref e)) => {
                let local = e.local_name();
                if local.as_ref() == b"t" {
                    in_t = false;
                } else if local.as_ref() == b"r" {
                    break;
                }
            }
            Ok(Event::Eof) => break,
            Err(_) => break,
            Ok(_) => {}
        }
    }
    Ok(out)
}

/// Map Unicode Mathematical Italic Latin letters (`U+1D434..=U+1D467`, `U+210E`) to ASCII.
fn normalize_math_char(ch: char) -> char {
    match ch as u32 {
        0x1D434..=0x1D44D => char::from_u32(u32::from(b'A') + (ch as u32 - 0x1D434)).unwrap_or(ch),
        0x1D44E..=0x1D467 => char::from_u32(u32::from(b'a') + (ch as u32 - 0x1D44E)).unwrap_or(ch),
        0x210E => 'h',
        _ => ch,
    }
}

fn read_omml_fraction(reader: &mut XmlReader<&[u8]>, depth: u32) -> Result<String> {
    let mut num = String::new();
    let mut den = String::new();
    let mut kind = None;

    loop {
        match reader.read_event() {
            Ok(Event::Start(ref e)) => match e.local_name().as_ref() {
                b"type" => kind = attr_by_local(e, b"val"),
                b"num" => num = read_omml_element(reader, b"num", depth + 1)?,
                b"den" => den = read_omml_element(reader, b"den", depth + 1)?,
                b"fPr" => {}
                _ => {}
            },
            Ok(Event::Empty(ref e)) => {
                if e.local_name().as_ref() == b"type" {
                    kind = attr_by_local(e, b"val");
                }
            }
            Ok(Event::End(ref e)) => {
                if e.local_name().as_ref() == b"f" {
                    break;
                }
            }
            Ok(Event::Eof) | Err(_) => break,
            Ok(_) => {}
        }
    }

    match kind.as_deref() {
        Some("lin") => Ok(format!("{num}/{den}")),
        // No fraction line, as in binomial coefficients; markitdown's command.
        Some("noBar") => Ok(format!("\\genfrac{{}}{{}}{{0pt}}{{}}{{{num}}}{{{den}}}")),
        _ => Ok(format!("\\frac{{{num}}}{{{den}}}")),
    }
}

fn read_omml_script(
    reader: &mut XmlReader<&[u8]>,
    end_tag: &[u8],
    has_sup: bool,
    has_sub: bool,
    depth: u32,
) -> Result<String> {
    let mut base = String::new();
    let mut sub = String::new();
    let mut sup = String::new();

    loop {
        match reader.read_event() {
            Ok(Event::Start(ref e)) => match e.local_name().as_ref() {
                b"e" => base = read_omml_element(reader, b"e", depth + 1)?,
                b"sub" => sub = read_omml_element(reader, b"sub", depth + 1)?,
                b"sup" => sup = read_omml_element(reader, b"sup", depth + 1)?,
                b"sSupPr" | b"sSubPr" | b"sSubSupPr" => {
                    let tag = e.local_name().as_ref().to_vec();
                    skip_element(reader, &tag)?;
                }
                _ => {}
            },
            Ok(Event::End(ref e)) => {
                if e.local_name().as_ref() == end_tag {
                    break;
                }
            }
            Ok(Event::Eof) | Err(_) => break,
            Ok(_) => {}
        }
    }

    let mut out = base;
    if has_sub && !sub.is_empty() {
        let _ = write!(out, "_{{{sub}}}");
    }
    if has_sup && !sup.is_empty() {
        let _ = write!(out, "^{{{sup}}}");
    }
    Ok(out)
}

fn read_omml_pre_script(reader: &mut XmlReader<&[u8]>, depth: u32) -> Result<String> {
    let mut base = String::new();
    let mut sub = String::new();
    let mut sup = String::new();

    loop {
        match reader.read_event() {
            Ok(Event::Start(ref e)) => match e.local_name().as_ref() {
                b"e" => base = read_omml_element(reader, b"e", depth + 1)?,
                b"sub" => sub = read_omml_element(reader, b"sub", depth + 1)?,
                b"sup" => sup = read_omml_element(reader, b"sup", depth + 1)?,
                b"sPrePr" => skip_element(reader, b"sPrePr")?,
                _ => {}
            },
            Ok(Event::End(ref e)) => {
                if e.local_name().as_ref() == b"sPre" {
                    break;
                }
            }
            Ok(Event::Eof) | Err(_) => break,
            Ok(_) => {}
        }
    }

    let mut out = String::new();
    if !sub.is_empty() {
        let _ = write!(out, "_{{{sub}}}");
    }
    if !sup.is_empty() {
        let _ = write!(out, "^{{{sup}}}");
    }
    out.push_str(&base);
    Ok(out)
}

fn read_omml_radical(reader: &mut XmlReader<&[u8]>, depth: u32) -> Result<String> {
    let mut deg = String::new();
    let mut body = String::new();
    let mut hide_deg = false;
    let mut in_pr = false;

    loop {
        match reader.read_event() {
            Ok(Event::Start(ref e)) => match e.local_name().as_ref() {
                b"radPr" => in_pr = true,
                b"degHide" if in_pr => hide_deg = omml_flag_is_on(e),
                b"deg" => deg = read_omml_element(reader, b"deg", depth + 1)?,
                b"e" => body = read_omml_element(reader, b"e", depth + 1)?,
                _ => {}
            },
            Ok(Event::Empty(ref e)) if in_pr => {
                if e.local_name().as_ref() == b"degHide" {
                    hide_deg = omml_flag_is_on(e);
                }
            }
            Ok(Event::End(ref e)) => {
                let local = e.local_name();
                if local.as_ref() == b"radPr" {
                    in_pr = false;
                } else if local.as_ref() == b"rad" {
                    break;
                }
            }
            Ok(Event::Eof) | Err(_) => break,
            Ok(_) => {}
        }
    }

    if hide_deg || deg.trim().is_empty() {
        Ok(format!("\\sqrt{{{body}}}"))
    } else {
        Ok(format!("\\sqrt[{deg}]{{{body}}}"))
    }
}

/// An OMML on/off property: present without `m:val` means on.
fn omml_flag_is_on(e: &BytesStart<'_>) -> bool {
    !matches!(
        attr_by_local(e, b"val").as_deref(),
        Some("0" | "off" | "false")
    )
}

fn read_omml_delimiter(reader: &mut XmlReader<&[u8]>, depth: u32) -> Result<String> {
    let mut beg = "(".to_string();
    let mut end = ")".to_string();
    let mut sep = "|".to_string();
    let mut items: Vec<String> = Vec::new();
    let mut in_d_pr = false;

    loop {
        match reader.read_event() {
            Ok(Event::Start(ref e)) => match e.local_name().as_ref() {
                b"dPr" => in_d_pr = true,
                b"begChr" if in_d_pr => {
                    beg = attr_by_local(e, b"val").unwrap_or_default();
                }
                b"endChr" if in_d_pr => {
                    end = attr_by_local(e, b"val").unwrap_or_default();
                }
                b"sepChr" if in_d_pr => {
                    sep = attr_by_local(e, b"val").unwrap_or_default();
                }
                b"e" => items.push(read_omml_element(reader, b"e", depth + 1)?),
                _ => {}
            },
            Ok(Event::Empty(ref e)) if in_d_pr => match e.local_name().as_ref() {
                b"begChr" => beg = attr_by_local(e, b"val").unwrap_or_default(),
                b"endChr" => end = attr_by_local(e, b"val").unwrap_or_default(),
                b"sepChr" => sep = attr_by_local(e, b"val").unwrap_or_default(),
                _ => {}
            },
            Ok(Event::End(ref e)) => {
                let local = e.local_name();
                if local.as_ref() == b"dPr" {
                    in_d_pr = false;
                } else if local.as_ref() == b"d" {
                    break;
                }
            }
            Ok(Event::Eof) | Err(_) => break,
            Ok(_) => {}
        }
    }

    let left_tok = format_latex_delim(&beg);
    let right_tok = format_latex_delim(&end);
    let joined = items.join(&sep);
    Ok(format!("\\left{left_tok}{joined}\\right{right_tok}"))
}

fn format_latex_delim(d: &str) -> String {
    match d {
        "" => ".".into(),
        "{" => "\\{".into(),
        "}" => "\\}".into(),
        other => other.to_string(),
    }
}

fn read_omml_nary(reader: &mut XmlReader<&[u8]>, depth: u32) -> Result<String> {
    let mut op = "∫".to_string();
    let mut sub = String::new();
    let mut sup = String::new();
    let mut body = String::new();
    let mut hide_sub = false;
    let mut hide_sup = false;
    let mut in_pr = false;

    loop {
        match reader.read_event() {
            Ok(Event::Start(ref e)) => match e.local_name().as_ref() {
                b"naryPr" => in_pr = true,
                b"chr" if in_pr => {
                    if let Some(v) = attr_by_local(e, b"val") {
                        op = v;
                    }
                }
                b"subHide" if in_pr => hide_sub = omml_flag_is_on(e),
                b"supHide" if in_pr => hide_sup = omml_flag_is_on(e),
                b"sub" => sub = read_omml_element(reader, b"sub", depth + 1)?,
                b"sup" => sup = read_omml_element(reader, b"sup", depth + 1)?,
                b"e" => body = read_omml_element(reader, b"e", depth + 1)?,
                _ => {}
            },
            Ok(Event::Empty(ref e)) if in_pr => match e.local_name().as_ref() {
                b"chr" => {
                    if let Some(v) = attr_by_local(e, b"val") {
                        op = v;
                    }
                }
                b"subHide" => hide_sub = omml_flag_is_on(e),
                b"supHide" => hide_sup = omml_flag_is_on(e),
                _ => {}
            },
            Ok(Event::End(ref e)) => {
                let local = e.local_name();
                if local.as_ref() == b"naryPr" {
                    in_pr = false;
                } else if local.as_ref() == b"nary" {
                    break;
                }
            }
            Ok(Event::Eof) | Err(_) => break,
            Ok(_) => {}
        }
    }

    let op_latex = match op.as_str() {
        "∑" => "\\sum",
        "∏" => "\\prod",
        "∫" => "\\int",
        "∬" => "\\iint",
        "∭" => "\\iiint",
        "∮" => "\\oint",
        "⋃" => "\\bigcup",
        "⋂" => "\\bigcap",
        other => other,
    };

    let mut out = op_latex.to_string();
    if !hide_sub && !sub.is_empty() {
        let _ = write!(out, "_{{{sub}}}");
    }
    if !hide_sup && !sup.is_empty() {
        let _ = write!(out, "^{{{sup}}}");
    }
    if !body.is_empty() {
        out.push(' ');
        out.push_str(&body);
    }
    Ok(out)
}

fn read_omml_func(reader: &mut XmlReader<&[u8]>, depth: u32) -> Result<String> {
    let mut fname = String::new();
    let mut arg = String::new();

    loop {
        match reader.read_event() {
            Ok(Event::Start(ref e)) => match e.local_name().as_ref() {
                b"fName" => fname = read_omml_element(reader, b"fName", depth + 1)?,
                b"e" => arg = read_omml_element(reader, b"e", depth + 1)?,
                b"funcPr" => skip_element(reader, b"funcPr")?,
                _ => {}
            },
            Ok(Event::End(ref e)) => {
                if e.local_name().as_ref() == b"func" {
                    break;
                }
            }
            Ok(Event::Eof) | Err(_) => break,
            Ok(_) => {}
        }
    }

    let clean_name = fname.trim().trim_end_matches('\u{2061}');
    if clean_name.is_empty() {
        return Ok(arg);
    }
    let (name, scripts) = split_func_scripts(clean_name);
    match name {
        "sin" | "cos" | "tan" | "cot" | "sec" | "csc" | "arcsin" | "arccos" | "arctan" | "sinh"
        | "cosh" | "tanh" | "coth" | "log" | "ln" | "exp" | "lim" | "max" | "min" | "sup"
        | "inf" | "det" | "gcd" | "arg" | "deg" | "dim" | "hom" | "ker" | "Pr" => {
            Ok(format!("\\{name}{scripts}({arg})"))
        }
        other => Ok(format!("\\operatorname{{{other}}}{scripts}({arg})")),
    }
}

/// Split a converted function name such as `log_{2}` or `\underset{x→0}{lim}`
/// into the name and its scripts, which belong outside the function command.
/// Names that are not plain letters are returned whole.
fn split_func_scripts(fname: &str) -> (&str, String) {
    let split = if let Some(rest) = fname.strip_prefix("\\underset{") {
        let mut depth = 0_u32;
        let mut escaped = false;
        let close = rest.char_indices().find(|&(_, ch)| match ch {
            // `\{` and `\}` are typed text, not grouping.
            _ if escaped => {
                escaped = false;
                false
            }
            '\\' => {
                escaped = true;
                false
            }
            '{' => {
                depth += 1;
                false
            }
            '}' if depth == 0 => true,
            '}' => {
                depth -= 1;
                false
            }
            _ => false,
        });
        close.and_then(|(i, _)| {
            let (limit, base) = rest.split_at_checked(i)?;
            let base = base.strip_prefix("}{")?.strip_suffix('}')?;
            Some((base, format!("_{{{limit}}}")))
        })
    } else {
        fname.find(['_', '^']).map(|i| {
            let (base, scripts) = fname.split_at(i);
            (base, scripts.to_string())
        })
    };
    match split {
        Some((name, scripts))
            if !name.trim().is_empty() && name.trim().chars().all(char::is_alphabetic) =>
        {
            (name.trim(), scripts)
        }
        _ => (fname, String::new()),
    }
}

fn read_omml_accent(reader: &mut XmlReader<&[u8]>, depth: u32) -> Result<String> {
    let mut chr = "\u{0302}".to_string();
    let mut body = String::new();
    let mut in_pr = false;

    loop {
        match reader.read_event() {
            Ok(Event::Start(ref e)) => match e.local_name().as_ref() {
                b"accPr" => in_pr = true,
                b"chr" if in_pr => {
                    if let Some(v) = attr_by_local(e, b"val") {
                        chr = v;
                    }
                }
                b"e" => body = read_omml_element(reader, b"e", depth + 1)?,
                _ => {}
            },
            Ok(Event::Empty(ref e)) if in_pr => {
                if e.local_name().as_ref() == b"chr"
                    && let Some(v) = attr_by_local(e, b"val")
                {
                    chr = v;
                }
            }
            Ok(Event::End(ref e)) => {
                let local = e.local_name();
                if local.as_ref() == b"accPr" {
                    in_pr = false;
                } else if local.as_ref() == b"acc" {
                    break;
                }
            }
            Ok(Event::Eof) | Err(_) => break,
            Ok(_) => {}
        }
    }

    let cmd = match chr.as_str() {
        "\u{0302}" | "^" => "\\hat",
        "\u{0303}" | "~" => "\\tilde",
        "\u{0304}" | "\u{00AF}" => "\\bar",
        // markitdown's command names; U+0305 is Word's "Bar" accent.
        "\u{0305}" => "\\overbar",
        "\u{0306}" => "\\breve",
        "\u{20D0}" => "\\leftharpoonaccent",
        "\u{20D1}" => "\\rightharpoonaccent",
        "\u{20DB}" => "\\dddot",
        "\u{20DC}" => "\\ddddot",
        "\u{20E1}" => "\\overleftrightarrow",
        "\u{0307}" => "\\dot",
        "\u{0308}" => "\\ddot",
        "\u{030C}" => "\\check",
        "\u{030A}" => "\\ocirc",
        "\u{20D6}" => "\\overleftarrow",
        "\u{20D7}" | "→" => "\\vec",
        "\u{20EE}" => "\\underleftarrow",
        "\u{20EF}" => "\\underrightarrow",
        "\u{0301}" => "\\acute",
        "\u{0300}" => "\\grave",
        _ => "\\hat",
    };
    Ok(format!("{cmd}{{{body}}}"))
}

fn read_omml_bar(reader: &mut XmlReader<&[u8]>, depth: u32) -> Result<String> {
    // OOXML puts the bar below when `m:pos` is omitted.
    let mut is_bottom = true;
    let mut body = String::new();
    let mut in_pr = false;

    loop {
        match reader.read_event() {
            Ok(Event::Start(ref e)) => match e.local_name().as_ref() {
                b"barPr" => in_pr = true,
                b"pos" if in_pr => {
                    is_bottom = attr_by_local(e, b"val").as_deref() == Some("bot");
                }
                b"e" => body = read_omml_element(reader, b"e", depth + 1)?,
                _ => {}
            },
            Ok(Event::Empty(ref e)) if in_pr => {
                if e.local_name().as_ref() == b"pos" {
                    is_bottom = attr_by_local(e, b"val").as_deref() == Some("bot");
                }
            }
            Ok(Event::End(ref e)) => {
                let local = e.local_name();
                if local.as_ref() == b"barPr" {
                    in_pr = false;
                } else if local.as_ref() == b"bar" {
                    break;
                }
            }
            Ok(Event::Eof) | Err(_) => break,
            Ok(_) => {}
        }
    }

    if is_bottom {
        Ok(format!("\\underline{{{body}}}"))
    } else {
        Ok(format!("\\overline{{{body}}}"))
    }
}

fn read_omml_group_chr(reader: &mut XmlReader<&[u8]>, depth: u32) -> Result<String> {
    // OOXML defaults: a brace below the base.
    let mut chr = "\u{23DF}".to_string();
    let mut is_top = false;
    let mut body = String::new();
    let mut in_pr = false;

    loop {
        match reader.read_event() {
            Ok(Event::Start(ref e)) => match e.local_name().as_ref() {
                b"groupChrPr" => in_pr = true,
                b"chr" if in_pr => {
                    if let Some(v) = attr_by_local(e, b"val") {
                        chr = v;
                    }
                }
                b"pos" if in_pr => {
                    is_top = attr_by_local(e, b"val").as_deref() == Some("top");
                }
                b"e" => body = read_omml_element(reader, b"e", depth + 1)?,
                _ => {}
            },
            Ok(Event::Empty(ref e)) if in_pr => match e.local_name().as_ref() {
                b"chr" => {
                    if let Some(v) = attr_by_local(e, b"val") {
                        chr = v;
                    }
                }
                b"pos" => is_top = attr_by_local(e, b"val").as_deref() == Some("top"),
                _ => {}
            },
            Ok(Event::End(ref e)) => {
                let local = e.local_name();
                if local.as_ref() == b"groupChrPr" {
                    in_pr = false;
                } else if local.as_ref() == b"groupChr" {
                    break;
                }
            }
            Ok(Event::Eof) | Err(_) => break,
            Ok(_) => {}
        }
    }

    let stretchy = match chr.as_str() {
        "\u{23DF}" => Some("\\underbrace"),
        "\u{23DE}" => Some("\\overbrace"),
        "\u{23DD}" => Some("\\underparen"),
        "\u{23DC}" => Some("\\overparen"),
        "\u{23B5}" => Some("\\underbracket"),
        "\u{23B4}" => Some("\\overbracket"),
        _ => None,
    };
    if let Some(cmd) = stretchy {
        return Ok(format!("{cmd}{{{body}}}"));
    }

    let mark = match chr.as_str() {
        "←" => "\\leftarrow",
        "→" => "\\rightarrow",
        "↔" => "\\leftrightarrow",
        "⇐" => "\\Leftarrow",
        "⇒" => "\\Rightarrow",
        "⇔" => "\\Leftrightarrow",
        // Other symbols are kept as is; ASCII could break the LaTeX.
        other if !other.is_ascii() => other,
        _ => return Ok(body),
    };
    let cmd = if is_top { "\\overset" } else { "\\underset" };
    Ok(format!("{cmd}{{{mark}}}{{{body}}}"))
}

fn read_omml_limit(
    reader: &mut XmlReader<&[u8]>,
    end_tag: &[u8],
    is_upper: bool,
    depth: u32,
) -> Result<String> {
    let mut base = String::new();
    let mut lim = String::new();

    loop {
        match reader.read_event() {
            Ok(Event::Start(ref e)) => match e.local_name().as_ref() {
                b"e" => base = read_omml_element(reader, b"e", depth + 1)?,
                b"lim" => lim = read_omml_element(reader, b"lim", depth + 1)?,
                b"limLowPr" | b"limUppPr" => {
                    let tag = e.local_name().as_ref().to_vec();
                    skip_element(reader, &tag)?;
                }
                _ => {}
            },
            Ok(Event::End(ref e)) => {
                if e.local_name().as_ref() == end_tag {
                    break;
                }
            }
            Ok(Event::Eof) | Err(_) => break,
            Ok(_) => {}
        }
    }

    if is_upper {
        Ok(format!("\\overset{{{lim}}}{{{base}}}"))
    } else {
        Ok(format!("\\underset{{{lim}}}{{{base}}}"))
    }
}

fn read_omml_matrix(reader: &mut XmlReader<&[u8]>, depth: u32) -> Result<String> {
    let mut rows: Vec<String> = Vec::new();

    loop {
        match reader.read_event() {
            Ok(Event::Start(ref e)) => match e.local_name().as_ref() {
                b"mr" => {
                    let mut cells: Vec<String> = Vec::new();
                    loop {
                        match reader.read_event() {
                            Ok(Event::Start(ref re)) if re.local_name().as_ref() == b"e" => {
                                cells.push(read_omml_element(reader, b"e", depth + 1)?);
                            }
                            Ok(Event::End(ref re)) if re.local_name().as_ref() == b"mr" => break,
                            Ok(Event::Eof) | Err(_) => break,
                            Ok(_) => {}
                        }
                    }
                    rows.push(cells.join(" & "));
                }
                b"mPr" => skip_element(reader, b"mPr")?,
                _ => {}
            },
            Ok(Event::End(ref e)) => {
                if e.local_name().as_ref() == b"m" {
                    break;
                }
            }
            Ok(Event::Eof) | Err(_) => break,
            Ok(_) => {}
        }
    }

    Ok(format!(
        "\\begin{{matrix}}{}\\end{{matrix}}",
        rows.join(" \\\\ ")
    ))
}

fn read_omml_eq_arr(reader: &mut XmlReader<&[u8]>, depth: u32) -> Result<String> {
    let mut lines: Vec<String> = Vec::new();

    loop {
        match reader.read_event() {
            Ok(Event::Start(ref e)) => match e.local_name().as_ref() {
                b"e" => lines.push(read_omml_element(reader, b"e", depth + 1)?),
                b"eqArrPr" => skip_element(reader, b"eqArrPr")?,
                _ => {}
            },
            Ok(Event::End(ref e)) => {
                if e.local_name().as_ref() == b"eqArr" {
                    break;
                }
            }
            Ok(Event::Eof) | Err(_) => break,
            Ok(_) => {}
        }
    }

    Ok(format!(
        "\\begin{{aligned}}{}\\end{{aligned}}",
        lines.join(" \\\\ ")
    ))
}

// ---------------------------------------------------------------------------
// Footnotes, Endnotes, and Comments
// ---------------------------------------------------------------------------

fn parse_notes_map(
    bytes: &[u8],
    item_tag: &[u8],
    state: &mut RenderState<'_>,
) -> Result<HashMap<String, String>> {
    let mut map = HashMap::new();
    let mut reader = XmlReader::from_reader(bytes);

    loop {
        state.ctx.check_timeout()?;
        match reader.read_event() {
            Ok(Event::Start(ref e)) => {
                if e.local_name().as_ref() == item_tag {
                    let id = attr_by_local(e, b"id");
                    let note_type = attr_by_local(e, b"type");
                    let is_separator = matches!(
                        note_type.as_deref(),
                        Some("separator" | "continuationSeparator" | "continuationNotice")
                    );
                    if is_separator {
                        skip_element(&mut reader, item_tag)?;
                        continue;
                    }
                    let mut note_text = String::new();
                    render_block_container(&mut reader, item_tag, state, &mut note_text, 0)?;
                    let trimmed = note_text.trim();
                    if let Some(note_id) = id
                        && !trimmed.is_empty()
                    {
                        map.insert(note_id, trimmed.to_string());
                    }
                }
            }
            Ok(Event::Eof) => break,
            Err(_) => break,
            Ok(_) => {}
        }
    }
    Ok(map)
}

fn append_notes_section(
    cited_ids: &[String],
    notes: &HashMap<String, String>,
    kind: &str,
    out: &mut String,
) {
    let mut emitted_any = false;
    for (idx, id) in cited_ids.iter().enumerate() {
        if let Some(body) = notes.get(id) {
            if !emitted_any {
                ensure_blank_line(out);
                emitted_any = true;
            }
            let num = idx + 1;
            let _ = writeln!(out, "{num}. {body} [↑](#{kind}-ref-{id})");
        }
    }
}

fn append_comments_section(
    cited_ids: &[String],
    comments: &HashMap<String, String>,
    out: &mut String,
) {
    for (idx, id) in cited_ids.iter().enumerate() {
        if let Some(body) = comments.get(id) {
            ensure_blank_line(out);
            let num = idx + 1;
            let _ = writeln!(out, "Comment [{num}]\n:   {body} [↑](#comment-ref-{id})");
        }
    }
}

// ---------------------------------------------------------------------------
// Package Metadata Parsers (styles.xml, numbering.xml, .rels, Content_Types)
// ---------------------------------------------------------------------------

fn parse_styles(bytes: &[u8]) -> HashMap<String, StyleDef> {
    let mut map = HashMap::new();
    let mut reader = XmlReader::from_reader(bytes);

    loop {
        match reader.read_event() {
            Ok(Event::Start(ref e)) => {
                if e.local_name().as_ref() == b"style" {
                    let style_id = attr_by_local(e, b"styleId");
                    if let Ok(def) = read_style_def(&mut reader)
                        && let Some(sid) = style_id.filter(|s| !s.is_empty())
                    {
                        map.insert(sid, def);
                    }
                }
            }
            Ok(Event::Eof) | Err(_) => break,
            Ok(_) => {}
        }
    }
    map
}

fn read_style_def(reader: &mut XmlReader<&[u8]>) -> Result<StyleDef> {
    let mut def = StyleDef::default();
    let mut in_num_pr = false;
    let mut in_r_pr = false;

    loop {
        match reader.read_event() {
            Ok(Event::Start(ref e)) => match e.local_name().as_ref() {
                b"name" => {
                    if let Some(v) = attr_by_local(e, b"val") {
                        def.name = v;
                    }
                }
                b"basedOn" => def.based_on = attr_by_local(e, b"val"),
                b"outlineLvl" => {
                    def.outline_lvl = attr_by_local(e, b"val").and_then(|v| v.parse::<u8>().ok());
                }
                b"numPr" => in_num_pr = true,
                b"numId" if in_num_pr => def.num_id = attr_by_local(e, b"val"),
                b"ilvl" if in_num_pr => {
                    def.ilvl = attr_by_local(e, b"val").and_then(|v| v.parse::<usize>().ok());
                }
                b"rPr" => in_r_pr = true,
                // Hold the properties from before a tracked change.
                b"pPrChange" => skip_element(reader, b"pPrChange")?,
                b"rPrChange" => skip_element(reader, b"rPrChange")?,
                b"b" if in_r_pr => def.bold = Some(toggle_val_enabled(e)),
                b"i" if in_r_pr => def.italic = Some(toggle_val_enabled(e)),
                b"strike" | b"dstrike" if in_r_pr => def.strike = Some(toggle_val_enabled(e)),
                b"u" if in_r_pr => {
                    let val = attr_by_local(e, b"val");
                    def.underline = Some(!matches!(
                        val.as_deref().map(str::to_ascii_lowercase).as_deref(),
                        Some("none" | "false" | "0")
                    ));
                }
                _ => {}
            },
            Ok(Event::Empty(ref e)) => match e.local_name().as_ref() {
                b"name" => {
                    if let Some(v) = attr_by_local(e, b"val") {
                        def.name = v;
                    }
                }
                b"basedOn" => def.based_on = attr_by_local(e, b"val"),
                b"outlineLvl" => {
                    def.outline_lvl = attr_by_local(e, b"val").and_then(|v| v.parse::<u8>().ok());
                }
                b"numId" if in_num_pr => def.num_id = attr_by_local(e, b"val"),
                b"ilvl" if in_num_pr => {
                    def.ilvl = attr_by_local(e, b"val").and_then(|v| v.parse::<usize>().ok());
                }
                b"b" if in_r_pr => def.bold = Some(toggle_val_enabled(e)),
                b"i" if in_r_pr => def.italic = Some(toggle_val_enabled(e)),
                b"strike" | b"dstrike" if in_r_pr => def.strike = Some(toggle_val_enabled(e)),
                b"u" if in_r_pr => {
                    let val = attr_by_local(e, b"val");
                    def.underline = Some(!matches!(
                        val.as_deref().map(str::to_ascii_lowercase).as_deref(),
                        Some("none" | "false" | "0")
                    ));
                }
                _ => {}
            },
            Ok(Event::End(ref e)) => match e.local_name().as_ref() {
                b"numPr" => in_num_pr = false,
                b"rPr" => in_r_pr = false,
                b"style" => break,
                _ => {}
            },
            Ok(Event::Eof) | Err(_) => break,
            Ok(_) => {}
        }
    }
    Ok(def)
}

fn parse_numbering(bytes: &[u8]) -> NumberingDefs {
    let mut defs = NumberingDefs::default();
    let mut reader = XmlReader::from_reader(bytes);

    let mut cur_abstract_id: Option<String> = None;
    let mut cur_ilvl: Option<usize> = None;
    let mut cur_level = LevelDef {
        is_ordered: false,
        start: 1,
    };

    let mut cur_num_id: Option<String> = None;
    let mut cur_num_abstract: Option<String> = None;
    let mut cur_override_ilvl: Option<usize> = None;
    let mut cur_overrides: HashMap<usize, usize> = HashMap::new();

    loop {
        match reader.read_event() {
            Ok(Event::Start(ref e)) => match e.local_name().as_ref() {
                b"abstractNum" => {
                    cur_abstract_id = attr_by_local(e, b"abstractNumId");
                }
                b"lvl" if cur_abstract_id.is_some() => {
                    cur_ilvl = attr_by_local(e, b"ilvl").and_then(|v| v.parse::<usize>().ok());
                    cur_level = LevelDef {
                        is_ordered: false,
                        start: 1,
                    };
                }
                b"numFmt" if cur_ilvl.is_some() => {
                    if let Some(fmt) = attr_by_local(e, b"val") {
                        cur_level.is_ordered = is_ordered_num_fmt(&fmt);
                    }
                }
                b"start" if cur_ilvl.is_some() => {
                    if let Some(s) = attr_by_local(e, b"val").and_then(|v| v.parse::<usize>().ok())
                    {
                        cur_level.start = s;
                    }
                }
                b"num" => {
                    cur_num_id = attr_by_local(e, b"numId");
                    cur_num_abstract = None;
                    cur_overrides.clear();
                }
                b"abstractNumId" if cur_num_id.is_some() => {
                    cur_num_abstract = attr_by_local(e, b"val");
                }
                b"lvlOverride" if cur_num_id.is_some() => {
                    cur_override_ilvl =
                        attr_by_local(e, b"ilvl").and_then(|v| v.parse::<usize>().ok());
                }
                b"startOverride" => {
                    if let (Some(lvl), Some(start)) = (
                        cur_override_ilvl,
                        attr_by_local(e, b"val").and_then(|v| v.parse::<usize>().ok()),
                    ) {
                        cur_overrides.insert(lvl, start);
                    }
                }
                _ => {}
            },
            Ok(Event::Empty(ref e)) => match e.local_name().as_ref() {
                b"numFmt" if cur_ilvl.is_some() => {
                    if let Some(fmt) = attr_by_local(e, b"val") {
                        cur_level.is_ordered = is_ordered_num_fmt(&fmt);
                    }
                }
                b"start" if cur_ilvl.is_some() => {
                    if let Some(s) = attr_by_local(e, b"val").and_then(|v| v.parse::<usize>().ok())
                    {
                        cur_level.start = s;
                    }
                }
                b"abstractNumId" if cur_num_id.is_some() => {
                    cur_num_abstract = attr_by_local(e, b"val");
                }
                b"startOverride" => {
                    if let (Some(lvl), Some(start)) = (
                        cur_override_ilvl,
                        attr_by_local(e, b"val").and_then(|v| v.parse::<usize>().ok()),
                    ) {
                        cur_overrides.insert(lvl, start);
                    }
                }
                _ => {}
            },
            Ok(Event::End(ref e)) => match e.local_name().as_ref() {
                b"lvl" => {
                    if let (Some(aid), Some(lvl)) = (cur_abstract_id.as_ref(), cur_ilvl) {
                        defs.abstract_nums
                            .entry(aid.clone())
                            .or_default()
                            .insert(lvl, cur_level.clone());
                    }
                    cur_ilvl = None;
                }
                b"abstractNum" => cur_abstract_id = None,
                b"lvlOverride" => cur_override_ilvl = None,
                b"num" => {
                    if let (Some(nid), Some(aid)) = (cur_num_id.take(), cur_num_abstract.take()) {
                        defs.nums.insert(
                            nid,
                            NumMapping {
                                abstract_id: aid,
                                start_overrides: std::mem::take(&mut cur_overrides),
                            },
                        );
                    }
                }
                _ => {}
            },
            Ok(Event::Eof) | Err(_) => break,
            Ok(_) => {}
        }
    }
    defs
}

fn is_ordered_num_fmt(fmt: &str) -> bool {
    !matches!(fmt.to_ascii_lowercase().as_str(), "bullet" | "none" | "")
}

fn ensure_blank_line(out: &mut String) {
    if out.is_empty() || out.ends_with("\n\n") {
        return;
    }
    if out.ends_with('\n') {
        out.push('\n');
    } else {
        out.push_str("\n\n");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn inherited_num_ids_are_borrowed_not_copied() {
        let mut styles = HashMap::new();
        styles.insert(
            "root".to_string(),
            StyleDef {
                num_id: Some("7".repeat(1_000)),
                ..StyleDef::default()
            },
        );
        for i in 0..3 {
            styles.insert(
                format!("s{i}"),
                StyleDef {
                    based_on: Some("root".to_string()),
                    ..StyleDef::default()
                },
            );
        }
        let resolved = build_resolved_styles(&styles, &StyleMap::default());
        let original = styles["root"].num_id.as_deref().unwrap();
        assert_eq!(resolved.len(), 4);
        for style in resolved.values() {
            assert!(std::ptr::eq(style.num_id.unwrap(), original));
        }
    }

    #[test]
    fn list_counters_restart_only_deeper_levels_of_the_same_list() {
        let level = LevelDef {
            is_ordered: true,
            start: 1,
        };
        let mapping = NumMapping {
            abstract_id: "a".to_string(),
            start_overrides: HashMap::new(),
        };
        let defs = NumberingDefs {
            abstract_nums: HashMap::from([(
                "a".to_string(),
                (0..3).map(|ilvl| (ilvl, level.clone())).collect(),
            )]),
            nums: HashMap::from([
                ("1".to_string(), mapping.clone()),
                ("2".to_string(), mapping),
            ]),
        };
        let mut lists = ListTracker::default();
        let numbers: Vec<ListMarker> = [
            ("1", 0),
            ("1", 1),
            ("1", 2),
            ("2", 1),
            ("1", 1),
            ("1", 2),
            ("1", 0),
            ("1", 1),
            ("2", 1),
        ]
        .into_iter()
        .map(|(num_id, ilvl)| lists.next_marker(num_id, ilvl, &defs).0)
        .collect();
        assert_eq!(
            numbers,
            [1, 1, 1, 1, 2, 1, 2, 1, 2].map(ListMarker::Ordered)
        );
    }

    #[test]
    fn coalesces_styled_runs_and_moves_outer_whitespace() {
        let mut pieces = Vec::new();
        let bold = RunStyle {
            bold: true,
            ..Default::default()
        };
        push_inline_text(&mut pieces, bold, "Hel");
        push_inline_text(&mut pieces, bold, "lo ");
        push_inline_text(&mut pieces, RunStyle::default(), "world");
        assert_eq!(
            render_inline_pieces(&pieces, UnderlineMode::HtmlU),
            "**Hello** world"
        );
    }

    #[test]
    fn converts_omml_equations_to_latex() {
        let xml = b"<m:oMath xmlns:m=\"http://schemas.openxmlformats.org/officeDocument/2006/math\">\
            <m:r><m:t>E=m</m:t></m:r>\
            <m:sSup><m:e><m:r><m:t>c</m:t></m:r></m:e><m:sup><m:r><m:t>2</m:t></m:r></m:sup></m:sSup>\
            </m:oMath>";
        let mut reader = XmlReader::from_reader(xml.as_slice());
        let mut buf = Vec::new();
        let _ = reader.read_event_into(&mut buf).unwrap();
        let latex = read_omml_element(&mut reader, b"oMath", 0).unwrap();
        assert_eq!(latex, "E=mc^{2}");
    }

    #[test]
    fn escapes_latex_special_characters_in_omml_text() {
        let xml = br"<m:oMath><m:r><m:t>{a_b^c}#&amp;$5%~ \{x</m:t></m:r></m:oMath>";
        let mut reader = XmlReader::from_reader(xml.as_slice());
        let mut buf = Vec::new();
        let _ = reader.read_event_into(&mut buf).unwrap();
        let latex = read_omml_element(&mut reader, b"oMath", 0).unwrap();
        assert_eq!(latex, r"\{a\_b\^c\}\#\&\$5\%\~ \{x");
    }

    #[test]
    fn parses_mammoth_style_map_rules() {
        let mut map = StyleMap::default();
        map.apply_rules(
            "p[style-name='Custom Title'] => h1:fresh\n\
             u => em\n\
             comment-reference => sup\n",
        );
        assert_eq!(
            map.paragraph_rules.get("custom title"),
            Some(&ParagraphTarget::Heading(1))
        );
        assert_eq!(map.underline_mode, UnderlineMode::Italic);
        assert!(map.include_comments);
    }
}
