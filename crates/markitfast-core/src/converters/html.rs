//! Pure-Rust HTML-to-Markdown converter matching MarkItDown's `_CustomMarkdownify`.
//!
//! Exports [`convert_html_str`] and [`convert_html_fragment`] so other converters
//! (Wikipedia, RSS/Atom, EPUB, Outlook MSG, Bing SERP, YouTube) can reuse the same
//! HTML rendering logic directly.

use std::borrow::Cow;
use std::cell::Cell;
use std::fmt::Write as _;
use std::sync::OnceLock;

use percent_encoding::{AsciiSet, NON_ALPHANUMERIC, utf8_percent_encode};
use scraper::{ElementRef, Html, Node, Selector};
use url::Url;

use super::decode_text;
use crate::limits::TableBudget;
use crate::markdown::{
    blockquote, code_fence, escape_link_text, format_image, format_table_bounded, inline_code,
    is_allowed_link_scheme, normalize_output, truncate_data_uri,
};
use crate::{
    ConversionContext, ConversionOptions, Converter, DocumentConverterResult, Error,
    PRIORITY_GENERIC_FILE_FORMAT, Result, StreamInfo,
};

thread_local! {
    static PLAIN_TEXT_FALLBACKS: Cell<u64> = const { Cell::new(0) };
}

/// Number of HTML depth-limit fallbacks on this thread. Compare before and
/// after a synchronous conversion to surface a warning, including nested feeds.
#[must_use]
pub fn plain_text_fallbacks() -> u64 {
    PLAIN_TEXT_FALLBACKS.get()
}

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
        convert_bounded(bytes, info, options, &TableBudget::default())
    }

    fn convert_with_context(
        &self,
        bytes: &[u8],
        info: &StreamInfo,
        ctx: &ConversionContext<'_>,
    ) -> Result<DocumentConverterResult> {
        ctx.check_timeout()?;
        convert_bounded(bytes, info, ctx.options(), ctx.tracker().table_budget())
    }
}

fn convert_bounded(
    bytes: &[u8],
    info: &StreamInfo,
    options: &ConversionOptions,
    budget: &TableBudget,
) -> Result<DocumentConverterResult> {
    if bytes.is_empty() {
        return Ok(DocumentConverterResult::new(""));
    }
    let text = decode_text(bytes, info.charset.as_deref())?;
    convert_html_str_bounded(&text, options, budget)
}

fn body_selector() -> Option<&'static Selector> {
    static SEL: OnceLock<Option<Selector>> = OnceLock::new();
    SEL.get_or_init(|| Selector::parse("body").ok()).as_ref()
}

fn title_selector() -> Option<&'static Selector> {
    static SEL: OnceLock<Option<Selector>> = OnceLock::new();
    SEL.get_or_init(|| Selector::parse("title").ok()).as_ref()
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
/// and [`ConversionOptions::strict`] is `true`, or [`Error::TablePaddingLimitExceeded`]
/// when `colspan` and ragged tables need too many empty cells.
pub fn convert_html_str(
    html: &str,
    options: &ConversionOptions,
) -> Result<DocumentConverterResult> {
    convert_html_str_bounded(html, options, &TableBudget::default())
}

/// [`convert_html_str`] charging table padding to a shared `budget`.
pub(crate) fn convert_html_str_bounded(
    html: &str,
    options: &ConversionOptions,
    budget: &TableBudget,
) -> Result<DocumentConverterResult> {
    if html.trim().is_empty() {
        return Ok(DocumentConverterResult::new(""));
    }

    let doc = Html::parse_document(&close_self_closed_raw_text(html));
    let title = extract_title(&doc);

    let root = body_selector()
        .and_then(|sel| doc.select(sel).next())
        .unwrap_or_else(|| doc.root_element());

    let markdown = convert_element_ref_with_capacity(root, None, options, budget, html.len() / 2)?;
    Ok(DocumentConverterResult::with_title(markdown, title))
}

/// Convert an HTML fragment string (such as an RSS item body, EPUB chapter snippet,
/// or email HTML body) to Markdown.
///
/// # Errors
///
/// Returns [`Error::NestingDepthExceeded`] when HTML nesting exceeds the maximum depth
/// and [`ConversionOptions::strict`] is `true`, or [`Error::TablePaddingLimitExceeded`]
/// when padding ragged tables needs too many cells.
pub fn convert_html_fragment(html: &str, options: &ConversionOptions) -> Result<String> {
    convert_html_fragment_with_base(html, None, options, &TableBudget::default())
}

/// Convert an HTML fragment string to Markdown, resolving relative link/image URLs
/// against `base_url` (and nested `xml:base` attributes) when present.
pub(crate) fn convert_html_fragment_with_base(
    html: &str,
    base_url: Option<&str>,
    options: &ConversionOptions,
    budget: &TableBudget,
) -> Result<String> {
    if html.trim().is_empty() {
        return Ok(String::new());
    }
    let fragment = Html::parse_fragment(html);
    convert_element_ref_with_capacity(
        fragment.root_element(),
        base_url,
        options,
        budget,
        html.len() / 2,
    )
}

/// Convert a selected `scraper` element directly to normalized Markdown without re-parsing.
pub(crate) fn convert_element_ref(
    element: ElementRef<'_>,
    base_url: Option<&str>,
    options: &ConversionOptions,
    budget: &TableBudget,
) -> Result<String> {
    convert_element_ref_with_capacity(element, base_url, options, budget, 0)
}

fn convert_element_ref_with_capacity(
    element: ElementRef<'_>,
    base_url: Option<&str>,
    options: &ConversionOptions,
    budget: &TableBudget,
    capacity_hint: usize,
) -> Result<String> {
    let walker = HtmlWalker { options, budget };
    let initial = WalkState {
        depth: 0,
        in_pre: false,
        in_code: false,
        in_table_cell: false,
        in_heading: false,
        list_depth: 0,
    };
    let parsed_base = base_url
        .map(str::trim)
        .filter(|b| !b.is_empty())
        .and_then(|b| Url::parse(b).ok());

    let mut raw = String::with_capacity(capacity_hint);
    match walker.render_children(element, parsed_base.as_ref(), initial, &mut raw) {
        Ok(()) => Ok(normalize_output(raw.trim())),
        Err(WalkError::TableBudgetExceeded) => {
            budget.check()?;
            Ok(String::new())
        }
        Err(WalkError::DepthExceeded) => {
            if options.strict {
                Err(Error::NestingDepthExceeded {
                    limit: MAX_HTML_DOM_DEPTH_U32,
                })
            } else {
                PLAIN_TEXT_FALLBACKS.set(plain_text_fallbacks().wrapping_add(1));
                let fallback = extract_plain_text_iterative(element);
                Ok(normalize_output(fallback.trim()))
            }
        }
    }
}

/// Elements whose content HTML5 reads as text up to the matching end tag.
const RAW_TEXT_ELEMENTS: [&str; 9] = [
    "iframe", "noembed", "noframes", "noscript", "script", "style", "textarea", "title", "xmp",
];

/// Rewrite `<title/>`, `<script src="a.js"/>` and the like as explicitly closed pairs.
///
/// HTML5 ignores the self-closing slash, so these would otherwise swallow the rest of
/// the document. They are common in XHTML, and `MarkItDown`'s parser treats them as empty.
fn close_self_closed_raw_text(html: &str) -> Cow<'_, str> {
    let mut out = String::new();
    let mut copied = 0;
    let mut pos = 0;

    while let Some(found) = html.get(pos..).and_then(|rest| rest.find('<')) {
        let start = pos + found;
        let Some(tag) = html.get(start + 1..) else {
            break;
        };
        if let Some(comment) = tag.strip_prefix("!--") {
            let Some(end) = comment.find("-->") else {
                break;
            };
            pos = start + "<!--".len() + end + "-->".len();
            continue;
        }
        if !tag.starts_with(|c: char| c.is_ascii_alphabetic()) {
            pos = start + 1;
            continue;
        }
        let Some((tag_len, self_closing)) = scan_start_tag(tag) else {
            break;
        };
        pos = start + 1 + tag_len;

        let name = tag
            .split(|c: char| c.is_ascii_whitespace() || c == '/' || c == '>')
            .next()
            .unwrap_or_default();
        if !RAW_TEXT_ELEMENTS
            .iter()
            .any(|raw| name.eq_ignore_ascii_case(raw))
        {
            continue;
        }

        if self_closing {
            // Keep everything up to the `/>`, then close the element explicitly.
            out.push_str(html.get(copied..pos - "/>".len()).unwrap_or_default());
            out.push_str("></");
            out.push_str(name);
            out.push('>');
            copied = pos;
        } else {
            // Skip the element's text, where tag lookalikes must stay untouched.
            let Some(end) = html.get(pos..).and_then(|rest| {
                rest.match_indices("</").find_map(|(at, _)| {
                    rest.get(at + 2..at + 2 + name.len())
                        .filter(|close| close.eq_ignore_ascii_case(name))
                        .map(|_| at)
                })
            }) else {
                break;
            };
            pos += end;
        }
    }

    if copied == 0 {
        return Cow::Borrowed(html);
    }
    out.push_str(html.get(copied..).unwrap_or_default());
    Cow::Owned(out)
}

/// Find the end of the start tag that begins `tag` (the text after `<`).
///
/// Returns the length through the closing `>` and whether the tag is self-closing,
/// or `None` if it never ends. A `>` inside a quoted value does not end the tag, and
/// a `/` that ends an unquoted value belongs to the value.
fn scan_start_tag(tag: &str) -> Option<(usize, bool)> {
    let mut quote = None;
    let mut after_equals = false;
    let mut unquoted = false;
    let mut slash = false;

    for (at, byte) in tag.bytes().enumerate() {
        if let Some(open) = quote {
            if byte == open {
                quote = None;
            }
            continue;
        }
        match byte {
            b'>' => return Some((at + 1, slash)),
            b'"' | b'\'' if after_equals => {
                quote = Some(byte);
                after_equals = false;
            }
            _ if byte.is_ascii_whitespace() => unquoted = false,
            b'=' if !unquoted => after_equals = true,
            _ if after_equals => {
                after_equals = false;
                unquoted = true;
            }
            _ => {}
        }
        slash = byte == b'/' && !unquoted;
    }
    None
}

/// Extract trimmed `<title>` text from a parsed HTML document, if non-empty.
pub(crate) fn extract_title(doc: &Html) -> Option<String> {
    let sel = title_selector()?;
    let title_el = doc.select(sel).next()?;
    let raw: String = title_el.text().collect();
    let trimmed = raw.trim();
    (!trimmed.is_empty()).then(|| trimmed.to_string())
}

#[derive(Debug, Clone, Copy)]
enum WalkError {
    DepthExceeded,
    TableBudgetExceeded,
}

/// Result of a walker step. Rendered Markdown is appended to the shared output buffer.
type WalkResult = std::result::Result<(), WalkError>;

#[derive(Debug, Clone, Copy)]
struct WalkState {
    depth: usize,
    in_pre: bool,
    in_code: bool,
    in_table_cell: bool,
    in_heading: bool,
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

/// Recursive HTML-to-Markdown renderer.
///
/// Every `render_*` method appends its Markdown to the end of a shared `out` buffer.
/// An element's output is the *region* `out[start..]`, where `start` is `out.len()`
/// when the method begins. A method only reads and rewrites its own region (it never
/// looks at the text before `start`), so the result equals concatenating each
/// element's standalone rendering, without copying child output at every level.
struct HtmlWalker<'a> {
    options: &'a ConversionOptions,
    budget: &'a TableBudget,
}

impl HtmlWalker<'_> {
    fn render_children(
        &self,
        parent: ElementRef<'_>,
        base_url: Option<&Url>,
        state: WalkState,
        out: &mut String,
    ) -> WalkResult {
        let next_state = state.descend()?;
        let region_start = out.len();
        let mut prev_kind: Option<ChildKind> = None;

        for child in parent.children() {
            let kind = classify_node(child.value());
            let ignorable = !state.in_pre
                && is_ignorable_whitespace(prev_kind, kind, || {
                    child.next_sibling().map(|next| classify_node(next.value()))
                })
                && parent.value().name() != "u"
                && !(keeps_blank_content(parent.value().name())
                    && child.prev_sibling().is_none()
                    && child.next_sibling().is_none());
            prev_kind = Some(kind);
            if ignorable {
                continue;
            }
            let child_start = out.len();
            match child.value() {
                Node::Text(text) => push_text(out, text, next_state),
                Node::Element(el) => {
                    let tag = el.name();
                    if is_stripped_tag(tag) {
                        continue;
                    }
                    let Some(el_ref) = ElementRef::wrap(child) else {
                        continue;
                    };
                    let child_base = effective_base(el_ref, base_url);
                    if next_state.in_pre {
                        // Code keeps no Markdown markup, but `<br>` is still a line break.
                        if tag == "br" {
                            out.push('\n');
                        }
                        self.render_children(el_ref, child_base.as_deref(), next_state, out)?;
                    } else {
                        self.render_element(el_ref, tag, child_base.as_deref(), next_state, out)?;
                    }
                }
                _ => continue,
            }
            // Collapse redundant spaces and blank lines between siblings outside <pre>.
            if !state.in_pre {
                collapse_boundary_newlines(out, region_start, child_start);
                collapse_boundary_spaces(out, region_start, child_start);
            }
        }
        Ok(())
    }

    fn render_element(
        &self,
        el: ElementRef<'_>,
        tag: &str,
        base_url: Option<&Url>,
        state: WalkState,
        out: &mut String,
    ) -> WalkResult {
        let start = out.len();
        match tag {
            "h1" | "h2" | "h3" | "h4" | "h5" | "h6" => {
                let heading_state = WalkState {
                    in_heading: true,
                    ..state
                };
                self.render_children(el, base_url, heading_state, out)?;
                collapse_newlines_in_region(out, start);
                let (prefix, suffix) = heading_wrapper(tag, state.in_table_cell);
                wrap_trimmed_region(out, start, prefix, suffix);
            }
            "p" | "div" | "section" | "article" | "main" | "header" | "footer" | "aside"
            | "nav" | "figure" | "figcaption" | "form" | "fieldset" | "address" | "details"
            | "summary" | "center" | "hgroup" | "search" => {
                self.render_children(el, base_url, state, out)?;
                if state.in_table_cell {
                    wrap_trimmed_region(out, start, " ", " ");
                } else {
                    wrap_trimmed_region(out, start, "\n\n", "\n\n");
                }
            }
            "br" => out.push_str(if state.in_table_cell { " " } else { "\n" }),
            "hr" => out.push_str(if state.in_table_cell {
                " --- "
            } else {
                "\n\n---\n\n"
            }),
            // A code span shows markup literally, so keep only the text, as markdownify does.
            "strong" | "b" | "em" | "i" | "del" | "s" | "strike" | "u" | "code" | "kbd"
            | "samp"
                if state.in_code =>
            {
                self.render_children(el, base_url, state, out)?;
            }
            "strong" | "b" => {
                self.render_children(el, base_url, state, out)?;
                wrap_inline_chomp(out, start, "**", "**", false);
            }
            "em" | "i" => {
                self.render_children(el, base_url, state, out)?;
                wrap_inline_chomp(out, start, "*", "*", false);
            }
            "del" | "s" | "strike" => {
                self.render_children(el, base_url, state, out)?;
                wrap_inline_chomp(out, start, "~~", "~~", false);
            }
            "u" => {
                self.render_children(el, base_url, state, out)?;
                wrap_inline_chomp(out, start, "<u>", "</u>", true);
            }
            "q" => {
                self.render_children(el, base_url, state, out)?;
                if out.len() > start {
                    out.insert(start, '"');
                    out.push('"');
                }
            }
            "code" | "kbd" | "samp" => {
                let code_state = WalkState {
                    in_code: true,
                    ..state
                };
                self.render_children(el, base_url, code_state, out)?;
                let region = out.get(start..).unwrap_or("");
                if region.trim().is_empty() {
                    // Whitespace-only code keeps its rendered text verbatim.
                    return Ok(());
                }
                let (prefix, core, _) = chomp_horizontal(region);
                if core.is_empty() {
                    return Ok(());
                }
                let core_start = start + prefix.len();
                let core_end = core_start + core.len();
                let code = inline_code(core);
                out.replace_range(core_start..core_end, &code);
            }
            "pre" => self.render_pre(el, base_url, state, out)?,
            "blockquote" => {
                self.render_children(el, base_url, state, out)?;
                let trimmed = out.get(start..).unwrap_or("").trim();
                if trimmed.is_empty() {
                    out.truncate(start);
                    return Ok(());
                }
                let quoted = blockquote(trimmed);
                out.truncate(start);
                if state.in_table_cell {
                    out.push_str(&quoted);
                } else {
                    out.push_str("\n\n");
                    out.push_str(&quoted);
                    out.push_str("\n\n");
                }
            }
            "a" => self.render_link(el, base_url, state, out)?,
            // markdownify keeps only the alt text inside headings and table cells.
            "img" if state.in_heading || state.in_table_cell => {
                let alt = el.attr("alt").unwrap_or("").chars();
                out.extend(alt.map(|c| if matches!(c, '\r' | '\n') { ' ' } else { c }));
            }
            "img" => out.push_str(&self.render_image(el, base_url)),
            "input" => out.push_str(render_input(el)),
            "ul" => self.render_list(el, false, base_url, state, out)?,
            "ol" => self.render_list(el, true, base_url, state, out)?,
            "li" => self.render_list_item(el, "*", base_url, state, out)?,
            "dl" => {
                self.render_children(el, base_url, state, out)?;
                wrap_trimmed_region(out, start, "\n\n", "\n\n");
            }
            "dt" => {
                self.render_children(el, base_url, state, out)?;
                wrap_trimmed_region(out, start, "", "\n");
            }
            "dd" => {
                self.render_children(el, base_url, state, out)?;
                wrap_trimmed_region(out, start, ":   ", "\n");
            }
            "table" => self.render_table(el, base_url, state, out)?,
            // Pass-through inline or structural tags (`span`, `body`, `html`, `sup`, `sub`, etc.).
            _ => self.render_children(el, base_url, state, out)?,
        }
        Ok(())
    }

    fn render_pre(
        &self,
        el: ElementRef<'_>,
        base_url: Option<&Url>,
        state: WalkState,
        out: &mut String,
    ) -> WalkResult {
        let pre_state = WalkState {
            in_pre: true,
            ..state
        };
        let start = out.len();
        self.render_children(el, base_url, pre_state, out)?;
        let raw = out.split_off(start);
        let normalized = if raw.contains('\r') {
            raw.replace("\r\n", "\n").replace('\r', "\n")
        } else {
            raw
        };
        let code = normalized.strip_prefix('\n').unwrap_or(&normalized);
        let code = code.strip_suffix('\n').unwrap_or(code);
        if code.is_empty() {
            return Ok(());
        }
        let fenced = code_fence(code, None);
        if state.in_table_cell {
            out.push_str(&fenced);
        } else {
            out.push_str("\n\n");
            out.push_str(&fenced);
            out.push_str("\n\n");
        }
        Ok(())
    }

    fn render_link(
        &self,
        el: ElementRef<'_>,
        base_url: Option<&Url>,
        state: WalkState,
        out: &mut String,
    ) -> WalkResult {
        let start = out.len();
        self.render_children(el, base_url, state, out)?;
        // Every early return below leaves the rendered link text unchanged.
        let region = out.get(start..).unwrap_or("");
        // Line breaks from the source or from block children stay outside the
        // brackets: a blank line inside them would stop it being a link.
        let padding = [' ', '\t', '\r', '\n'];
        let core = region.trim_matches(padding);
        if core.is_empty() {
            return Ok(());
        }
        let core_start = start + region.len() - region.trim_start_matches(padding).len();
        let core_end = core_start + core.len();

        let raw_href = el.attr("href").map(str::trim).unwrap_or("");
        if raw_href.is_empty() {
            return Ok(());
        }

        let resolved = resolve_url(raw_href, base_url);
        if !is_allowed_link_scheme(&resolved) || is_malformed_http_url(&resolved) {
            return Ok(());
        }

        let dest = encode_html_href(&resolved);
        if dest.is_empty() {
            return Ok(());
        }

        let title = el.attr("title").map(str::trim).filter(|t| !t.is_empty());

        // Emit `<url>` autolink when link text equals the destination URL with no title.
        if title.is_none()
            && !element_contains_img(el)
            && (dest.starts_with("http://") || dest.starts_with("https://"))
        {
            let raw_text: String = el.text().collect();
            if raw_text.trim() == dest || core.replace("\\_", "_") == dest {
                out.replace_range(core_start..core_end, &format!("<{dest}>"));
                return Ok(());
            }
        }

        // Write `](dest "title")` after the link text, then put back the trailing
        // spaces/tabs (usually none) that stay outside the brackets.
        let suffix = (out.len() > core_end).then(|| out.split_off(core_end));
        if let Some(Cow::Owned(escaped)) = out.get(core_start..).map(escape_link_text) {
            out.replace_range(core_start.., &escaped);
        }
        out.push_str("](");
        out.push_str(&dest);
        if let Some(t) = title {
            out.push_str(" \"");
            for ch in t.chars() {
                if matches!(ch, '\\' | '"') {
                    out.push('\\');
                }
                out.push(ch);
            }
            out.push('"');
        }
        out.push(')');
        if let Some(suffix) = suffix {
            out.push_str(&suffix);
        }
        out.insert(core_start, '[');
        Ok(())
    }

    fn render_image(&self, el: ElementRef<'_>, base_url: Option<&Url>) -> String {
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
            Cow::Borrowed(chosen)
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
        base_url: Option<&Url>,
        state: WalkState,
        out: &mut String,
    ) -> WalkResult {
        let next_state = state.descend()?;
        let mut counter = if ordered {
            el.attr("start")
                .and_then(|s| s.trim().parse::<usize>().ok())
                .unwrap_or(1)
        } else {
            1
        };
        let unordered_marker = match state.list_depth % 3 {
            0 => "*",
            1 => "+",
            _ => "-",
        };
        let wrap = state.list_depth == 0 && !state.in_table_cell;

        let start = out.len();
        if wrap {
            out.push_str("\n\n");
        }
        let mut has_lines = false;
        let mut ordered_marker = String::new();

        for child in el.children() {
            let Some(child_el) = ElementRef::wrap(child) else {
                continue;
            };
            let child_tag = child_el.value().name();
            let child_base = effective_base(child_el, base_url);
            // Lines are joined with `\n`; the separator is dropped if the line is empty.
            let separator_start = out.len();
            if has_lines {
                out.push('\n');
            }
            let line_start = out.len();
            let wrote_line = if child_tag == "li" {
                let marker = if ordered {
                    ordered_marker.clear();
                    let _ = write!(ordered_marker, "{counter}.");
                    counter = counter.saturating_add(1);
                    ordered_marker.as_str()
                } else {
                    unordered_marker
                };
                self.render_list_item(child_el, marker, child_base.as_deref(), next_state, out)?;
                out.len() > line_start
            } else if matches!(child_tag, "ul" | "ol") {
                let nested_state = WalkState {
                    list_depth: state.list_depth.saturating_add(1),
                    ..next_state
                };
                self.render_list(
                    child_el,
                    child_tag == "ol",
                    child_base.as_deref(),
                    nested_state,
                    out,
                )?;
                trim_region_matches(out, line_start, |c| c == '\n')
            } else if !is_stripped_tag(child_tag) {
                self.render_element(child_el, child_tag, child_base.as_deref(), next_state, out)?;
                trim_region_matches(out, line_start, char::is_whitespace)
            } else {
                false
            };
            if wrote_line {
                has_lines = true;
            } else {
                out.truncate(separator_start);
            }
        }

        if !has_lines {
            out.truncate(start);
        } else if wrap {
            out.push_str("\n\n");
        }
        Ok(())
    }

    fn render_list_item(
        &self,
        el: ElementRef<'_>,
        marker: &str,
        base_url: Option<&Url>,
        state: WalkState,
        out: &mut String,
    ) -> WalkResult {
        let next_state = state.descend()?;
        let (indent_cow, cont_cow): (Cow<'static, str>, Cow<'static, str>) = match state.list_depth
        {
            0 => (Cow::Borrowed(""), Cow::Borrowed("  ")),
            1 => (Cow::Borrowed("  "), Cow::Borrowed("    ")),
            2 => (Cow::Borrowed("    "), Cow::Borrowed("      ")),
            d => {
                let ind = "  ".repeat(d);
                let cont = format!("{ind}  ");
                (Cow::Owned(ind), Cow::Owned(cont))
            }
        };
        let item = ListItemFormat {
            marker,
            continuation_indent: &cont_cow,
            indent: &indent_cow,
        };
        let mut wrote_marker = false;
        // Start of the inline text collected since the last nested list.
        let mut inline_start = out.len();
        let mut prev_kind: Option<ChildKind> = None;

        for child in el.children() {
            let kind = classify_node(child.value());
            let ignorable = !state.in_pre
                && is_ignorable_whitespace(prev_kind, kind, || {
                    child.next_sibling().map(|next| classify_node(next.value()))
                });
            prev_kind = Some(kind);
            if ignorable {
                continue;
            }
            if let Some(child_el) = ElementRef::wrap(child) {
                let child_tag = child_el.value().name();
                let child_base = effective_base(child_el, base_url);
                if matches!(child_tag, "ul" | "ol") {
                    item.flush_text(out, inline_start, &mut wrote_marker);

                    let separator_start = out.len();
                    if wrote_marker {
                        out.push('\n');
                    } else {
                        out.push_str(item.indent);
                        out.push_str(item.marker);
                        out.push('\n');
                    }
                    let nested_start = out.len();
                    let nested_state = WalkState {
                        list_depth: state.list_depth.saturating_add(1),
                        ..next_state
                    };
                    self.render_list(
                        child_el,
                        child_tag == "ol",
                        child_base.as_deref(),
                        nested_state,
                        out,
                    )?;
                    if trim_region_matches(out, nested_start, |c| c == '\n') {
                        wrote_marker = true;
                    } else {
                        out.truncate(separator_start);
                    }
                    inline_start = out.len();
                    continue;
                }
                if is_stripped_tag(child_tag) {
                    continue;
                }
                let child_start = out.len();
                self.render_element(child_el, child_tag, child_base.as_deref(), next_state, out)?;
                collapse_boundary_spaces(out, inline_start, child_start);
            } else if let Node::Text(text) = child.value() {
                let child_start = out.len();
                push_text(out, text, next_state);
                collapse_boundary_spaces(out, inline_start, child_start);
            }
        }
        item.flush_text(out, inline_start, &mut wrote_marker);
        Ok(())
    }

    fn render_table(
        &self,
        el: ElementRef<'_>,
        base_url: Option<&Url>,
        state: WalkState,
        out: &mut String,
    ) -> WalkResult {
        let next_state = state.descend()?;
        let mut captions: Vec<String> = Vec::new();
        let mut rows: Vec<TableRow> = Vec::new();

        self.collect_table_children(
            el,
            false,
            base_url,
            next_state,
            &mut TableParts {
                captions: &mut captions,
                rows: &mut rows,
                scratch: out,
            },
        )?;

        let start = out.len();
        if !state.in_table_cell {
            out.push_str("\n\n");
        }
        let content_start = out.len();
        for cap in captions {
            if !cap.is_empty() {
                if out.len() > content_start {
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
                    format_table_bounded(&first.cells, &body, self.budget)
                }
                _ => {
                    let empty_header = vec![String::new(); width];
                    let body: Vec<&[String]> = rows.iter().map(|r| r.cells.as_slice()).collect();
                    format_table_bounded(&empty_header, &body, self.budget)
                }
            }
            .map_err(|_| WalkError::TableBudgetExceeded)?;
            let trimmed_table = table_md.trim_end_matches('\n');
            if !trimmed_table.is_empty() {
                if out.len() > content_start {
                    out.push_str("\n\n");
                }
                out.push_str(trimmed_table);
            }
        }

        if out.len() == content_start {
            out.truncate(start);
        } else if !state.in_table_cell {
            out.push_str("\n\n");
        }
        Ok(())
    }

    fn collect_table_children(
        &self,
        parent: ElementRef<'_>,
        in_thead: bool,
        base_url: Option<&Url>,
        state: WalkState,
        parts: &mut TableParts<'_>,
    ) -> WalkResult {
        let next_state = state.descend()?;
        for child in parent.children() {
            let Some(child_el) = ElementRef::wrap(child) else {
                continue;
            };
            let child_base = effective_base(child_el, base_url);
            match child_el.value().name() {
                "caption" => {
                    let start = parts.scratch.len();
                    self.render_children(
                        child_el,
                        child_base.as_deref(),
                        next_state,
                        parts.scratch,
                    )?;
                    let trimmed = parts.scratch.get(start..).unwrap_or("").trim();
                    if !trimmed.is_empty() {
                        parts.captions.push(trimmed.to_string());
                    }
                    parts.scratch.truncate(start);
                }
                "thead" => {
                    self.collect_table_children(
                        child_el,
                        true,
                        child_base.as_deref(),
                        next_state,
                        parts,
                    )?;
                }
                "tbody" | "tfoot" => {
                    self.collect_table_children(
                        child_el,
                        false,
                        child_base.as_deref(),
                        next_state,
                        parts,
                    )?;
                }
                "tr" => {
                    if let Some(row) = self.render_table_row(
                        child_el,
                        in_thead,
                        child_base.as_deref(),
                        next_state,
                        parts.scratch,
                    )? {
                        parts.rows.push(row);
                    }
                }
                _ => {}
            }
        }
        Ok(())
    }

    /// Render one `<tr>`. Cells are rendered at the end of `scratch`, which is
    /// restored to its original length before returning.
    fn render_table_row(
        &self,
        tr: ElementRef<'_>,
        in_thead: bool,
        base_url: Option<&Url>,
        state: WalkState,
        scratch: &mut String,
    ) -> std::result::Result<Option<TableRow>, WalkError> {
        let cell_state = WalkState {
            in_table_cell: true,
            ..state.descend()?
        };

        let mut cells: Vec<String> = Vec::new();
        let mut cell_count = 0usize;
        let mut all_th = true;
        let start = scratch.len();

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

            let cell_base = effective_base(cell_el, base_url);
            self.render_children(cell_el, cell_base.as_deref(), cell_state, scratch)?;
            let collapsed = collapse_cell_whitespace(scratch.get(start..).unwrap_or(""));
            scratch.truncate(start);
            let colspan = cell_el
                .attr("colspan")
                .and_then(|s| s.trim().parse::<usize>().ok())
                .unwrap_or(1)
                .clamp(1, MAX_TABLE_COLSPAN);
            // A few bytes of markup make up to 63 empty cells, so they count as padding.
            self.budget
                .charge(colspan - 1)
                .map_err(|_| WalkError::TableBudgetExceeded)?;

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

/// Resolve an element's `xml:base` against the inherited base URL, borrowing the
/// inherited value when the element does not override it.
fn effective_base<'b>(el: ElementRef<'_>, inherited: Option<&'b Url>) -> Option<Cow<'b, Url>> {
    if let Some(override_base) = el.attr("xml:base") {
        let trimmed = override_base.trim();
        if !trimmed.is_empty() {
            if let Some(parent) = inherited
                && let Ok(joined) = parent.join(trimmed)
            {
                return Some(Cow::Owned(joined));
            }
            if let Ok(abs) = Url::parse(trimmed) {
                return Some(Cow::Owned(abs));
            }
        }
    }
    inherited.map(Cow::Borrowed)
}

/// Captions and rows collected while walking a `<table>`, plus the shared output
/// buffer used as scratch space for rendering cells.
struct TableParts<'a> {
    captions: &'a mut Vec<String>,
    rows: &'a mut Vec<TableRow>,
    scratch: &'a mut String,
}

/// Marker and indentation for one rendered list item.
struct ListItemFormat<'a> {
    marker: &'a str,
    indent: &'a str,
    continuation_indent: &'a str,
}

impl ListItemFormat<'_> {
    /// Replace the inline text in `out[inline_start..]` with its formatted list lines:
    /// the first line of the item gets the marker, later lines the continuation indent.
    /// Whitespace-only text is removed.
    fn flush_text(&self, out: &mut String, inline_start: usize, wrote_marker: &mut bool) {
        let trimmed = out.get(inline_start..).unwrap_or("").trim();
        if trimmed.is_empty() {
            out.truncate(inline_start);
            return;
        }
        let normalized = normalize_output(trimmed);
        out.truncate(inline_start);
        for line in normalized.split('\n') {
            if !*wrote_marker {
                out.push_str(self.indent);
                out.push_str(self.marker);
                out.push(' ');
                out.push_str(line.trim_start());
                *wrote_marker = true;
            } else {
                out.push('\n');
                if !line.trim().is_empty() {
                    out.push_str(self.continuation_indent);
                    out.push_str(line);
                }
            }
        }
    }
}

/// Leave at most one blank line where a just-rendered child at `out[child_start..]`
/// meets the parent's region before it, as markdownify does.
///
/// The final output pass would do this too, but `<blockquote>` prefixes every line
/// before that, which keeps the extra lines. Blank lines inside a child are kept.
fn collapse_boundary_newlines(out: &mut String, region_start: usize, child_start: usize) {
    let (Some(before), Some(child)) = (out.get(region_start..child_start), out.get(child_start..))
    else {
        return;
    };
    let trailing = before.bytes().rev().take_while(|&b| b == b'\n').count();
    let leading = child.bytes().take_while(|&b| b == b'\n').count();
    let excess = (trailing + leading).saturating_sub(2).min(leading);
    if excess > 0 {
        out.drain(child_start..child_start + excess);
    }
}

/// Drop the leading spaces of a just-rendered child at `out[child_start..]` when the
/// parent's region (`out[region_start..child_start]`) already ends with a space.
fn collapse_boundary_spaces(out: &mut String, region_start: usize, child_start: usize) {
    if child_start <= region_start {
        return;
    }
    let bytes = out.as_bytes();
    if child_start
        .checked_sub(1)
        .and_then(|i| bytes.get(i))
        .is_none_or(|b| *b != b' ')
    {
        return;
    }
    let spaces = bytes
        .get(child_start..)
        .map_or(0, |rest| rest.iter().take_while(|b| **b == b' ').count());
    if spaces > 0 {
        out.drain(child_start..child_start + spaces);
    }
}

/// Trim `out[start..]` like [`str::trim`] and, unless it is blank, wrap it in
/// `prefix` and `suffix`. A blank region is removed.
fn wrap_trimmed_region(out: &mut String, start: usize, prefix: &str, suffix: &str) {
    let region = out.get(start..).unwrap_or("");
    let end_len = region.trim_end().len();
    if end_len == 0 {
        out.truncate(start);
        return;
    }
    let lead = end_len - region.get(..end_len).unwrap_or("").trim_start().len();
    out.truncate(start + end_len);
    // Child blocks usually already start with the wanted prefix (`\n\n`): keep it in place.
    if out.get(start..start + lead) != Some(prefix) {
        out.replace_range(start..start + lead, prefix);
    }
    out.push_str(suffix);
}

/// Trim characters matching `pat` from both ends of `out[start..]`.
/// Returns whether anything is left.
fn trim_region_matches(out: &mut String, start: usize, pat: fn(char) -> bool) -> bool {
    let region = out.get(start..).unwrap_or("");
    let end_len = region.trim_end_matches(pat).len();
    let lead = end_len
        - region
            .get(..end_len)
            .unwrap_or("")
            .trim_start_matches(pat)
            .len();
    out.truncate(start + end_len);
    if lead > 0 {
        out.drain(start..start + lead);
    }
    end_len > lead
}

/// Apply [`collapse_newlines_to_space`] to `out[start..]` in place.
fn collapse_newlines_in_region(out: &mut String, start: usize) {
    let region = out.get(start..).unwrap_or("");
    if !region.contains(['\r', '\n']) {
        return;
    }
    let collapsed = collapse_newlines_to_space(region);
    out.truncate(start);
    out.push_str(&collapsed);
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

/// Whether a child of kind `kind` is whitespace-only text next to a block (or at the
/// start or end of its parent), which `markdownify` drops. `prev` is the previous
/// sibling's kind; `next` classifies the next sibling and is only called when needed.
fn is_ignorable_whitespace(
    prev: Option<ChildKind>,
    kind: ChildKind,
    next: impl FnOnce() -> Option<ChildKind>,
) -> bool {
    if kind != ChildKind::WhitespaceText {
        return false;
    }
    prev.is_none_or(|k| k == ChildKind::BlockOrStripped)
        || next().is_none_or(|k| k == ChildKind::BlockOrStripped)
}

/// Whether `markdownify` keeps the text of a `tag` element that holds only whitespace,
/// as in `a<span> </span>b`. It drops blank links, code spans and quotes, and blocks.
fn keeps_blank_content(tag: &str) -> bool {
    !is_block_tag(tag) && !matches!(tag, "a" | "code" | "kbd" | "samp" | "q")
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

fn heading_wrapper(tag: &str, in_table_cell: bool) -> (&'static str, &'static str) {
    if in_table_cell {
        let prefix = match tag {
            "h1" => "# ",
            "h2" => "## ",
            "h3" => "### ",
            "h4" => "#### ",
            "h5" => "##### ",
            _ => "###### ",
        };
        (prefix, "")
    } else {
        let prefix = match tag {
            "h1" => "\n\n# ",
            "h2" => "\n\n## ",
            "h3" => "\n\n### ",
            "h4" => "\n\n#### ",
            "h5" => "\n\n##### ",
            _ => "\n\n###### ",
        };
        (prefix, "\n\n")
    }
}

/// Normalize HTML text nodes outside `<pre>`:
/// - Collapses runs of horizontal ASCII whitespace (`' '`, `'\t'`, `'\x0C'`) to `' '`.
/// - Preserves single line breaks (`\n`) while stripping leading indentation on the next line,
///   matching `markdownify`'s whitespace handling (so `<strike>J\nK</strike>` preserves `\n`).
/// - Escapes `*` and `_` outside `<code>`/`<pre>`.
///
/// Appends the result to `out`.
fn push_text(out: &mut String, text: &str, state: WalkState) {
    if state.in_pre {
        out.push_str(text);
        return;
    }

    let start = out.len();
    out.reserve(text.len());
    let bytes = text.as_bytes();
    let mut prev_space = false;
    let mut prev_newline = false;
    // Start of the current run of ordinary characters, copied with one `push_str`.
    // Every special character is ASCII, so run boundaries are char boundaries.
    let mut run_start = 0usize;
    let mut i = 0usize;

    while let Some(&b) = bytes.get(i) {
        if !matches!(b, b'\r' | b'\n' | b' ' | b'\t' | b'\x0C' | b'*' | b'_') {
            i += 1;
            continue;
        }
        if run_start < i {
            out.push_str(text.get(run_start..i).unwrap_or(""));
            prev_space = false;
            prev_newline = false;
        }
        i += 1;
        match b {
            b'\r' | b'\n' => {
                if b == b'\r' && bytes.get(i) == Some(&b'\n') {
                    i += 1;
                }
                while out.len() > start && out.ends_with(' ') {
                    let _ = out.pop();
                }
                if !prev_newline {
                    out.push('\n');
                    prev_newline = true;
                }
                prev_space = false;
            }
            b' ' | b'\t' | b'\x0C' => {
                if !prev_space && !prev_newline {
                    out.push(' ');
                    prev_space = true;
                }
            }
            _ => {
                // `*` or `_`.
                prev_space = false;
                prev_newline = false;
                if !state.in_code {
                    out.push('\\');
                }
                out.push(char::from(b));
            }
        }
        run_start = i;
    }
    if run_start < bytes.len() {
        out.push_str(text.get(run_start..).unwrap_or(""));
    }
}

fn render_input(el: ElementRef<'_>) -> &'static str {
    if el
        .attr("type")
        .is_some_and(|t| t.trim().eq_ignore_ascii_case("checkbox"))
    {
        if el.attr("checked").is_some() {
            "[x] "
        } else {
            "[ ] "
        }
    } else {
        ""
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

/// Wrap the rendered inline text in `out[start..]` with `open`/`close`, keeping leading
/// and trailing spaces/tabs outside the markers. Blank text is removed, or kept
/// verbatim when `keep_blank_verbatim` is set.
fn wrap_inline_chomp(
    out: &mut String,
    start: usize,
    open: &str,
    close: &str,
    keep_blank_verbatim: bool,
) {
    let inner = out.get(start..).unwrap_or("");
    if inner.trim().is_empty() {
        if !keep_blank_verbatim {
            out.truncate(start);
        }
        return;
    }
    let (prefix, core, _) = chomp_horizontal(inner);
    if core.is_empty() {
        return;
    }
    let core_start = start + prefix.len();
    let core_end = core_start + core.len();
    out.insert_str(core_end, close);
    out.insert_str(core_start, open);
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
    let text = text.trim();
    let mut out = String::with_capacity(text.len());
    // `text` starts and ends with non-whitespace, so every ASCII whitespace run is
    // interior and becomes one space, and `out` needs no second trim.
    for (idx, piece) in text
        .split(['\r', '\n', '\t', ' '])
        .filter(|piece| !piece.is_empty())
        .enumerate()
    {
        if idx > 0 {
            out.push(' ');
        }
        out.push_str(piece);
    }
    out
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
    let prefix_len = if raw
        .get(..8)
        .is_some_and(|p| p.eq_ignore_ascii_case("https://"))
    {
        8
    } else if raw
        .get(..7)
        .is_some_and(|p| p.eq_ignore_ascii_case("http://"))
    {
        7
    } else {
        return false;
    };
    // Check authority bracket balance (e.g. `http://[invalid`).
    let after = raw.get(prefix_len..).unwrap_or("");
    let authority = after.split(['/', '?', '#']).next().unwrap_or("");
    if authority.contains('[') || authority.contains(']') {
        return Url::parse(raw).is_err();
    }
    false
}

fn resolve_url<'a>(raw: &'a str, base_url: Option<&Url>) -> Cow<'a, str> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Cow::Borrowed("");
    }
    if let Some(parsed_base) = base_url
        && let Ok(joined) = parsed_base.join(trimmed)
    {
        return Cow::Owned(joined.into());
    }
    Cow::Borrowed(trimmed)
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
                for child in el.children().rev() {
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
    fn self_closing_raw_text_elements_do_not_swallow_the_document() {
        let opts = ConversionOptions::default();
        for tag in [
            "<title/>",
            "<script src=\"a.js\" />",
            "<SCRIPT type='a>b'/>",
            "<style/>",
            "<textarea/>",
            "<iframe/>",
            "<noscript/>",
        ] {
            let html = format!("<html><head>{tag}</head><body>{tag}<p>Body</p></body></html>");
            let res = convert_html_str(&html, &opts).unwrap();
            assert_eq!(res.markdown, "Body", "{tag}");
        }
    }

    #[test]
    fn self_closing_lookalikes_inside_text_are_left_alone() {
        let opts = ConversionOptions::default();
        for html in [
            "<script>var s = '<script/>'; hidden()</script><p>Body</p>",
            "<!-- <title/> --><p>Body</p>",
            "<div data-x=\"<style/>\"><p>Body</p></div>",
            // The slash belongs to the unquoted URL, so the element stays open.
            "<p>Body</p><script src=http://a.example/>hidden()</script>",
        ] {
            let res = convert_html_str(html, &opts).unwrap();
            assert_eq!(res.markdown, "Body", "{html}");
        }
    }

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
    fn keeps_line_breaks_outside_link_brackets() {
        let opts = ConversionOptions::default();
        for (html, expected) in [
            (
                "<p>See <a href=\"/a\">\n  the guide\n</a> now</p>",
                "See\n[the guide](/a)\n now",
            ),
            (
                "<a href=\"/card\">\n  <div>Card</div>\n</a>",
                "[Card](/card)",
            ),
            (
                "<a href=\"https://example.org\"><p>https://example.org</p></a>",
                "<https://example.org>",
            ),
        ] {
            let res = convert_html_str(html, &opts).unwrap();
            assert_eq!(res.markdown, expected, "{html}");
        }
    }

    #[test]
    fn writes_no_formatting_markup_inside_code_spans() {
        let opts = ConversionOptions::default();
        for (html, expected) in [
            ("<code><b>a</b> <em>b</em> <del>c</del></code>", "`a b c`"),
            ("<code>Vec&lt;<i>T</i>&gt;</code>", "`Vec<T>`"),
            ("<kbd><kbd>Ctrl</kbd>+<kbd>C</kbd></kbd>", "`Ctrl+C`"),
            ("<samp><strong><u>ok</u></strong></samp>", "`ok`"),
        ] {
            let res = convert_html_str(html, &opts).unwrap();
            assert_eq!(res.markdown, expected, "{html}");
        }
    }

    #[test]
    fn preserves_underline_and_strikethrough_edge_cases() {
        let opts = ConversionOptions::default();
        assert_eq!(
            convert_html_fragment("<p>First<u>\t</u>Last</p>", &opts).unwrap(),
            "First Last"
        );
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
