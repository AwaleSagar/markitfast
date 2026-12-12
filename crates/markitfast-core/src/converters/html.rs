//! Pure-Rust HTML-to-Markdown converter matching MarkItDown's `_CustomMarkdownify`.
//!
//! Exports [`convert_html_str`] and [`convert_html_fragment`] so other converters
//! (Wikipedia, RSS/Atom, EPUB, Outlook MSG, Bing SERP, YouTube) can reuse the same
//! HTML rendering logic directly.

use percent_encoding::{AsciiSet, NON_ALPHANUMERIC, utf8_percent_encode};
use scraper::{ElementRef, Html, Node, Selector};

use super::decode_text;
use crate::markdown::{
    blockquote, code_fence, format_image, format_table, inline_code, is_allowed_link_scheme,
    normalize_output, truncate_data_uri,
};
use crate::{
    ConversionOptions, Converter, DocumentConverterResult, Error, PRIORITY_GENERIC_FILE_FORMAT,
    Result, StreamInfo,
};

/// Maximum HTML DOM nesting depth before triggering the depth-limit fallback (or error
/// when [`ConversionOptions::strict`] is enabled).
const MAX_HTML_DOM_DEPTH: usize = 256;
/// Same limit as `u32` for [`Error::NestingDepthExceeded`].
const MAX_HTML_DOM_DEPTH_U32: u32 = 256;
/// Upper bound on HTML table `colspan` expansion to prevent memory amplification.
const MAX_TABLE_COLSPAN: usize = 64;

/// Characters percent-encoded in HTML link paths, matching Python's
/// `urllib.parse.quote(path, safe="/")` (`A-Za-z0-9-._~/` remain unencoded).
const HTML_PATH_ENCODE_SET: &AsciiSet = &NON_ALPHANUMERIC
    .remove(b'-')
    .remove(b'_')
    .remove(b'.')
    .remove(b'~')
    .remove(b'/');

/// HTML-to-Markdown converter matching MarkItDown's `HtmlConverter`.
pub struct HtmlConverter;

impl Converter for HtmlConverter {
    fn accepts(&self, info: &StreamInfo) -> bool {
        matches!(info.extension.as_deref(), Some(".html" | ".htm" | ".xhtml"))
            || info.mimetype_essence().is_some_and(|mime| {
                matches!(
                    mime,
                    "text/html" | "application/xhtml" | "application/xhtml+xml"
                )
            })
    }

    fn priority(&self) -> f64 {
        PRIORITY_GENERIC_FILE_FORMAT
    }

    fn convert(
        &self,
        bytes: &[u8],
        info: &StreamInfo,
        options: &ConversionOptions,
    ) -> Result<DocumentConverterResult> {
        if bytes.is_empty() {
            return Ok(DocumentConverterResult::new(""));
        }
        let text = decode_text(bytes, info.charset.as_deref())?;
        convert_html_str(&text, options)
    }
}

/// Convert a full HTML document string to Markdown, extracting `<title>` if present.
///
/// Strips `<script>`, `<style>`, and `<noscript>` elements, enforces a recursion depth
/// limit (falling back to plain text unless [`ConversionOptions::strict`] is `true`),
/// and applies MarkItDown's link, image, table, list, and data-URI rules.
///
/// # Errors
///
/// Returns [`Error::NestingDepthExceeded`] when HTML nesting exceeds the maximum depth
/// and [`ConversionOptions::strict`] is `true`.
pub fn convert_html_str(
    html: &str,
    options: &ConversionOptions,
) -> Result<DocumentConverterResult> {
    if html.trim().is_empty() {
        return Ok(DocumentConverterResult::new(""));
    }

    let doc = Html::parse_document(html);
    let title = extract_title(&doc);

    let body_selector = Selector::parse("body").ok();
    let root = body_selector
        .as_ref()
        .and_then(|sel| doc.select(sel).next())
        .unwrap_or_else(|| doc.root_element());

    let markdown = convert_element_ref(root, None, options)?;
    Ok(DocumentConverterResult::with_title(markdown, title))
}

/// Convert an HTML fragment string (such as an RSS item body, EPUB chapter snippet,
/// or email HTML body) to Markdown.
///
/// # Errors
///
/// Returns [`Error::NestingDepthExceeded`] when HTML nesting exceeds the maximum depth
/// and [`ConversionOptions::strict`] is `true`.
pub fn convert_html_fragment(html: &str, options: &ConversionOptions) -> Result<String> {
    convert_html_fragment_with_base(html, None, options)
}

/// Convert an HTML fragment string to Markdown, resolving relative link/image URLs
/// against `base_url` (and nested `xml:base` attributes) when present.
pub(crate) fn convert_html_fragment_with_base(
    html: &str,
    base_url: Option<&str>,
    options: &ConversionOptions,
) -> Result<String> {
    if html.trim().is_empty() {
        return Ok(String::new());
    }
    let fragment = Html::parse_fragment(html);
    convert_element_ref(fragment.root_element(), base_url, options)
}

/// Convert a selected `scraper` element directly to normalized Markdown without re-parsing.
pub(crate) fn convert_element_ref(
    element: ElementRef<'_>,
    base_url: Option<&str>,
    options: &ConversionOptions,
) -> Result<String> {
    let walker = HtmlWalker { options };
    let initial = WalkState {
        depth: 0,
        in_pre: false,
        in_code: false,
        in_table_cell: false,
        list_depth: 0,
    };

    match walker.render_children(element, base_url, initial) {
        Ok(raw) => Ok(normalize_output(raw.trim())),
        Err(WalkError::DepthExceeded) => {
            if options.strict {
                Err(Error::NestingDepthExceeded {
                    limit: MAX_HTML_DOM_DEPTH_U32,
                })
            } else {
                let fallback = extract_plain_text_iterative(element);
                Ok(normalize_output(fallback.trim()))
            }
        }
    }
}

/// Extract trimmed `<title>` text from a parsed HTML document, if non-empty.
pub(crate) fn extract_title(doc: &Html) -> Option<String> {
    let sel = Selector::parse("title").ok()?;
    let title_el = doc.select(&sel).next()?;
    let raw: String = title_el.text().collect();
    let trimmed = raw.trim();
    (!trimmed.is_empty()).then(|| trimmed.to_string())
}

#[derive(Debug, Clone, Copy)]
enum WalkError {
    DepthExceeded,
}

#[derive(Debug, Clone, Copy)]
struct WalkState {
    depth: usize,
    in_pre: bool,
    in_code: bool,
    in_table_cell: bool,
    list_depth: usize,
}

impl WalkState {
    fn descend(self) -> std::result::Result<Self, WalkError> {
        let next = self.depth.saturating_add(1);
        if next > MAX_HTML_DOM_DEPTH {
            return Err(WalkError::DepthExceeded);
        }
        Ok(Self {
            depth: next,
            ..self
        })
    }
}

struct HtmlWalker<'a> {
    options: &'a ConversionOptions,
}

impl<'a> HtmlWalker<'a> {
    fn effective_base(&self, el: ElementRef<'_>, inherited: Option<&str>) -> Option<String> {
        if let Some(override_base) = el.attr("xml:base") {
            let trimmed = override_base.trim();
            if !trimmed.is_empty() {
                return Some(resolve_url(trimmed, inherited));
            }
        }
        inherited.map(str::to_string)
    }

    fn render_children(
        &self,
        parent: ElementRef<'_>,
        base_url: Option<&str>,
        state: WalkState,
    ) -> std::result::Result<String, WalkError> {
        let next_state = state.descend()?;
        let children: Vec<_> = parent.children().collect();
        let kinds: Vec<ChildKind> = children.iter().map(|c| classify_node(c.value())).collect();
        let mut out = String::new();

        for (idx, child) in children.into_iter().enumerate() {
            if !state.in_pre && is_ignorable_whitespace_at(&kinds, idx) {
                continue;
            }
            let rendered = match child.value() {
                Node::Text(text) => render_text(text.as_ref(), next_state),
                Node::Element(el) => {
                    let tag = el.name();
                    if is_stripped_tag(tag) {
                        continue;
                    }
                    let Some(el_ref) = ElementRef::wrap(child) else {
                        continue;
                    };
                    let child_base = self.effective_base(el_ref, base_url);
                    if next_state.in_pre {
                        self.render_children(el_ref, child_base.as_deref(), next_state)?
                    } else {
                        self.render_element(el_ref, tag, child_base.as_deref(), next_state)?
                    }
                }
                _ => continue,
            };
            if rendered.is_empty() {
                continue;
            }
            // Collapse redundant spaces at inline boundaries outside <pre>.
            if !state.in_pre && out.ends_with(' ') && rendered.starts_with(' ') {
                out.push_str(rendered.trim_start_matches(' '));
            } else {
                out.push_str(&rendered);
            }
        }
        Ok(out)
    }

    fn render_element(
        &self,
        el: ElementRef<'_>,
        tag: &str,
        base_url: Option<&str>,
        state: WalkState,
    ) -> std::result::Result<String, WalkError> {
        match tag {
            "h1" | "h2" | "h3" | "h4" | "h5" | "h6" => {
                let level = heading_level(tag);
                let inner = self.render_children(el, base_url, state)?;
                let clean = collapse_newlines_to_space(&inner);
                let trimmed = clean.trim();
                if trimmed.is_empty() {
                    return Ok(String::new());
                }
                let hashes = "#".repeat(level);
                if state.in_table_cell {
                    Ok(format!("{hashes} {trimmed}"))
                } else {
                    Ok(format!("\n\n{hashes} {trimmed}\n\n"))
                }
            }
            "p" => {
                let inner = self.render_children(el, base_url, state)?;
                let trimmed = inner.trim();
                if trimmed.is_empty() {
                    return Ok(String::new());
                }
                if state.in_table_cell {
                    Ok(format!(" {trimmed} "))
                } else {
                    Ok(format!("\n\n{trimmed}\n\n"))
                }
            }
            "div" | "section" | "article" | "main" | "header" | "footer" | "aside" | "nav"
            | "figure" | "figcaption" | "form" | "fieldset" | "address" | "details" | "summary"
            | "center" | "hgroup" | "search" => {
                let inner = self.render_children(el, base_url, state)?;
                let trimmed = inner.trim();
                if trimmed.is_empty() {
                    return Ok(String::new());
                }
                if state.in_table_cell {
                    Ok(format!(" {trimmed} "))
                } else {
                    Ok(format!("\n\n{trimmed}\n\n"))
                }
            }
            "br" => {
                if state.in_table_cell {
                    Ok(" ".into())
                } else {
                    Ok("\n".into())
                }
            }
            "hr" => {
                if state.in_table_cell {
                    Ok(" --- ".into())
                } else {
                    Ok("\n\n---\n\n".into())
                }
            }
            "strong" | "b" => {
                let inner = self.render_children(el, base_url, state)?;
                Ok(wrap_inline_chomp(&inner, "**", "**", false))
            }
            "em" | "i" => {
                let inner = self.render_children(el, base_url, state)?;
                Ok(wrap_inline_chomp(&inner, "*", "*", false))
            }
            "del" | "s" | "strike" => {
                let inner = self.render_children(el, base_url, state)?;
                Ok(wrap_inline_chomp(&inner, "~~", "~~", false))
            }
            "u" => {
                let inner = self.render_children(el, base_url, state)?;
                Ok(wrap_inline_chomp(&inner, "<u>", "</u>", true))
            }
            "q" => {
                let inner = self.render_children(el, base_url, state)?;
                if inner.is_empty() {
                    Ok(String::new())
                } else {
                    Ok(format!("\"{inner}\""))
                }
            }
            "code" | "kbd" | "samp" => {
                let code_state = WalkState {
                    in_code: true,
                    ..state
                };
                let inner = self.render_children(el, base_url, code_state)?;
                if inner.trim().is_empty() {
                    return Ok(inner);
                }
                let (prefix, core, suffix) = chomp_horizontal(&inner);
                if core.is_empty() {
                    return Ok(format!("{prefix}{suffix}"));
                }
                Ok(format!("{prefix}{}{suffix}", inline_code(core)))
            }
            "pre" => self.render_pre(el, base_url, state),
            "blockquote" => {
                let inner = self.render_children(el, base_url, state)?;
                let trimmed = inner.trim();
                if trimmed.is_empty() {
                    return Ok(String::new());
                }
                let quoted = blockquote(trimmed);
                if state.in_table_cell {
                    Ok(quoted)
                } else {
                    Ok(format!("\n\n{quoted}\n\n"))
                }
            }
            "a" => self.render_link(el, base_url, state),
            "img" => Ok(self.render_image(el, base_url)),
            "input" => Ok(render_input(el)),
            "ul" => self.render_list(el, false, base_url, state),
            "ol" => self.render_list(el, true, base_url, state),
            "li" => self.render_list_item(el, "*", base_url, state),
            "dl" => {
                let inner = self.render_children(el, base_url, state)?;
                let trimmed = inner.trim();
                if trimmed.is_empty() {
                    return Ok(String::new());
                }
                Ok(format!("\n\n{trimmed}\n\n"))
            }
            "dt" => {
                let inner = self.render_children(el, base_url, state)?;
                let trimmed = inner.trim();
                if trimmed.is_empty() {
                    return Ok(String::new());
                }
                Ok(format!("{trimmed}\n"))
            }
            "dd" => {
                let inner = self.render_children(el, base_url, state)?;
                let trimmed = inner.trim();
                if trimmed.is_empty() {
                    return Ok(String::new());
                }
                Ok(format!(":   {trimmed}\n"))
            }
            "table" => self.render_table(el, base_url, state),
            // Pass-through inline or structural tags (`span`, `body`, `html`, `sup`, `sub`, etc.).
            _ => self.render_children(el, base_url, state),
        }
    }

    fn render_pre(
        &self,
        el: ElementRef<'_>,
        base_url: Option<&str>,
        state: WalkState,
    ) -> std::result::Result<String, WalkError> {
        let pre_state = WalkState {
            in_pre: true,
            ..state
        };
        let raw = self.render_children(el, base_url, pre_state)?;
        let normalized = raw.replace("\r\n", "\n").replace('\r', "\n");
        let code = normalized.strip_prefix('\n').unwrap_or(&normalized);
        let code = code.strip_suffix('\n').unwrap_or(code);
        if code.is_empty() {
            return Ok(String::new());
        }
        let fenced = code_fence(code, None);
        if state.in_table_cell {
            Ok(fenced)
        } else {
            Ok(format!("\n\n{fenced}\n\n"))
        }
    }

    fn render_link(
        &self,
        el: ElementRef<'_>,
        base_url: Option<&str>,
        state: WalkState,
    ) -> std::result::Result<String, WalkError> {
        let inner = self.render_children(el, base_url, state)?;
        let (prefix, core, suffix) = chomp_horizontal(&inner);
        if core.is_empty() {
            return Ok(format!("{prefix}{suffix}"));
        }

        let raw_href = el.attr("href").map(str::trim).unwrap_or("");
        if raw_href.is_empty() {
            return Ok(inner);
        }

        let resolved = resolve_url(raw_href, base_url);
        if !is_allowed_link_scheme(&resolved) || is_malformed_http_url(&resolved) {
            return Ok(format!("{prefix}{core}{suffix}"));
        }

        let dest = encode_html_href(&resolved);
        if dest.is_empty() {
            return Ok(format!("{prefix}{core}{suffix}"));
        }

        let title = el.attr("title").map(str::trim).filter(|t| !t.is_empty());

        // Emit `<url>` autolink when link text equals the destination URL with no title.
        if title.is_none()
            && !element_contains_img(el)
            && (dest.starts_with("http://") || dest.starts_with("https://"))
        {
            let raw_text: String = el.text().collect();
            if raw_text.trim() == dest || core.replace("\\_", "_") == dest {
                return Ok(format!("{prefix}<{dest}>{suffix}"));
            }
        }

        match title {
            Some(t) => {
                let escaped = t.replace('\\', "\\\\").replace('"', "\\\"");
                Ok(format!("{prefix}[{core}]({dest} \"{escaped}\"){suffix}"))
            }
            None => Ok(format!("{prefix}[{core}]({dest}){suffix}")),
        }
    }

    fn render_image(&self, el: ElementRef<'_>, base_url: Option<&str>) -> String {
        let raw_src = el.attr("src").map(str::trim).unwrap_or("");
        let data_src = el.attr("data-src").map(str::trim).unwrap_or("");
        let chosen = if !data_src.is_empty()
            && (raw_src.is_empty() || (is_data_uri(raw_src) && !self.options.keep_data_uris))
        {
            data_src
        } else {
            raw_src
        };

        let alt = el.attr("alt").unwrap_or("");
        let title = el.attr("title");
        if chosen.is_empty() && alt.is_empty() {
            return String::new();
        }

        let resolved = if is_data_uri(chosen) {
            chosen.to_string()
        } else {
            resolve_url(chosen, base_url)
        };
        let final_src = truncate_data_uri(&resolved, self.options.keep_data_uris);
        format_image(alt, &final_src, title)
    }

    fn render_list(
        &self,
        el: ElementRef<'_>,
        ordered: bool,
        base_url: Option<&str>,
        state: WalkState,
    ) -> std::result::Result<String, WalkError> {
        let next_state = state.descend()?;
        let mut counter = if ordered {
            el.attr("start")
                .and_then(|s| s.trim().parse::<usize>().ok())
                .unwrap_or(1)
        } else {
            1
        };

        let mut lines: Vec<String> = Vec::new();
        for child in el.children() {
            let Some(child_el) = ElementRef::wrap(child) else {
                continue;
            };
            let child_tag = child_el.value().name();
            let child_base = self.effective_base(child_el, base_url);
            if child_tag == "li" {
                let marker = if ordered {
                    let m = format!("{counter}.");
                    counter = counter.saturating_add(1);
                    m
                } else {
                    match state.list_depth % 3 {
                        0 => "*".to_string(),
                        1 => "+".to_string(),
                        _ => "-".to_string(),
                    }
                };
                let item =
                    self.render_list_item(child_el, &marker, child_base.as_deref(), next_state)?;
                if !item.is_empty() {
                    lines.push(item);
                }
            } else if matches!(child_tag, "ul" | "ol") {
                let nested_state = WalkState {
                    list_depth: state.list_depth.saturating_add(1),
                    ..next_state
                };
                let nested = self.render_list(
                    child_el,
                    child_tag == "ol",
                    child_base.as_deref(),
                    nested_state,
                )?;
                let trimmed = nested.trim_matches('\n');
                if !trimmed.is_empty() {
                    lines.push(trimmed.to_string());
                }
            } else if !is_stripped_tag(child_tag) {
                let other =
                    self.render_element(child_el, child_tag, child_base.as_deref(), next_state)?;
                let trimmed = other.trim();
                if !trimmed.is_empty() {
                    lines.push(trimmed.to_string());
                }
            }
        }

        if lines.is_empty() {
            return Ok(String::new());
        }

        let joined = lines.join("\n");
        if state.list_depth == 0 && !state.in_table_cell {
            Ok(format!("\n\n{joined}\n\n"))
        } else {
            Ok(joined)
        }
    }

    fn render_list_item(
        &self,
        el: ElementRef<'_>,
        marker: &str,
        base_url: Option<&str>,
        state: WalkState,
    ) -> std::result::Result<String, WalkError> {
        let next_state = state.descend()?;
        let children: Vec<_> = el.children().collect();
        let kinds: Vec<ChildKind> = children.iter().map(|c| classify_node(c.value())).collect();
        let indent = "  ".repeat(state.list_depth);
        let continuation_indent = format!("{indent}  ");

        let mut parts: Vec<ListPart> = Vec::new();
        let mut current_inline = String::new();

        for (idx, child) in children.into_iter().enumerate() {
            if !state.in_pre && is_ignorable_whitespace_at(&kinds, idx) {
                continue;
            }
            if let Some(child_el) = ElementRef::wrap(child) {
                let child_tag = child_el.value().name();
                let child_base = self.effective_base(child_el, base_url);
                if matches!(child_tag, "ul" | "ol") {
                    if !current_inline.trim().is_empty() {
                        parts.push(ListPart::Text(current_inline.trim().to_string()));
                    }
                    current_inline.clear();

                    let nested_state = WalkState {
                        list_depth: state.list_depth.saturating_add(1),
                        ..next_state
                    };
                    let nested = self.render_list(
                        child_el,
                        child_tag == "ol",
                        child_base.as_deref(),
                        nested_state,
                    )?;
                    let trimmed = nested.trim_matches('\n');
                    if !trimmed.is_empty() {
                        parts.push(ListPart::NestedList(trimmed.to_string()));
                    }
                    continue;
                }
                if is_stripped_tag(child_tag) {
                    continue;
                }
                let rendered =
                    self.render_element(child_el, child_tag, child_base.as_deref(), next_state)?;
                if !rendered.is_empty() {
                    if current_inline.ends_with(' ') && rendered.starts_with(' ') {
                        current_inline.push_str(rendered.trim_start_matches(' '));
                    } else {
                        current_inline.push_str(&rendered);
                    }
                }
            } else if let Node::Text(text) = child.value() {
                let rendered = render_text(text.as_ref(), next_state);
                if !rendered.is_empty() {
                    if current_inline.ends_with(' ') && rendered.starts_with(' ') {
                        current_inline.push_str(rendered.trim_start_matches(' '));
                    } else {
                        current_inline.push_str(&rendered);
                    }
                }
            }
        }
        if !current_inline.trim().is_empty() {
            parts.push(ListPart::Text(current_inline.trim().to_string()));
        }

        if parts.is_empty() {
            return Ok(String::new());
        }

        let mut out = String::new();
        let mut wrote_marker = false;

        for part in parts {
            match part {
                ListPart::Text(text) => {
                    let normalized = normalize_output(&text);
                    for line in normalized.split('\n') {
                        if !wrote_marker {
                            out.push_str(&indent);
                            out.push_str(marker);
                            out.push(' ');
                            out.push_str(line.trim_start());
                            wrote_marker = true;
                        } else {
                            out.push('\n');
                            if !line.trim().is_empty() {
                                out.push_str(&continuation_indent);
                                out.push_str(line);
                            }
                        }
                    }
                }
                ListPart::NestedList(nested) => {
                    if !wrote_marker {
                        out.push_str(&indent);
                        out.push_str(marker);
                        out.push('\n');
                        wrote_marker = true;
                    } else {
                        out.push('\n');
                    }
                    out.push_str(&nested);
                }
            }
        }

        Ok(out)
    }

    fn render_table(
        &self,
        el: ElementRef<'_>,
        base_url: Option<&str>,
        state: WalkState,
    ) -> std::result::Result<String, WalkError> {
        let next_state = state.descend()?;
        let mut captions: Vec<String> = Vec::new();
        let mut rows: Vec<TableRow> = Vec::new();

        self.collect_table_children(el, false, base_url, next_state, &mut captions, &mut rows)?;

        let mut out = String::new();
        for cap in captions {
            if !cap.is_empty() {
                if !out.is_empty() {
                    out.push_str("\n\n");
                }
                out.push_str(&cap);
            }
        }

        let width = rows.iter().map(|r| r.cells.len()).max().unwrap_or(0);
        if width > 0 {
            let table_md = match rows.split_first() {
                Some((first, rest)) if first.in_thead || first.all_th => {
                    let body: Vec<&[String]> = rest.iter().map(|r| r.cells.as_slice()).collect();
                    format_table(&first.cells, &body)
                }
                _ => {
                    let empty_header = vec![String::new(); width];
                    let body: Vec<&[String]> = rows.iter().map(|r| r.cells.as_slice()).collect();
                    format_table(&empty_header, &body)
                }
            };
            let trimmed_table = table_md.trim_end_matches('\n');
            if !trimmed_table.is_empty() {
                if !out.is_empty() {
                    out.push_str("\n\n");
                }
                out.push_str(trimmed_table);
            }
        }

        if out.is_empty() {
            return Ok(String::new());
        }

        if state.in_table_cell {
            Ok(out)
        } else {
            Ok(format!("\n\n{out}\n\n"))
        }
    }

    fn collect_table_children(
        &self,
        parent: ElementRef<'_>,
        in_thead: bool,
        base_url: Option<&str>,
        state: WalkState,
        captions: &mut Vec<String>,
        rows: &mut Vec<TableRow>,
    ) -> std::result::Result<(), WalkError> {
        let next_state = state.descend()?;
        for child in parent.children() {
            let Some(child_el) = ElementRef::wrap(child) else {
                continue;
            };
            let child_base = self.effective_base(child_el, base_url);
            match child_el.value().name() {
                "caption" => {
                    let cap = self.render_children(child_el, child_base.as_deref(), next_state)?;
                    let trimmed = cap.trim();
                    if !trimmed.is_empty() {
                        captions.push(trimmed.to_string());
                    }
                }
                "thead" => {
                    self.collect_table_children(
                        child_el,
                        true,
                        child_base.as_deref(),
                        next_state,
                        captions,
                        rows,
                    )?;
                }
                "tbody" | "tfoot" => {
                    self.collect_table_children(
                        child_el,
                        false,
                        child_base.as_deref(),
                        next_state,
                        captions,
                        rows,
                    )?;
                }
                "tr" => {
                    if let Some(row) = self.render_table_row(
                        child_el,
                        in_thead,
                        child_base.as_deref(),
                        next_state,
                    )? {
                        rows.push(row);
                    }
                }
                _ => {}
            }
        }
        Ok(())
    }

    fn render_table_row(
        &self,
        tr: ElementRef<'_>,
        in_thead: bool,
        base_url: Option<&str>,
        state: WalkState,
    ) -> std::result::Result<Option<TableRow>, WalkError> {
        let cell_state = WalkState {
            in_table_cell: true,
            ..state.descend()?
        };

        let mut cells: Vec<String> = Vec::new();
        let mut cell_count = 0usize;
        let mut all_th = true;

        for child in tr.children() {
            let Some(cell_el) = ElementRef::wrap(child) else {
                continue;
            };
            let name = cell_el.value().name();
            if name != "td" && name != "th" {
                continue;
            }
            cell_count += 1;
            if name != "th" {
                all_th = false;
            }

            let cell_base = self.effective_base(cell_el, base_url);
            let raw = self.render_children(cell_el, cell_base.as_deref(), cell_state)?;
            let collapsed = collapse_cell_whitespace(&raw);
            let colspan = cell_el
                .attr("colspan")
                .and_then(|s| s.trim().parse::<usize>().ok())
                .unwrap_or(1)
                .clamp(1, MAX_TABLE_COLSPAN);

            cells.push(collapsed);
            for _ in 1..colspan {
                cells.push(String::new());
            }
        }

        if cell_count == 0 {
            return Ok(None);
        }

        Ok(Some(TableRow {
            in_thead,
            all_th,
            cells,
        }))
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ChildKind {
    WhitespaceText,
    BlockOrStripped,
    Inline,
}

fn classify_node(node: &Node) -> ChildKind {
    match node {
        Node::Text(text) => {
            if text.bytes().all(|b| b.is_ascii_whitespace()) {
                ChildKind::WhitespaceText
            } else {
                ChildKind::Inline
            }
        }
        Node::Element(el) => {
            if is_block_tag(el.name()) || is_stripped_tag(el.name()) {
                ChildKind::BlockOrStripped
            } else {
                ChildKind::Inline
            }
        }
        Node::Comment(_) => ChildKind::BlockOrStripped,
        _ => ChildKind::Inline,
    }
}

fn is_ignorable_whitespace_at(kinds: &[ChildKind], idx: usize) -> bool {
    if kinds.get(idx) != Some(&ChildKind::WhitespaceText) {
        return false;
    }
    let prev_is_block_or_none = idx == 0
        || kinds
            .get(idx - 1)
            .is_none_or(|k| *k == ChildKind::BlockOrStripped);
    let next_is_block_or_none = kinds
        .get(idx + 1)
        .is_none_or(|k| *k == ChildKind::BlockOrStripped);
    prev_is_block_or_none || next_is_block_or_none
}

enum ListPart {
    Text(String),
    NestedList(String),
}

struct TableRow {
    in_thead: bool,
    all_th: bool,
    cells: Vec<String>,
}

fn is_stripped_tag(tag: &str) -> bool {
    matches!(tag, "script" | "style" | "noscript" | "template" | "head")
}

fn is_block_tag(tag: &str) -> bool {
    matches!(
        tag,
        "address"
            | "article"
            | "aside"
            | "blockquote"
            | "body"
            | "caption"
            | "center"
            | "dd"
            | "details"
            | "div"
            | "dl"
            | "dt"
            | "fieldset"
            | "figcaption"
            | "figure"
            | "footer"
            | "form"
            | "h1"
            | "h2"
            | "h3"
            | "h4"
            | "h5"
            | "h6"
            | "head"
            | "header"
            | "hgroup"
            | "hr"
            | "html"
            | "li"
            | "main"
            | "nav"
            | "ol"
            | "p"
            | "pre"
            | "search"
            | "section"
            | "summary"
            | "table"
            | "tbody"
            | "td"
            | "tfoot"
            | "th"
            | "thead"
            | "tr"
            | "ul"
    )
}

fn heading_level(tag: &str) -> usize {
    match tag {
        "h1" => 1,
        "h2" => 2,
        "h3" => 3,
        "h4" => 4,
        "h5" => 5,
        _ => 6,
    }
}

/// Normalize HTML text nodes outside `<pre>`:
/// - Collapses runs of horizontal ASCII whitespace (`' '`, `'\t'`, `'\x0C'`) to `' '`.
/// - Preserves single line breaks (`\n`) while stripping leading indentation on the next line,
///   matching `markdownify`'s whitespace handling (so `<strike>J\nK</strike>` preserves `\n`).
/// - Escapes `*` and `_` outside `<code>`/`<pre>`.
fn render_text(text: &str, state: WalkState) -> String {
    if state.in_pre {
        return text.to_string();
    }

    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    let mut prev_space = false;
    let mut prev_newline = false;

    while let Some(ch) = chars.next() {
        match ch {
            '\r' => {
                if chars.peek() == Some(&'\n') {
                    let _ = chars.next();
                }
                while out.ends_with(' ') {
                    let _ = out.pop();
                }
                if !prev_newline {
                    out.push('\n');
                    prev_newline = true;
                }
                prev_space = false;
            }
            '\n' => {
                while out.ends_with(' ') {
                    let _ = out.pop();
                }
                if !prev_newline {
                    out.push('\n');
                    prev_newline = true;
                }
                prev_space = false;
            }
            ' ' | '\t' | '\x0C' => {
                if !prev_space && !prev_newline {
                    out.push(' ');
                    prev_space = true;
                }
            }
            other => {
                prev_space = false;
                prev_newline = false;
                if !state.in_code && matches!(other, '*' | '_') {
                    out.push('\\');
                }
                out.push(other);
            }
        }
    }
    out
}

fn render_input(el: ElementRef<'_>) -> String {
    if el
        .attr("type")
        .is_some_and(|t| t.trim().eq_ignore_ascii_case("checkbox"))
    {
        if el.attr("checked").is_some() {
            "[x] ".into()
        } else {
            "[ ] ".into()
        }
    } else {
        String::new()
    }
}

fn chomp_horizontal(s: &str) -> (&str, &str, &str) {
    let start = s
        .find(|c: char| !matches!(c, ' ' | '\t'))
        .unwrap_or(s.len());
    let prefix = s.get(..start).unwrap_or("");
    let rest = s.get(start..).unwrap_or("");
    let end = rest
        .rfind(|c: char| !matches!(c, ' ' | '\t'))
        .map_or(0, |i| {
            let ch_len = rest
                .get(i..)
                .and_then(|r| r.chars().next())
                .map_or(1, char::len_utf8);
            i + ch_len
        });
    let core = rest.get(..end).unwrap_or("");
    let suffix = rest.get(end..).unwrap_or("");
    (prefix, core, suffix)
}

fn wrap_inline_chomp(inner: &str, open: &str, close: &str, keep_blank_verbatim: bool) -> String {
    if inner.trim().is_empty() {
        return if keep_blank_verbatim {
            inner.to_string()
        } else {
            String::new()
        };
    }
    let (prefix, core, suffix) = chomp_horizontal(inner);
    if core.is_empty() {
        return format!("{prefix}{suffix}");
    }
    format!("{prefix}{open}{core}{close}{suffix}")
}

fn collapse_newlines_to_space(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut prev_space = false;
    for ch in text.chars() {
        if matches!(ch, '\r' | '\n') {
            if !prev_space {
                out.push(' ');
                prev_space = true;
            }
        } else {
            prev_space = ch == ' ';
            out.push(ch);
        }
    }
    out
}

fn collapse_cell_whitespace(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut prev_ws = false;
    for ch in text.trim().chars() {
        if matches!(ch, '\r' | '\n' | '\t') || ch == ' ' {
            if !prev_ws {
                out.push(' ');
                prev_ws = true;
            }
        } else {
            prev_ws = false;
            out.push(ch);
        }
    }
    out.trim().to_string()
}

fn is_data_uri(uri: &str) -> bool {
    uri.len() >= 5
        && uri
            .get(..5)
            .is_some_and(|p| p.eq_ignore_ascii_case("data:"))
}

fn element_contains_img(el: ElementRef<'_>) -> bool {
    let mut stack: Vec<ElementRef<'_>> = el.child_elements().collect();
    while let Some(child_el) = stack.pop() {
        if child_el.value().name() == "img" {
            return true;
        }
        stack.extend(child_el.child_elements());
    }
    false
}

fn is_malformed_http_url(raw: &str) -> bool {
    let lower = raw.to_ascii_lowercase();
    if lower.starts_with("http://") || lower.starts_with("https://") {
        // Check authority bracket balance (e.g. `http://[invalid`).
        let after = raw
            .get(if lower.starts_with("https://") { 8 } else { 7 }..)
            .unwrap_or("");
        let authority = after.split(['/', '?', '#']).next().unwrap_or("");
        if authority.contains('[') || authority.contains(']') {
            return url::Url::parse(raw).is_err();
        }
    }
    false
}

fn resolve_url(raw: &str, base_url: Option<&str>) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    if let Some(base) = base_url.map(str::trim).filter(|b| !b.is_empty()) {
        if let Ok(parsed_base) = url::Url::parse(base) {
            if let Ok(joined) = parsed_base.join(trimmed) {
                return joined.into();
            }
        }
    }
    trimmed.to_string()
}

/// Percent-encode an HTML link destination matching MarkItDown's `_CustomMarkdownify`:
/// preserves existing `%HH` byte escapes verbatim in the path (including `%2F` and
/// non-UTF-8 byte sequences), quotes all other non-unreserved path characters, and
/// leaves scheme, authority, query, and fragment untouched.
fn encode_html_href(href: &str) -> String {
    let trimmed = href.trim();
    if trimmed.is_empty() {
        return String::new();
    }

    let (before_frag, fragment) = match trimmed.split_once('#') {
        Some((b, f)) => (b, Some(f)),
        None => (trimmed, None),
    };
    let (before_query, query) = match before_frag.split_once('?') {
        Some((b, q)) => (b, Some(q)),
        None => (before_frag, None),
    };

    let (prefix, path) = if let Some(scheme_sep) = before_query.find("://") {
        let after_scheme = scheme_sep + 3;
        match before_query.get(after_scheme..).and_then(|s| s.find('/')) {
            Some(rel_slash) => {
                let split_at = after_scheme + rel_slash;
                (
                    before_query.get(..split_at).unwrap_or(before_query),
                    before_query.get(split_at..).unwrap_or(""),
                )
            }
            None => (before_query, ""),
        }
    } else if let Some(rest) = before_query.strip_prefix("//") {
        match rest.find('/') {
            Some(rel_slash) => {
                let split_at = 2 + rel_slash;
                (
                    before_query.get(..split_at).unwrap_or(before_query),
                    before_query.get(split_at..).unwrap_or(""),
                )
            }
            None => (before_query, ""),
        }
    } else {
        ("", before_query)
    };

    let encoded_path = quote_path_preserving_percent_octets(path);

    let mut out = String::with_capacity(trimmed.len() + 16);
    out.push_str(prefix);
    out.push_str(&encoded_path);
    if let Some(q) = query {
        out.push('?');
        out.push_str(q);
    }
    if let Some(f) = fragment {
        out.push('#');
        out.push_str(f);
    }
    out
}

fn quote_path_preserving_percent_octets(path: &str) -> String {
    if path.is_empty() {
        return String::new();
    }
    let bytes = path.as_bytes();
    let mut out = String::with_capacity(path.len() + 8);
    let mut seg_start = 0usize;
    let mut i = 0usize;

    while i < bytes.len() {
        if bytes.get(i) == Some(&b'%')
            && bytes.get(i + 1).is_some_and(u8::is_ascii_hexdigit)
            && bytes.get(i + 2).is_some_and(u8::is_ascii_hexdigit)
        {
            if let Some(segment) = path.get(seg_start..i) {
                for enc in utf8_percent_encode(segment, HTML_PATH_ENCODE_SET) {
                    out.push_str(enc);
                }
            }
            if let Some(octet) = path.get(i..i + 3) {
                out.push_str(octet);
            }
            i += 3;
            seg_start = i;
        } else {
            i += 1;
        }
    }

    if let Some(tail) = path.get(seg_start..) {
        for enc in utf8_percent_encode(tail, HTML_PATH_ENCODE_SET) {
            out.push_str(enc);
        }
    }
    out
}

/// Iterative (non-recursive) plain-text fallback for pathologically nested HTML.
fn extract_plain_text_iterative(root: ElementRef<'_>) -> String {
    enum WalkItem<'a> {
        Element(ElementRef<'a>),
        Text(&'a str),
    }

    let mut out = String::new();
    let mut stack: Vec<WalkItem<'_>> = vec![WalkItem::Element(root)];

    while let Some(item) = stack.pop() {
        match item {
            WalkItem::Text(text) => {
                let trimmed = text.trim();
                if !trimmed.is_empty() {
                    if !out.is_empty() && !out.ends_with([' ', '\n']) {
                        out.push(' ');
                    }
                    out.push_str(trimmed);
                }
            }
            WalkItem::Element(el) => {
                let tag = el.value().name();
                if is_stripped_tag(tag) {
                    continue;
                }
                if is_block_tag(tag) && !out.is_empty() && !out.ends_with('\n') {
                    out.push('\n');
                }
                let children: Vec<_> = el.children().collect();
                for child in children.into_iter().rev() {
                    match child.value() {
                        Node::Text(t) => stack.push(WalkItem::Text(t.as_ref())),
                        Node::Element(_) => {
                            if let Some(child_el) = ElementRef::wrap(child) {
                                stack.push(WalkItem::Element(child_el));
                            }
                        }
                        _ => {}
                    }
                }
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn converts_headings_inline_styles_links_and_strips_scripts() {
        let html = r#"<!DOCTYPE html>
<html>
<head>
  <title>Demo Page</title>
  <style>p { color: red; }</style>
  <script>alert("no");</script>
</head>
<body>
  <noscript>No JS</noscript>
  <h1>Overview</h1>
  <p>Has <strong>bold</strong>, <em>italic</em>, <u>under</u>, <del>gone</del>, <code>x`y</code>,
     <a href="https://example.org/my file.html" title="Docs">link</a>,
     <a href="javascript:alert(1)">unsafe</a>, and
     <a href="https://example.org">https://example.org</a>.</p>
</body>
</html>"#;
        let res = convert_html_str(html, &ConversionOptions::default()).unwrap();
        assert_eq!(res.title.as_deref(), Some("Demo Page"));
        assert!(res.markdown.contains("# Overview"));
        assert!(res.markdown.contains("**bold**"));
        assert!(res.markdown.contains("*italic*"));
        assert!(res.markdown.contains("<u>under</u>"));
        assert!(res.markdown.contains("~~gone~~"));
        assert!(res.markdown.contains("``x`y``"));
        assert!(
            res.markdown
                .contains("[link](https://example.org/my%20file.html \"Docs\")")
        );
        assert!(res.markdown.contains("unsafe"));
        assert!(!res.markdown.contains("javascript:"));
        assert!(res.markdown.contains("<https://example.org>"));
        assert!(!res.markdown.contains("alert"));
        assert!(!res.markdown.contains("color: red"));
        assert!(!res.markdown.contains("No JS"));
    }

    #[test]
    fn preserves_underline_and_strikethrough_edge_cases() {
        let opts = ConversionOptions::default();
        assert_eq!(
            convert_html_fragment("<p>First<u></u>Last</p>", &opts).unwrap(),
            "FirstLast"
        );
        assert_eq!(
            convert_html_fragment("<p>First<u>&#160;</u>Last</p>", &opts).unwrap(),
            "First\u{00A0}Last"
        );
        assert_eq!(
            convert_html_fragment("<p>First<u><br></u>Last</p>", &opts).unwrap(),
            "First\nLast"
        );
        assert_eq!(
            convert_html_fragment("<p>First<u> word </u>Last</p>", &opts).unwrap(),
            "First <u>word</u> Last"
        );
        assert_eq!(
            convert_html_fragment("<p>Newline I<strike>J\nK</strike>L.</p>", &opts).unwrap(),
            "Newline I~~J\nK~~L."
        );
        assert_eq!(
            convert_html_fragment("<p>Runs D<strike>  E  </strike>F.</p>", &opts).unwrap(),
            "Runs D ~~E~~ F."
        );
    }

    #[test]
    fn respects_keep_data_uris_and_data_src() {
        let html = r#"<p><img alt="A" src="DATA:image/png;base64,AAAA"></p>
<p><img alt="B" src="data:image/gif;base64,BBBB" data-src="https://example.org/b.jpg"></p>"#;

        let default_md = convert_html_fragment(html, &ConversionOptions::default()).unwrap();
        assert_eq!(
            default_md,
            "![A](DATA:image/png;base64...)\n\n![B](https://example.org/b.jpg)"
        );

        let keep_opts = ConversionOptions::default().with_keep_data_uris(true);
        let kept_md = convert_html_fragment(html, &keep_opts).unwrap();
        assert_eq!(
            kept_md,
            "![A](DATA:image/png;base64,AAAA)\n\n![B](data:image/gif;base64,BBBB)"
        );
    }

    #[test]
    fn enforces_recursion_depth_with_fallback_and_strict_mode() {
        let mut deep = String::new();
        for _ in 0..300 {
            deep.push_str("<div>");
        }
        deep.push_str("Deep text");
        for _ in 0..300 {
            deep.push_str("</div>");
        }

        let fallback = convert_html_str(&deep, &ConversionOptions::default()).unwrap();
        assert_eq!(fallback.markdown, "Deep text");

        let strict_opts = ConversionOptions {
            strict: true,
            ..Default::default()
        };
        let err = convert_html_str(&deep, &strict_opts).unwrap_err();
        assert!(matches!(err, Error::NestingDepthExceeded { .. }));
    }

    #[test]
    fn encodes_href_paths_preserving_percent_octets_and_query() {
        assert_eq!(
            encode_html_href("https://abc.com/hist/%a5%c8%a5%c3%a5%d7"),
            "https://abc.com/hist/%a5%c8%a5%c3%a5%d7"
        );
        assert_eq!(
            encode_html_href("https://example.com/items/a%2Fb"),
            "https://example.com/items/a%2Fb"
        );
        assert_eq!(
            encode_html_href("https://example.com/items/%ZZ/%2F"),
            "https://example.com/items/%25ZZ/%2F"
        );
        assert_eq!(
            encode_html_href("https://example.com/100% complete"),
            "https://example.com/100%25%20complete"
        );
        assert_eq!(
            encode_html_href("https://example.com/a path?query=a b%20c#fragment with spaces"),
            "https://example.com/a%20path?query=a b%20c#fragment with spaces"
        );
        assert_eq!(
            encode_html_href("/wiki/File:Microsoft_logo_(2012).svg"),
            "/wiki/File%3AMicrosoft_logo_%282012%29.svg"
        );
    }
}
