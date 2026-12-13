//! Web and cloud service converters matching Microsoft MarkItDown `v0.1.10`.
//!
//! Includes:
//! - [`BingSerpConverter`]: parses Bing organic search result HTML pages offline and
//!   decodes Base64URL `u=` redirect links.
//! - [`YouTubeConverter`]: extracts YouTube page metadata (`<title>`, `<meta>`,
//!   `ytInitialData`, `ytInitialPlayerResponse`) offline, with an optional
//!   [`YouTubeTranscriptFetcher`] hook (and `ureq`-backed caption XML fetcher behind
//!   `feature = "llm"`) plus clean HTML fallback.
//! - [`DocumentIntelligenceConverter`]: optional Azure Document Intelligence converter
//!   supporting REST analysis behind `feature = "llm"` and custom
//!   [`DocumentIntelligenceClient`] injection, while never intercepting local files when
//!   unconfigured.
//! - [`ContentUnderstandingConverter`]: optional Azure Content Understanding converter
//!   supporting modality-aware analyzer routing, MIME alias canonicalization, and YAML
//!   front-matter formatting, while never intercepting local files when unconfigured.

use std::collections::{BTreeMap, HashMap};
use std::fmt;
use std::fmt::Write as _;
use std::sync::Arc;
use std::time::Duration;

use base64::Engine as _;
use quick_xml::Reader as XmlReader;
use quick_xml::events::Event as XmlEvent;
use scraper::{ElementRef, Html, Node, Selector};

use super::decode_text;
use crate::markdown;
use crate::{
    ConversionOptions, Converter, DocumentConverterResult, Error, PRIORITY_SPECIFIC_FILE_FORMAT,
    Result, StreamInfo,
};

/// Maximum HTML DOM recursion depth when converting SERP snippets or YouTube HTML fallbacks.
const MAX_HTML_DEPTH: usize = 128;

/// Maximum JSON recursion depth when searching `ytInitialData` for descriptions.
const MAX_JSON_SEARCH_DEPTH: usize = 64;

/// Maximum XML events scanned when parsing YouTube timedtext caption XML.
const MAX_CAPTION_XML_EVENTS: usize = 65_536;

/// Upper bound on HTTP responses fetched by service clients.
#[cfg(feature = "llm")]
const MAX_SERVICE_HTTP_BYTES: usize = 16 * 1024 * 1024;

/// Default Azure Document Intelligence REST API version.
pub const DEFAULT_DOCINTEL_API_VERSION: &str = "2024-11-30";

/// Default Azure Document Intelligence model ID matching MarkItDown.
pub const DEFAULT_DOCINTEL_MODEL_ID: &str = "prebuilt-layout";

/// Default Azure Content Understanding REST API version.
pub const DEFAULT_CU_API_VERSION: &str = "2025-11-01";

// ---------------------------------------------------------------------------
// Bing SERP Converter
// ---------------------------------------------------------------------------

/// Converter for Bing search engine results pages (`https://www.bing.com/search?...`).
///
/// Works 100% offline on the provided HTML bytes, decoding Bing's Base64URL `u=`
/// click-redirect links and formatting organic `.b_algo` results as Markdown matching
/// Microsoft MarkItDown's `BingSerpConverter`.
#[derive(Debug, Default, Clone, Copy)]
pub struct BingSerpConverter;

impl BingSerpConverter {
    /// Create a new [`BingSerpConverter`].
    pub fn new() -> Self {
        Self
    }
}

impl Converter for BingSerpConverter {
    fn accepts(&self, info: &StreamInfo) -> bool {
        let Some(raw_url) = info.url.as_deref() else {
            return false;
        };
        if !is_bing_search_url(raw_url) {
            return false;
        }
        is_html_stream(info)
    }

    fn priority(&self) -> f64 {
        PRIORITY_SPECIFIC_FILE_FORMAT
    }

    fn convert(
        &self,
        bytes: &[u8],
        info: &StreamInfo,
        options: &ConversionOptions,
    ) -> Result<DocumentConverterResult> {
        let raw_url = info
            .url
            .as_deref()
            .filter(|u| is_bing_search_url(u))
            .ok_or_else(|| {
                Error::Conversion("bing serp conversion requires a bing search url".into())
            })?;
        let query = extract_query_param(raw_url, "q").unwrap_or_default();
        let html_str = decode_text(bytes, info.charset.as_deref())?;
        let document = Html::parse_document(&html_str);
        let title = extract_html_title(&document);

        let Ok(algo_sel) = Selector::parse(".b_algo") else {
            return Err(Error::Conversion("invalid internal css selector".into()));
        };

        let mut results: Vec<String> = Vec::new();
        for elem in document.select(&algo_sel) {
            let mut rendered = String::new();
            let mut render_ctx = HtmlRenderCtx {
                keep_data_uris: options.keep_data_uris,
                decode_bing_redirects: true,
                in_pre: false,
                list_depth: 0,
            };
            render_element(elem, &mut rendered, &mut render_ctx, 0);

            let collapsed = rendered
                .split('\n')
                .map(str::trim)
                .filter(|line| !line.is_empty())
                .collect::<Vec<_>>()
                .join("\n");
            if !collapsed.is_empty() {
                results.push(collapsed);
            }
        }

        let mut out = format!("## A Bing search for '{query}' found the following results:\n\n");
        out.push_str(&results.join("\n\n"));

        Ok(DocumentConverterResult::with_title(out, title))
    }
}

/// Check whether `raw_url` is a Bing SERP URL (`https://www.bing.com/search?...q=...`).
pub fn is_bing_search_url(raw_url: &str) -> bool {
    let Ok(parsed) = url::Url::parse(raw_url.trim()) else {
        return false;
    };
    parsed.scheme() == "https"
        && parsed
            .host_str()
            .is_some_and(|h| h.eq_ignore_ascii_case("www.bing.com"))
        && parsed.path() == "/search"
        && parsed.query_pairs().any(|(k, _)| k == "q")
}

/// Decode a Bing click-redirect URL (`https://www.bing.com/ck/a?...&u=a1<base64url>`)
/// back to its target destination URL, returning the original `href` if not a redirect
/// or if decoding fails.
pub fn decode_bing_redirect_url(href: &str) -> String {
    let Ok(parsed) = url::Url::parse(href) else {
        return href.to_string();
    };
    let Some((_, u_val)) = parsed.query_pairs().find(|(k, _)| k == "u") else {
        return href.to_string();
    };
    let Some(stripped) = u_val.get(2..) else {
        return href.to_string();
    };
    let trimmed = stripped.trim().trim_end_matches('=');
    if trimmed.is_empty() {
        return href.to_string();
    }
    let decoded = base64::engine::general_purpose::URL_SAFE_NO_PAD
        .decode(trimmed)
        .or_else(|_| base64::engine::general_purpose::STANDARD_NO_PAD.decode(trimmed));
    match decoded {
        Ok(bytes) => match String::from_utf8(bytes) {
            Ok(url_str) if !url_str.trim().is_empty() => url_str,
            _ => href.to_string(),
        },
        Err(_) => href.to_string(),
    }
}

// ---------------------------------------------------------------------------
// YouTube Converter
// ---------------------------------------------------------------------------

/// Caption track entry discovered inside YouTube's `ytInitialPlayerResponse`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct YouTubeCaptionTrack {
    /// BCP-47 language code (e.g. `"en"`, `"fr"`).
    pub language_code: String,
    /// Timedtext XML endpoint URL for this caption track.
    pub base_url: String,
    /// Optional human-readable track label.
    pub name: Option<String>,
}

/// Extension hook for fetching YouTube video transcripts.
///
/// [`YouTubeConverter::new`] does not attach a fetcher and performs zero network
/// calls. Attach `HttpYouTubeTranscriptFetcher` (behind `feature = "llm"`) or a
/// custom implementation via [`YouTubeConverter::with_transcript_fetcher`].
pub trait YouTubeTranscriptFetcher: Send + Sync {
    /// Fetch transcript text for `video_id`, optionally using discovered `caption_tracks`
    /// and a preferred `language` hint.
    ///
    /// # Errors
    ///
    /// Returns [`Error`] if fetching or parsing the transcript fails.
    fn fetch_transcript(
        &self,
        video_id: &str,
        caption_tracks: &[YouTubeCaptionTrack],
        language: Option<&str>,
    ) -> Result<Option<String>>;
}

/// HTTP-backed YouTube caption XML fetcher enabled behind `feature = "llm"`.
///
/// Only fetches HTTPS caption track URLs hosted on `youtube.com` / `*.youtube.com`
/// extracted from `ytInitialPlayerResponse`.
#[cfg(feature = "llm")]
#[derive(Debug, Clone)]
pub struct HttpYouTubeTranscriptFetcher {
    timeout: Option<Duration>,
}

#[cfg(feature = "llm")]
impl Default for HttpYouTubeTranscriptFetcher {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(feature = "llm")]
impl HttpYouTubeTranscriptFetcher {
    /// Create a fetcher with a default 30-second HTTP timeout.
    pub fn new() -> Self {
        Self {
            timeout: Some(Duration::from_secs(30)),
        }
    }

    /// Create a fetcher with a custom HTTP timeout.
    pub fn with_timeout(timeout: Duration) -> Self {
        Self {
            timeout: Some(timeout),
        }
    }
}

#[cfg(feature = "llm")]
impl YouTubeTranscriptFetcher for HttpYouTubeTranscriptFetcher {
    fn fetch_transcript(
        &self,
        _video_id: &str,
        caption_tracks: &[YouTubeCaptionTrack],
        language: Option<&str>,
    ) -> Result<Option<String>> {
        let Some(track) = select_caption_track(caption_tracks, language) else {
            return Ok(None);
        };
        if !is_allowed_youtube_caption_url(&track.base_url) {
            return Ok(None);
        }
        let agent = super::image::build_http_agent(self.timeout);
        let response = agent
            .get(&track.base_url)
            .call()
            .map_err(|e| Error::Conversion(format!("youtube caption fetch failed: {e}")))?;
        let reader = response.into_body().into_reader();
        let raw = crate::limits::read_bounded(reader, MAX_SERVICE_HTTP_BYTES)?;
        let xml = std::str::from_utf8(&raw)
            .map_err(|e| Error::Conversion(format!("youtube caption XML is not UTF-8: {e}")))?;
        let parsed = parse_youtube_caption_xml(xml)?;
        Ok((!parsed.is_empty()).then_some(parsed))
    }
}

/// Converter for YouTube watch/shorts/embed/youtu.be HTML pages.
///
/// Extracts `<title>`, `<meta>` tags, `ytInitialData` descriptions, and
/// `ytInitialPlayerResponse` metadata/caption tracks purely offline from the HTML
/// bytes. Falls back to clean HTML-to-Markdown conversion when no video metadata or
/// transcript is found.
#[derive(Default)]
pub struct YouTubeConverter {
    transcript_fetcher: Option<Arc<dyn YouTubeTranscriptFetcher>>,
}

impl fmt::Debug for YouTubeConverter {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("YouTubeConverter")
            .field("has_transcript_fetcher", &self.transcript_fetcher.is_some())
            .finish()
    }
}

impl YouTubeConverter {
    /// Create a pure-Rust, offline [`YouTubeConverter`] (zero network calls).
    pub fn new() -> Self {
        Self {
            transcript_fetcher: None,
        }
    }

    /// Create a [`YouTubeConverter`] that optionally fetches transcripts through `fetcher`.
    pub fn with_transcript_fetcher(fetcher: Arc<dyn YouTubeTranscriptFetcher>) -> Self {
        Self {
            transcript_fetcher: Some(fetcher),
        }
    }
}

impl Converter for YouTubeConverter {
    fn accepts(&self, info: &StreamInfo) -> bool {
        let Some(raw_url) = info.url.as_deref() else {
            return false;
        };
        if extract_youtube_video_id(raw_url).is_none() {
            return false;
        }
        is_html_stream(info)
    }

    fn priority(&self) -> f64 {
        PRIORITY_SPECIFIC_FILE_FORMAT
    }

    fn convert(
        &self,
        bytes: &[u8],
        info: &StreamInfo,
        options: &ConversionOptions,
    ) -> Result<DocumentConverterResult> {
        let html_str = decode_text(bytes, info.charset.as_deref())?;
        let document = Html::parse_document(&html_str);

        let mut metadata: HashMap<String, String> = HashMap::new();
        if let Some(t) = extract_html_title(&document) {
            metadata.insert("title".into(), t);
        }

        if let Ok(meta_sel) = Selector::parse("meta") {
            for meta in document.select(&meta_sel) {
                let elem = meta.value();
                let content = elem.attr("content").unwrap_or("");
                if content.is_empty() {
                    continue;
                }
                for attr_name in ["itemprop", "property", "name"] {
                    if let Some(key) = elem.attr(attr_name).filter(|k| !k.is_empty()) {
                        metadata.insert(key.to_string(), content.to_string());
                        break;
                    }
                }
            }
        }

        let mut caption_tracks: Vec<YouTubeCaptionTrack> = Vec::new();
        if let Ok(script_sel) = Selector::parse("script") {
            for script in document.select(&script_sel) {
                let text: String = script.text().collect();
                if text.is_empty() {
                    continue;
                }
                if text.contains("ytInitialData")
                    && let Some(json_slice) = extract_assigned_json_object(&text, "ytInitialData")
                    && let Ok(data) = serde_json::from_str::<serde_json::Value>(json_slice)
                    && let Some(desc_obj) = find_json_key(&data, "attributedDescriptionBodyText", 0)
                    && let Some(content) =
                        desc_obj.get("content").and_then(serde_json::Value::as_str)
                    && !content.is_empty()
                {
                    metadata.insert("description".into(), content.to_string());
                }
                if text.contains("ytInitialPlayerResponse")
                    && let Some(json_slice) =
                        extract_assigned_json_object(&text, "ytInitialPlayerResponse")
                    && let Ok(data) = serde_json::from_str::<serde_json::Value>(json_slice)
                {
                    extract_player_response_metadata(&data, &mut metadata, &mut caption_tracks);
                }
            }
        }

        let mut webpage_text = String::new();
        let title = first_meta(&metadata, &["title", "og:title", "name"]).unwrap_or_default();
        if !title.is_empty() {
            let _ = write!(webpage_text, "\n## {title}\n");
        }

        let mut stats = String::new();
        if let Some(views) = first_meta(&metadata, &["interactionCount"]) {
            let _ = writeln!(stats, "- **Views:** {views}");
        }
        if let Some(keywords) = first_meta(&metadata, &["keywords"]) {
            let _ = writeln!(stats, "- **Keywords:** {keywords}");
        }
        if let Some(runtime) = first_meta(&metadata, &["duration"]) {
            let _ = writeln!(stats, "- **Runtime:** {runtime}");
        }
        if !stats.is_empty() {
            let _ = write!(webpage_text, "\n### Video Metadata\n{stats}\n");
        }

        if let Some(description) = first_meta(&metadata, &["description", "og:description"]) {
            let _ = write!(webpage_text, "\n### Description\n{description}\n");
        }

        if let (Some(fetcher), Some(video_id)) = (
            self.transcript_fetcher.as_deref(),
            info.url.as_deref().and_then(extract_youtube_video_id),
        ) && let Ok(Some(transcript)) =
            fetcher.fetch_transcript(&video_id, &caption_tracks, options.language.as_deref())
        {
            let trimmed = transcript.trim();
            if !trimmed.is_empty() {
                let _ = write!(webpage_text, "\n### Transcript\n{trimmed}\n");
            }
        }

        if webpage_text.is_empty() {
            let fallback = render_html_document(&document, options);
            return Ok(DocumentConverterResult::with_title(fallback, None));
        }

        let final_title = (!title.is_empty()).then_some(title);
        Ok(DocumentConverterResult::with_title(
            format!("# YouTube\n{webpage_text}"),
            final_title,
        ))
    }
}

/// Extract a YouTube video ID from `watch`, `shorts`, `embed`, or `youtu.be` URLs.
pub fn extract_youtube_video_id(raw_url: &str) -> Option<String> {
    let decoded = percent_encoding::percent_decode_str(raw_url.trim())
        .decode_utf8_lossy()
        .replace("\\?", "?")
        .replace("\\=", "=");
    let parsed = url::Url::parse(&decoded).ok()?;
    if !matches!(parsed.scheme(), "http" | "https") {
        return None;
    }
    let host = parsed.host_str()?.to_ascii_lowercase();
    let segments: Vec<&str> = parsed
        .path_segments()
        .map(|s| s.filter(|p| !p.is_empty()).collect())
        .unwrap_or_default();

    if matches!(host.as_str(), "youtu.be" | "www.youtu.be") {
        return segments.first().map(|s| (*s).to_string());
    }

    if matches!(
        host.as_str(),
        "youtube.com" | "www.youtube.com" | "m.youtube.com"
    ) {
        match segments.first().copied() {
            Some("watch") => {
                return parsed
                    .query_pairs()
                    .find(|(k, _)| k == "v")
                    .map(|(_, v)| v.into_owned())
                    .filter(|v| !v.is_empty());
            }
            Some("shorts" | "embed") => {
                return segments.get(1).map(|s| (*s).to_string());
            }
            _ => {}
        }
    }

    None
}

/// Parse YouTube timedtext caption XML (`<transcript><text>...</text></transcript>` or
/// `<timedtext><body><p><s>...</s></p></body></timedtext>`) into plain transcript text.
///
/// # Errors
///
/// Returns [`Error::Conversion`] if the XML payload is malformed.
pub fn parse_youtube_caption_xml(xml: &str) -> Result<String> {
    let trimmed = xml.trim();
    if trimmed.is_empty() {
        return Ok(String::new());
    }

    let mut reader = XmlReader::from_str(trimmed);
    reader.config_mut().trim_text(false);

    let mut segments: Vec<String> = Vec::new();
    let mut in_cue = false;
    let mut open_depth = 0usize;
    let mut current = String::new();

    for _ in 0..MAX_CAPTION_XML_EVENTS {
        match reader.read_event() {
            Ok(XmlEvent::Start(ref e)) => {
                open_depth += 1;
                let local = e.local_name();
                let name = String::from_utf8_lossy(local.as_ref()).to_ascii_lowercase();
                if matches!(name.as_str(), "text" | "p" | "s") {
                    in_cue = true;
                    current.clear();
                }
            }
            Ok(ref event @ (XmlEvent::Text(_) | XmlEvent::GeneralRef(_))) if in_cue => {
                let unescaped = super::xml_text(event);
                current.push_str(&unescaped);
            }
            Ok(XmlEvent::CData(ref e)) if in_cue => {
                current.push_str(&String::from_utf8_lossy(e.as_ref()));
            }
            Ok(XmlEvent::End(ref e)) => {
                open_depth = open_depth.saturating_sub(1);
                let local = e.local_name();
                let name = String::from_utf8_lossy(local.as_ref()).to_ascii_lowercase();
                if matches!(name.as_str(), "text" | "p" | "s") && in_cue {
                    // YouTube captions occasionally double-encode HTML entities (&amp;#39;).
                    let decoded = decode_basic_html_entities(&current);
                    let collapsed = collapse_whitespace(&decoded);
                    if !collapsed.is_empty() {
                        segments.push(collapsed);
                    }
                    current.clear();
                    if name != "s" {
                        in_cue = false;
                    }
                }
            }
            Ok(XmlEvent::Eof) => {
                if open_depth > 0 {
                    return Err(Error::Conversion(
                        "malformed youtube caption XML: unclosed element".into(),
                    ));
                }
                break;
            }
            Err(e) => {
                return Err(Error::Conversion(format!(
                    "malformed youtube caption XML: {e}"
                )));
            }
            Ok(_) => {}
        }
    }

    Ok(segments.join(" "))
}

/// Select the best matching caption track for an optional `language` hint (defaulting to English).
pub fn select_caption_track<'a>(
    tracks: &'a [YouTubeCaptionTrack],
    language: Option<&str>,
) -> Option<&'a YouTubeCaptionTrack> {
    if tracks.is_empty() {
        return None;
    }
    if let Some(lang) = language.map(str::trim).filter(|s| !s.is_empty()) {
        let lower = lang.to_ascii_lowercase();
        let primary = lower.split(['-', '_']).next().unwrap_or(&lower);
        if let Some(exact) = tracks
            .iter()
            .find(|t| t.language_code.eq_ignore_ascii_case(&lower))
        {
            return Some(exact);
        }
        if let Some(prefix) = tracks.iter().find(|t| {
            t.language_code
                .to_ascii_lowercase()
                .split(['-', '_'])
                .next()
                == Some(primary)
        }) {
            return Some(prefix);
        }
    }
    tracks
        .iter()
        .find(|t| t.language_code.eq_ignore_ascii_case("en") || t.language_code.starts_with("en-"))
        .or_else(|| tracks.first())
}

#[cfg(feature = "llm")]
fn is_allowed_youtube_caption_url(raw_url: &str) -> bool {
    let Ok(parsed) = url::Url::parse(raw_url.trim()) else {
        return false;
    };
    if parsed.scheme() != "https" {
        return false;
    }
    let Some(host) = parsed.host_str() else {
        return false;
    };
    let lower = host.to_ascii_lowercase();
    lower == "youtube.com" || lower.ends_with(".youtube.com")
}

fn extract_player_response_metadata(
    data: &serde_json::Value,
    metadata: &mut HashMap<String, String>,
    tracks: &mut Vec<YouTubeCaptionTrack>,
) {
    if let Some(details) = data.get("videoDetails") {
        if let Some(title) = details
            .get("title")
            .and_then(serde_json::Value::as_str)
            .filter(|s| !s.is_empty())
        {
            metadata
                .entry("title".into())
                .or_insert_with(|| title.to_string());
        }
        if let Some(desc) = details
            .get("shortDescription")
            .and_then(serde_json::Value::as_str)
            .filter(|s| !s.is_empty())
        {
            metadata
                .entry("description".into())
                .or_insert_with(|| desc.to_string());
        }
        if let Some(views) = details
            .get("viewCount")
            .and_then(serde_json::Value::as_str)
            .filter(|s| !s.is_empty())
        {
            metadata
                .entry("interactionCount".into())
                .or_insert_with(|| views.to_string());
        }
        if let Some(kw_arr) = details
            .get("keywords")
            .and_then(serde_json::Value::as_array)
        {
            let joined = kw_arr
                .iter()
                .filter_map(serde_json::Value::as_str)
                .filter(|s| !s.is_empty())
                .collect::<Vec<_>>()
                .join(", ");
            if !joined.is_empty() {
                metadata.entry("keywords".into()).or_insert(joined);
            }
        }
        if let Some(secs_str) = details
            .get("lengthSeconds")
            .and_then(serde_json::Value::as_str)
            && let Ok(total_secs) = secs_str.parse::<u64>()
            && total_secs > 0
        {
            metadata
                .entry("duration".into())
                .or_insert_with(|| format_iso8601_duration(total_secs));
        }
    }

    if let Some(caption_list) = data
        .get("captions")
        .and_then(|c| c.get("playerCaptionsTracklistRenderer"))
        .and_then(|r| r.get("captionTracks"))
        .and_then(serde_json::Value::as_array)
    {
        for track in caption_list {
            let Some(base_url) = track
                .get("baseUrl")
                .and_then(serde_json::Value::as_str)
                .filter(|s| !s.is_empty())
            else {
                continue;
            };
            let language_code = track
                .get("languageCode")
                .and_then(serde_json::Value::as_str)
                .unwrap_or("en")
                .to_string();
            let name = track
                .get("name")
                .and_then(|n| n.get("simpleText"))
                .and_then(serde_json::Value::as_str)
                .map(str::to_string);
            tracks.push(YouTubeCaptionTrack {
                language_code,
                base_url: base_url.to_string(),
                name,
            });
        }
    }
}

fn format_iso8601_duration(total_secs: u64) -> String {
    let hours = total_secs / 3600;
    let mins = (total_secs % 3600) / 60;
    let secs = total_secs % 60;
    let mut out = String::from("PT");
    if hours > 0 {
        let _ = write!(out, "{hours}H");
    }
    if mins > 0 {
        let _ = write!(out, "{mins}M");
    }
    if secs > 0 || (hours == 0 && mins == 0) {
        let _ = write!(out, "{secs}S");
    }
    out
}

fn extract_assigned_json_object<'a>(script: &'a str, var_name: &str) -> Option<&'a str> {
    let idx = script.find(var_name)?;
    let after_name = script.get(idx + var_name.len()..)?;
    let eq_idx = after_name.find('=')?;
    let after_eq = after_name.get(eq_idx + 1..)?.trim_start();
    if !after_eq.starts_with('{') {
        return None;
    }

    let mut depth = 0usize;
    let mut in_string = false;
    let mut escaped = false;
    for (byte_idx, ch) in after_eq.char_indices() {
        if in_string {
            if escaped {
                escaped = false;
            } else if ch == '\\' {
                escaped = true;
            } else if ch == '"' {
                in_string = false;
            }
            continue;
        }
        match ch {
            '"' => in_string = true,
            '{' => depth += 1,
            '}' => {
                depth = depth.saturating_sub(1);
                if depth == 0 {
                    return after_eq.get(..=byte_idx);
                }
            }
            _ => {}
        }
    }
    None
}

fn find_json_key<'a>(
    value: &'a serde_json::Value,
    target: &str,
    depth: usize,
) -> Option<&'a serde_json::Value> {
    if depth >= MAX_JSON_SEARCH_DEPTH {
        return None;
    }
    match value {
        serde_json::Value::Object(map) => {
            if let Some(found) = map.get(target) {
                return Some(found);
            }
            for child in map.values() {
                if let Some(found) = find_json_key(child, target, depth + 1) {
                    return Some(found);
                }
            }
            None
        }
        serde_json::Value::Array(items) => {
            for child in items {
                if let Some(found) = find_json_key(child, target, depth + 1) {
                    return Some(found);
                }
            }
            None
        }
        _ => None,
    }
}

fn first_meta(metadata: &HashMap<String, String>, keys: &[&str]) -> Option<String> {
    for &key in keys {
        if let Some(val) = metadata.get(key)
            && !val.is_empty()
        {
            return Some(val.clone());
        }
    }
    None
}

// ---------------------------------------------------------------------------
// Azure Document Intelligence Converter
// ---------------------------------------------------------------------------

/// File types supported by [`DocumentIntelligenceConverter`], matching Microsoft
/// MarkItDown's `DocumentIntelligenceFileType`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum DocumentIntelligenceFileType {
    /// Microsoft Word (`.docx`) — no OCR features.
    Docx,
    /// Microsoft PowerPoint (`.pptx`) — no OCR features.
    Pptx,
    /// Microsoft Excel (`.xlsx`) — no OCR features.
    Xlsx,
    /// HTML document (`.html`) — no OCR features.
    Html,
    /// PDF document (`.pdf`) — supports OCR features.
    Pdf,
    /// JPEG image (`.jpg`, `.jpeg`) — supports OCR features.
    Jpeg,
    /// PNG image (`.png`) — supports OCR features.
    Png,
    /// BMP image (`.bmp`) — supports OCR features.
    Bmp,
    /// TIFF image (`.tiff`, `.tif`) — supports OCR features.
    Tiff,
}

impl DocumentIntelligenceFileType {
    /// Default set of file types accepted when [`DocumentIntelligenceConverter`] is
    /// configured (all supported formats except HTML, matching MarkItDown).
    pub fn default_set() -> Vec<Self> {
        vec![
            Self::Docx,
            Self::Pptx,
            Self::Xlsx,
            Self::Pdf,
            Self::Jpeg,
            Self::Png,
            Self::Bmp,
            Self::Tiff,
        ]
    }

    /// Returns `true` if Azure Document Intelligence supports OCR add-on features
    /// (such as `queryFields`) for this file type.
    pub fn supports_ocr_features(self) -> bool {
        matches!(
            self,
            Self::Pdf | Self::Jpeg | Self::Png | Self::Bmp | Self::Tiff
        )
    }

    fn extensions(self) -> &'static [&'static str] {
        match self {
            Self::Docx => &[".docx"],
            Self::Pptx => &[".pptx"],
            Self::Xlsx => &[".xlsx"],
            Self::Html => &[".html"],
            Self::Pdf => &[".pdf"],
            Self::Jpeg => &[".jpg", ".jpeg"],
            Self::Png => &[".png"],
            Self::Bmp => &[".bmp"],
            Self::Tiff => &[".tiff", ".tif"],
        }
    }

    fn mime_prefixes(self) -> &'static [&'static str] {
        match self {
            Self::Docx => {
                &["application/vnd.openxmlformats-officedocument.wordprocessingml.document"]
            }
            Self::Pptx => &["application/vnd.openxmlformats-officedocument.presentationml"],
            Self::Xlsx => &["application/vnd.openxmlformats-officedocument.spreadsheetml.sheet"],
            Self::Html => &["text/html", "application/xhtml+xml"],
            Self::Pdf => &["application/pdf", "application/x-pdf"],
            Self::Jpeg => &["image/jpeg"],
            Self::Png => &["image/png"],
            Self::Bmp => &["image/bmp"],
            Self::Tiff => &["image/tiff"],
        }
    }
}

/// Configuration for [`DocumentIntelligenceConverter`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DocumentIntelligenceConfig {
    /// Azure Document Intelligence HTTPS endpoint (e.g. `https://<name>.cognitiveservices.azure.com`).
    /// The REST client only polls the same origin and does not follow redirects.
    pub endpoint: String,
    /// Optional Azure subscription key (`Ocp-Apim-Subscription-Key`).
    pub api_key: Option<String>,
    /// Optional Entra ID / OAuth2 Bearer token (`Authorization: Bearer ...`).
    pub bearer_token: Option<String>,
    /// Azure Document Intelligence REST API version (default `"2024-11-30"`).
    pub api_version: String,
    /// Document Intelligence model ID (default `"prebuilt-layout"`).
    pub model_id: String,
    /// Optional analysis add-on features (applied only to OCR-supported file types).
    pub features: Vec<String>,
    /// Optional `queryFields` names (applied only to OCR-supported file types).
    pub query_fields: Vec<String>,
    /// Accepted file types (defaults to [`DocumentIntelligenceFileType::default_set`]).
    pub file_types: Vec<DocumentIntelligenceFileType>,
    /// Optional HTTP request timeout.
    pub timeout: Option<Duration>,
}

impl DocumentIntelligenceConfig {
    /// Build a configuration for `endpoint` with MarkItDown's default model and file types.
    pub fn new(endpoint: impl Into<String>) -> Self {
        Self {
            endpoint: endpoint.into(),
            api_key: None,
            bearer_token: None,
            api_version: DEFAULT_DOCINTEL_API_VERSION.into(),
            model_id: DEFAULT_DOCINTEL_MODEL_ID.into(),
            features: Vec::new(),
            query_fields: Vec::new(),
            file_types: DocumentIntelligenceFileType::default_set(),
            timeout: Some(Duration::from_secs(120)),
        }
    }

    /// Build a configuration from environment variables (`MARKITDOWN_DOCINTEL_ENDPOINT` or
    /// `MARKITFAST_DOCINTEL_ENDPOINT`, plus optional `AZURE_API_KEY`,
    /// `MARKITFAST_DOCINTEL_MODEL_ID`, `MARKITFAST_DOCINTEL_API_VERSION`).
    ///
    /// Returns `None` when no endpoint is configured.
    pub fn from_env() -> Option<Self> {
        let endpoint = std::env::var("MARKITDOWN_DOCINTEL_ENDPOINT")
            .ok()
            .or_else(|| std::env::var("MARKITFAST_DOCINTEL_ENDPOINT").ok())
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())?;
        let mut cfg = Self::new(endpoint);
        cfg.api_key = std::env::var("AZURE_API_KEY")
            .ok()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty());
        if let Ok(model) = std::env::var("MARKITFAST_DOCINTEL_MODEL_ID") {
            let trimmed = model.trim();
            if !trimmed.is_empty() {
                cfg.model_id = trimmed.to_string();
            }
        }
        if let Ok(ver) = std::env::var("MARKITFAST_DOCINTEL_API_VERSION") {
            let trimmed = ver.trim();
            if !trimmed.is_empty() {
                cfg.api_version = trimmed.to_string();
            }
        }
        Some(cfg)
    }
}

/// Request payload passed to a [`DocumentIntelligenceClient`].
#[derive(Debug, Clone)]
pub struct DocumentIntelligenceRequest<'a> {
    /// Raw document bytes to analyze.
    pub bytes: &'a [u8],
    /// Stream metadata for the document.
    pub stream_info: &'a StreamInfo,
    /// Model identifier (`"prebuilt-layout"`, `"prebuilt-invoice"`, etc.).
    pub model_id: &'a str,
    /// Effective analysis add-on features (empty for Office/HTML types).
    pub features: Vec<String>,
    /// Effective `queryFields` (empty for Office/HTML types).
    pub query_fields: Vec<String>,
}

/// Analyzed document response returned by a [`DocumentIntelligenceClient`].
#[derive(Debug, Clone, Default, PartialEq)]
pub struct DocumentIntelligenceResponse {
    /// Markdown content returned in `analyzeResult.content`.
    pub content: String,
    /// Structured documents returned in `analyzeResult.documents`.
    pub documents: Vec<serde_json::Value>,
}

/// Extension hook for Azure Document Intelligence backends (REST client, Azure SDK
/// bridge, or offline test mocks).
pub trait DocumentIntelligenceClient: Send + Sync {
    /// Analyze a document and return its Markdown content and structured documents.
    ///
    /// # Errors
    ///
    /// Returns [`Error`] on network, authentication, or service failures.
    fn analyze(
        &self,
        request: &DocumentIntelligenceRequest<'_>,
    ) -> Result<DocumentIntelligenceResponse>;
}

/// Optional Azure Document Intelligence converter matching MarkItDown `v0.1.10`.
///
/// When unconfigured (`DocumentIntelligenceConverter::unconfigured()` / `Default`),
/// [`Converter::accepts`] always returns `false` so local files are never intercepted
/// and zero network calls are ever made.
#[derive(Default)]
pub struct DocumentIntelligenceConverter {
    config: Option<DocumentIntelligenceConfig>,
    client: Option<Arc<dyn DocumentIntelligenceClient>>,
}

impl fmt::Debug for DocumentIntelligenceConverter {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("DocumentIntelligenceConverter")
            .field("configured", &self.is_configured())
            .field("has_custom_client", &self.client.is_some())
            .finish()
    }
}

impl DocumentIntelligenceConverter {
    /// Create an unconfigured instance that never accepts any input.
    pub fn unconfigured() -> Self {
        Self {
            config: None,
            client: None,
        }
    }

    /// Create a converter configured with `config`.
    ///
    /// If `config.endpoint` is empty/whitespace, the converter remains unconfigured and
    /// will not intercept any inputs.
    pub fn new(config: DocumentIntelligenceConfig) -> Self {
        if config.endpoint.trim().is_empty() {
            return Self::unconfigured();
        }
        Self {
            config: Some(config),
            client: None,
        }
    }

    /// Create a configured converter backed by a custom [`DocumentIntelligenceClient`].
    pub fn with_client(
        config: DocumentIntelligenceConfig,
        client: Arc<dyn DocumentIntelligenceClient>,
    ) -> Self {
        if config.endpoint.trim().is_empty() {
            return Self::unconfigured();
        }
        Self {
            config: Some(config),
            client: Some(client),
        }
    }

    /// Create a converter from `MARKITDOWN_DOCINTEL_ENDPOINT` / `MARKITFAST_DOCINTEL_ENDPOINT`,
    /// or [`Self::unconfigured`] if unset.
    pub fn from_env() -> Self {
        match DocumentIntelligenceConfig::from_env() {
            Some(cfg) => Self::new(cfg),
            None => Self::unconfigured(),
        }
    }

    /// Returns `true` when an Azure Document Intelligence endpoint is configured.
    pub fn is_configured(&self) -> bool {
        self.config
            .as_ref()
            .is_some_and(|cfg| !cfg.endpoint.trim().is_empty())
    }

    /// Access the active configuration, if configured.
    pub fn config(&self) -> Option<&DocumentIntelligenceConfig> {
        self.config.as_ref()
    }

    /// Compute the effective Azure analysis features for `info`.
    ///
    /// Office and HTML types (`DOCX`, `PPTX`, `XLSX`, `HTML`) do not support OCR
    /// add-ons and always receive an empty list, matching MarkItDown `v0.1.10`.
    pub fn effective_analysis_features(&self, info: &StreamInfo) -> Vec<String> {
        let Some(cfg) = &self.config else {
            return Vec::new();
        };
        if is_non_ocr_docintel_stream(info) {
            return Vec::new();
        }
        let mut features = cfg.features.clone();
        if !cfg.query_fields.is_empty() && !features.iter().any(|f| f == "queryFields") {
            features.push("queryFields".into());
        }
        features
    }
}

impl Converter for DocumentIntelligenceConverter {
    fn accepts(&self, info: &StreamInfo) -> bool {
        let Some(cfg) = &self.config else {
            return false;
        };
        if cfg.endpoint.trim().is_empty() {
            return false;
        }
        let ext = info.extension.as_deref();
        let mime = info.mimetype_essence();
        cfg.file_types.iter().any(|ft| {
            ext.is_some_and(|e| ft.extensions().contains(&e))
                || mime.is_some_and(|m| ft.mime_prefixes().iter().any(|p| m.starts_with(p)))
        })
    }

    fn priority(&self) -> f64 {
        PRIORITY_SPECIFIC_FILE_FORMAT
    }

    fn convert(
        &self,
        bytes: &[u8],
        info: &StreamInfo,
        options: &ConversionOptions,
    ) -> Result<DocumentConverterResult> {
        let Some(cfg) = &self.config else {
            return Err(Error::MissingDependency(
                "document intelligence endpoint is not configured".into(),
            ));
        };
        if bytes.is_empty() {
            return Ok(DocumentConverterResult::new(""));
        }

        let features = self.effective_analysis_features(info);
        let query_fields = if features.iter().any(|f| f == "queryFields") {
            cfg.query_fields.clone()
        } else {
            Vec::new()
        };
        let req = DocumentIntelligenceRequest {
            bytes,
            stream_info: info,
            model_id: &cfg.model_id,
            features,
            query_fields,
        };

        let response = if let Some(client) = &self.client {
            client.analyze(&req)?
        } else {
            analyze_via_rest(cfg, &req, options)?
        };

        let markdown_text =
            format_docintel_result(&response.content, &response.documents, Some(&cfg.model_id));
        Ok(DocumentConverterResult::new(markdown_text))
    }
}

// Azure credentials belong only to the configured HTTPS origin. Never include
// the raw URL in validation errors because its query can contain a token.
fn azure_https_url(raw: &str, kind: &str) -> Result<url::Url> {
    let invalid = || {
        Error::Conversion(format!(
            "invalid azure {kind}: expected an HTTPS URL without credentials or fragment"
        ))
    };
    let url = url::Url::parse(raw.trim()).map_err(|_| invalid())?;
    if url.scheme() != "https"
        || !url.username().is_empty()
        || url.password().is_some()
        || url.fragment().is_some()
    {
        return Err(invalid());
    }
    Ok(url)
}

fn azure_analyze_url(endpoint: &str, path: &str) -> Result<url::Url> {
    let mut url = azure_https_url(endpoint, "endpoint")?;
    url.set_path(&format!("{}/{path}", url.path().trim_end_matches('/')));
    Ok(url)
}

#[cfg(feature = "llm")]
fn azure_poll_url(endpoint: &str, location: &str) -> Result<String> {
    let origin = azure_https_url(endpoint, "endpoint")?.origin();
    let url = azure_https_url(location, "Operation-Location")?;
    if url.origin() != origin {
        return Err(Error::Conversion(
            "azure Operation-Location must have the same origin as the endpoint".into(),
        ));
    }
    // Send exactly the normalized URL whose origin was checked.
    Ok(url.into())
}

#[cfg(feature = "llm")]
fn build_azure_agent(timeout: Option<Duration>) -> ureq::Agent {
    // A redirect would bypass the origin check for the subscription key.
    super::image::http_agent_builder(timeout)
        .https_only(true)
        .max_redirects(0)
        .build()
        .new_agent()
}

#[cfg(not(feature = "llm"))]
fn analyze_via_rest(
    _cfg: &DocumentIntelligenceConfig,
    _req: &DocumentIntelligenceRequest<'_>,
    _options: &ConversionOptions,
) -> Result<DocumentIntelligenceResponse> {
    Err(Error::FeatureDisabled {
        feature: "llm",
        format: "azure-document-intelligence".into(),
    })
}

#[cfg(feature = "llm")]
fn analyze_via_rest(
    cfg: &DocumentIntelligenceConfig,
    req: &DocumentIntelligenceRequest<'_>,
    options: &ConversionOptions,
) -> Result<DocumentIntelligenceResponse> {
    let analyze_url = build_docintel_analyze_url(cfg, req)?;
    let encoded = base64::engine::general_purpose::STANDARD.encode(req.bytes);
    let body = serde_json::json!({ "base64Source": encoded });

    let timeout = options.timeout.or(cfg.timeout);
    let agent = build_azure_agent(timeout);
    let user_agent = format!("markitfast-docintel/{}", env!("CARGO_PKG_VERSION"));

    let mut http_req = agent
        .post(&analyze_url)
        .header("Content-Type", "application/json")
        .header("User-Agent", &user_agent);
    if let Some(key) = cfg.api_key.as_deref().filter(|k| !k.trim().is_empty()) {
        http_req = http_req.header("Ocp-Apim-Subscription-Key", key);
    } else if let Some(token) = cfg.bearer_token.as_deref().filter(|t| !t.trim().is_empty()) {
        http_req = http_req.header("Authorization", &format!("Bearer {token}"));
    }

    let response = http_req
        .send_json(&body)
        .map_err(|e| Error::Conversion(format!("document intelligence request failed: {e}")))?;
    let status = response.status().as_u16();
    let op_location = response
        .headers()
        .get("operation-location")
        .and_then(|v| v.to_str().ok());

    if status == 202 {
        let Some(poll_url) = op_location else {
            return Err(Error::Conversion(
                "document intelligence 202 response missing Operation-Location header".into(),
            ));
        };
        let poll_url = azure_poll_url(&cfg.endpoint, poll_url)?;
        return poll_docintel_operation(&agent, cfg, &poll_url, &user_agent, timeout);
    }

    let raw =
        crate::limits::read_bounded(response.into_body().into_reader(), MAX_SERVICE_HTTP_BYTES)?;
    let text = std::str::from_utf8(&raw).map_err(|e| {
        Error::Conversion(format!("document intelligence response is not UTF-8: {e}"))
    })?;
    parse_docintel_analyze_json(text)
}

#[cfg(feature = "llm")]
fn poll_docintel_operation(
    agent: &ureq::Agent,
    cfg: &DocumentIntelligenceConfig,
    poll_url: &str,
    user_agent: &str,
    timeout: Option<Duration>,
) -> Result<DocumentIntelligenceResponse> {
    let deadline = timeout.and_then(|d| std::time::Instant::now().checked_add(d));
    const MAX_POLLS: usize = 60;

    for attempt in 0..MAX_POLLS {
        if let Some(dl) = deadline
            && std::time::Instant::now() >= dl
        {
            return Err(Error::Timeout {
                limit: timeout.unwrap_or(Duration::ZERO),
            });
        }
        let mut req = agent.get(poll_url).header("User-Agent", user_agent);
        if let Some(key) = cfg.api_key.as_deref().filter(|k| !k.trim().is_empty()) {
            req = req.header("Ocp-Apim-Subscription-Key", key);
        } else if let Some(token) = cfg.bearer_token.as_deref().filter(|t| !t.trim().is_empty()) {
            req = req.header("Authorization", &format!("Bearer {token}"));
        }

        let resp = req
            .call()
            .map_err(|e| Error::Conversion(format!("document intelligence poll failed: {e}")))?;
        let raw =
            crate::limits::read_bounded(resp.into_body().into_reader(), MAX_SERVICE_HTTP_BYTES)?;
        let text = std::str::from_utf8(&raw).map_err(|e| {
            Error::Conversion(format!(
                "document intelligence poll response is not UTF-8: {e}"
            ))
        })?;
        let val: serde_json::Value = serde_json::from_str(text).map_err(|e| {
            Error::Conversion(format!("invalid document intelligence poll JSON: {e}"))
        })?;
        let op_status = val
            .get("status")
            .and_then(serde_json::Value::as_str)
            .unwrap_or("");
        match op_status {
            "succeeded" => return extract_docintel_response_from_json(&val),
            "failed" => {
                let detail = val
                    .get("error")
                    .and_then(|e| e.get("message"))
                    .and_then(serde_json::Value::as_str)
                    .unwrap_or("analysis operation failed");
                return Err(Error::Conversion(format!(
                    "document intelligence failed: {detail}"
                )));
            }
            "running" | "notStarted" if attempt + 1 < MAX_POLLS => {
                std::thread::sleep(Duration::from_millis(250));
            }
            _ => {
                return Err(Error::Conversion(format!(
                    "unexpected document intelligence operation status: {op_status}"
                )));
            }
        }
    }

    Err(Error::Conversion(
        "document intelligence polling exceeded maximum attempts".into(),
    ))
}

/// Build the Azure Document Intelligence `:analyze` REST URL for `cfg` and `req`.
///
/// # Errors
///
/// Returns [`Error::Conversion`] unless `cfg.endpoint` is a valid HTTPS URL
/// without embedded credentials or a fragment.
pub fn build_docintel_analyze_url(
    cfg: &DocumentIntelligenceConfig,
    req: &DocumentIntelligenceRequest<'_>,
) -> Result<String> {
    let path = format!(
        "documentintelligence/documentModels/{}:analyze",
        req.model_id
    );
    let mut parsed = azure_analyze_url(&cfg.endpoint, &path)?;
    {
        let mut pairs = parsed.query_pairs_mut();
        pairs.append_pair("api-version", &cfg.api_version);
        pairs.append_pair("outputContentFormat", "markdown");
        if !req.features.is_empty() {
            pairs.append_pair("features", &req.features.join(","));
        }
        if !req.query_fields.is_empty() {
            pairs.append_pair("queryFields", &req.query_fields.join(","));
        }
    }
    Ok(parsed.into())
}

/// Parse an Azure Document Intelligence REST JSON body (`{"analyzeResult": ...}` or
/// top-level `{"content": ..., "documents": ...}`).
///
/// # Errors
///
/// Returns [`Error::Conversion`] if `body` is not valid JSON.
pub fn parse_docintel_analyze_json(body: &str) -> Result<DocumentIntelligenceResponse> {
    let val: serde_json::Value = serde_json::from_str(body)
        .map_err(|e| Error::Conversion(format!("invalid document intelligence JSON: {e}")))?;
    extract_docintel_response_from_json(&val)
}

fn extract_docintel_response_from_json(
    root: &serde_json::Value,
) -> Result<DocumentIntelligenceResponse> {
    let analyze = root.get("analyzeResult").unwrap_or(root);
    let content = analyze
        .get("content")
        .and_then(serde_json::Value::as_str)
        .unwrap_or("")
        .to_string();
    let documents = analyze
        .get("documents")
        .and_then(serde_json::Value::as_array)
        .cloned()
        .unwrap_or_default();
    Ok(DocumentIntelligenceResponse { content, documents })
}

/// Strip `<!--...-->` comments from Document Intelligence Markdown output and prepend
/// YAML front matter when structured `documents[*].fields` are present.
pub fn format_docintel_result(
    content: &str,
    documents: &[serde_json::Value],
    model_id: Option<&str>,
) -> String {
    let stripped = strip_html_comments(content);
    let front_matter = fields_to_front_matter(documents, model_id);
    if front_matter.is_empty() {
        stripped
    } else {
        format!("{front_matter}{stripped}")
    }
}

/// Serialize Azure Document Intelligence `documents[*].fields` into YAML front matter
/// matching MarkItDown `v0.1.10`.
///
/// Returns an empty string when there are no documents or no non-empty extracted fields.
pub fn fields_to_front_matter(documents: &[serde_json::Value], model_id: Option<&str>) -> String {
    if documents.is_empty() {
        return String::new();
    }

    let mut extracted_docs: Vec<BTreeMap<String, YamlValue>> = Vec::with_capacity(documents.len());
    for doc in documents {
        let mut extracted = BTreeMap::new();
        if let Some(fields_map) = doc.get("fields").and_then(serde_json::Value::as_object) {
            for (name, field_val) in fields_map {
                let parsed = extract_docintel_field_value(field_val, 0);
                if parsed.is_empty_for_front_matter() {
                    continue;
                }
                extracted.insert(name.clone(), parsed);
            }
        }
        extracted_docs.push(extracted);
    }

    if !extracted_docs.iter().any(|m| !m.is_empty()) {
        return String::new();
    }

    let mut root_entries: Vec<(String, YamlValue)> = Vec::new();
    if let Some(model) = model_id.filter(|m| !m.is_empty()) {
        root_entries.push(("modelId".into(), YamlValue::String(model.to_string())));
    }
    if extracted_docs.len() == 1 {
        let first = extracted_docs.into_iter().next().unwrap_or_default();
        root_entries.push(("fields".into(), YamlValue::Map(first.into_iter().collect())));
    } else {
        let docs_list = extracted_docs
            .into_iter()
            .map(|fields| {
                YamlValue::Map(vec![(
                    "fields".into(),
                    YamlValue::Map(fields.into_iter().collect()),
                )])
            })
            .collect();
        root_entries.push(("documents".into(), YamlValue::List(docs_list)));
    }

    let body = dump_yaml(&YamlValue::Map(root_entries), 0);
    format!("---\n{body}\n---\n\n")
}

#[derive(Debug, Clone, PartialEq)]
enum YamlValue {
    Null,
    Bool(bool),
    Int(i64),
    Float(f64),
    String(String),
    List(Vec<Self>),
    Map(Vec<(String, Self)>),
}

impl YamlValue {
    fn is_empty_for_front_matter(&self) -> bool {
        match self {
            Self::Null => true,
            Self::String(s) => s.is_empty(),
            Self::List(items) => items.is_empty(),
            Self::Map(entries) => entries.is_empty(),
            Self::Bool(_) | Self::Int(_) | Self::Float(_) => false,
        }
    }

    fn is_non_empty_container(&self) -> bool {
        matches!(self, Self::List(items) if !items.is_empty())
            || matches!(self, Self::Map(entries) if !entries.is_empty())
    }
}

fn extract_docintel_field_value(field: &serde_json::Value, depth: usize) -> YamlValue {
    if depth >= MAX_JSON_SEARCH_DEPTH {
        return YamlValue::Null;
    }
    let Some(obj) = field.as_object() else {
        return json_to_yaml(field, depth);
    };

    for key in [
        "valueString",
        "value_string",
        "valueBoolean",
        "value_boolean",
        "valueInteger",
        "value_integer",
        "valueNumber",
        "value_number",
        "valueDate",
        "value_date",
        "valueTime",
        "value_time",
        "valuePhoneNumber",
        "value_phone_number",
        "valueCountryRegion",
        "value_country_region",
        "valueSelectionMark",
        "value_selection_mark",
        "valueSignature",
        "value_signature",
    ] {
        if let Some(val) = obj.get(key)
            && !val.is_null()
        {
            return json_to_yaml(val, depth + 1);
        }
    }

    if let Some(cur) = obj
        .get("valueCurrency")
        .or_else(|| obj.get("value_currency"))
        .and_then(serde_json::Value::as_object)
        && let Some(amount) = cur.get("amount").filter(|v| !v.is_null())
    {
        let code = cur
            .get("currencyCode")
            .or_else(|| cur.get("currency_code"))
            .or_else(|| cur.get("currencySymbol"))
            .or_else(|| cur.get("currency_symbol"))
            .and_then(serde_json::Value::as_str)
            .filter(|s| !s.is_empty());
        if let Some(c) = code {
            return YamlValue::String(format!("{amount} {c}"));
        }
        return json_to_yaml(amount, depth + 1);
    }

    if let Some(addr) = obj.get("valueAddress").or_else(|| obj.get("value_address"))
        && !addr.is_null()
    {
        if let Some(content) = obj.get("content").and_then(serde_json::Value::as_str)
            && !content.is_empty()
        {
            return YamlValue::String(content.to_string());
        }
        return YamlValue::String(addr.to_string());
    }

    if let Some(group) = obj
        .get("valueSelectionGroup")
        .or_else(|| obj.get("value_selection_group"))
        .and_then(serde_json::Value::as_array)
    {
        let items = group
            .iter()
            .map(|v| json_to_yaml(v, depth + 1))
            .collect::<Vec<_>>();
        return YamlValue::List(items);
    }

    if let Some(arr) = obj
        .get("valueArray")
        .or_else(|| obj.get("value_array"))
        .and_then(serde_json::Value::as_array)
    {
        let items = arr
            .iter()
            .map(|item| extract_docintel_field_value(item, depth + 1))
            .collect::<Vec<_>>();
        return YamlValue::List(items);
    }

    if let Some(map) = obj
        .get("valueObject")
        .or_else(|| obj.get("value_object"))
        .and_then(serde_json::Value::as_object)
    {
        let entries = map
            .iter()
            .map(|(k, v)| (k.clone(), extract_docintel_field_value(v, depth + 1)))
            .collect::<Vec<_>>();
        return YamlValue::Map(entries);
    }

    if let Some(content) = obj.get("content")
        && !content.is_null()
    {
        return json_to_yaml(content, depth + 1);
    }

    YamlValue::Null
}

fn json_to_yaml(value: &serde_json::Value, depth: usize) -> YamlValue {
    if depth >= MAX_JSON_SEARCH_DEPTH {
        return YamlValue::Null;
    }
    match value {
        serde_json::Value::Null => YamlValue::Null,
        serde_json::Value::Bool(b) => YamlValue::Bool(*b),
        serde_json::Value::Number(n) => {
            if let Some(i) = n.as_i64() {
                YamlValue::Int(i)
            } else if let Some(f) = n.as_f64() {
                YamlValue::Float(f)
            } else {
                YamlValue::String(n.to_string())
            }
        }
        serde_json::Value::String(s) => YamlValue::String(s.clone()),
        serde_json::Value::Array(items) => {
            YamlValue::List(items.iter().map(|i| json_to_yaml(i, depth + 1)).collect())
        }
        serde_json::Value::Object(map) => YamlValue::Map(
            map.iter()
                .map(|(k, v)| (k.clone(), json_to_yaml(v, depth + 1)))
                .collect(),
        ),
    }
}

fn dump_yaml(value: &YamlValue, indent: usize) -> String {
    let pad = "  ".repeat(indent);
    match value {
        YamlValue::Map(entries) => {
            if entries.is_empty() {
                return format!("{pad}{{}}");
            }
            let mut lines = Vec::new();
            for (k, v) in entries {
                let key = yaml_scalar_str(k);
                if v.is_non_empty_container() {
                    lines.push(format!("{pad}{key}:"));
                    lines.push(dump_yaml(v, indent + 1));
                } else {
                    lines.push(format!("{pad}{key}: {}", yaml_inline(v)));
                }
            }
            lines.join("\n")
        }
        YamlValue::List(items) => {
            if items.is_empty() {
                return format!("{pad}[]");
            }
            let mut lines = Vec::new();
            for item in items {
                if item.is_non_empty_container() {
                    lines.push(format!("{pad}-"));
                    lines.push(dump_yaml(item, indent + 1));
                } else {
                    lines.push(format!("{pad}- {}", yaml_inline(item)));
                }
            }
            lines.join("\n")
        }
        other => format!("{pad}{}", yaml_inline(other)),
    }
}

fn yaml_inline(value: &YamlValue) -> String {
    match value {
        YamlValue::Null => "null".into(),
        YamlValue::Bool(true) => "true".into(),
        YamlValue::Bool(false) => "false".into(),
        YamlValue::Int(i) => i.to_string(),
        YamlValue::Float(f) => format_yaml_float(*f),
        YamlValue::String(s) => yaml_scalar_str(s),
        YamlValue::List(_) => "[]".into(),
        YamlValue::Map(_) => "{}".into(),
    }
}

fn format_yaml_float(value: f64) -> String {
    if !value.is_finite() {
        return yaml_scalar_str(&value.to_string());
    }
    let rendered = if value.fract() == 0.0 && value.abs() < 1e16 {
        format!("{value:.1}")
    } else {
        format!("{value}")
    };
    if let Some((mantissa, exp)) = rendered.split_once('e')
        && !mantissa.contains('.')
    {
        return format!("{mantissa}.0e{exp}");
    }
    rendered
}

fn yaml_scalar_str(s: &str) -> String {
    let is_safe_bare = !s.is_empty()
        && s == s.trim()
        && s.chars()
            .next()
            .is_some_and(|c| c.is_ascii_alphabetic() || c == '_')
        && s.chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, ' ' | '_' | '.' | '/' | '-'))
        && !matches!(
            s.to_ascii_lowercase().as_str(),
            "null" | "true" | "false" | "yes" | "no" | "on" | "off" | "y" | "n"
        );

    if is_safe_bare {
        return s.to_string();
    }

    let mut out = String::with_capacity(s.len() + 2);
    out.push('"');
    for ch in s.chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if is_yaml_control_or_nonchar(c) => {
                let code = u32::from(c);
                let _ = write!(out, "\\u{code:04x}");
            }
            other => out.push(other),
        }
    }
    out.push('"');
    out
}

fn is_yaml_control_or_nonchar(ch: char) -> bool {
    let code = u32::from(ch);
    code <= 0x1F
        || (0x7F..=0x9F).contains(&code)
        || matches!(code, 0x2028 | 0x2029 | 0xFFFE | 0xFFFF)
}

fn strip_html_comments(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut rest = input;
    while let Some(start) = rest.find("<!--") {
        if let Some(before) = rest.get(..start) {
            out.push_str(before);
        }
        let after_open = rest.get(start + 4..).unwrap_or("");
        if let Some(end) = after_open.find("-->") {
            rest = after_open.get(end + 3..).unwrap_or("");
        } else {
            out.push_str("<!--");
            rest = after_open;
            break;
        }
    }
    out.push_str(rest);
    out
}

fn is_non_ocr_docintel_stream(info: &StreamInfo) -> bool {
    let non_ocr = [
        DocumentIntelligenceFileType::Docx,
        DocumentIntelligenceFileType::Pptx,
        DocumentIntelligenceFileType::Xlsx,
        DocumentIntelligenceFileType::Html,
    ];
    let ext = info.extension.as_deref();
    let mime = info.mimetype_essence();
    non_ocr.iter().any(|ft| {
        ext.is_some_and(|e| ft.extensions().contains(&e))
            || mime.is_some_and(|m| ft.mime_prefixes().iter().any(|p| m.starts_with(p)))
    })
}

// ---------------------------------------------------------------------------
// Azure Content Understanding Converter
// ---------------------------------------------------------------------------

/// Modality categories used by [`ContentUnderstandingConverter`] for analyzer routing.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ContentUnderstandingModality {
    /// Text and office documents (also compatible with image inputs).
    Document,
    /// Raster image files.
    Image,
    /// Audio recordings.
    Audio,
    /// Video containers.
    Video,
}

impl ContentUnderstandingModality {
    /// Canonical lowercase modality name matching upstream MarkItDown (`"document"`,
    /// `"image"`, `"audio"`, `"video"`).
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Document => "document",
            Self::Image => "image",
            Self::Audio => "audio",
            Self::Video => "video",
        }
    }

    /// Default prebuilt analyzer ID selected for this modality when no compatible
    /// custom analyzer is configured.
    pub fn default_prebuilt_analyzer(self) -> &'static str {
        match self {
            Self::Document | Self::Image => "prebuilt-documentSearch",
            Self::Video => "prebuilt-videoSearch",
            Self::Audio => "prebuilt-audioSearch",
        }
    }

    /// Return `true` when an analyzer with modality `self` can process a file with
    /// `file_modality` (document analyzers accept both document and image inputs).
    pub fn is_compatible_with_file(self, file_modality: Self) -> bool {
        match self {
            Self::Document => matches!(file_modality, Self::Document | Self::Image),
            other => other == file_modality,
        }
    }
}

/// File types supported by [`ContentUnderstandingConverter`], matching Microsoft
/// MarkItDown `v0.1.10`'s `ContentUnderstandingFileType`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ContentUnderstandingFileType {
    /// PDF document (`.pdf`).
    Pdf,
    /// Word document (`.docx`).
    Docx,
    /// PowerPoint presentation (`.pptx`).
    Pptx,
    /// Excel workbook (`.xlsx`).
    Xlsx,
    /// HTML document (`.html`).
    Html,
    /// Plain text (`.txt`).
    Txt,
    /// Markdown text (`.md`).
    Md,
    /// Rich Text Format (`.rtf`).
    Rtf,
    /// XML document (`.xml`).
    Xml,
    /// RFC 822 email (`.eml`).
    Eml,
    /// Outlook message (`.msg`).
    Msg,
    /// JPEG image (`.jpg`, `.jpeg`, `.jpe`).
    Jpeg,
    /// PNG image (`.png`).
    Png,
    /// BMP image (`.bmp`).
    Bmp,
    /// TIFF image (`.tiff`, `.tif`).
    Tiff,
    /// HEIF/HEIC image (`.heif`, `.heic`).
    Heif,
    /// MP4 video (`.mp4`).
    Mp4,
    /// M4V video (`.m4v`).
    M4v,
    /// QuickTime video (`.mov`).
    Mov,
    /// AVI video (`.avi`).
    Avi,
    /// Matroska video (`.mkv`).
    Mkv,
    /// WebM video (`.webm`).
    Webm,
    /// Flash video (`.flv`).
    Flv,
    /// Windows Media video (`.wmv`).
    Wmv,
    /// WAV audio (`.wav`).
    Wav,
    /// MP3 audio (`.mp3`).
    Mp3,
    /// M4A audio (`.m4a`).
    M4a,
    /// FLAC audio (`.flac`).
    Flac,
    /// OGG audio (`.ogg`).
    Ogg,
    /// AAC audio (`.aac`).
    Aac,
    /// Windows Media audio (`.wma`).
    Wma,
}

impl ContentUnderstandingFileType {
    /// All 31 file types supported by Content Understanding (default set when no
    /// restriction is specified).
    pub fn all() -> Vec<Self> {
        vec![
            Self::Pdf,
            Self::Docx,
            Self::Pptx,
            Self::Xlsx,
            Self::Html,
            Self::Txt,
            Self::Md,
            Self::Rtf,
            Self::Xml,
            Self::Eml,
            Self::Msg,
            Self::Jpeg,
            Self::Png,
            Self::Bmp,
            Self::Tiff,
            Self::Heif,
            Self::Mp4,
            Self::M4v,
            Self::Mov,
            Self::Avi,
            Self::Mkv,
            Self::Webm,
            Self::Flv,
            Self::Wmv,
            Self::Wav,
            Self::Mp3,
            Self::M4a,
            Self::Flac,
            Self::Ogg,
            Self::Aac,
            Self::Wma,
        ]
    }

    /// Parse a CLI / enum value name (e.g. `"pdf"`, `"webm"`, `"m4v"`), case-insensitively.
    pub fn from_str_name(value: &str) -> Option<Self> {
        match value.trim().to_ascii_lowercase().as_str() {
            "pdf" => Some(Self::Pdf),
            "docx" => Some(Self::Docx),
            "pptx" => Some(Self::Pptx),
            "xlsx" => Some(Self::Xlsx),
            "html" => Some(Self::Html),
            "txt" => Some(Self::Txt),
            "md" => Some(Self::Md),
            "rtf" => Some(Self::Rtf),
            "xml" => Some(Self::Xml),
            "eml" => Some(Self::Eml),
            "msg" => Some(Self::Msg),
            "jpeg" => Some(Self::Jpeg),
            "png" => Some(Self::Png),
            "bmp" => Some(Self::Bmp),
            "tiff" => Some(Self::Tiff),
            "heif" => Some(Self::Heif),
            "mp4" => Some(Self::Mp4),
            "m4v" => Some(Self::M4v),
            "mov" => Some(Self::Mov),
            "avi" => Some(Self::Avi),
            "mkv" => Some(Self::Mkv),
            "webm" => Some(Self::Webm),
            "flv" => Some(Self::Flv),
            "wmv" => Some(Self::Wmv),
            "wav" => Some(Self::Wav),
            "mp3" => Some(Self::Mp3),
            "m4a" => Some(Self::M4a),
            "flac" => Some(Self::Flac),
            "ogg" => Some(Self::Ogg),
            "aac" => Some(Self::Aac),
            "wma" => Some(Self::Wma),
            _ => None,
        }
    }

    /// Canonical lowercase enum identifier matching MarkItDown's `ContentUnderstandingFileType`.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Pdf => "pdf",
            Self::Docx => "docx",
            Self::Pptx => "pptx",
            Self::Xlsx => "xlsx",
            Self::Html => "html",
            Self::Txt => "txt",
            Self::Md => "md",
            Self::Rtf => "rtf",
            Self::Xml => "xml",
            Self::Eml => "eml",
            Self::Msg => "msg",
            Self::Jpeg => "jpeg",
            Self::Png => "png",
            Self::Bmp => "bmp",
            Self::Tiff => "tiff",
            Self::Heif => "heif",
            Self::Mp4 => "mp4",
            Self::M4v => "m4v",
            Self::Mov => "mov",
            Self::Avi => "avi",
            Self::Mkv => "mkv",
            Self::Webm => "webm",
            Self::Flv => "flv",
            Self::Wmv => "wmv",
            Self::Wav => "wav",
            Self::Mp3 => "mp3",
            Self::M4a => "m4a",
            Self::Flac => "flac",
            Self::Ogg => "ogg",
            Self::Aac => "aac",
            Self::Wma => "wma",
        }
    }

    /// Modality category for this file type.
    pub fn modality(self) -> ContentUnderstandingModality {
        match self {
            Self::Pdf
            | Self::Docx
            | Self::Pptx
            | Self::Xlsx
            | Self::Html
            | Self::Txt
            | Self::Md
            | Self::Rtf
            | Self::Xml
            | Self::Eml
            | Self::Msg => ContentUnderstandingModality::Document,
            Self::Jpeg | Self::Png | Self::Bmp | Self::Tiff | Self::Heif => {
                ContentUnderstandingModality::Image
            }
            Self::Mp4
            | Self::M4v
            | Self::Mov
            | Self::Avi
            | Self::Mkv
            | Self::Webm
            | Self::Flv
            | Self::Wmv => ContentUnderstandingModality::Video,
            Self::Wav | Self::Mp3 | Self::M4a | Self::Flac | Self::Ogg | Self::Aac | Self::Wma => {
                ContentUnderstandingModality::Audio
            }
        }
    }

    /// Recognized lowercase file extensions for this file type.
    pub fn extensions(self) -> &'static [&'static str] {
        match self {
            Self::Pdf => &[".pdf"],
            Self::Docx => &[".docx"],
            Self::Pptx => &[".pptx"],
            Self::Xlsx => &[".xlsx"],
            Self::Html => &[".html"],
            Self::Txt => &[".txt"],
            Self::Md => &[".md"],
            Self::Rtf => &[".rtf"],
            Self::Xml => &[".xml"],
            Self::Eml => &[".eml"],
            Self::Msg => &[".msg"],
            Self::Jpeg => &[".jpg", ".jpeg", ".jpe"],
            Self::Png => &[".png"],
            Self::Bmp => &[".bmp"],
            Self::Tiff => &[".tiff"],
            Self::Heif => &[".heif", ".heic"],
            Self::Mp4 => &[".mp4"],
            Self::M4v => &[".m4v"],
            Self::Mov => &[".mov"],
            Self::Avi => &[".avi"],
            Self::Mkv => &[".mkv"],
            Self::Webm => &[".webm"],
            Self::Flv => &[".flv"],
            Self::Wmv => &[".wmv"],
            Self::Wav => &[".wav"],
            Self::Mp3 => &[".mp3"],
            Self::M4a => &[".m4a"],
            Self::Flac => &[".flac"],
            Self::Ogg => &[".ogg"],
            Self::Aac => &[".aac"],
            Self::Wma => &[".wma"],
        }
    }

    /// Recognized MIME prefixes for this file type.
    pub fn mime_prefixes(self) -> &'static [&'static str] {
        match self {
            Self::Pdf => &["application/pdf", "application/x-pdf"],
            Self::Docx => {
                &["application/vnd.openxmlformats-officedocument.wordprocessingml.document"]
            }
            Self::Pptx => &["application/vnd.openxmlformats-officedocument.presentationml"],
            Self::Xlsx => &["application/vnd.openxmlformats-officedocument.spreadsheetml.sheet"],
            Self::Html => &["text/html", "application/xhtml+xml"],
            Self::Txt => &["text/plain"],
            Self::Md => &["text/markdown"],
            Self::Rtf => &["text/rtf", "application/rtf"],
            Self::Xml => &["text/xml", "application/xml"],
            Self::Eml => &["message/rfc822"],
            Self::Msg => &["application/vnd.ms-outlook"],
            Self::Jpeg => &["image/jpeg"],
            Self::Png => &["image/png"],
            Self::Bmp => &["image/bmp"],
            Self::Tiff => &["image/tiff"],
            Self::Heif => &["image/heif", "image/heic"],
            Self::Mp4 => &["video/mp4"],
            Self::M4v => &["video/x-m4v"],
            Self::Mov => &["video/quicktime"],
            Self::Avi => &["video/x-msvideo"],
            Self::Mkv => &["video/x-matroska"],
            Self::Webm => &["video/webm"],
            Self::Flv => &["video/x-flv"],
            Self::Wmv => &["video/x-ms-wmv"],
            Self::Wav => &["audio/wav", "audio/x-wav"],
            Self::Mp3 => &["audio/mpeg", "audio/mp3"],
            Self::M4a => &["audio/mp4", "audio/m4a", "audio/x-m4a"],
            Self::Flac => &["audio/flac", "audio/x-flac"],
            Self::Ogg => &["audio/ogg"],
            Self::Aac => &["audio/aac"],
            Self::Wma => &["audio/x-ms-wma"],
        }
    }
}

/// Canonicalize a MIME type for Azure Content Understanding, resolving legacy `x-*`
/// aliases (`audio/x-wav`, `audio/x-flac`, `audio/x-m4a`, `video/x-m4v`).
pub fn canonical_cu_mime_type(mimetype: Option<&str>) -> String {
    let cleaned = mimetype
        .unwrap_or("")
        .split(';')
        .next()
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase();
    if cleaned.is_empty() {
        return "application/octet-stream".into();
    }
    match cleaned.as_str() {
        "audio/x-wav" => "audio/wav".into(),
        "audio/x-flac" => "audio/flac".into(),
        "audio/x-m4a" => "audio/mp4".into(),
        "video/x-m4v" => "video/mp4".into(),
        _ => cleaned,
    }
}

/// Detect a supported [`ContentUnderstandingFileType`] from `info`'s extension or MIME
/// type, respecting an optional `allowed` subset.
pub fn detect_cu_file_type(
    info: &StreamInfo,
    allowed: Option<&[ContentUnderstandingFileType]>,
) -> Option<ContentUnderstandingFileType> {
    let is_allowed = |ft: ContentUnderstandingFileType| match allowed {
        Some(list) => list.contains(&ft),
        None => true,
    };

    if let Some(ext) = info.extension.as_deref() {
        let lower = ext.to_ascii_lowercase();
        for ft in ContentUnderstandingFileType::all() {
            if ft.extensions().contains(&lower.as_str()) && is_allowed(ft) {
                return Some(ft);
            }
        }
    }

    let cleaned_mime = info
        .mimetype
        .as_deref()
        .unwrap_or("")
        .split(';')
        .next()
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase();
    if cleaned_mime.is_empty() {
        return None;
    }

    for ft in ContentUnderstandingFileType::all() {
        if !is_allowed(ft) {
            continue;
        }
        if ft
            .mime_prefixes()
            .iter()
            .any(|prefix| cleaned_mime.starts_with(prefix))
        {
            return Some(ft);
        }
    }
    None
}

/// Resolve the canonical `Content-Type` sent to Azure Content Understanding, keeping
/// `file_type` as the single source of truth when caller `mimetype` conflicts.
pub fn content_type_for_cu(
    file_type: ContentUnderstandingFileType,
    mimetype: Option<&str>,
) -> String {
    let prefixes = file_type.mime_prefixes();
    let canonical = canonical_cu_mime_type(mimetype);

    if !prefixes.is_empty()
        && canonical != "application/octet-stream"
        && prefixes.iter().any(|prefix| canonical.starts_with(prefix))
    {
        return canonical;
    }
    if let Some(&first_prefix) = prefixes.first() {
        return canonical_cu_mime_type(Some(first_prefix));
    }
    canonical
}

/// Look up the modality of a known prebuilt Azure Content Understanding analyzer without
/// making a network call.
pub fn known_prebuilt_cu_modality(analyzer_id: &str) -> Option<ContentUnderstandingModality> {
    match analyzer_id {
        "prebuilt-documentSearch"
        | "prebuilt-layout"
        | "prebuilt-read"
        | "prebuilt-document"
        | "prebuilt-invoice"
        | "prebuilt-receipt"
        | "prebuilt-receipt.generic"
        | "prebuilt-receipt.hotel"
        | "prebuilt-idDocument"
        | "prebuilt-idDocument.generic"
        | "prebuilt-idDocument.passport"
        | "prebuilt-healthInsuranceCard.us"
        | "prebuilt-contract"
        | "prebuilt-creditCard"
        | "prebuilt-creditMemo"
        | "prebuilt-bankStatement.us"
        | "prebuilt-check.us"
        | "prebuilt-purchaseOrder"
        | "prebuilt-procurement"
        | "prebuilt-payStub.us"
        | "prebuilt-utilityBill"
        | "prebuilt-marriageCertificate.us"
        | "prebuilt-documentFieldSchema"
        | "prebuilt-documentFields"
        | "prebuilt-tax.us"
        | "prebuilt-tax.us.w2"
        | "prebuilt-tax.us.w4"
        | "prebuilt-tax.us.1040"
        | "prebuilt-mortgage.us"
        | "prebuilt-mortgage.us.1003"
        | "prebuilt-mortgage.us.closingDisclosure" => Some(ContentUnderstandingModality::Document),
        "prebuilt-image" | "prebuilt-imageSearch" => Some(ContentUnderstandingModality::Image),
        "prebuilt-audio" | "prebuilt-audioSearch" | "prebuilt-callCenter" => {
            Some(ContentUnderstandingModality::Audio)
        }
        "prebuilt-video" | "prebuilt-videoSearch" | "prebuilt-videoSynopsis" => {
            Some(ContentUnderstandingModality::Video)
        }
        _ => None,
    }
}

/// Map a Content Understanding `baseAnalyzerId` to its [`ContentUnderstandingModality`].
pub fn base_analyzer_modality(base_analyzer_id: Option<&str>) -> ContentUnderstandingModality {
    match base_analyzer_id {
        Some("prebuilt-image") => ContentUnderstandingModality::Image,
        Some("prebuilt-audio") => ContentUnderstandingModality::Audio,
        Some("prebuilt-video") => ContentUnderstandingModality::Video,
        _ => ContentUnderstandingModality::Document,
    }
}

/// Resolve the modality of `analyzer_id` from the built-in prebuilt cache or via
/// [`ContentUnderstandingClient::get_analyzer_base_id`].
///
/// # Errors
///
/// Returns [`Error::Conversion`] if an unknown/custom analyzer cannot be resolved.
pub fn resolve_cu_analyzer_modality(
    client: Option<&dyn ContentUnderstandingClient>,
    analyzer_id: &str,
) -> Result<ContentUnderstandingModality> {
    if let Some(modality) = known_prebuilt_cu_modality(analyzer_id) {
        return Ok(modality);
    }
    let Some(c) = client else {
        return Err(Error::Conversion(format!(
            "failed to resolve analyzer '{analyzer_id}': no content understanding client configured"
        )));
    };
    let base_id = c.get_analyzer_base_id(analyzer_id).map_err(|e| {
        Error::Conversion(format!("failed to resolve analyzer '{analyzer_id}': {e}"))
    })?;
    Ok(base_analyzer_modality(base_id.as_deref()))
}

/// Configuration for [`ContentUnderstandingConverter`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ContentUnderstandingConfig {
    /// Azure Content Understanding HTTPS endpoint.
    /// The REST client only polls the same origin and does not follow redirects.
    pub endpoint: String,
    /// Optional Azure subscription key (`Ocp-Apim-Subscription-Key`).
    pub api_key: Option<String>,
    /// Optional Entra ID / OAuth2 Bearer token (`Authorization: Bearer ...`).
    pub bearer_token: Option<String>,
    /// Content Understanding REST API version (default `"2025-11-01"`).
    pub api_version: String,
    /// Optional custom or prebuilt analyzer ID for compatible modalities.
    pub analyzer_id: Option<String>,
    /// Optional pre-resolved modality for `analyzer_id` (avoids network lookup when set).
    pub analyzer_modality: Option<ContentUnderstandingModality>,
    /// Accepted file types (defaults to all 31 supported types).
    pub file_types: Vec<ContentUnderstandingFileType>,
    /// Optional HTTP request timeout.
    pub timeout: Option<Duration>,
}

impl ContentUnderstandingConfig {
    /// Build a configuration for `endpoint` accepting all 31 supported file types.
    pub fn new(endpoint: impl Into<String>) -> Self {
        Self {
            endpoint: endpoint.into(),
            api_key: None,
            bearer_token: None,
            api_version: DEFAULT_CU_API_VERSION.into(),
            analyzer_id: None,
            analyzer_modality: None,
            file_types: ContentUnderstandingFileType::all(),
            timeout: Some(Duration::from_secs(120)),
        }
    }

    /// Build a configuration from environment variables (`MARKITDOWN_CU_ENDPOINT` or
    /// `MARKITFAST_CU_ENDPOINT`, plus optional `AZURE_API_KEY` and `MARKITFAST_CU_ANALYZER_ID`).
    ///
    /// Returns `None` when no endpoint is configured.
    pub fn from_env() -> Option<Self> {
        let endpoint = std::env::var("MARKITDOWN_CU_ENDPOINT")
            .ok()
            .or_else(|| std::env::var("MARKITFAST_CU_ENDPOINT").ok())
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())?;
        let mut cfg = Self::new(endpoint);
        cfg.api_key = std::env::var("AZURE_API_KEY")
            .ok()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty());
        cfg.analyzer_id = std::env::var("MARKITFAST_CU_ANALYZER_ID")
            .ok()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty());
        Some(cfg)
    }
}

/// Request payload passed to a [`ContentUnderstandingClient`].
#[derive(Debug, Clone)]
pub struct ContentUnderstandingRequest<'a> {
    /// Resolved analyzer ID selected via modality-aware routing.
    pub analyzer_id: &'a str,
    /// Raw document, image, audio, or video bytes.
    pub bytes: &'a [u8],
    /// Canonical `Content-Type` resolved from the detected file type.
    pub content_type: String,
    /// Stream metadata for the input.
    pub stream_info: &'a StreamInfo,
}

/// Single content item returned inside Azure Content Understanding `result.contents`.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct ContentUnderstandingContentItem {
    /// MIME type reported for this analyzed item (e.g. `"application/pdf"`).
    pub mime_type: Option<String>,
    /// Extracted Markdown body for this item.
    pub markdown: String,
    /// Optional structured fields map (`{ fieldName: { valueString: ... } }`).
    pub fields: serde_json::Map<String, serde_json::Value>,
}

/// Response returned by a [`ContentUnderstandingClient`].
#[derive(Debug, Clone, Default, PartialEq)]
pub struct ContentUnderstandingResponse {
    /// Analyzed content items (`result.contents`).
    pub contents: Vec<ContentUnderstandingContentItem>,
}

/// Extension hook for Azure Content Understanding backends (REST client, Azure SDK
/// bridge, or offline test mocks).
pub trait ContentUnderstandingClient: Send + Sync {
    /// Fetch `baseAnalyzerId` for a custom/unknown `analyzer_id`.
    ///
    /// # Errors
    ///
    /// Returns [`Error`] if the analyzer does not exist or the lookup fails.
    fn get_analyzer_base_id(&self, analyzer_id: &str) -> Result<Option<String>>;

    /// Submit binary bytes to `request.analyzer_id` and return analyzed contents.
    ///
    /// # Errors
    ///
    /// Returns [`Error`] on network, authentication, or service failures.
    fn analyze_binary(
        &self,
        request: &ContentUnderstandingRequest<'_>,
    ) -> Result<ContentUnderstandingResponse>;
}

/// Optional Azure Content Understanding converter matching MarkItDown `v0.1.10`.
///
/// When unconfigured (`ContentUnderstandingConverter::unconfigured()` / `Default`),
/// [`Converter::accepts`] always returns `false` so local files are never intercepted
/// and zero network calls are ever made.
#[derive(Default)]
pub struct ContentUnderstandingConverter {
    config: Option<ContentUnderstandingConfig>,
    client: Option<Arc<dyn ContentUnderstandingClient>>,
}

impl fmt::Debug for ContentUnderstandingConverter {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ContentUnderstandingConverter")
            .field("configured", &self.is_configured())
            .field("has_custom_client", &self.client.is_some())
            .finish()
    }
}

impl ContentUnderstandingConverter {
    /// Create an unconfigured instance that never accepts any input.
    pub fn unconfigured() -> Self {
        Self {
            config: None,
            client: None,
        }
    }

    /// Create a converter configured with `config`.
    ///
    /// If `config.endpoint` is blank, returns an unconfigured converter.
    pub fn new(mut config: ContentUnderstandingConfig) -> Self {
        if config.endpoint.trim().is_empty() {
            return Self::unconfigured();
        }
        if config.analyzer_modality.is_none()
            && let Some(id) = config.analyzer_id.as_deref()
        {
            config.analyzer_modality = known_prebuilt_cu_modality(id);
        }
        Self {
            config: Some(config),
            client: None,
        }
    }

    /// Create a configured converter backed by a custom [`ContentUnderstandingClient`],
    /// resolving any custom `analyzer_id`'s modality immediately (matching MarkItDown's
    /// init-time resolution).
    ///
    /// # Errors
    ///
    /// Returns [`Error::Conversion`] if `config.analyzer_id` is custom/unknown and
    /// `client.get_analyzer_base_id(...)` fails.
    pub fn with_client(
        mut config: ContentUnderstandingConfig,
        client: Arc<dyn ContentUnderstandingClient>,
    ) -> Result<Self> {
        if config.endpoint.trim().is_empty() {
            return Ok(Self::unconfigured());
        }
        if config.analyzer_modality.is_none()
            && let Some(id) = config.analyzer_id.as_deref()
        {
            let resolved = resolve_cu_analyzer_modality(Some(client.as_ref()), id)?;
            config.analyzer_modality = Some(resolved);
        }
        Ok(Self {
            config: Some(config),
            client: Some(client),
        })
    }

    /// Create a converter from `MARKITDOWN_CU_ENDPOINT` / `MARKITFAST_CU_ENDPOINT`,
    /// or [`Self::unconfigured`] if unset.
    pub fn from_env() -> Self {
        match ContentUnderstandingConfig::from_env() {
            Some(cfg) => Self::new(cfg),
            None => Self::unconfigured(),
        }
    }

    /// Returns `true` when an Azure Content Understanding endpoint is configured.
    pub fn is_configured(&self) -> bool {
        self.config
            .as_ref()
            .is_some_and(|cfg| !cfg.endpoint.trim().is_empty())
    }

    /// Access the active configuration, if configured.
    pub fn config(&self) -> Option<&ContentUnderstandingConfig> {
        self.config.as_ref()
    }

    /// Select the analyzer ID for `file_type` using modality-aware routing.
    pub fn select_analyzer_id(&self, file_type: ContentUnderstandingFileType) -> String {
        let file_modality = file_type.modality();
        if let Some(cfg) = &self.config
            && let (Some(custom_id), Some(analyzer_mod)) =
                (cfg.analyzer_id.as_deref(), cfg.analyzer_modality)
            && analyzer_mod.is_compatible_with_file(file_modality)
        {
            return custom_id.to_string();
        }
        file_modality.default_prebuilt_analyzer().to_string()
    }
}

impl Converter for ContentUnderstandingConverter {
    fn accepts(&self, info: &StreamInfo) -> bool {
        let Some(cfg) = &self.config else {
            return false;
        };
        if cfg.endpoint.trim().is_empty() {
            return false;
        }
        detect_cu_file_type(info, Some(&cfg.file_types)).is_some()
    }

    fn priority(&self) -> f64 {
        PRIORITY_SPECIFIC_FILE_FORMAT
    }

    fn convert(
        &self,
        bytes: &[u8],
        info: &StreamInfo,
        options: &ConversionOptions,
    ) -> Result<DocumentConverterResult> {
        let Some(cfg) = &self.config else {
            return Err(Error::MissingDependency(
                "content understanding endpoint is not configured".into(),
            ));
        };
        let Some(file_type) = detect_cu_file_type(info, Some(&cfg.file_types)) else {
            return Err(Error::Conversion(
                "unsupported file type for content understanding conversion".into(),
            ));
        };

        let analyzer_id = self.select_analyzer_id(file_type);
        let content_type = content_type_for_cu(file_type, info.mimetype.as_deref());
        let req = ContentUnderstandingRequest {
            analyzer_id: &analyzer_id,
            bytes,
            content_type,
            stream_info: info,
        };

        let response = if let Some(client) = &self.client {
            client.analyze_binary(&req)?
        } else {
            analyze_cu_via_rest(cfg, &req, options)?
        };

        let markdown_text = format_cu_result(&response);
        Ok(DocumentConverterResult::new(markdown_text))
    }
}

#[cfg(not(feature = "llm"))]
fn analyze_cu_via_rest(
    _cfg: &ContentUnderstandingConfig,
    _req: &ContentUnderstandingRequest<'_>,
    _options: &ConversionOptions,
) -> Result<ContentUnderstandingResponse> {
    Err(Error::FeatureDisabled {
        feature: "llm",
        format: "azure-content-understanding".into(),
    })
}

#[cfg(feature = "llm")]
fn analyze_cu_via_rest(
    cfg: &ContentUnderstandingConfig,
    req: &ContentUnderstandingRequest<'_>,
    options: &ConversionOptions,
) -> Result<ContentUnderstandingResponse> {
    let analyze_url = build_cu_analyze_url(cfg, req.analyzer_id)?;
    let timeout = options.timeout.or(cfg.timeout);
    let agent = build_azure_agent(timeout);
    let user_agent = format!("markitfast-cu/{}", env!("CARGO_PKG_VERSION"));

    let mut http_req = agent
        .post(&analyze_url)
        .header("Content-Type", &req.content_type)
        .header("User-Agent", &user_agent);
    if let Some(key) = cfg.api_key.as_deref().filter(|k| !k.trim().is_empty()) {
        http_req = http_req.header("Ocp-Apim-Subscription-Key", key);
    } else if let Some(token) = cfg.bearer_token.as_deref().filter(|t| !t.trim().is_empty()) {
        http_req = http_req.header("Authorization", &format!("Bearer {token}"));
    }

    let response = http_req
        .send(req.bytes)
        .map_err(|e| Error::Conversion(format!("content understanding request failed: {e}")))?;
    let status = response.status().as_u16();
    let op_location = response
        .headers()
        .get("operation-location")
        .and_then(|v| v.to_str().ok());

    if status == 202 {
        let Some(poll_url) = op_location else {
            return Err(Error::Conversion(
                "content understanding 202 response missing Operation-Location header".into(),
            ));
        };
        let poll_url = azure_poll_url(&cfg.endpoint, poll_url)?;
        return poll_cu_operation(&agent, cfg, &poll_url, &user_agent, timeout);
    }

    let raw =
        crate::limits::read_bounded(response.into_body().into_reader(), MAX_SERVICE_HTTP_BYTES)?;
    let text = std::str::from_utf8(&raw).map_err(|e| {
        Error::Conversion(format!("content understanding response is not UTF-8: {e}"))
    })?;
    parse_cu_analyze_json(text)
}

#[cfg(feature = "llm")]
fn poll_cu_operation(
    agent: &ureq::Agent,
    cfg: &ContentUnderstandingConfig,
    poll_url: &str,
    user_agent: &str,
    timeout: Option<Duration>,
) -> Result<ContentUnderstandingResponse> {
    let deadline = timeout.and_then(|d| std::time::Instant::now().checked_add(d));
    const MAX_POLLS: usize = 60;

    for attempt in 0..MAX_POLLS {
        if let Some(dl) = deadline
            && std::time::Instant::now() >= dl
        {
            return Err(Error::Timeout {
                limit: timeout.unwrap_or(Duration::ZERO),
            });
        }
        let mut req = agent.get(poll_url).header("User-Agent", user_agent);
        if let Some(key) = cfg.api_key.as_deref().filter(|k| !k.trim().is_empty()) {
            req = req.header("Ocp-Apim-Subscription-Key", key);
        } else if let Some(token) = cfg.bearer_token.as_deref().filter(|t| !t.trim().is_empty()) {
            req = req.header("Authorization", &format!("Bearer {token}"));
        }

        let resp = req
            .call()
            .map_err(|e| Error::Conversion(format!("content understanding poll failed: {e}")))?;
        let raw =
            crate::limits::read_bounded(resp.into_body().into_reader(), MAX_SERVICE_HTTP_BYTES)?;
        let text = std::str::from_utf8(&raw).map_err(|e| {
            Error::Conversion(format!(
                "content understanding poll response is not UTF-8: {e}"
            ))
        })?;
        let val: serde_json::Value = serde_json::from_str(text).map_err(|e| {
            Error::Conversion(format!("invalid content understanding poll JSON: {e}"))
        })?;
        let op_status = val
            .get("status")
            .and_then(serde_json::Value::as_str)
            .unwrap_or("");
        match op_status {
            "Succeeded" | "succeeded" => return extract_cu_response_from_json(&val),
            "Failed" | "failed" => {
                let detail = val
                    .get("error")
                    .and_then(|e| e.get("message"))
                    .and_then(serde_json::Value::as_str)
                    .unwrap_or("content understanding operation failed");
                return Err(Error::Conversion(format!(
                    "content understanding failed: {detail}"
                )));
            }
            "Running" | "running" | "NotStarted" | "notStarted" if attempt + 1 < MAX_POLLS => {
                std::thread::sleep(Duration::from_millis(250));
            }
            _ => {
                return Err(Error::Conversion(format!(
                    "unexpected content understanding operation status: {op_status}"
                )));
            }
        }
    }

    Err(Error::Conversion(
        "content understanding polling exceeded maximum attempts".into(),
    ))
}

/// Build the Azure Content Understanding `:analyzeBinary` REST URL.
///
/// # Errors
///
/// Returns [`Error::Conversion`] unless `cfg.endpoint` is a valid HTTPS URL
/// without embedded credentials or a fragment.
pub fn build_cu_analyze_url(cfg: &ContentUnderstandingConfig, analyzer_id: &str) -> Result<String> {
    let path = format!("contentunderstanding/analyzers/{analyzer_id}:analyzeBinary");
    let mut parsed = azure_analyze_url(&cfg.endpoint, &path)?;
    parsed
        .query_pairs_mut()
        .append_pair("api-version", &cfg.api_version);
    Ok(parsed.into())
}

/// Parse an Azure Content Understanding REST JSON body (`{"result": {"contents": [...]}}`
/// or top-level `{"contents": [...]}`).
///
/// # Errors
///
/// Returns [`Error::Conversion`] if `body` is not valid JSON.
pub fn parse_cu_analyze_json(body: &str) -> Result<ContentUnderstandingResponse> {
    let val: serde_json::Value = serde_json::from_str(body)
        .map_err(|e| Error::Conversion(format!("invalid content understanding JSON: {e}")))?;
    extract_cu_response_from_json(&val)
}

fn extract_cu_response_from_json(root: &serde_json::Value) -> Result<ContentUnderstandingResponse> {
    let container = root.get("result").unwrap_or(root);
    let raw_contents = container
        .get("contents")
        .and_then(serde_json::Value::as_array)
        .cloned()
        .unwrap_or_default();

    let mut contents = Vec::with_capacity(raw_contents.len());
    for item in raw_contents {
        let mime_type = item
            .get("mimeType")
            .or_else(|| item.get("mime_type"))
            .and_then(serde_json::Value::as_str)
            .map(str::to_string);
        let markdown = item
            .get("markdown")
            .and_then(serde_json::Value::as_str)
            .unwrap_or("")
            .to_string();
        let fields = item
            .get("fields")
            .and_then(serde_json::Value::as_object)
            .cloned()
            .unwrap_or_default();
        contents.push(ContentUnderstandingContentItem {
            mime_type,
            markdown,
            fields,
        });
    }
    Ok(ContentUnderstandingResponse { contents })
}

/// Format a [`ContentUnderstandingResponse`] as Markdown with YAML front matter
/// matching Azure Content Understanding's `to_llm_input()` output.
pub fn format_cu_result(response: &ContentUnderstandingResponse) -> String {
    if response.contents.is_empty() {
        return String::new();
    }

    let mut sections: Vec<String> = Vec::with_capacity(response.contents.len());
    for item in &response.contents {
        let mut fm_entries: Vec<(String, YamlValue)> = Vec::new();
        if let Some(mime) = item.mime_type.as_deref().filter(|m| !m.is_empty()) {
            fm_entries.push(("mimeType".into(), YamlValue::String(mime.to_string())));
        }

        let mut extracted_fields = BTreeMap::new();
        for (name, field_val) in &item.fields {
            let parsed = extract_docintel_field_value(field_val, 0);
            if !parsed.is_empty_for_front_matter() {
                extracted_fields.insert(name.clone(), parsed);
            }
        }
        if !extracted_fields.is_empty() {
            fm_entries.push((
                "fields".into(),
                YamlValue::Map(extracted_fields.into_iter().collect()),
            ));
        }

        let mut section = String::new();
        if !fm_entries.is_empty() {
            let yaml_body = dump_yaml(&YamlValue::Map(fm_entries), 0);
            let _ = write!(section, "---\n{yaml_body}\n---\n\n");
        }
        section.push_str(&item.markdown);
        sections.push(section);
    }

    sections.join("\n\n")
}

// ---------------------------------------------------------------------------
// Shared HTML helpers for Bing SERP & YouTube fallback
// ---------------------------------------------------------------------------

fn is_html_stream(info: &StreamInfo) -> bool {
    matches!(info.extension.as_deref(), Some(".html" | ".htm"))
        || info
            .mimetype_essence()
            .is_some_and(|m| m.starts_with("text/html") || m.starts_with("application/xhtml"))
}

fn extract_query_param(raw_url: &str, name: &str) -> Option<String> {
    let parsed = url::Url::parse(raw_url).ok()?;
    parsed
        .query_pairs()
        .find(|(k, _)| k == name)
        .map(|(_, v)| v.into_owned())
}

fn extract_html_title(document: &Html) -> Option<String> {
    let sel = Selector::parse("title").ok()?;
    let title_elem = document.select(&sel).next()?;
    let text: String = title_elem.text().collect();
    let trimmed = text.trim();
    (!trimmed.is_empty()).then(|| trimmed.to_string())
}

struct HtmlRenderCtx {
    keep_data_uris: bool,
    decode_bing_redirects: bool,
    in_pre: bool,
    list_depth: usize,
}

fn render_html_document(document: &Html, options: &ConversionOptions) -> String {
    let mut out = String::new();
    let mut ctx = HtmlRenderCtx {
        keep_data_uris: options.keep_data_uris,
        decode_bing_redirects: false,
        in_pre: false,
        list_depth: 0,
    };

    if let Ok(body_sel) = Selector::parse("body")
        && let Some(body) = document.select(&body_sel).next()
    {
        render_children(body, &mut out, &mut ctx, 0);
        return markdown::normalize_output(out.trim());
    }
    render_children(document.root_element(), &mut out, &mut ctx, 0);
    markdown::normalize_output(out.trim())
}

fn render_children(elem: ElementRef<'_>, out: &mut String, ctx: &mut HtmlRenderCtx, depth: usize) {
    if depth >= MAX_HTML_DEPTH {
        let plain: String = elem.text().collect();
        out.push_str(&collapse_whitespace(&plain));
        return;
    }
    for child in elem.children() {
        match child.value() {
            Node::Text(text) => {
                if ctx.in_pre {
                    out.push_str(text);
                } else {
                    append_collapsed_text(out, text);
                }
            }
            Node::Element(_) => {
                if let Some(child_elem) = ElementRef::wrap(child) {
                    render_element(child_elem, out, ctx, depth + 1);
                }
            }
            _ => {}
        }
    }
}

fn render_element(elem: ElementRef<'_>, out: &mut String, ctx: &mut HtmlRenderCtx, depth: usize) {
    if depth >= MAX_HTML_DEPTH {
        let plain: String = elem.text().collect();
        out.push_str(&collapse_whitespace(&plain));
        return;
    }

    let val = elem.value();
    let tag = val.name().to_ascii_lowercase();
    if matches!(
        tag.as_str(),
        "script" | "style" | "noscript" | "template" | "head"
    ) {
        return;
    }
    if ctx.decode_bing_redirects
        && val
            .classes()
            .any(|c| c.eq_ignore_ascii_case("algoslug_icon"))
    {
        return;
    }

    let add_tptt_space =
        ctx.decode_bing_redirects && val.classes().any(|c| c.eq_ignore_ascii_case("tptt"));

    match tag.as_str() {
        "h1" | "h2" | "h3" | "h4" | "h5" | "h6" => {
            let level = tag
                .as_bytes()
                .get(1)
                .and_then(|&b| b.checked_sub(b'0'))
                .unwrap_or(1);
            let mut inner = String::new();
            render_children(elem, &mut inner, ctx, depth + 1);
            let formatted = markdown::heading(level, inner.trim());
            if !formatted.is_empty() {
                ensure_newline(out);
                out.push_str(&formatted);
                out.push('\n');
            }
        }
        "p" | "div" | "section" | "article" | "header" | "footer" | "main" => {
            ensure_newline(out);
            render_children(elem, out, ctx, depth + 1);
            ensure_newline(out);
        }
        "br" => out.push('\n'),
        "hr" => {
            ensure_blank_line(out);
            out.push_str("---\n\n");
        }
        "strong" | "b" => {
            render_inline_wrapper(elem, out, ctx, depth, "**", "**");
        }
        "em" | "i" => {
            render_inline_wrapper(elem, out, ctx, depth, "*", "*");
        }
        "s" | "del" | "strike" => {
            render_inline_wrapper(elem, out, ctx, depth, "~~", "~~");
        }
        "u" => {
            render_inline_wrapper(elem, out, ctx, depth, "<u>", "</u>");
        }
        "code" => {
            let text: String = elem.text().collect();
            if ctx.in_pre {
                out.push_str(&text);
            } else if !text.is_empty() {
                out.push_str(&markdown::inline_code(&text));
            }
        }
        "pre" => {
            let mut inner = String::new();
            let prev_pre = ctx.in_pre;
            ctx.in_pre = true;
            render_children(elem, &mut inner, ctx, depth + 1);
            ctx.in_pre = prev_pre;
            ensure_blank_line(out);
            out.push_str(&markdown::code_fence(inner.trim_matches('\n'), None));
            out.push_str("\n\n");
        }
        "blockquote" => {
            let mut inner = String::new();
            render_children(elem, &mut inner, ctx, depth + 1);
            let trimmed = inner.trim();
            if !trimmed.is_empty() {
                ensure_blank_line(out);
                out.push_str(&markdown::blockquote(trimmed));
                out.push_str("\n\n");
            }
        }
        "a" => {
            let mut inner = String::new();
            render_children(elem, &mut inner, ctx, depth + 1);
            let label = inner.trim();
            if ctx.in_pre {
                out.push_str(label);
            } else if let Some(raw_href) = val.attr("href") {
                let href = if ctx.decode_bing_redirects {
                    decode_bing_redirect_url(raw_href)
                } else {
                    raw_href.to_string()
                };
                if !label.is_empty() && markdown::is_allowed_link_scheme(&href) {
                    out.push_str(&markdown::format_link(label, &href, val.attr("title")));
                } else {
                    out.push_str(label);
                }
            } else {
                out.push_str(label);
            }
        }
        "img" => {
            let raw_src = val.attr("src").unwrap_or("");
            let data_src = val.attr("data-src").unwrap_or("");
            let chosen_src = if (raw_src.is_empty()
                || (!ctx.keep_data_uris
                    && raw_src
                        .get(..5)
                        .is_some_and(|p| p.eq_ignore_ascii_case("data:"))))
                && !data_src.is_empty()
            {
                data_src
            } else {
                raw_src
            };
            let final_src = markdown::truncate_data_uri(chosen_src, ctx.keep_data_uris);
            if !final_src.is_empty() {
                let alt = val.attr("alt").unwrap_or("");
                out.push_str(&markdown::format_image(alt, &final_src, val.attr("title")));
            }
        }
        "ul" | "ol" => {
            let ordered = tag == "ol";
            ensure_newline(out);
            let mut idx = 1usize;
            for child in elem.children() {
                if let Some(li) = ElementRef::wrap(child)
                    && li.value().name().eq_ignore_ascii_case("li")
                {
                    let mut item_text = String::new();
                    ctx.list_depth += 1;
                    render_children(li, &mut item_text, ctx, depth + 1);
                    ctx.list_depth = ctx.list_depth.saturating_sub(1);
                    let trimmed = item_text.trim();
                    if !trimmed.is_empty() {
                        let marker = if ordered {
                            markdown::ListMarker::Ordered(idx)
                        } else {
                            markdown::ListMarker::Unordered
                        };
                        out.push_str(&markdown::list_item(ctx.list_depth, marker, trimmed));
                        out.push('\n');
                        idx += 1;
                    }
                }
            }
        }
        "table" => {
            render_html_table(elem, out, ctx, depth + 1);
        }
        _ => {
            render_children(elem, out, ctx, depth + 1);
        }
    }

    if add_tptt_space && !out.ends_with(' ') {
        out.push(' ');
    }
}

fn render_inline_wrapper(
    elem: ElementRef<'_>,
    out: &mut String,
    ctx: &mut HtmlRenderCtx,
    depth: usize,
    open: &str,
    close: &str,
) {
    let mut inner = String::new();
    render_children(elem, &mut inner, ctx, depth + 1);
    let trimmed = inner.trim();
    if !trimmed.is_empty() {
        let leading_space = inner.starts_with(char::is_whitespace);
        let trailing_space = inner.ends_with(char::is_whitespace);
        if leading_space && !out.is_empty() && !out.ends_with(char::is_whitespace) {
            out.push(' ');
        }
        out.push_str(open);
        out.push_str(trimmed);
        out.push_str(close);
        if trailing_space {
            out.push(' ');
        }
    }
}

fn render_html_table(
    table: ElementRef<'_>,
    out: &mut String,
    ctx: &mut HtmlRenderCtx,
    depth: usize,
) {
    let Ok(tr_sel) = Selector::parse("tr") else {
        return;
    };
    let mut rows: Vec<Vec<String>> = Vec::new();
    for tr in table.select(&tr_sel) {
        let mut row = Vec::new();
        for child in tr.children() {
            if let Some(cell) = ElementRef::wrap(child) {
                let name = cell.value().name();
                if name.eq_ignore_ascii_case("td") || name.eq_ignore_ascii_case("th") {
                    let mut cell_buf = String::new();
                    render_children(cell, &mut cell_buf, ctx, depth + 1);
                    row.push(cell_buf.trim().to_string());
                }
            }
        }
        if !row.is_empty() {
            rows.push(row);
        }
    }
    let formatted = markdown::format_table_rows(&rows);
    if !formatted.is_empty() {
        ensure_blank_line(out);
        out.push_str(&formatted);
        out.push('\n');
    }
}

fn ensure_newline(out: &mut String) {
    if !out.is_empty() && !out.ends_with('\n') {
        out.push('\n');
    }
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

fn append_collapsed_text(out: &mut String, raw: &str) {
    let mut prev_ws = out.ends_with(char::is_whitespace);
    for ch in raw.chars() {
        if ch.is_whitespace() {
            if !prev_ws {
                out.push(' ');
                prev_ws = true;
            }
        } else {
            out.push(ch);
            prev_ws = false;
        }
    }
}

fn collapse_whitespace(raw: &str) -> String {
    raw.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn decode_basic_html_entities(s: &str) -> String {
    s.replace("&amp;", "&")
        .replace("&#39;", "'")
        .replace("&apos;", "'")
        .replace("&quot;", "\"")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&nbsp;", " ")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(feature = "llm")]
    #[test]
    fn azure_polling_requires_the_configured_https_origin() {
        let endpoint = "https://EXAMPLE.org/base";
        assert_eq!(
            azure_poll_url(endpoint, "https://example.org:443/jobs/1?api-version=v1").unwrap(),
            "https://example.org/jobs/1?api-version=v1"
        );
        let custom_port = "https://example.org:8443/jobs/1";
        assert_eq!(
            azure_poll_url(custom_port, custom_port).unwrap(),
            custom_port
        );
        for location in [
            "http://example.org/jobs/1",
            "https://other.example.org/jobs/1?token=private",
            "https://user:private@example.org/jobs/1",
            "https://example.org/jobs/1#fragment",
            custom_port,
            "/jobs/1",
            "invalid",
        ] {
            let err = azure_poll_url(endpoint, location).unwrap_err();
            assert!(!err.to_string().contains("private"));
        }
    }

    #[cfg(feature = "llm")]
    #[test]
    fn azure_agent_disables_redirects_for_all_requests() {
        let agent = build_azure_agent(None);
        assert!(agent.config().https_only());
        assert_eq!(agent.config().max_redirects(), 0);
    }

    #[test]
    fn bing_redirect_url_decoding_handles_base64url_and_passthrough() {
        assert_eq!(
            decode_bing_redirect_url(
                "https://www.bing.com/ck/a?u=a1aHR0cHM6Ly9leGFtcGxlLm9yZy9ydXN0LW1hcmtkb3du"
            ),
            "https://example.org/rust-markdown"
        );
        assert_eq!(
            decode_bing_redirect_url("https://example.org/direct"),
            "https://example.org/direct"
        );
    }

    #[test]
    fn youtube_video_id_parses_all_supported_formats() {
        for url in [
            "https://www.youtube.com/watch?v=V2qZ_lgxTzg",
            "https://youtu.be/V2qZ_lgxTzg",
            "https://www.youtube.com/shorts/V2qZ_lgxTzg",
            "https://www.youtube.com/embed/V2qZ_lgxTzg",
            "https://m.youtube.com/watch?v=V2qZ_lgxTzg&t=10s",
        ] {
            assert_eq!(
                extract_youtube_video_id(url).as_deref(),
                Some("V2qZ_lgxTzg"),
                "failed for {url}"
            );
        }
        assert_eq!(
            extract_youtube_video_id("https://example.org/watch?v=1"),
            None
        );
    }

    #[test]
    fn youtube_caption_xml_parses_transcript_and_timedtext() {
        let xml = r#"<transcript><text start="0.0" dur="1.2">Hello &amp;#39;world&#39;</text><text start="1.2" dur="2.0">from Rust.</text></transcript>"#;
        assert_eq!(
            parse_youtube_caption_xml(xml).unwrap(),
            "Hello 'world' from Rust."
        );
    }

    #[test]
    fn docintel_front_matter_and_comment_stripping() {
        let docs = vec![serde_json::json!({
            "fields": {
                "VendorName": {"type": "string", "valueString": "Contoso Ltd."},
                "InvoiceTotal": {"type": "number", "valueNumber": 1250.0},
                "Note": {"type": "string", "valueString": "line1\nline2: colon"}
            }
        })];
        let out = format_docintel_result(
            "<!-- PageHeader --># Invoice\n\nBody",
            &docs,
            Some("prebuilt-invoice"),
        );
        assert!(out.starts_with("---\nmodelId: prebuilt-invoice\nfields:\n"));
        assert!(out.contains("  VendorName: Contoso Ltd.\n"));
        assert!(out.contains("  InvoiceTotal: 1250.0\n"));
        assert!(out.contains("  Note: \"line1\\nline2: colon\"\n"));
        assert!(out.contains("# Invoice\n\nBody"));
        assert!(!out.contains("PageHeader"));
    }
}
