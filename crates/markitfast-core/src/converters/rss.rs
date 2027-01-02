//! RSS 2.0, RSS 1.0 (`rdf:RDF`), and Atom 1.0 feed converter matching MarkItDown's `RssConverter`.

use std::rc::Rc;

use quick_xml::NsReader;
use quick_xml::encoding::Decoder;
use quick_xml::events::{BytesStart, Event};
use quick_xml::name::ResolveResult;
use scraper::{ElementRef, Html, Node};

use super::decode_text;
use super::html::convert_html_fragment_with_base;
use crate::limits::TableBudget;
use crate::{
    ConversionContext, ConversionOptions, Converter, DocumentConverterResult, Error, Result,
    StreamInfo,
};

/// Maximum XML nesting depth allowed while streaming RSS/Atom feeds iteratively.
const MAX_FEED_DEPTH: u32 = 4096;
/// Maximum prefix bytes inspected when sniffing whether XML bytes are a feed.
const MAX_SNIFF_BYTES: usize = 64 * 1024;
/// Maximum XML events scanned during root-tag feed sniffing.
const MAX_SNIFF_EVENTS: usize = 128;

const ATOM_NAMESPACE: &[u8] = b"http://www.w3.org/2005/Atom";
const XHTML_NAMESPACE: &[u8] = b"http://www.w3.org/1999/xhtml";
const CONTENT_NAMESPACE: &[u8] = b"http://purl.org/rss/1.0/modules/content/";
const RSS1_NAMESPACE: &[u8] = b"http://purl.org/rss/1.0/";

/// RSS 2.0, RSS 1.0 (RDF), and Atom 1.0 converter matching MarkItDown's `RssConverter`.
pub struct RssConverter;

impl RssConverter {
    fn has_explicit_feed_hint(info: &StreamInfo) -> bool {
        matches!(info.extension.as_deref(), Some(".rss" | ".atom"))
            || info.mimetype_essence().is_some_and(|mime| {
                mime.starts_with("application/rss") || mime.starts_with("application/atom")
            })
    }

    fn has_xml_hint(info: &StreamInfo) -> bool {
        info.extension.as_deref() == Some(".xml")
            || info
                .mimetype_essence()
                .is_some_and(|mime| mime == "application/xml" || mime == "text/xml")
    }
}

impl Converter for RssConverter {
    fn accepts(&self, info: &StreamInfo) -> bool {
        Self::has_explicit_feed_hint(info) || Self::has_xml_hint(info)
    }

    fn accepts_bytes(&self, bytes: &[u8], info: &StreamInfo) -> bool {
        if !self.accepts(info) {
            return false;
        }
        if bytes.is_empty() {
            return Self::has_explicit_feed_hint(info);
        }
        is_feed_bytes(bytes, info)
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
    if text.trim().is_empty() {
        return Ok(DocumentConverterResult::new(""));
    }

    let feed = parse_feed(&text, info.url.as_deref())?;
    render_feed(&feed, options, budget)
}

/// Returns `true` if `bytes` looks like an RSS 2.0 (`<rss>`), RSS 1.0 (`<rdf:RDF>`),
/// or Atom 1.0 (`<feed>`) feed.
pub(crate) fn is_feed_bytes(bytes: &[u8], info: &StreamInfo) -> bool {
    if bytes.is_empty() {
        return false;
    }

    let prefix = bytes
        .get(..bytes.len().min(MAX_SNIFF_BYTES))
        .unwrap_or(bytes);
    let Ok(sample) = decode_text(prefix, info.charset.as_deref()) else {
        return false;
    };

    let mut reader = NsReader::from_str(&sample);
    reader.config_mut().trim_text(true);

    let mut root_kind: Option<FeedKind> = None;
    let mut root_ns: Option<Vec<u8>> = None;
    let mut is_rss_rdf_ns = false;

    for _ in 0..MAX_SNIFF_EVENTS {
        match reader.read_resolved_event() {
            Ok((ns, Event::Start(ref e))) | Ok((ns, Event::Empty(ref e))) => {
                let local = local_name_lower(e);
                let ns_bytes = resolve_ns_bytes(&ns);

                if root_kind.is_none() {
                    match local.as_str() {
                        "rss" => return true,
                        "feed" => {
                            if ns_bytes.is_some() && ns_bytes != Some(ATOM_NAMESPACE) {
                                return false;
                            }
                            if info.extension.as_deref() == Some(".atom") {
                                return true;
                            }
                            root_kind = Some(FeedKind::Atom);
                            root_ns = ns_bytes.map(<[u8]>::to_vec);
                        }
                        "rdf" => {
                            for attr in e.attributes().flatten() {
                                if attr.value.as_ref() == RSS1_NAMESPACE {
                                    is_rss_rdf_ns = true;
                                }
                            }
                            if is_rss_rdf_ns || info.extension.as_deref() == Some(".rss") {
                                return true;
                            }
                            root_kind = Some(FeedKind::Rdf);
                        }
                        _ => return false,
                    }
                } else {
                    match root_kind {
                        Some(FeedKind::Atom)
                            if local == "entry" && ns_bytes == root_ns.as_deref() =>
                        {
                            return true;
                        }
                        Some(FeedKind::Rdf) if local == "channel" || local == "item" => {
                            return true;
                        }
                        _ => {}
                    }
                }
            }
            Ok((_, Event::Eof)) | Err(_) => break,
            Ok(_) => {}
        }
    }

    matches!(root_kind, Some(FeedKind::Rdf) if is_rss_rdf_ns)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum FeedKind {
    Rss,
    Rdf,
    Atom,
}

#[derive(Debug, Clone)]
struct TextConstruct {
    value: String,
    kind: ContentKind,
    /// Shared, because one long `xml:base` can apply to every element of a feed.
    base_url: Option<Rc<str>>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ContentKind {
    PlainText,
    Html,
    Xhtml,
    Binary,
}

#[derive(Debug, Default)]
struct FeedItem {
    title: Option<TextConstruct>,
    date: Option<String>,
    summary: Option<TextConstruct>,
    content: Option<TextConstruct>,
}

#[derive(Debug)]
struct ParsedFeed {
    kind: FeedKind,
    title: Option<TextConstruct>,
    subtitle: Option<TextConstruct>,
    items: Vec<FeedItem>,
}

#[derive(Debug, Clone, Copy)]
enum CaptureTarget {
    FeedTitle,
    FeedSubtitle,
    ItemTitle,
    ItemDate,
    ItemSummary,
    ItemContent,
}

struct ActiveCapture {
    target: CaptureTarget,
    start_depth: u32,
    kind: ContentKind,
    base_url: Option<Rc<str>>,
    buf: String,
}

fn parse_feed(xml: &str, initial_url: Option<&str>) -> Result<ParsedFeed> {
    let mut reader = NsReader::from_str(xml);
    reader.config_mut().check_end_names = true;

    let mut depth: u32 = 0;
    let mut kind: Option<FeedKind> = None;
    let mut root_ns: Option<Vec<u8>> = None;
    let mut saw_channel = false;
    let mut in_channel = false;
    let mut feed_title: Option<TextConstruct> = None;
    let mut feed_subtitle: Option<TextConstruct> = None;
    let mut items: Vec<FeedItem> = Vec::new();
    let mut current_item: Option<FeedItem> = None;
    let mut ignored_subtree_depth: Option<u32> = None;
    let mut capture: Option<ActiveCapture> = None;

    // Stack of `(depth, resolved_base_url)` for nested `xml:base` inheritance.
    let mut base_stack: Vec<(u32, Rc<str>)> = Vec::new();
    if let Some(u) = initial_url.map(str::trim).filter(|u| !u.is_empty()) {
        base_stack.push((0, u.into()));
    }

    loop {
        let decoder = reader.decoder();
        match reader.read_resolved_event() {
            Ok((ns, Event::Start(ref e))) => {
                depth = depth.saturating_add(1);
                if depth > MAX_FEED_DEPTH {
                    return Err(Error::NestingDepthExceeded {
                        limit: MAX_FEED_DEPTH,
                    });
                }

                if let Some(xml_base) = get_attr_value(e, b"xml:base", decoder)
                    && let Some(url) =
                        resolve_xml_base(&xml_base, base_stack.last().map(|(_, u)| &**u))
                {
                    base_stack.push((depth, url.into()));
                }
                let current_base = base_stack.last().map(|(_, u)| Rc::clone(u));
                let ns_bytes = resolve_ns_bytes(&ns);
                let local = local_name_lower(e);

                if let Some(ref mut cap) = capture {
                    handle_capture_start(cap, e, ns_bytes, &local, decoder, false);
                    continue;
                }

                if ignored_subtree_depth.is_some() {
                    continue;
                }

                if depth == 1 {
                    match local.as_str() {
                        "rss" => {
                            kind = Some(FeedKind::Rss);
                            root_ns = ns_bytes.map(<[u8]>::to_vec);
                        }
                        "rdf" => {
                            kind = Some(FeedKind::Rdf);
                            root_ns = None;
                        }
                        "feed" => {
                            if ns_bytes.is_some() && ns_bytes != Some(ATOM_NAMESPACE) {
                                return Err(Error::Conversion(
                                    "unsupported Atom feed namespace".into(),
                                ));
                            }
                            kind = Some(FeedKind::Atom);
                            root_ns = ns_bytes.map(<[u8]>::to_vec);
                        }
                        _ => {
                            return Err(Error::Conversion(format!(
                                "unsupported RSS/Atom root element: <{local}>"
                            )));
                        }
                    }
                    continue;
                }

                match kind {
                    Some(FeedKind::Rss | FeedKind::Rdf) => {
                        let matches_feed_ns =
                            kind == Some(FeedKind::Rdf) || ns_bytes == root_ns.as_deref();
                        if local == "channel" && depth == 2 && matches_feed_ns {
                            saw_channel = true;
                            in_channel = true;
                        } else if local == "item"
                            && matches_feed_ns
                            && ((kind == Some(FeedKind::Rss) && in_channel && depth == 3)
                                || (kind == Some(FeedKind::Rdf) && depth == 2))
                        {
                            current_item = Some(FeedItem::default());
                        } else if current_item.is_some() {
                            let item_child_depth = if kind == Some(FeedKind::Rss) { 4 } else { 3 };
                            if depth == item_child_depth {
                                if local == "title" && matches_feed_ns {
                                    capture = Some(ActiveCapture {
                                        target: CaptureTarget::ItemTitle,
                                        start_depth: depth,
                                        kind: ContentKind::PlainText,
                                        base_url: current_base,
                                        buf: String::new(),
                                    });
                                } else if (local == "pubdate" && matches_feed_ns)
                                    || (kind == Some(FeedKind::Rdf) && local == "date")
                                {
                                    capture = Some(ActiveCapture {
                                        target: CaptureTarget::ItemDate,
                                        start_depth: depth,
                                        kind: ContentKind::PlainText,
                                        base_url: None,
                                        buf: String::new(),
                                    });
                                } else if local == "description" && matches_feed_ns {
                                    capture = Some(ActiveCapture {
                                        target: CaptureTarget::ItemSummary,
                                        start_depth: depth,
                                        kind: ContentKind::Html,
                                        base_url: current_base,
                                        buf: String::new(),
                                    });
                                } else if local == "encoded" && ns_bytes == Some(CONTENT_NAMESPACE)
                                {
                                    capture = Some(ActiveCapture {
                                        target: CaptureTarget::ItemContent,
                                        start_depth: depth,
                                        kind: ContentKind::Html,
                                        base_url: current_base,
                                        buf: String::new(),
                                    });
                                } else {
                                    ignored_subtree_depth = Some(depth);
                                }
                            }
                        } else if in_channel && depth == 3 {
                            if local == "title" && matches_feed_ns {
                                capture = Some(ActiveCapture {
                                    target: CaptureTarget::FeedTitle,
                                    start_depth: depth,
                                    kind: ContentKind::PlainText,
                                    base_url: current_base,
                                    buf: String::new(),
                                });
                            } else if local == "description" && matches_feed_ns {
                                capture = Some(ActiveCapture {
                                    target: CaptureTarget::FeedSubtitle,
                                    start_depth: depth,
                                    kind: ContentKind::PlainText,
                                    base_url: current_base,
                                    buf: String::new(),
                                });
                            } else {
                                ignored_subtree_depth = Some(depth);
                            }
                        }
                    }
                    Some(FeedKind::Atom) => {
                        let matches_atom_ns = ns_bytes == root_ns.as_deref();
                        if !matches_atom_ns {
                            ignored_subtree_depth = Some(depth);
                            continue;
                        }
                        if local == "entry" && depth == 2 {
                            current_item = Some(FeedItem::default());
                        } else if current_item.is_some() && depth == 3 {
                            match local.as_str() {
                                "title" => {
                                    capture = Some(ActiveCapture {
                                        target: CaptureTarget::ItemTitle,
                                        start_depth: depth,
                                        kind: atom_content_kind(e, false, decoder),
                                        base_url: current_base,
                                        buf: String::new(),
                                    });
                                }
                                "updated" => {
                                    capture = Some(ActiveCapture {
                                        target: CaptureTarget::ItemDate,
                                        start_depth: depth,
                                        kind: ContentKind::PlainText,
                                        base_url: None,
                                        buf: String::new(),
                                    });
                                }
                                "summary" => {
                                    capture = Some(ActiveCapture {
                                        target: CaptureTarget::ItemSummary,
                                        start_depth: depth,
                                        kind: atom_content_kind(e, false, decoder),
                                        base_url: current_base,
                                        buf: String::new(),
                                    });
                                }
                                "content" => {
                                    let content_kind = atom_content_kind(e, true, decoder);
                                    if content_kind != ContentKind::Binary {
                                        capture = Some(ActiveCapture {
                                            target: CaptureTarget::ItemContent,
                                            start_depth: depth,
                                            kind: content_kind,
                                            base_url: current_base,
                                            buf: String::new(),
                                        });
                                    } else {
                                        ignored_subtree_depth = Some(depth);
                                    }
                                }
                                _ => {
                                    ignored_subtree_depth = Some(depth);
                                }
                            }
                        } else if current_item.is_none() && depth == 2 {
                            match local.as_str() {
                                "title" => {
                                    capture = Some(ActiveCapture {
                                        target: CaptureTarget::FeedTitle,
                                        start_depth: depth,
                                        kind: atom_content_kind(e, false, decoder),
                                        base_url: current_base,
                                        buf: String::new(),
                                    });
                                }
                                "subtitle" => {
                                    capture = Some(ActiveCapture {
                                        target: CaptureTarget::FeedSubtitle,
                                        start_depth: depth,
                                        kind: atom_content_kind(e, false, decoder),
                                        base_url: current_base,
                                        buf: String::new(),
                                    });
                                }
                                _ => {
                                    ignored_subtree_depth = Some(depth);
                                }
                            }
                        }
                    }
                    None => {}
                }
            }
            Ok((ns, Event::Empty(ref e))) => {
                let ns_bytes = resolve_ns_bytes(&ns);
                let local = local_name_lower(e);
                if let Some(ref mut cap) = capture {
                    handle_capture_start(cap, e, ns_bytes, &local, decoder, true);
                } else if depth == 0 && local == "rss" {
                    kind = Some(FeedKind::Rss);
                } else if depth == 0 && local == "feed" {
                    kind = Some(FeedKind::Atom);
                } else if depth == 1 && local == "channel" && ns_bytes == root_ns.as_deref() {
                    // `<channel/>` is an empty channel, not a missing one.
                    saw_channel = true;
                }
            }
            Ok((_, ref event @ (Event::Text(_) | Event::GeneralRef(_)))) => {
                if let Some(ref mut cap) = capture {
                    let unescaped = super::xml_text(event);
                    let is_direct = depth == cap.start_depth;
                    match cap.kind {
                        ContentKind::PlainText => cap.buf.push_str(&unescaped),
                        ContentKind::Html if is_direct => cap.buf.push_str(&unescaped),
                        ContentKind::Html | ContentKind::Xhtml => {
                            push_html_escaped_text(&mut cap.buf, &unescaped);
                        }
                        ContentKind::Binary => {}
                    }
                }
            }
            Ok((_, Event::CData(ref c))) => {
                if let Some(ref mut cap) = capture {
                    let text = String::from_utf8_lossy(c.as_ref());
                    let is_direct = depth == cap.start_depth;
                    match cap.kind {
                        ContentKind::PlainText => cap.buf.push_str(&text),
                        ContentKind::Html if is_direct => cap.buf.push_str(&text),
                        ContentKind::Html | ContentKind::Xhtml => {
                            push_html_escaped_text(&mut cap.buf, &text);
                        }
                        ContentKind::Binary => {}
                    }
                }
            }
            Ok((ns, Event::End(ref e))) => {
                let closing_depth = depth;
                let Some(next_depth) = depth.checked_sub(1) else {
                    return Err(Error::Conversion(
                        "malformed RSS/Atom XML: unexpected closing tag".into(),
                    ));
                };
                depth = next_depth;

                if base_stack.last().is_some_and(|(d, _)| *d == closing_depth) {
                    let _ = base_stack.pop();
                }

                let ns_bytes = resolve_ns_bytes(&ns);
                let local = String::from_utf8_lossy(e.local_name().as_ref()).to_ascii_lowercase();

                if let Some(cap) = capture.as_mut() {
                    if cap.start_depth == closing_depth {
                        if let Some(done) = capture.take() {
                            commit_capture(
                                done,
                                &mut feed_title,
                                &mut feed_subtitle,
                                current_item.as_mut(),
                            );
                        }
                    } else {
                        handle_capture_end(cap, e.name().as_ref(), ns_bytes, &local);
                    }
                    continue;
                }

                if ignored_subtree_depth == Some(closing_depth) {
                    ignored_subtree_depth = None;
                    continue;
                }

                if matches!(kind, Some(FeedKind::Rss | FeedKind::Rdf)) {
                    if local == "channel" && closing_depth == 2 {
                        in_channel = false;
                    } else if local == "item"
                        && let Some(item) = current_item.take()
                    {
                        items.push(item);
                    }
                } else if kind == Some(FeedKind::Atom)
                    && local == "entry"
                    && closing_depth == 2
                    && let Some(item) = current_item.take()
                {
                    items.push(item);
                }
            }
            Ok((_, Event::Eof)) => break,
            Ok(_) => {}
            Err(err) => {
                return Err(Error::Conversion(format!("malformed RSS/Atom XML: {err}")));
            }
        }
    }

    if depth != 0 {
        return Err(Error::Conversion(
            "malformed RSS/Atom XML: unclosed element".into(),
        ));
    }

    let Some(feed_kind) = kind else {
        return Err(Error::Conversion(
            "malformed RSS/Atom XML: missing root element".into(),
        ));
    };

    if feed_kind == FeedKind::Rss && !saw_channel {
        return Err(Error::Conversion("no channel found in RSS feed".into()));
    }

    Ok(ParsedFeed {
        kind: feed_kind,
        title: feed_title,
        subtitle: feed_subtitle,
        items,
    })
}

fn handle_capture_start(
    cap: &mut ActiveCapture,
    e: &BytesStart<'_>,
    ns_bytes: Option<&[u8]>,
    local: &str,
    decoder: Decoder,
    self_closing: bool,
) {
    match cap.kind {
        ContentKind::PlainText => {
            if is_text_break_element(local) {
                cap.buf.push('\n');
            }
        }
        ContentKind::Html | ContentKind::Xhtml => {
            let tag_name = if ns_bytes == Some(XHTML_NAMESPACE) {
                local.to_string()
            } else {
                String::from_utf8_lossy(e.name().as_ref()).into_owned()
            };
            cap.buf.push('<');
            cap.buf.push_str(&tag_name);
            for attr in e.attributes().flatten() {
                let key = String::from_utf8_lossy(attr.key.as_ref());
                if key == "xmlns" || key.starts_with("xmlns:") {
                    continue;
                }
                let val = attr
                    .decoded_and_normalized_value(quick_xml::XmlVersion::Implicit1_0, decoder)
                    .map(|c| c.into_owned())
                    .unwrap_or_else(|_| String::from_utf8_lossy(attr.value.as_ref()).into_owned());
                cap.buf.push(' ');
                cap.buf.push_str(&key);
                cap.buf.push_str("=\"");
                push_html_escaped_attr(&mut cap.buf, &val);
                cap.buf.push('"');
            }
            if !self_closing {
                cap.buf.push('>');
            } else if is_void_element(&tag_name) {
                cap.buf.push_str("/>");
            } else {
                // HTML5 ignores the slash here, so the element would stay
                // open and wrap everything after it.
                cap.buf.push_str("></");
                cap.buf.push_str(&tag_name);
                cap.buf.push('>');
            }
        }
        ContentKind::Binary => {}
    }
}

/// HTML elements that never have content, so `<br/>` is already complete.
/// Writing `<br></br>` instead would produce two line breaks.
fn is_void_element(name: &str) -> bool {
    [
        "area", "base", "br", "col", "embed", "hr", "img", "input", "keygen", "link", "meta",
        "param", "source", "track", "wbr",
    ]
    .iter()
    .any(|void| name.eq_ignore_ascii_case(void))
}

fn handle_capture_end(
    cap: &mut ActiveCapture,
    raw_name: &[u8],
    ns_bytes: Option<&[u8]>,
    local: &str,
) {
    match cap.kind {
        ContentKind::PlainText => {
            if is_text_break_element(local) {
                cap.buf.push('\n');
            }
        }
        ContentKind::Html | ContentKind::Xhtml => {
            let tag_name = if ns_bytes == Some(XHTML_NAMESPACE) {
                local.to_string()
            } else {
                String::from_utf8_lossy(raw_name).into_owned()
            };
            cap.buf.push_str("</");
            cap.buf.push_str(&tag_name);
            cap.buf.push('>');
        }
        ContentKind::Binary => {}
    }
}

fn commit_capture(
    cap: ActiveCapture,
    feed_title: &mut Option<TextConstruct>,
    feed_subtitle: &mut Option<TextConstruct>,
    current_item: Option<&mut FeedItem>,
) {
    let construct = TextConstruct {
        value: cap.buf,
        kind: cap.kind,
        base_url: cap.base_url,
    };
    match cap.target {
        CaptureTarget::FeedTitle => {
            if feed_title.is_none() {
                *feed_title = Some(construct);
            }
        }
        CaptureTarget::FeedSubtitle => {
            if feed_subtitle.is_none() {
                *feed_subtitle = Some(construct);
            }
        }
        CaptureTarget::ItemTitle => {
            if let Some(item) = current_item
                && item.title.is_none()
            {
                item.title = Some(construct);
            }
        }
        CaptureTarget::ItemDate => {
            if let Some(item) = current_item {
                let flattened = flatten_whitespace(&construct.value);
                if item.date.is_none() && !flattened.is_empty() {
                    item.date = Some(flattened);
                }
            }
        }
        CaptureTarget::ItemSummary => {
            if let Some(item) = current_item
                && item.summary.is_none()
            {
                item.summary = Some(construct);
            }
        }
        CaptureTarget::ItemContent => {
            if let Some(item) = current_item
                && item.content.is_none()
            {
                item.content = Some(construct);
            }
        }
    }
}

fn render_feed(
    feed: &ParsedFeed,
    options: &ConversionOptions,
    budget: &TableBudget,
) -> Result<DocumentConverterResult> {
    let mut out = String::new();

    let result_title = feed
        .title
        .as_ref()
        .map(render_heading_text)
        .filter(|s| !s.is_empty());

    if let Some(ref title) = result_title {
        out.push_str("# ");
        out.push_str(title);
        out.push('\n');
    }

    if let Some(ref sub) = feed.subtitle {
        let sub_text = match feed.kind {
            // RSS channel description retains its original whitespace (matching MarkItDown).
            FeedKind::Rss | FeedKind::Rdf => sub.value.clone(),
            FeedKind::Atom => render_heading_text(sub),
        };
        if !sub_text.is_empty() {
            out.push_str(&sub_text);
            out.push('\n');
        }
    }

    let date_label = match feed.kind {
        FeedKind::Atom => "Updated on: ",
        FeedKind::Rss | FeedKind::Rdf => "Published on: ",
    };

    for item in &feed.items {
        let item_title = item
            .title
            .as_ref()
            .map(render_heading_text)
            .filter(|s| !s.is_empty());

        if let Some(ref t) = item_title {
            if !out.is_empty() {
                out.push('\n');
            }
            out.push_str("## ");
            out.push_str(t);
            out.push('\n');
        }

        if let Some(ref date) = item.date {
            // Without a title, the date would run into the previous item's body.
            if !out.is_empty() && !out.ends_with('\n') {
                out.push_str("\n\n");
            }
            out.push_str(date_label);
            out.push_str(date);
            out.push('\n');
        }

        let mut bodies: Vec<String> = Vec::new();
        if let Some(ref summary) = item.summary {
            let rendered = render_body(summary, options, budget)?;
            if !rendered.is_empty() {
                bodies.push(rendered);
            }
        }
        if let Some(ref content) = item.content {
            let rendered = render_body(content, options, budget)?;
            if !rendered.is_empty() {
                bodies.push(rendered);
            }
        }

        let body = bodies.join("\n\n");
        if !body.is_empty() {
            if !out.is_empty() && !out.ends_with('\n') {
                out.push_str("\n\n");
            }
            out.push_str(&body);
        }
    }

    Ok(DocumentConverterResult::with_title(out, result_title))
}

fn render_heading_text(tc: &TextConstruct) -> String {
    match tc.kind {
        ContentKind::Html | ContentKind::Xhtml => {
            let frag = Html::parse_fragment(&tc.value);
            let plain = extract_text_with_block_breaks(frag.root_element());
            flatten_lines(&plain)
        }
        ContentKind::PlainText | ContentKind::Binary => flatten_lines(&tc.value),
    }
}

fn render_body(
    tc: &TextConstruct,
    options: &ConversionOptions,
    budget: &TableBudget,
) -> Result<String> {
    match tc.kind {
        ContentKind::PlainText => Ok(dedent_atom_text(&tc.value)),
        ContentKind::Html | ContentKind::Xhtml => {
            convert_html_fragment_with_base(&tc.value, tc.base_url.as_deref(), options, budget)
        }
        ContentKind::Binary => Ok(String::new()),
    }
}

/// Iteratively extract plain text from an HTML fragment, inserting `\n` around block
/// elements while keeping inline elements concatenated (e.g. `co<b>op</b>erate` -> `cooperate`).
fn extract_text_with_block_breaks(root: ElementRef<'_>) -> String {
    enum Item<'a> {
        El(ElementRef<'a>),
        Text(&'a str),
        Break,
    }

    let mut out = String::new();
    let mut stack: Vec<Item<'_>> = vec![Item::El(root)];

    while let Some(item) = stack.pop() {
        match item {
            Item::Break => out.push('\n'),
            Item::Text(t) => out.push_str(t),
            Item::El(el) => {
                let tag = el.value().name();
                if matches!(tag, "script" | "style" | "noscript") {
                    continue;
                }
                let is_block = is_text_break_element(tag);
                if is_block {
                    out.push('\n');
                    stack.push(Item::Break);
                }
                let children: Vec<_> = el.children().collect();
                for child in children.into_iter().rev() {
                    match child.value() {
                        Node::Text(t) => stack.push(Item::Text(t.as_ref())),
                        Node::Element(_) => {
                            if let Some(child_el) = ElementRef::wrap(child) {
                                stack.push(Item::El(child_el));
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

fn atom_content_kind(e: &BytesStart<'_>, allow_media_types: bool, decoder: Decoder) -> ContentKind {
    // External `<content src="...">` elements carry no inline body.
    if allow_media_types && get_attr_value(e, b"src", decoder).is_some() {
        return ContentKind::Binary;
    }

    let Some(raw_type) = get_attr_value(e, b"type", decoder) else {
        return ContentKind::PlainText;
    };
    let lower = raw_type.trim().to_ascii_lowercase();
    if lower.is_empty() || lower == "text" {
        return ContentKind::PlainText;
    }
    if lower == "html" {
        return ContentKind::Html;
    }
    if lower == "xhtml" {
        return ContentKind::Xhtml;
    }
    if !allow_media_types {
        return ContentKind::PlainText;
    }

    let media_type = lower.split(';').next().unwrap_or("").trim();
    if media_type == "text/html" {
        ContentKind::Html
    } else if media_type.ends_with("+xml") || media_type.ends_with("/xml") {
        ContentKind::Xhtml
    } else if media_type.starts_with("text/") {
        ContentKind::PlainText
    } else {
        ContentKind::Binary
    }
}

fn is_text_break_element(local: &str) -> bool {
    matches!(
        local,
        "address"
            | "article"
            | "aside"
            | "blockquote"
            | "br"
            | "dd"
            | "div"
            | "dl"
            | "dt"
            | "figcaption"
            | "figure"
            | "footer"
            | "h1"
            | "h2"
            | "h3"
            | "h4"
            | "h5"
            | "h6"
            | "header"
            | "hr"
            | "li"
            | "main"
            | "nav"
            | "ol"
            | "p"
            | "pre"
            | "section"
            | "table"
            | "td"
            | "th"
            | "tr"
            | "ul"
    )
}

fn resolve_ns_bytes<'a>(ns: &'a ResolveResult<'a>) -> Option<&'a [u8]> {
    match ns {
        ResolveResult::Bound(b) => Some(b.as_ref()),
        ResolveResult::Unbound | ResolveResult::Unknown(_) => None,
    }
}

fn local_name_lower(e: &BytesStart<'_>) -> String {
    String::from_utf8_lossy(e.local_name().as_ref()).to_ascii_lowercase()
}

fn get_attr_value(e: &BytesStart<'_>, key: &[u8], decoder: Decoder) -> Option<String> {
    for attr in e.attributes().flatten() {
        if attr.key.as_ref().eq_ignore_ascii_case(key) {
            if let Ok(unescaped) =
                attr.decoded_and_normalized_value(quick_xml::XmlVersion::Implicit1_0, decoder)
            {
                return Some(unescaped.into_owned());
            }
            return Some(String::from_utf8_lossy(attr.value.as_ref()).into_owned());
        }
    }
    None
}

fn resolve_xml_base(xml_base: &str, current: Option<&str>) -> Option<String> {
    let trimmed = xml_base.trim();
    if trimmed.is_empty() {
        // Empty xml:base inherits the parent base rather than clearing it.
        return None;
    }
    if let Ok(abs) = url::Url::parse(trimmed) {
        return Some(abs.into());
    }
    if let Some(parent) = current
        && let Ok(base) = url::Url::parse(parent)
        && let Ok(joined) = base.join(trimmed)
    {
        return Some(joined.into());
    }
    Some(trimmed.to_string())
}

fn push_html_escaped_text(buf: &mut String, text: &str) {
    for ch in text.chars() {
        match ch {
            '&' => buf.push_str("&amp;"),
            '<' => buf.push_str("&lt;"),
            '>' => buf.push_str("&gt;"),
            other => buf.push(other),
        }
    }
}

fn push_html_escaped_attr(buf: &mut String, text: &str) {
    for ch in text.chars() {
        match ch {
            '&' => buf.push_str("&amp;"),
            '<' => buf.push_str("&lt;"),
            '>' => buf.push_str("&gt;"),
            '"' => buf.push_str("&quot;"),
            other => buf.push(other),
        }
    }
}

fn flatten_whitespace(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn flatten_lines(text: &str) -> String {
    text.lines()
        .map(str::trim)
        .filter(|part| !part.is_empty())
        .collect::<Vec<_>>()
        .join(" ")
}

/// Dedent Atom plain-text content matching MarkItDown's `_get_atom_content`:
/// excludes the first line from common-indent calculation so inline opening lines
/// do not prevent dedenting subsequent indented lines.
fn dedent_atom_text(text: &str) -> String {
    let normalized = text.replace("\r\n", "\n").replace('\r', "\n");
    let lines: Vec<&str> = normalized.split('\n').collect();
    if lines.len() <= 1 {
        return normalized.trim().to_string();
    }

    let rest = lines.get(1..).unwrap_or(&[]);
    let min_indent = rest
        .iter()
        .filter(|line| !line.trim().is_empty())
        .map(|line| line.len() - line.trim_start_matches([' ', '\t']).len())
        .min()
        .unwrap_or(0);

    let mut out = String::with_capacity(normalized.len());
    if let Some(first) = lines.first() {
        out.push_str(first);
    }
    for line in rest {
        out.push('\n');
        if !line.trim().is_empty() {
            out.push_str(line.get(min_indent..).unwrap_or(line));
        }
    }
    out.trim().to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn self_closing_channel_is_an_empty_feed() {
        let info = StreamInfo::with_extension("rss");
        let options = ConversionOptions::default();
        let out = RssConverter
            .convert(br#"<rss version="2.0"><channel/></rss>"#, &info, &options)
            .unwrap();
        assert_eq!(out.markdown, "");

        // A `channel` that is not a direct child of `rss` still does not count.
        assert!(
            RssConverter
                .convert(b"<rss><x><channel/></x></rss>", &info, &options)
                .is_err()
        );
    }

    #[test]
    fn sniffs_rss_atom_and_rdf_but_declines_generic_xml() {
        let info = StreamInfo::with_extension("xml");
        assert!(RssConverter.accepts_bytes(
            b"<?xml version=\"1.0\"?><rss version=\"2.0\"><channel/></rss>",
            &info
        ));
        assert!(RssConverter.accepts_bytes(
            b"<?xml version=\"1.0\"?><feed xmlns=\"http://www.w3.org/2005/Atom\"><entry/></feed>",
            &info
        ));
        assert!(RssConverter.accepts_bytes(
            b"<?xml version=\"1.0\"?><rdf:RDF xmlns:rdf=\"http://www.w3.org/1999/02/22-rdf-syntax-ns#\" xmlns=\"http://purl.org/rss/1.0/\"><channel/><item/></rdf:RDF>",
            &info
        ));
        assert!(
            !RssConverter
                .accepts_bytes(b"<?xml version=\"1.0\"?><catalog><book/></catalog>", &info)
        );
    }

    #[test]
    fn converts_prefixed_atom_and_nested_xhtml_xml_base() {
        let atom = br#"<a:feed xmlns:a="http://www.w3.org/2005/Atom"
            xmlns:x="http://www.w3.org/1999/xhtml" xml:base="https://example.com/root/">
          <a:title>Feed</a:title>
          <a:entry xml:base="entries/">
            <a:title>Entry</a:title>
            <a:content type="xhtml" xml:base="../articles/">
              <x:div xml:base="chapter/">
                <x:p xml:base="../appendix/">
                  <x:a xml:base="../../assets/" href="story">Story</x:a>
                  <x:a href="sibling">Sibling</x:a>
                </x:p>
                <x:a href="after">After</x:a>
                <x:img src="" data-src="../lazy.png" alt="Lazy"/>
              </x:div>
            </a:content>
          </a:entry>
        </a:feed>"#;
        let res = RssConverter
            .convert(
                atom,
                &StreamInfo::with_extension("atom"),
                &ConversionOptions::default(),
            )
            .unwrap();
        assert_eq!(res.title.as_deref(), Some("Feed"));
        assert!(
            res.markdown
                .contains("[Story](https://example.com/root/assets/story)")
        );
        assert!(
            res.markdown
                .contains("[Sibling](https://example.com/root/articles/appendix/sibling)")
        );
        assert!(
            res.markdown
                .contains("[After](https://example.com/root/articles/chapter/after)")
        );
        assert!(
            res.markdown
                .contains("![Lazy](https://example.com/root/articles/lazy.png)")
        );
    }

    #[test]
    fn self_closing_xhtml_elements_do_not_wrap_the_following_text() {
        let atom = br#"<feed xmlns="http://www.w3.org/2005/Atom"><entry>
            <content type="xhtml"><div xmlns="http://www.w3.org/1999/xhtml">
              <p><i class="icon"/>Icon text</p>
              <p><a href="https://example.com/x"/>Plain<br/>next</p>
            </div></content>
          </entry></feed>"#;
        let res = RssConverter
            .convert(
                atom,
                &StreamInfo::with_extension("atom"),
                &ConversionOptions::default(),
            )
            .unwrap();
        assert!(res.markdown.contains("Icon text"), "{}", res.markdown);
        assert!(res.markdown.contains("Plain"), "{}", res.markdown);
        assert!(!res.markdown.contains('*'), "{}", res.markdown);
        assert!(!res.markdown.contains("]("), "{}", res.markdown);
    }

    #[test]
    fn handles_deeply_nested_rss_body_and_titles_without_stack_overflow() {
        let open_b = "<b>".repeat(500);
        let close_b = "</b>".repeat(500);
        let open_div = "<div>".repeat(500);
        let close_div = "</div>".repeat(500);
        let deep_body = format!(
            "<rss><channel><title>{open_b}Deep title{close_b}</title>\
             <item><title>Item</title>\
             <description><![CDATA[{open_div}Deep <b>body</b>.{close_div}]]></description>\
             </item></channel></rss>",
        );

        let fallback = RssConverter
            .convert(
                deep_body.as_bytes(),
                &StreamInfo::with_extension("rss"),
                &ConversionOptions::default(),
            )
            .unwrap();
        assert_eq!(fallback.title.as_deref(), Some("Deep title"));
        assert!(fallback.markdown.contains("Deep"));
        assert!(fallback.markdown.contains("body"));
        assert!(!fallback.markdown.contains("<div>"));

        let strict_opts = ConversionOptions {
            strict: true,
            ..Default::default()
        };
        let err = RssConverter
            .convert(
                deep_body.as_bytes(),
                &StreamInfo::with_extension("rss"),
                &strict_opts,
            )
            .unwrap_err();
        assert!(matches!(err, Error::NestingDepthExceeded { .. }));
    }

    #[test]
    fn elements_share_their_inherited_xml_base() {
        let xml = r#"<rss xml:base="https://example.com/a/"><channel>
            <item><description>one</description></item>
            <item><description>two</description></item>
            <item xml:base="b/"><description>three</description></item>
        </channel></rss>"#;
        let feed = parse_feed(xml, None).unwrap();
        let bases: Vec<Rc<str>> = feed
            .items
            .into_iter()
            .map(|item| item.summary.unwrap().base_url.unwrap())
            .collect();
        let [one, two, three] = bases.as_slice() else {
            panic!("expected three items");
        };
        // A copy per element would make a long base quadratic in the feed size.
        assert!(Rc::ptr_eq(one, two));
        assert_eq!(&**three, "https://example.com/a/b/");
    }

    #[test]
    fn rejects_malformed_rss_xml() {
        let err = RssConverter
            .convert(
                b"<rss><channel><title>Broken",
                &StreamInfo::with_extension("rss"),
                &ConversionOptions::default(),
            )
            .unwrap_err();
        assert!(matches!(err, Error::Conversion(_)));
    }
}
