//! Wikipedia HTML converter matching MarkItDown's `WikipediaConverter`.

use scraper::{Html, Selector};

use super::decode_text;
use super::html::{convert_element_ref, convert_html_str_bounded, extract_title};
use crate::limits::TableBudget;
use crate::{
    ConversionContext, ConversionOptions, Converter, DocumentConverterResult, Result, StreamInfo,
};

/// Wikipedia HTML converter matching MarkItDown's `WikipediaConverter`.
///
/// Matches HTML inputs whose [`StreamInfo::url`] points to a Wikipedia host
/// (`https?://<lang>[.m].wikipedia.org/...`), extracts the main article heading and
/// `#mw-content-text` body (omitting navigation sidebars), and reuses [`super::html`]
/// for Markdown rendering.
pub struct WikipediaConverter;

impl Converter for WikipediaConverter {
    fn accepts(&self, info: &StreamInfo) -> bool {
        let is_html = matches!(info.extension.as_deref(), Some(".html" | ".htm" | ".xhtml"))
            || info.mimetype_essence().is_some_and(|mime| {
                matches!(
                    mime,
                    "text/html" | "application/xhtml" | "application/xhtml+xml"
                )
            });
        is_html && info.url.as_deref().is_some_and(is_wikipedia_url)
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

    let doc = Html::parse_document(&text);
    let content_selector = Selector::parse("#mw-content-text").ok();
    let Some(content_el) = content_selector
        .as_ref()
        .and_then(|sel| doc.select(sel).next())
    else {
        return convert_html_str_bounded(&text, options, budget);
    };

    let main_title = extract_wikipedia_title(&doc);
    let body = convert_element_ref(content_el, None, options, budget)?;

    let markdown = match main_title.as_deref() {
        Some(title) if body.is_empty() => format!("# {title}"),
        Some(title) => format!("# {title}\n\n{body}"),
        None => body,
    };

    Ok(DocumentConverterResult::with_title(markdown, main_title))
}

/// Returns `true` when `raw_url` matches `^https?://[a-zA-Z]{2,3}(\.m)?\.wikipedia\.org/`.
pub(crate) fn is_wikipedia_url(raw_url: &str) -> bool {
    let Ok(parsed) = url::Url::parse(raw_url.trim()) else {
        return false;
    };
    if !matches!(parsed.scheme(), "http" | "https") {
        return false;
    }
    let Some(host) = parsed.host_str() else {
        return false;
    };
    let lower = host.to_ascii_lowercase();
    let Some(prefix) = lower.strip_suffix(".wikipedia.org") else {
        return false;
    };
    let lang = prefix.strip_suffix(".m").unwrap_or(prefix);
    (2..=3).contains(&lang.len()) && lang.bytes().all(|b| b.is_ascii_alphabetic())
}

fn extract_wikipedia_title(doc: &Html) -> Option<String> {
    for selector_str in ["span.mw-page-title-main", "h1#firstHeading"] {
        if let Ok(sel) = Selector::parse(selector_str)
            && let Some(el) = doc.select(&sel).next()
        {
            let text: String = el.text().collect();
            let trimmed = text.trim();
            if !trimmed.is_empty() {
                return Some(trimmed.to_string());
            }
        }
    }
    extract_title(doc)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recognizes_standard_and_mobile_wikipedia_urls() {
        assert!(is_wikipedia_url("https://en.wikipedia.org/wiki/Rust"));
        assert!(is_wikipedia_url("http://fr.m.wikipedia.org/wiki/Rust"));
        assert!(is_wikipedia_url("https://ceb.wikipedia.org/wiki/Test"));
        assert!(!is_wikipedia_url("https://example.org/wiki/Rust"));
        assert!(!is_wikipedia_url("https://wikipedia.org/wiki/Rust"));
        assert!(!is_wikipedia_url("https://toolong.wikipedia.org/wiki/Rust"));
        assert!(!is_wikipedia_url("ftp://en.wikipedia.org/wiki/Rust"));
    }

    #[test]
    fn extracts_main_title_and_content_without_sidebar() {
        let html = br#"<!DOCTYPE html>
<html><head><title>Rust - Wikipedia</title></head>
<body>
  <nav id="mw-panel">Sidebar noise</nav>
  <h1 id="firstHeading"><span class="mw-page-title-main">Rust</span></h1>
  <div id="mw-content-text"><p>Systems language.</p></div>
</body></html>"#;
        let mut info = StreamInfo::with_url("https://en.wikipedia.org/wiki/Rust");
        info.extension = Some(".html".into());
        assert!(WikipediaConverter.accepts(&info));

        let res = WikipediaConverter
            .convert(html, &info, &ConversionOptions::default())
            .unwrap();
        assert_eq!(res.title.as_deref(), Some("Rust"));
        assert_eq!(res.markdown, "# Rust\n\nSystems language.");
        assert!(!res.markdown.contains("Sidebar noise"));
    }

    #[test]
    fn falls_back_to_full_html_when_content_div_missing() {
        let html =
            b"<html><head><title>Foo - Wikipedia</title></head><body><p>Hi</p></body></html>";
        let mut info = StreamInfo::with_url("https://en.wikipedia.org/wiki/Foo");
        info.extension = Some(".html".into());
        let res = WikipediaConverter
            .convert(html, &info, &ConversionOptions::default())
            .unwrap();
        assert_eq!(res.title.as_deref(), Some("Foo - Wikipedia"));
        assert_eq!(res.markdown, "Hi");
    }
}
