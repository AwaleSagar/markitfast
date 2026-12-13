//! Pure-Rust image metadata extraction and optional LLM image captioning.
//!
//! Matches Microsoft MarkItDown's `ImageConverter` output contract (`Key: Value`
//! metadata lines followed by an optional `# Description:` section) without
//! invoking external `exiftool` subprocesses.

use std::fmt;
use std::fmt::Write as _;
use std::io::{Cursor, Read as _};
use std::sync::Arc;

use base64::Engine as _;
use exif::{Context, In, Reader as ExifReader, Tag, Value as ExifValue};
use flate2::read::ZlibDecoder;
use quick_xml::Reader as XmlReader;
use quick_xml::events::Event as XmlEvent;

use crate::{
    ConversionOptions, Converter, DocumentConverterResult, Error, PRIORITY_SPECIFIC_FILE_FORMAT,
    Result, StreamInfo,
};

/// File extensions handled by [`ImageConverter`].
const IMAGE_EXTENSIONS: &[&str] = &[
    ".jpg", ".jpeg", ".png", ".gif", ".webp", ".bmp", ".tiff", ".tif",
];

/// Default multimodal captioning prompt matching MarkItDown.
pub const DEFAULT_IMAGE_CAPTION_PROMPT: &str = "Write a detailed caption for this image.";

/// Upper bound on container segments/chunks scanned to prevent DoS on crafted inputs.
const MAX_CONTAINER_CHUNKS: usize = 4096;

/// Upper bound on decompressed bytes from a single PNG `zTXt` or `iTXt` chunk.
const MAX_DECOMPRESSED_TEXT_BYTES: usize = 1024 * 1024;

/// Upper bound on XML events scanned inside an XMP metadata packet.
const MAX_XMP_EVENTS: usize = 8192;

/// Upper bound on HTTP response size read from an OpenAI-compatible vision endpoint.
#[cfg(feature = "llm")]
const MAX_LLM_RESPONSE_BYTES: usize = 4 * 1024 * 1024;

/// Structured image metadata matching MarkItDown's `ImageConverter` fields.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ImageMetadata {
    /// Image dimensions formatted as `"{width}x{height}"`.
    pub image_size: Option<String>,
    /// Image title (XMP `dc:title`, PNG `Title`, EXIF `XPTitle`).
    pub title: Option<String>,
    /// Image caption or headline (XMP `photoshop:Headline`, PNG `Caption`).
    pub caption: Option<String>,
    /// Image description (EXIF `ImageDescription`, XMP `dc:description`, PNG `Description`).
    pub description: Option<String>,
    /// Keywords/tags (XMP `dc:subject`, PNG `Keywords`, EXIF `XPKeywords`).
    pub keywords: Option<String>,
    /// Artist or creator (EXIF `Artist`, XMP `dc:creator`, PNG `Artist`).
    pub artist: Option<String>,
    /// Author (XMP `pdf:Author`, PNG `Author`, EXIF `XPAuthor`).
    pub author: Option<String>,
    /// Original capture timestamp (EXIF `DateTimeOriginal`, XMP `exif:DateTimeOriginal`).
    pub date_time_original: Option<String>,
    /// Creation timestamp (EXIF `DateTimeDigitized`, PNG `Creation Time`, XMP `xmp:CreateDate`).
    pub create_date: Option<String>,
    /// Formatted GPS coordinates (`"{lat}, {lon}"`).
    pub gps_position: Option<String>,
}

impl ImageMetadata {
    /// Returns `true` when no metadata fields were extracted.
    pub fn is_empty(&self) -> bool {
        self.image_size.is_none()
            && self.title.is_none()
            && self.caption.is_none()
            && self.description.is_none()
            && self.keywords.is_none()
            && self.artist.is_none()
            && self.author.is_none()
            && self.date_time_original.is_none()
            && self.create_date.is_none()
            && self.gps_position.is_none()
    }

    /// Format extracted metadata as MarkItDown-compatible `Key: Value\n` lines in
    /// canonical field order.
    pub fn to_markdown(&self) -> String {
        let fields: [(&str, Option<&str>); 10] = [
            ("ImageSize", self.image_size.as_deref()),
            ("Title", self.title.as_deref()),
            ("Caption", self.caption.as_deref()),
            ("Description", self.description.as_deref()),
            ("Keywords", self.keywords.as_deref()),
            ("Artist", self.artist.as_deref()),
            ("Author", self.author.as_deref()),
            ("DateTimeOriginal", self.date_time_original.as_deref()),
            ("CreateDate", self.create_date.as_deref()),
            ("GPSPosition", self.gps_position.as_deref()),
        ];

        let mut out = String::new();
        for (key, val) in fields {
            if let Some(v) = val.map(str::trim).filter(|s| !s.is_empty()) {
                let _ = writeln!(out, "{key}: {v}");
            }
        }
        out
    }
}

/// Extension hook for generating AI image captions.
///
/// Implement this trait in Rust or bridge a Python `llm_client` callback in
/// `markitfast-py` so [`ImageConverter`] can emit `# Description:` sections
/// without coupling core metadata extraction to any specific HTTP client or SDK.
pub trait ImageCaptioner: Send + Sync {
    /// Generate an optional text description for `bytes` using `prompt`.
    ///
    /// Return `Ok(None)` when the model returns no caption text.
    ///
    /// # Errors
    ///
    /// Returns [`Error`] if caption generation fails; errors propagate out of
    /// [`ImageConverter::convert`] so downstream fallback converters may run.
    fn caption(&self, bytes: &[u8], info: &StreamInfo, prompt: &str) -> Result<Option<String>>;
}

/// Configuration for [`OpenAiVisionCaptioner`].
#[cfg(feature = "llm")]
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OpenAiVisionConfig {
    /// Base URL for an OpenAI-compatible API (default: `"https://api.openai.com/v1"`).
    pub base_url: String,
    /// Optional Bearer API key.
    pub api_key: Option<String>,
    /// Vision-capable model name (e.g. `"gpt-4o"`).
    pub model: String,
    /// Optional default prompt override when [`ConversionOptions::llm_prompt`] is unset.
    pub prompt: Option<String>,
    /// Optional HTTP request timeout.
    pub timeout: Option<std::time::Duration>,
}

#[cfg(feature = "llm")]
impl OpenAiVisionConfig {
    /// Create a configuration targeting OpenAI's default `/v1` API base URL.
    pub fn new(model: impl Into<String>, api_key: Option<String>) -> Self {
        Self {
            base_url: "https://api.openai.com/v1".into(),
            api_key,
            model: model.into(),
            prompt: None,
            timeout: Some(std::time::Duration::from_secs(60)),
        }
    }

    /// Build a configuration from explicit `MARKITFAST_LLM_*` environment variables.
    ///
    /// Requires `MARKITFAST_LLM_MODEL` to be explicitly set and non-empty so that
    /// ambient `OPENAI_API_KEY` variables never trigger unexpected network requests.
    /// Reads `MARKITFAST_LLM_BASE_URL` (default `"https://api.openai.com/v1"`),
    /// `MARKITFAST_LLM_API_KEY` (fallback `OPENAI_API_KEY`), and `MARKITFAST_LLM_PROMPT`.
    pub fn from_env() -> Option<Self> {
        let model = std::env::var("MARKITFAST_LLM_MODEL")
            .ok()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())?;
        let base_url = std::env::var("MARKITFAST_LLM_BASE_URL")
            .ok()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| "https://api.openai.com/v1".into());
        let api_key = std::env::var("MARKITFAST_LLM_API_KEY")
            .ok()
            .or_else(|| std::env::var("OPENAI_API_KEY").ok())
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty());
        let prompt = std::env::var("MARKITFAST_LLM_PROMPT")
            .ok()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty());

        // Require either an API key or a custom non-default base URL (e.g. local Ollama/vLLM).
        if api_key.is_none() && base_url == "https://api.openai.com/v1" {
            return None;
        }

        Some(Self {
            base_url,
            api_key,
            model,
            prompt,
            timeout: Some(std::time::Duration::from_secs(60)),
        })
    }
}

/// OpenAI-compatible HTTP vision captioner backed by `ureq` and `rustls`.
#[cfg(feature = "llm")]
#[derive(Debug, Clone)]
pub struct OpenAiVisionCaptioner {
    config: OpenAiVisionConfig,
}

#[cfg(feature = "llm")]
impl OpenAiVisionCaptioner {
    /// Construct a vision captioner from explicit configuration.
    pub fn new(config: OpenAiVisionConfig) -> Self {
        Self { config }
    }

    /// Construct a vision captioner from `MARKITFAST_LLM_*` environment variables, if set.
    pub fn from_env() -> Option<Self> {
        OpenAiVisionConfig::from_env().map(Self::new)
    }

    /// Access the active vision configuration.
    pub fn config(&self) -> &OpenAiVisionConfig {
        &self.config
    }
}

#[cfg(feature = "llm")]
impl ImageCaptioner for OpenAiVisionCaptioner {
    fn caption(&self, bytes: &[u8], info: &StreamInfo, prompt: &str) -> Result<Option<String>> {
        let effective_prompt = if prompt.trim().is_empty() {
            self.config
                .prompt
                .as_deref()
                .filter(|p| !p.trim().is_empty())
                .unwrap_or(DEFAULT_IMAGE_CAPTION_PROMPT)
        } else {
            prompt
        };
        let payload =
            build_openai_vision_payload(bytes, info, &self.config.model, Some(effective_prompt));
        let endpoint = format!(
            "{}/chat/completions",
            self.config.base_url.trim_end_matches('/')
        );
        let agent = build_http_agent(self.config.timeout);

        let mut req = agent
            .post(&endpoint)
            .header("Content-Type", "application/json");
        if let Some(key) = self
            .config
            .api_key
            .as_deref()
            .filter(|k| !k.trim().is_empty())
        {
            req = req.header("Authorization", &format!("Bearer {key}"));
        }

        let response = req
            .send_json(&payload)
            .map_err(|e| Error::Conversion(format!("llm vision request failed: {e}")))?;

        let reader = response.into_body().into_reader();
        let raw = crate::limits::read_bounded(reader, MAX_LLM_RESPONSE_BYTES)?;
        let body = std::str::from_utf8(&raw)
            .map_err(|e| Error::Conversion(format!("llm vision response is not UTF-8: {e}")))?;
        parse_openai_caption_response(body)
    }
}

/// Pure-Rust image converter extracting EXIF, XMP, and container metadata, with
/// optional AI captioning via an [`ImageCaptioner`].
///
/// By default (`ImageConverter::new()` / `ImageConverter::default()`), this converter
/// is 100% offline and pure Rust with zero network calls and zero subprocesses.
#[derive(Default)]
pub struct ImageConverter {
    captioner: Option<Arc<dyn ImageCaptioner>>,
}

impl fmt::Debug for ImageConverter {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ImageConverter")
            .field("has_captioner", &self.captioner.is_some())
            .finish()
    }
}

impl ImageConverter {
    /// Create a pure-Rust, offline image metadata converter (no captioner attached).
    pub fn new() -> Self {
        Self { captioner: None }
    }

    /// Create an image converter that also invokes `captioner` to emit `# Description:`.
    pub fn with_captioner(captioner: Arc<dyn ImageCaptioner>) -> Self {
        Self {
            captioner: Some(captioner),
        }
    }

    /// Create an image converter with [`OpenAiVisionCaptioner::from_env`] attached when
    /// explicitly configured via `MARKITFAST_LLM_MODEL`, or offline otherwise.
    #[cfg(feature = "llm")]
    pub fn from_env() -> Self {
        Self {
            captioner: OpenAiVisionCaptioner::from_env()
                .map(|c| Arc::new(c) as Arc<dyn ImageCaptioner>),
        }
    }
}

impl Converter for ImageConverter {
    fn accepts(&self, info: &StreamInfo) -> bool {
        info.extension
            .as_deref()
            .is_some_and(|e| IMAGE_EXTENSIONS.contains(&e))
            || info
                .mimetype_essence()
                .is_some_and(|m| m.starts_with("image/"))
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
        convert_image_with_captioner(bytes, info, options, self.captioner.as_deref())
    }
}

/// Convert image bytes to Markdown metadata plus an optional caption from `captioner`.
///
/// This helper lets language bindings (such as `markitfast-py`) pass per-call
/// `llm_client` callbacks cleanly without re-registering converters.
///
/// # Errors
///
/// Returns [`Error::Conversion`] if non-empty input bytes are truncated or not a
/// valid supported image container, or propagates errors returned by `captioner`.
pub fn convert_image_with_captioner(
    bytes: &[u8],
    info: &StreamInfo,
    options: &ConversionOptions,
    captioner: Option<&dyn ImageCaptioner>,
) -> Result<DocumentConverterResult> {
    if bytes.is_empty() {
        return Ok(DocumentConverterResult::new(""));
    }

    let metadata = extract_image_metadata(bytes, info, options)?;
    let mut md = metadata.to_markdown();

    if let Some(cap) = captioner {
        let prompt = options
            .llm_prompt
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or(DEFAULT_IMAGE_CAPTION_PROMPT);
        if let Some(description) = cap.caption(bytes, info, prompt)? {
            let trimmed = description.trim();
            if !trimmed.is_empty() {
                md.push_str("\n# Description:\n");
                md.push_str(trimmed);
                md.push('\n');
            }
        }
    }

    Ok(DocumentConverterResult::new(md))
}

/// Build an OpenAI-compatible vision chat completions JSON request body for `bytes`.
pub fn build_openai_vision_payload(
    bytes: &[u8],
    info: &StreamInfo,
    model: &str,
    prompt: Option<&str>,
) -> serde_json::Value {
    let prompt_text = prompt
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(DEFAULT_IMAGE_CAPTION_PROMPT);
    let content_type = resolve_image_mimetype(bytes, info);
    let encoded = base64::engine::general_purpose::STANDARD.encode(bytes);
    let data_uri = format!("data:{content_type};base64,{encoded}");

    serde_json::json!({
        "model": model,
        "messages": [
            {
                "role": "user",
                "content": [
                    {
                        "type": "text",
                        "text": prompt_text
                    },
                    {
                        "type": "image_url",
                        "image_url": {
                            "url": data_uri
                        }
                    }
                ]
            }
        ]
    })
}

/// Parse the caption text (`choices[0].message.content`) from an OpenAI chat
/// completions JSON response body.
///
/// # Errors
///
/// Returns [`Error::Conversion`] if `body` is not valid JSON.
pub fn parse_openai_caption_response(body: &str) -> Result<Option<String>> {
    let value: serde_json::Value = serde_json::from_str(body)
        .map_err(|e| Error::Conversion(format!("invalid llm vision JSON response: {e}")))?;

    let content = value
        .get("choices")
        .and_then(serde_json::Value::as_array)
        .and_then(|choices| choices.first())
        .and_then(|choice| choice.get("message"))
        .and_then(|msg| msg.get("content"));

    match content {
        Some(serde_json::Value::String(text)) => Ok(Some(text.clone())),
        Some(serde_json::Value::Array(parts)) => {
            let mut combined = String::new();
            for part in parts {
                if let Some(text) = part.get("text").and_then(serde_json::Value::as_str) {
                    if !combined.is_empty() {
                        combined.push('\n');
                    }
                    combined.push_str(text);
                }
            }
            Ok((!combined.is_empty()).then_some(combined))
        }
        _ => Ok(None),
    }
}

/// Extract pure-Rust container dimensions, EXIF, PNG text chunks, and XMP metadata.
///
/// # Errors
///
/// Returns [`Error::Conversion`] when the image header/container is truncated or
/// unrecognized.
pub fn extract_image_metadata(
    bytes: &[u8],
    _info: &StreamInfo,
    options: &ConversionOptions,
) -> Result<ImageMetadata> {
    if bytes.is_empty() {
        return Ok(ImageMetadata::default());
    }

    let mut meta = ImageMetadata::default();
    let max_text_bytes = options.max_input_bytes.min(MAX_DECOMPRESSED_TEXT_BYTES);

    if bytes.starts_with(&[0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A]) {
        parse_png(bytes, max_text_bytes, &mut meta)?;
        merge_exif(bytes, &mut meta);
        return Ok(meta);
    }

    if bytes.starts_with(&[0xFF, 0xD8]) {
        let jpeg_comment = parse_jpeg(bytes, &mut meta)?;
        merge_exif(bytes, &mut meta);
        if let Some(comment) = jpeg_comment {
            set_if_none(&mut meta.description, comment);
        }
        return Ok(meta);
    }

    if bytes.starts_with(b"GIF87a") || bytes.starts_with(b"GIF89a") {
        parse_gif(bytes, &mut meta)?;
        return Ok(meta);
    }

    if bytes.starts_with(b"RIFF") && bytes.get(8..12) == Some(b"WEBP") {
        parse_webp(bytes, &mut meta)?;
        merge_exif(bytes, &mut meta);
        return Ok(meta);
    }

    if bytes.starts_with(b"BM") {
        parse_bmp(bytes, &mut meta)?;
        return Ok(meta);
    }

    if bytes.starts_with(&[b'I', b'I', 0x2A, 0x00]) || bytes.starts_with(&[b'M', b'M', 0x00, 0x2A])
    {
        parse_tiff(bytes, &mut meta)?;
        return Ok(meta);
    }

    Err(Error::Conversion(
        "unrecognized or malformed image header".into(),
    ))
}

fn resolve_image_mimetype(bytes: &[u8], info: &StreamInfo) -> &'static str {
    if let Some(mime) = info.mimetype_essence() {
        match mime {
            "image/jpeg" | "image/jpg" => return "image/jpeg",
            "image/png" => return "image/png",
            "image/gif" => return "image/gif",
            "image/webp" => return "image/webp",
            "image/bmp" | "image/x-ms-bmp" => return "image/bmp",
            "image/tiff" => return "image/tiff",
            _ => {}
        }
    }
    if bytes.starts_with(&[0xFF, 0xD8]) {
        "image/jpeg"
    } else if bytes.starts_with(&[0x89, b'P', b'N', b'G']) {
        "image/png"
    } else if bytes.starts_with(b"GIF87a") || bytes.starts_with(b"GIF89a") {
        "image/gif"
    } else if bytes.starts_with(b"RIFF") && bytes.get(8..12) == Some(b"WEBP") {
        "image/webp"
    } else if bytes.starts_with(b"BM") {
        "image/bmp"
    } else if bytes.starts_with(&[b'I', b'I', 0x2A, 0x00])
        || bytes.starts_with(&[b'M', b'M', 0x00, 0x2A])
    {
        "image/tiff"
    } else {
        "application/octet-stream"
    }
}

fn parse_png(bytes: &[u8], max_text_bytes: usize, meta: &mut ImageMetadata) -> Result<()> {
    // PNG signature (8) + first IHDR chunk (4 len + 4 type + 13 data + 4 crc = 25).
    if bytes.len() < 33 {
        return Err(Error::Conversion(
            "malformed png image: file truncated before IHDR".into(),
        ));
    }

    let mut pos = 8usize;
    let mut saw_ihdr = false;

    for chunk_idx in 0..MAX_CONTAINER_CHUNKS {
        if pos == bytes.len() {
            break;
        }
        let Some(header) = bytes.get(pos..pos + 8) else {
            return Err(Error::Conversion(
                "malformed png image: truncated chunk header".into(),
            ));
        };
        let chunk_len = usize::try_from(read_u32_be(header, 0).unwrap_or(0)).unwrap_or(usize::MAX);
        let chunk_type = header.get(4..8).unwrap_or(&[]);

        let data_start = pos + 8;
        let Some(data_end) = data_start.checked_add(chunk_len) else {
            return Err(Error::Conversion(
                "malformed png image: chunk length overflow".into(),
            ));
        };
        let Some(next_pos) = data_end.checked_add(4) else {
            return Err(Error::Conversion(
                "malformed png image: chunk crc offset overflow".into(),
            ));
        };
        let Some(chunk_data) = bytes.get(data_start..data_end) else {
            return Err(Error::Conversion(
                "malformed png image: chunk extends past end of input".into(),
            ));
        };
        if next_pos > bytes.len() {
            return Err(Error::Conversion(
                "malformed png image: truncated chunk crc".into(),
            ));
        }

        if chunk_idx == 0 {
            if chunk_type != b"IHDR" || chunk_len != 13 {
                return Err(Error::Conversion(
                    "malformed png image: first chunk is not a valid IHDR".into(),
                ));
            }
            let width = read_u32_be(chunk_data, 0).unwrap_or(0);
            let height = read_u32_be(chunk_data, 4).unwrap_or(0);
            if width == 0 || height == 0 {
                return Err(Error::Conversion(
                    "malformed png image: zero image dimension in IHDR".into(),
                ));
            }
            meta.image_size = Some(format!("{width}x{height}"));
            saw_ihdr = true;
        } else if chunk_type == b"tEXt" {
            parse_png_text_chunk(chunk_data, meta);
        } else if chunk_type == b"zTXt" {
            parse_png_ztxt_chunk(chunk_data, max_text_bytes, meta);
        } else if chunk_type == b"iTXt" {
            parse_png_itxt_chunk(chunk_data, max_text_bytes, meta);
        } else if chunk_type == b"IEND" {
            break;
        }

        pos = next_pos;
    }

    if !saw_ihdr {
        return Err(Error::Conversion(
            "malformed png image: missing IHDR".into(),
        ));
    }
    Ok(())
}

fn parse_png_text_chunk(data: &[u8], meta: &mut ImageMetadata) {
    let Some(nul_pos) = data.iter().position(|&b| b == 0) else {
        return;
    };
    let keyword_bytes = data.get(..nul_pos).unwrap_or(&[]);
    let val_bytes = data.get(nul_pos + 1..).unwrap_or(&[]);
    let keyword = decode_latin1(keyword_bytes);
    let value = decode_latin1(val_bytes);
    apply_png_keyword(&keyword, &value, meta);
}

fn parse_png_ztxt_chunk(data: &[u8], max_text_bytes: usize, meta: &mut ImageMetadata) {
    let Some(nul_pos) = data.iter().position(|&b| b == 0) else {
        return;
    };
    let keyword_bytes = data.get(..nul_pos).unwrap_or(&[]);
    let Some(&compression_method) = data.get(nul_pos + 1) else {
        return;
    };
    if compression_method != 0 {
        return;
    }
    let compressed = data.get(nul_pos + 2..).unwrap_or(&[]);
    if let Ok(decompressed) = inflate_bounded(compressed, max_text_bytes) {
        let keyword = decode_latin1(keyword_bytes);
        let value = decode_latin1(&decompressed);
        apply_png_keyword(&keyword, &value, meta);
    }
}

fn parse_png_itxt_chunk(data: &[u8], max_text_bytes: usize, meta: &mut ImageMetadata) {
    let Some(nul_pos) = data.iter().position(|&b| b == 0) else {
        return;
    };
    let keyword = decode_latin1(data.get(..nul_pos).unwrap_or(&[]));
    let Some(&compression_flag) = data.get(nul_pos + 1) else {
        return;
    };
    let Some(&compression_method) = data.get(nul_pos + 2) else {
        return;
    };
    let rest = data.get(nul_pos + 3..).unwrap_or(&[]);
    // Skip language tag (NUL-terminated) and translated keyword (NUL-terminated).
    let Some(lang_nul) = rest.iter().position(|&b| b == 0) else {
        return;
    };
    let after_lang = rest.get(lang_nul + 1..).unwrap_or(&[]);
    let Some(trans_nul) = after_lang.iter().position(|&b| b == 0) else {
        return;
    };
    let text_bytes = after_lang.get(trans_nul + 1..).unwrap_or(&[]);

    let decoded_bytes = if compression_flag == 1 {
        if compression_method != 0 {
            return;
        }
        let Ok(decompressed) = inflate_bounded(text_bytes, max_text_bytes) else {
            return;
        };
        decompressed
    } else {
        text_bytes.to_vec()
    };

    let value = String::from_utf8_lossy(&decoded_bytes).into_owned();
    if keyword.eq_ignore_ascii_case("xml:com.adobe.xmp") {
        parse_xmp_packet(&value, meta);
    } else {
        apply_png_keyword(&keyword, &value, meta);
    }
}

fn apply_png_keyword(keyword: &str, value: &str, meta: &mut ImageMetadata) {
    let clean = clean_text(value);
    if clean.is_empty() {
        return;
    }
    match keyword.trim().to_ascii_lowercase().as_str() {
        "title" => set_if_none(&mut meta.title, clean),
        "caption" => set_if_none(&mut meta.caption, clean),
        "description" => meta.description = Some(clean),
        "comment" => set_if_none(&mut meta.description, clean),
        "keywords" | "subject" => set_if_none(&mut meta.keywords, clean),
        "artist" => set_if_none(&mut meta.artist, clean),
        "author" => set_if_none(&mut meta.author, clean),
        "datetimeoriginal" => set_if_none(&mut meta.date_time_original, clean),
        "creation time" | "createdate" | "date:create" => set_if_none(&mut meta.create_date, clean),
        _ => {}
    }
}

fn parse_jpeg(bytes: &[u8], meta: &mut ImageMetadata) -> Result<Option<String>> {
    if bytes.len() < 4 {
        return Err(Error::Conversion(
            "malformed jpeg image: file too short".into(),
        ));
    }

    let mut pos = 2usize;
    let mut found_sof = false;
    let mut com_comment: Option<String> = None;

    for _ in 0..MAX_CONTAINER_CHUNKS {
        if pos >= bytes.len() {
            break;
        }
        // Skip any fill 0xFF bytes before a marker.
        if bytes.get(pos) != Some(&0xFF) {
            return Err(Error::Conversion(
                "malformed jpeg image: expected marker prefix 0xFF".into(),
            ));
        }
        while bytes.get(pos) == Some(&0xFF) {
            pos += 1;
        }
        let Some(&marker) = bytes.get(pos) else {
            return Err(Error::Conversion(
                "malformed jpeg image: truncated marker byte".into(),
            ));
        };
        pos += 1;

        // End of image or start of entropy-coded scan.
        if marker == 0xD9 || marker == 0xDA {
            break;
        }
        // Standalone markers without length fields (RST0..RST7, TEM, SOI).
        if matches!(marker, 0x00 | 0x01 | 0xD0..=0xD8) {
            continue;
        }

        let Some(len_raw) = read_u16_be(bytes, pos) else {
            return Err(Error::Conversion(
                "malformed jpeg image: truncated segment length".into(),
            ));
        };
        let seg_len = usize::from(len_raw);
        if seg_len < 2 {
            return Err(Error::Conversion(
                "malformed jpeg image: invalid segment length < 2".into(),
            ));
        }
        let payload_start = pos + 2;
        let Some(seg_end) = pos.checked_add(seg_len) else {
            return Err(Error::Conversion(
                "malformed jpeg image: segment length overflow".into(),
            ));
        };
        let Some(payload) = bytes.get(payload_start..seg_end) else {
            return Err(Error::Conversion(
                "malformed jpeg image: truncated segment payload".into(),
            ));
        };

        // Start of Frame (SOF0..SOF3, SOF5..SOF7, SOF9..SOF11, SOF13..SOF15) carries dimensions.
        if matches!(
            marker,
            0xC0..=0xC3 | 0xC5..=0xC7 | 0xC9..=0xCB | 0xCD..=0xCF
        ) {
            if let (Some(height), Some(width)) = (read_u16_be(payload, 1), read_u16_be(payload, 3))
                && width > 0
                && height > 0
            {
                meta.image_size = Some(format!("{width}x{height}"));
                found_sof = true;
            }
        } else if marker == 0xE1 {
            // APP1 XMP packet ("http://ns.adobe.com/xap/1.0/\0").
            const XMP_PREFIX: &[u8] = b"http://ns.adobe.com/xap/1.0/\0";
            if let Some(xmp_bytes) = payload.strip_prefix(XMP_PREFIX) {
                let xmp_text = String::from_utf8_lossy(xmp_bytes);
                parse_xmp_packet(&xmp_text, meta);
            }
        } else if marker == 0xFE && com_comment.is_none() {
            // COM (JPEG comment) fallback for Description if EXIF/XMP lack one.
            let comment = clean_text(&String::from_utf8_lossy(payload));
            if !comment.is_empty() {
                com_comment = Some(comment);
            }
        }

        pos = seg_end;
    }

    if !found_sof {
        return Err(Error::Conversion(
            "malformed jpeg image: missing start-of-frame header".into(),
        ));
    }
    Ok(com_comment)
}

fn parse_gif(bytes: &[u8], meta: &mut ImageMetadata) -> Result<()> {
    if bytes.len() < 10 {
        return Err(Error::Conversion(
            "malformed gif image: header truncated".into(),
        ));
    }
    let width = read_u16_le(bytes, 6).unwrap_or(0);
    let height = read_u16_le(bytes, 8).unwrap_or(0);
    if width == 0 || height == 0 {
        return Err(Error::Conversion(
            "malformed gif image: zero image dimension".into(),
        ));
    }
    meta.image_size = Some(format!("{width}x{height}"));

    // Optional scan for a GIF Comment Extension (0x21 0xFE) after the header/GCT.
    if bytes.len() >= 13 {
        let packed = bytes.get(10).copied().unwrap_or(0);
        let mut pos = 13usize;
        if (packed & 0x80) != 0 {
            let gct_entries = 1usize << ((packed & 0x07) + 1);
            pos = pos.saturating_add(gct_entries * 3);
        }
        let mut steps = 0usize;
        while pos < bytes.len() && steps < MAX_CONTAINER_CHUNKS {
            steps += 1;
            match bytes.get(pos).copied() {
                Some(0x3B) | None => break, // GIF trailer
                Some(0x21) => {
                    let Some(&label) = bytes.get(pos + 1) else {
                        break;
                    };
                    pos += 2;
                    let mut comment_bytes = Vec::new();
                    while pos < bytes.len() {
                        let sub_len = usize::from(bytes.get(pos).copied().unwrap_or(0));
                        pos += 1;
                        if sub_len == 0 {
                            break;
                        }
                        let Some(sub) = bytes.get(pos..pos + sub_len) else {
                            pos = bytes.len();
                            break;
                        };
                        if label == 0xFE && comment_bytes.len() < 4096 {
                            comment_bytes.extend_from_slice(sub);
                        }
                        pos += sub_len;
                    }
                    if label == 0xFE && !comment_bytes.is_empty() {
                        let comment = clean_text(&String::from_utf8_lossy(&comment_bytes));
                        if !comment.is_empty() {
                            set_if_none(&mut meta.description, comment);
                        }
                    }
                }
                _ => break,
            }
        }
    }

    Ok(())
}

fn parse_webp(bytes: &[u8], meta: &mut ImageMetadata) -> Result<()> {
    if bytes.len() < 20 {
        return Err(Error::Conversion(
            "malformed webp image: file truncated".into(),
        ));
    }

    let mut pos = 12usize;
    let mut found_dims = false;

    for _ in 0..MAX_CONTAINER_CHUNKS {
        if pos + 8 > bytes.len() {
            break;
        }
        let chunk_id = bytes.get(pos..pos + 4).unwrap_or(&[]);
        let chunk_size = usize::try_from(read_u32_le(bytes, pos + 4).unwrap_or(0)).unwrap_or(0);
        let data_start = pos + 8;
        let Some(data_end) = data_start.checked_add(chunk_size) else {
            return Err(Error::Conversion(
                "malformed webp image: chunk length overflow".into(),
            ));
        };
        let Some(chunk_data) = bytes.get(data_start..data_end) else {
            return Err(Error::Conversion(
                "malformed webp image: truncated chunk payload".into(),
            ));
        };

        if !found_dims {
            if chunk_id == b"VP8X" && chunk_data.len() >= 10 {
                let w = read_u24_le(chunk_data, 4).unwrap_or(0) + 1;
                let h = read_u24_le(chunk_data, 7).unwrap_or(0) + 1;
                if w > 0 && h > 0 {
                    meta.image_size = Some(format!("{w}x{h}"));
                    found_dims = true;
                }
            } else if chunk_id == b"VP8L"
                && chunk_data.len() >= 5
                && chunk_data.first() == Some(&0x2F)
            {
                let bits = read_u32_le(chunk_data, 1).unwrap_or(0);
                let w = (bits & 0x3FFF) + 1;
                let h = ((bits >> 14) & 0x3FFF) + 1;
                meta.image_size = Some(format!("{w}x{h}"));
                found_dims = true;
            } else if chunk_id == b"VP8 "
                && chunk_data.len() >= 10
                && chunk_data.get(3..6) == Some(&[0x9D, 0x01, 0x2A])
            {
                let w = read_u16_le(chunk_data, 6).unwrap_or(0) & 0x3FFF;
                let h = read_u16_le(chunk_data, 8).unwrap_or(0) & 0x3FFF;
                if w > 0 && h > 0 {
                    meta.image_size = Some(format!("{w}x{h}"));
                    found_dims = true;
                }
            }
        }

        if chunk_id == b"XMP " {
            let xmp_text = String::from_utf8_lossy(chunk_data);
            parse_xmp_packet(&xmp_text, meta);
        }

        let padded = chunk_size + (chunk_size & 1);
        pos = match data_start.checked_add(padded) {
            Some(next) => next,
            None => break,
        };
    }

    if !found_dims {
        return Err(Error::Conversion(
            "malformed webp image: missing VP8/VP8L/VP8X header".into(),
        ));
    }
    Ok(())
}

fn parse_bmp(bytes: &[u8], meta: &mut ImageMetadata) -> Result<()> {
    if bytes.len() < 26 {
        return Err(Error::Conversion(
            "malformed bmp image: header truncated".into(),
        ));
    }
    let dib_size = read_u32_le(bytes, 14).unwrap_or(0);
    let (width, height) = if dib_size == 12 {
        let w = u32::from(read_u16_le(bytes, 18).unwrap_or(0));
        let h = u32::from(read_u16_le(bytes, 20).unwrap_or(0));
        (w, h)
    } else if dib_size >= 40 {
        let w_raw = read_i32_le(bytes, 18).unwrap_or(0);
        let h_raw = read_i32_le(bytes, 22).unwrap_or(0);
        if w_raw <= 0 || h_raw == 0 {
            return Err(Error::Conversion(
                "malformed bmp image: invalid dimensions".into(),
            ));
        }
        (w_raw.unsigned_abs(), h_raw.unsigned_abs())
    } else {
        return Err(Error::Conversion(
            "malformed bmp image: unsupported DIB header size".into(),
        ));
    };

    if width == 0 || height == 0 {
        return Err(Error::Conversion(
            "malformed bmp image: zero image dimension".into(),
        ));
    }
    meta.image_size = Some(format!("{width}x{height}"));
    Ok(())
}

fn parse_tiff(bytes: &[u8], meta: &mut ImageMetadata) -> Result<()> {
    let mut cursor = Cursor::new(bytes);
    let exif = ExifReader::new()
        .read_from_container(&mut cursor)
        .map_err(|e| Error::Conversion(format!("malformed tiff image: {e}")))?;
    apply_exif_fields(&exif, meta);
    Ok(())
}

fn merge_exif(bytes: &[u8], meta: &mut ImageMetadata) {
    let mut cursor = Cursor::new(bytes);
    if let Ok(exif) = ExifReader::new().read_from_container(&mut cursor) {
        apply_exif_fields(&exif, meta);
    }
}

fn apply_exif_fields(exif: &exif::Exif, meta: &mut ImageMetadata) {
    // Dimensions fallback (primary source for TIFF, fallback for JPEG/PNG/WebP).
    if meta.image_size.is_none() {
        let dims = exif_uint(exif, Tag::ImageWidth)
            .zip(exif_uint(exif, Tag::ImageLength))
            .or_else(|| {
                exif_uint(exif, Tag::PixelXDimension).zip(exif_uint(exif, Tag::PixelYDimension))
            });
        if let Some((w, h)) = dims
            && w > 0
            && h > 0
        {
            meta.image_size = Some(format!("{w}x{h}"));
        }
    }

    if let Some(desc) = exif_ascii(exif, Tag::ImageDescription) {
        set_if_none(&mut meta.description, desc);
    }
    if let Some(artist) = exif_ascii(exif, Tag::Artist) {
        set_if_none(&mut meta.artist, artist);
    }
    if let Some(dto) = exif_ascii(exif, Tag::DateTimeOriginal) {
        set_if_none(&mut meta.date_time_original, dto);
    }
    if let Some(cd) = exif_ascii(exif, Tag::DateTimeDigitized) {
        set_if_none(&mut meta.create_date, cd);
    }

    // Windows Explorer UTF-16LE XP* tags in IFD0.
    if let Some(title) = exif_xp_utf16(exif, 0x9C9B) {
        set_if_none(&mut meta.title, title);
    }
    if let Some(comment) = exif_xp_utf16(exif, 0x9C9C) {
        set_if_none(&mut meta.description, comment);
    }
    if let Some(author) = exif_xp_utf16(exif, 0x9C9D) {
        set_if_none(&mut meta.author, author);
    }
    if let Some(keywords) = exif_xp_utf16(exif, 0x9C9E) {
        set_if_none(&mut meta.keywords, keywords);
    }
    if let Some(subject) = exif_xp_utf16(exif, 0x9C9F) {
        set_if_none(&mut meta.caption, subject);
    }

    if meta.gps_position.is_none()
        && let Some(gps) = format_gps_position(exif)
    {
        meta.gps_position = Some(gps);
    }
}

fn exif_uint(exif: &exif::Exif, tag: Tag) -> Option<u32> {
    exif.get_field(tag, In::PRIMARY)?.value.get_uint(0)
}

fn exif_ascii(exif: &exif::Exif, tag: Tag) -> Option<String> {
    let field = exif.get_field(tag, In::PRIMARY)?;
    match &field.value {
        ExifValue::Ascii(parts) => {
            let joined = parts
                .iter()
                .map(|raw| {
                    let trimmed = raw
                        .iter()
                        .copied()
                        .take_while(|&b| b != 0)
                        .collect::<Vec<_>>();
                    clean_text(&String::from_utf8_lossy(&trimmed))
                })
                .filter(|s| !s.is_empty())
                .collect::<Vec<_>>()
                .join(", ");
            (!joined.is_empty()).then_some(joined)
        }
        _ => {
            let s = clean_text(&field.display_value().to_string());
            let unquoted = s.trim_matches('"').trim();
            (!unquoted.is_empty()).then(|| unquoted.to_string())
        }
    }
}

fn exif_xp_utf16(exif: &exif::Exif, tag_number: u16) -> Option<String> {
    let field = exif.get_field(Tag(Context::Tiff, tag_number), In::PRIMARY)?;
    let raw = match &field.value {
        ExifValue::Byte(b) | ExifValue::Undefined(b, _) => b.as_slice(),
        _ => return None,
    };
    let mut units = Vec::with_capacity(raw.len() / 2);
    for pair in raw.as_chunks::<2>().0 {
        if let (Some(&lo), Some(&hi)) = (pair.first(), pair.get(1)) {
            let code = u16::from_le_bytes([lo, hi]);
            if code == 0 {
                break;
            }
            units.push(code);
        }
    }
    let text = clean_text(&String::from_utf16_lossy(&units));
    (!text.is_empty()).then_some(text)
}

fn format_gps_position(exif: &exif::Exif) -> Option<String> {
    let lat_field = exif.get_field(Tag::GPSLatitude, In::PRIMARY)?;
    let lon_field = exif.get_field(Tag::GPSLongitude, In::PRIMARY)?;
    let lat_ref = exif_ascii(exif, Tag::GPSLatitudeRef).unwrap_or_else(|| "N".into());
    let lon_ref = exif_ascii(exif, Tag::GPSLongitudeRef).unwrap_or_else(|| "E".into());

    let lat_str = format_dms(&lat_field.value, &lat_ref)?;
    let lon_str = format_dms(&lon_field.value, &lon_ref)?;
    Some(format!("{lat_str}, {lon_str}"))
}

fn format_dms(value: &ExifValue, hemi: &str) -> Option<String> {
    let ExifValue::Rational(rats) = value else {
        return None;
    };
    let d_rat = rats.first()?;
    let m_rat = rats.get(1)?;
    let s_rat = rats.get(2)?;
    if d_rat.denom == 0 || m_rat.denom == 0 || s_rat.denom == 0 {
        return None;
    }

    let total_deg = f64::from(d_rat.num) / f64::from(d_rat.denom)
        + (f64::from(m_rat.num) / f64::from(m_rat.denom)) / 60.0
        + (f64::from(s_rat.num) / f64::from(s_rat.denom)) / 3600.0;
    if !total_deg.is_finite() {
        return None;
    }

    let deg_f = total_deg.trunc();
    let rem_min = (total_deg - deg_f) * 60.0;
    let min_f = rem_min.trunc();
    let sec_f = (rem_min - min_f) * 60.0;

    let hemi_char = hemi.trim().to_ascii_uppercase();
    Some(format!(
        "{deg_f:.0} deg {min_f:.0}' {sec_f:.2}\" {hemi_char}"
    ))
}

fn parse_xmp_packet(xml: &str, meta: &mut ImageMetadata) {
    let mut reader = XmlReader::from_str(xml);
    reader.config_mut().trim_text(true);

    let mut stack: Vec<String> = Vec::new();
    let mut subjects: Vec<String> = Vec::new();
    let mut creators: Vec<String> = Vec::new();
    let mut text_buf = String::new();

    for _ in 0..MAX_XMP_EVENTS {
        match reader.read_event() {
            Ok(XmlEvent::Start(ref e)) => {
                let name = String::from_utf8_lossy(e.name().as_ref()).to_ascii_lowercase();
                extract_xmp_attrs(e, reader.decoder(), meta);
                stack.push(name);
                text_buf.clear();
            }
            Ok(XmlEvent::Empty(ref e)) => {
                extract_xmp_attrs(e, reader.decoder(), meta);
            }
            Ok(ref event @ (XmlEvent::Text(_) | XmlEvent::GeneralRef(_))) => {
                let decoded = super::xml_text(event);
                text_buf.push_str(&decoded);
            }
            Ok(XmlEvent::CData(ref e)) => {
                text_buf.push_str(&String::from_utf8_lossy(e.as_ref()));
            }
            Ok(XmlEvent::End(_)) => {
                let value = clean_text(&text_buf);
                text_buf.clear();
                if !value.is_empty() {
                    apply_xmp_element(&stack, &value, meta, &mut subjects, &mut creators);
                }
                let _ = stack.pop();
            }
            Ok(XmlEvent::Eof) | Err(_) => break,
            Ok(_) => {}
        }
    }

    if !subjects.is_empty() {
        set_if_none(&mut meta.keywords, subjects.join(", "));
    }
    if !creators.is_empty() {
        set_if_none(&mut meta.artist, creators.join(", "));
    }
}

fn extract_xmp_attrs(
    e: &quick_xml::events::BytesStart<'_>,
    decoder: quick_xml::Decoder,
    meta: &mut ImageMetadata,
) {
    for attr in e.attributes().flatten() {
        let key = String::from_utf8_lossy(attr.key.as_ref()).to_ascii_lowercase();
        let Ok(raw_val) =
            attr.decoded_and_normalized_value(quick_xml::XmlVersion::Implicit1_0, decoder)
        else {
            continue;
        };
        let val = clean_text(&raw_val);
        if val.is_empty() {
            continue;
        }
        match key.as_str() {
            "dc:title" => set_if_none(&mut meta.title, val),
            "photoshop:headline" => set_if_none(&mut meta.caption, val),
            "dc:description" => set_if_none(&mut meta.description, val),
            "dc:subject" => set_if_none(&mut meta.keywords, val),
            "dc:creator" => set_if_none(&mut meta.artist, val),
            "pdf:author" | "xmp:author" => set_if_none(&mut meta.author, val),
            "exif:datetimeoriginal" => set_if_none(&mut meta.date_time_original, val),
            "xmp:createdate" | "photoshop:datecreated" => set_if_none(&mut meta.create_date, val),
            _ => {}
        }
    }
}

fn apply_xmp_element(
    stack: &[String],
    value: &str,
    meta: &mut ImageMetadata,
    subjects: &mut Vec<String>,
    creators: &mut Vec<String>,
) {
    // Match either direct element (e.g. <pdf:Author>...</pdf:Author>) or RDF container
    // item (<dc:title><rdf:Alt><rdf:li>...</rdf:li></rdf:Alt></dc:title>).
    let target = stack
        .iter()
        .rev()
        .find(|tag| !matches!(tag.as_str(), "rdf:li" | "rdf:alt" | "rdf:seq" | "rdf:bag"));
    let Some(tag) = target.map(String::as_str) else {
        return;
    };
    match tag {
        "dc:title" => set_if_none(&mut meta.title, value.to_string()),
        "photoshop:headline" => set_if_none(&mut meta.caption, value.to_string()),
        "dc:description" => set_if_none(&mut meta.description, value.to_string()),
        "dc:subject" => subjects.push(value.to_string()),
        "dc:creator" => creators.push(value.to_string()),
        "pdf:author" | "xmp:author" => set_if_none(&mut meta.author, value.to_string()),
        "exif:datetimeoriginal" => set_if_none(&mut meta.date_time_original, value.to_string()),
        "xmp:createdate" | "photoshop:datecreated" => {
            set_if_none(&mut meta.create_date, value.to_string());
        }
        _ => {}
    }
}

fn inflate_bounded(compressed: &[u8], max_bytes: usize) -> Result<Vec<u8>> {
    let decoder = ZlibDecoder::new(compressed);
    let take_cap = u64::try_from(max_bytes)
        .unwrap_or(u64::MAX)
        .saturating_add(1);
    let mut limited = decoder.take(take_cap);
    let mut out = Vec::new();
    limited
        .read_to_end(&mut out)
        .map_err(|e| Error::Conversion(format!("failed to decompress png text chunk: {e}")))?;
    if out.len() > max_bytes {
        return Err(Error::Conversion(
            "png compressed text chunk exceeds size limit".into(),
        ));
    }
    Ok(out)
}

fn decode_latin1(bytes: &[u8]) -> String {
    bytes.iter().map(|&b| char::from(b)).collect()
}

fn clean_text(raw: &str) -> String {
    raw.trim_matches('\0').trim().to_string()
}

fn set_if_none(slot: &mut Option<String>, val: String) {
    if slot.is_none() && !val.is_empty() {
        *slot = Some(val);
    }
}

fn read_u16_be(bytes: &[u8], offset: usize) -> Option<u16> {
    let slice = bytes.get(offset..offset + 2)?;
    let arr: [u8; 2] = slice.try_into().ok()?;
    Some(u16::from_be_bytes(arr))
}

fn read_u16_le(bytes: &[u8], offset: usize) -> Option<u16> {
    let slice = bytes.get(offset..offset + 2)?;
    let arr: [u8; 2] = slice.try_into().ok()?;
    Some(u16::from_le_bytes(arr))
}

fn read_u24_le(bytes: &[u8], offset: usize) -> Option<u32> {
    let b0 = u32::from(*bytes.get(offset)?);
    let b1 = u32::from(*bytes.get(offset + 1)?);
    let b2 = u32::from(*bytes.get(offset + 2)?);
    Some(b0 | (b1 << 8) | (b2 << 16))
}

fn read_u32_be(bytes: &[u8], offset: usize) -> Option<u32> {
    let slice = bytes.get(offset..offset + 4)?;
    let arr: [u8; 4] = slice.try_into().ok()?;
    Some(u32::from_be_bytes(arr))
}

fn read_u32_le(bytes: &[u8], offset: usize) -> Option<u32> {
    let slice = bytes.get(offset..offset + 4)?;
    let arr: [u8; 4] = slice.try_into().ok()?;
    Some(u32::from_le_bytes(arr))
}

fn read_i32_le(bytes: &[u8], offset: usize) -> Option<i32> {
    let slice = bytes.get(offset..offset + 4)?;
    let arr: [u8; 4] = slice.try_into().ok()?;
    Some(i32::from_le_bytes(arr))
}

/// Build a `ureq::Agent` wired to the `rustls` `ring` crypto provider.
#[cfg(feature = "llm")]
pub(crate) fn build_http_agent(timeout: Option<std::time::Duration>) -> ureq::Agent {
    http_agent_builder(timeout).build().new_agent()
}

/// Share TLS and timeout settings while allowing service-specific request policies.
#[cfg(feature = "llm")]
pub(crate) fn http_agent_builder(
    timeout: Option<std::time::Duration>,
) -> ureq::config::ConfigBuilder<ureq::typestate::AgentScope> {
    #[expect(
        deprecated,
        reason = "workspace Cargo.toml enables rustls with the ring crypto provider only"
    )]
    let crypto = Arc::new(rustls::crypto::ring::default_provider());
    let tls = ureq::tls::TlsConfig::builder()
        .provider(ureq::tls::TlsProvider::Rustls)
        .unversioned_rustls_crypto_provider(crypto)
        .build();
    let mut builder = ureq::Agent::config_builder().tls_config(tls);
    if let Some(dur) = timeout {
        builder = builder.timeout_global(Some(dur));
    }
    builder
}

#[cfg(test)]
mod tests {
    use super::*;

    struct StaticCaptioner(Option<&'static str>);

    impl ImageCaptioner for StaticCaptioner {
        fn caption(
            &self,
            _bytes: &[u8],
            _info: &StreamInfo,
            _prompt: &str,
        ) -> Result<Option<String>> {
            Ok(self.0.map(str::to_string))
        }
    }

    #[test]
    fn accepts_standard_image_extensions_and_mimes() {
        let conv = ImageConverter::new();
        for ext in IMAGE_EXTENSIONS {
            assert!(conv.accepts(&StreamInfo::with_extension(ext)));
        }
        assert!(conv.accepts(&StreamInfo::with_mimetype("image/jpeg")));
        assert!(conv.accepts(&StreamInfo::with_mimetype("image/avif")));
        assert!(!conv.accepts(&StreamInfo::with_extension("txt")));
    }

    #[test]
    fn gif_and_bmp_headers_extract_dimensions() {
        let gif = b"GIF89a\x20\x00\x10\x00\x00\x00\x00\x3B";
        let meta = extract_image_metadata(
            gif,
            &StreamInfo::with_extension("gif"),
            &ConversionOptions::default(),
        )
        .unwrap();
        assert_eq!(meta.image_size.as_deref(), Some("32x16"));

        let mut bmp = vec![0u8; 54];
        bmp[0..2].copy_from_slice(b"BM");
        bmp[14..18].copy_from_slice(&40u32.to_le_bytes());
        bmp[18..22].copy_from_slice(&64i32.to_le_bytes());
        bmp[22..26].copy_from_slice(&(-48i32).to_le_bytes());
        let bmp_meta = extract_image_metadata(
            &bmp,
            &StreamInfo::with_extension("bmp"),
            &ConversionOptions::default(),
        )
        .unwrap();
        assert_eq!(bmp_meta.image_size.as_deref(), Some("64x48"));
    }

    #[test]
    fn webp_vp8l_and_xmp_extract_metadata() {
        // Minimal WebP with VP8L 10x20 + XMP chunk.
        let xmp = b"<x:xmpmeta xmlns:x='adobe:ns:meta/'><rdf:RDF xmlns:rdf='http://www.w3.org/1999/02/22-rdf-syntax-ns#'><rdf:Description xmlns:dc='http://purl.org/dc/elements/1.1/'><dc:title><rdf:Alt><rdf:li>WebP Title</rdf:li></rdf:Alt></dc:title></rdf:Description></rdf:RDF></x:xmpmeta>";
        let bits: u32 = 9 | (19 << 14);
        let mut vp8l = vec![0x2F];
        vp8l.extend_from_slice(&bits.to_le_bytes());

        let mut webp = Vec::new();
        webp.extend_from_slice(b"RIFF");
        webp.extend_from_slice(&0u32.to_le_bytes());
        webp.extend_from_slice(b"WEBP");
        webp.extend_from_slice(b"VP8L");
        webp.extend_from_slice(&u32::try_from(vp8l.len()).unwrap().to_le_bytes());
        webp.extend_from_slice(&vp8l);
        if vp8l.len() % 2 == 1 {
            webp.push(0);
        }
        webp.extend_from_slice(b"XMP ");
        webp.extend_from_slice(&u32::try_from(xmp.len()).unwrap().to_le_bytes());
        webp.extend_from_slice(xmp);
        if xmp.len() % 2 == 1 {
            webp.push(0);
        }
        let riff_len = u32::try_from(webp.len() - 8).unwrap();
        webp[4..8].copy_from_slice(&riff_len.to_le_bytes());

        let meta = extract_image_metadata(
            &webp,
            &StreamInfo::with_extension("webp"),
            &ConversionOptions::default(),
        )
        .unwrap();
        assert_eq!(meta.image_size.as_deref(), Some("10x20"));
        assert_eq!(meta.title.as_deref(), Some("WebP Title"));
    }

    #[test]
    fn openai_payload_and_response_parser_work_offline() {
        let gif = b"GIF89a\x01\x00\x01\x00\x00\x00\x00\x3B";
        let payload =
            build_openai_vision_payload(gif, &StreamInfo::with_extension("gif"), "gpt-4o", None);
        assert_eq!(payload["model"], "gpt-4o");
        assert_eq!(
            payload["messages"][0]["content"][0]["text"],
            DEFAULT_IMAGE_CAPTION_PROMPT
        );
        assert!(
            payload["messages"][0]["content"][1]["image_url"]["url"]
                .as_str()
                .unwrap()
                .starts_with("data:image/gif;base64,")
        );

        let resp = r#"{"choices":[{"message":{"content":"  A tiny pixel.  "}}]}"#;
        assert_eq!(
            parse_openai_caption_response(resp).unwrap().as_deref(),
            Some("  A tiny pixel.  ")
        );

        let conv =
            ImageConverter::with_captioner(Arc::new(StaticCaptioner(Some("  A tiny pixel.  "))));
        let out = conv
            .convert(
                gif,
                &StreamInfo::with_extension("gif"),
                &ConversionOptions::default(),
            )
            .unwrap();
        assert_eq!(
            out.markdown,
            "ImageSize: 1x1\n\n# Description:\nA tiny pixel.\n"
        );
    }
}
