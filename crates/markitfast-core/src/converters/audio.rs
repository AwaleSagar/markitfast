//! Pure-Rust audio metadata extraction and optional speech transcription.
//!
//! Matches Microsoft MarkItDown's `AudioConverter` output contract (`Key: Value`
//! metadata lines plus an optional `### Audio Transcript:` section) using pure-Rust
//! RIFF/WAV parsing and `lofty` tag/property extraction with zero C dependencies or
//! external subprocesses.
//!
//! # Speech Transcription Hooks
//!
//! Core metadata extraction always runs offline in pure Rust. To enable speech
//! transcription:
//! - Implement [`AudioTranscriber`] in Rust (for local Whisper, custom ASR, or a
//!   Python `speech_recognition` bridge in `markitfast-py`) and pass it to
//!   [`AudioConverter::with_transcriber`] or [`convert_audio_with_transcriber`].
//! - Enable the `audio` and `llm` Cargo features to use `WhisperHttpTranscriber`,
//!   a pure-Rust multipart HTTP client targeting OpenAI-compatible `/v1/audio/transcriptions`
//!   endpoints (such as OpenAI Whisper or a local `whisper.cpp` HTTP server).

use std::fmt;
use std::fmt::Write as _;
use std::io::Cursor;
use std::sync::Arc;
#[cfg(any(feature = "audio", feature = "llm"))]
use std::time::Duration;

use lofty::config::ParseOptions;
use lofty::file::{AudioFile as _, FileType, TaggedFileExt as _};
use lofty::probe::Probe;
use lofty::tag::{Accessor as _, ItemKey, Tag};

use super::decode_windows_codepage;
use crate::{
    ConversionOptions, Converter, DocumentConverterResult, Error, PRIORITY_SPECIFIC_FILE_FORMAT,
    Result, StreamInfo,
};

/// File extensions handled by [`AudioConverter`].
const AUDIO_EXTENSIONS: &[&str] = &[".wav", ".mp3", ".m4a", ".mp4", ".flac", ".ogg", ".aac"];

/// Default transcription language matching MarkItDown's `AudioConverter`.
pub const DEFAULT_TRANSCRIPTION_LANGUAGE: &str = "en-US";

/// Upper bound on RIFF chunks inspected when parsing WAV files.
const MAX_RIFF_CHUNKS: usize = 4096;

/// Upper bound on HTTP response size read from a Whisper transcription endpoint.
#[cfg(feature = "llm")]
const MAX_TRANSCRIPTION_RESPONSE_BYTES: usize = 4 * 1024 * 1024;

/// Structured audio metadata matching MarkItDown's `AudioConverter` fields.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AudioMetadata {
    /// Track or recording title.
    pub title: Option<String>,
    /// Primary artist or performer.
    pub artist: Option<String>,
    /// Author, composer, or writer.
    pub author: Option<String>,
    /// Band, orchestra, or album artist (`TPE2`).
    pub band: Option<String>,
    /// Album or product title.
    pub album: Option<String>,
    /// Musical or spoken genre.
    pub genre: Option<String>,
    /// Track number (optionally `"track/total"`).
    pub track: Option<String>,
    /// Original recording/release date.
    pub date_time_original: Option<String>,
    /// Creation or encoding date.
    pub create_date: Option<String>,
    /// Number of audio channels.
    pub num_channels: Option<u32>,
    /// Sample rate in Hz.
    pub sample_rate: Option<u32>,
    /// Average bytes per second (RIFF WAV `fmt ` header).
    pub avg_bytes_per_sec: Option<u32>,
    /// Bits per sample / bit depth.
    pub bits_per_sample: Option<u32>,
    /// Formatted playback duration when non-zero.
    pub duration: Option<String>,
}

impl AudioMetadata {
    /// Returns `true` when no metadata fields were extracted.
    pub fn is_empty(&self) -> bool {
        self.title.is_none()
            && self.artist.is_none()
            && self.author.is_none()
            && self.band.is_none()
            && self.album.is_none()
            && self.genre.is_none()
            && self.track.is_none()
            && self.date_time_original.is_none()
            && self.create_date.is_none()
            && self.num_channels.is_none()
            && self.sample_rate.is_none()
            && self.avg_bytes_per_sec.is_none()
            && self.bits_per_sample.is_none()
            && self.duration.is_none()
    }

    /// Format extracted metadata as MarkItDown-compatible `Key: Value\n` lines in
    /// canonical field order.
    pub fn to_markdown(&self) -> String {
        let mut out = String::new();
        let text_fields: [(&str, Option<&str>); 9] = [
            ("Title", self.title.as_deref()),
            ("Artist", self.artist.as_deref()),
            ("Author", self.author.as_deref()),
            ("Band", self.band.as_deref()),
            ("Album", self.album.as_deref()),
            ("Genre", self.genre.as_deref()),
            ("Track", self.track.as_deref()),
            ("DateTimeOriginal", self.date_time_original.as_deref()),
            ("CreateDate", self.create_date.as_deref()),
        ];
        for (key, value) in text_fields {
            if let Some(v) = value.map(str::trim).filter(|s| !s.is_empty()) {
                let _ = writeln!(out, "{key}: {v}");
            }
        }
        let numeric_fields: [(&str, Option<u32>); 4] = [
            ("NumChannels", self.num_channels),
            ("SampleRate", self.sample_rate),
            ("AvgBytesPerSec", self.avg_bytes_per_sec),
            ("BitsPerSample", self.bits_per_sample),
        ];
        for (key, value) in numeric_fields {
            if let Some(v) = value {
                let _ = writeln!(out, "{key}: {v}");
            }
        }
        if let Some(dur) = self
            .duration
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            let _ = writeln!(out, "Duration: {dur}");
        }
        out
    }
}

/// Extension hook for speech-to-text transcription.
///
/// Implement this trait to integrate a local Whisper engine, an HTTP ASR service,
/// or a Python `speech_recognition` plugin callback without pulling C/C++ build
/// dependencies into default builds.
pub trait AudioTranscriber: Send + Sync {
    /// Transcribe audio `bytes` of container `format` (e.g. `"wav"`, `"mp3"`, `"mp4"`).
    ///
    /// `language` carries an optional BCP-47 hint (such as `"en-US"` or `"en"`).
    /// Returning `Err(Error::MissingDependency(_))` causes [`AudioConverter`] to skip
    /// transcription and return extracted metadata cleanly, matching MarkItDown.
    ///
    /// # Errors
    ///
    /// Returns [`Error`] if transcription fails or a required backend/feature is missing.
    fn transcribe(
        &self,
        bytes: &[u8],
        format: &str,
        language: Option<&str>,
    ) -> Result<Option<String>>;
}

/// Configuration for [`WhisperHttpTranscriber`], targeting any OpenAI-compatible
/// `/v1/audio/transcriptions` HTTP endpoint (OpenAI Whisper, Azure OpenAI, or local
/// `whisper.cpp` HTTP servers).
#[cfg(any(feature = "audio", feature = "llm"))]
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WhisperApiConfig {
    /// Full transcription endpoint URL (e.g. `"https://api.openai.com/v1/audio/transcriptions"`).
    pub endpoint: String,
    /// Optional Bearer API key.
    pub api_key: Option<String>,
    /// Whisper model identifier (default: `"whisper-1"`).
    pub model: String,
    /// Optional HTTP timeout.
    pub timeout: Option<Duration>,
}

#[cfg(any(feature = "audio", feature = "llm"))]
impl WhisperApiConfig {
    /// Create a configuration targeting OpenAI's default Whisper transcriptions endpoint.
    pub fn new(endpoint: impl Into<String>, api_key: Option<String>) -> Self {
        Self {
            endpoint: endpoint.into(),
            api_key,
            model: "whisper-1".into(),
            timeout: Some(Duration::from_secs(120)),
        }
    }

    /// Build a configuration from explicit `MARKITFAST_AUDIO_*` environment variables.
    ///
    /// Requires `MARKITFAST_AUDIO_ENDPOINT` (or `MARKITFAST_WHISPER_ENDPOINT`) to be
    /// explicitly set so ambient API keys never trigger unintended network calls.
    pub fn from_env() -> Option<Self> {
        let endpoint = std::env::var("MARKITFAST_AUDIO_ENDPOINT")
            .ok()
            .or_else(|| std::env::var("MARKITFAST_WHISPER_ENDPOINT").ok())
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())?;
        let api_key = std::env::var("MARKITFAST_AUDIO_API_KEY")
            .ok()
            .or_else(|| std::env::var("OPENAI_API_KEY").ok())
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty());
        let model = std::env::var("MARKITFAST_AUDIO_MODEL")
            .ok()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| "whisper-1".into());

        Some(Self {
            endpoint,
            api_key,
            model,
            timeout: Some(Duration::from_secs(120)),
        })
    }
}

/// Pure-Rust HTTP Whisper transcription client.
///
/// Requires the `llm` Cargo feature at runtime to perform HTTPS requests via `ureq`
/// and `rustls`. When built with `--features audio` alone (without `llm`), calling
/// [`AudioTranscriber::transcribe`] returns [`Error::FeatureDisabled`] while still
/// exposing multipart payload helpers and [`WhisperApiConfig`].
#[cfg(any(feature = "audio", feature = "llm"))]
#[derive(Debug, Clone)]
pub struct WhisperHttpTranscriber {
    config: WhisperApiConfig,
}

#[cfg(any(feature = "audio", feature = "llm"))]
impl WhisperHttpTranscriber {
    /// Construct an HTTP Whisper transcriber from explicit configuration.
    pub fn new(config: WhisperApiConfig) -> Self {
        Self { config }
    }

    /// Construct an HTTP Whisper transcriber from `MARKITFAST_AUDIO_ENDPOINT`, if set.
    pub fn from_env() -> Option<Self> {
        WhisperApiConfig::from_env().map(Self::new)
    }

    /// Access the active Whisper API configuration.
    pub fn config(&self) -> &WhisperApiConfig {
        &self.config
    }
}

#[cfg(any(feature = "audio", feature = "llm"))]
impl AudioTranscriber for WhisperHttpTranscriber {
    fn transcribe(
        &self,
        bytes: &[u8],
        format: &str,
        language: Option<&str>,
    ) -> Result<Option<String>> {
        #[cfg(not(feature = "llm"))]
        {
            let _ = (bytes, format, language);
            Err(Error::FeatureDisabled {
                feature: "llm",
                format: "whisper-http-transcription".into(),
            })
        }

        #[cfg(feature = "llm")]
        {
            let (content_type, body) =
                build_whisper_multipart_body(bytes, format, &self.config.model, language);
            let agent = super::image::build_http_agent(self.config.timeout);
            let mut req = agent
                .post(&self.config.endpoint)
                .header("Content-Type", &content_type);
            if let Some(key) = self
                .config
                .api_key
                .as_deref()
                .filter(|k| !k.trim().is_empty())
            {
                req = req.header("Authorization", &format!("Bearer {key}"));
            }
            let response = req.send(body.as_slice()).map_err(|e| {
                Error::Conversion(format!("audio transcription request failed: {e}"))
            })?;
            let reader = response.into_body().into_reader();
            let raw = crate::limits::read_bounded(reader, MAX_TRANSCRIPTION_RESPONSE_BYTES)?;
            let text = std::str::from_utf8(&raw).map_err(|e| {
                Error::Conversion(format!("audio transcription response is not UTF-8: {e}"))
            })?;
            parse_whisper_transcription_response(text)
        }
    }
}

/// Build an RFC 7578 `multipart/form-data` request body for OpenAI-compatible
/// Whisper transcription endpoints.
///
/// Returns `(content_type_header, body_bytes)`.
#[cfg(any(feature = "audio", feature = "llm"))]
pub fn build_whisper_multipart_body(
    bytes: &[u8],
    format: &str,
    model: &str,
    language: Option<&str>,
) -> (String, Vec<u8>) {
    let boundary = "----markitfastWhisperBoundary7f3b9c2e";
    let clean_ext = format
        .trim()
        .trim_start_matches('.')
        .chars()
        .filter(char::is_ascii_alphanumeric)
        .collect::<String>();
    let ext = if clean_ext.is_empty() {
        "wav".to_string()
    } else {
        clean_ext.to_ascii_lowercase()
    };
    let mime = match ext.as_str() {
        "wav" => "audio/wav",
        "mp3" => "audio/mpeg",
        "m4a" => "audio/mp4",
        "mp4" => "video/mp4",
        "flac" => "audio/flac",
        "ogg" => "audio/ogg",
        "aac" => "audio/aac",
        _ => "application/octet-stream",
    };

    let mut body = Vec::with_capacity(bytes.len() + 512);
    // File part
    body.extend_from_slice(format!("--{boundary}\r\n").as_bytes());
    body.extend_from_slice(
        format!("Content-Disposition: form-data; name=\"file\"; filename=\"audio.{ext}\"\r\n")
            .as_bytes(),
    );
    body.extend_from_slice(format!("Content-Type: {mime}\r\n\r\n").as_bytes());
    body.extend_from_slice(bytes);
    body.extend_from_slice(b"\r\n");

    // Model part
    append_form_field(&mut body, boundary, "model", model);
    append_form_field(&mut body, boundary, "response_format", "json");

    // Optional ISO-639-1 language code (e.g. "en-US" -> "en")
    if let Some(lang) = language.map(str::trim).filter(|s| !s.is_empty()) {
        let primary = lang.split(['-', '_']).next().unwrap_or(lang);
        if !primary.is_empty() {
            append_form_field(&mut body, boundary, "language", primary);
        }
    }

    body.extend_from_slice(format!("--{boundary}--\r\n").as_bytes());
    let content_type = format!("multipart/form-data; boundary={boundary}");
    (content_type, body)
}

#[cfg(any(feature = "audio", feature = "llm"))]
fn append_form_field(body: &mut Vec<u8>, boundary: &str, name: &str, value: &str) {
    body.extend_from_slice(format!("--{boundary}\r\n").as_bytes());
    body.extend_from_slice(
        format!("Content-Disposition: form-data; name=\"{name}\"\r\n\r\n").as_bytes(),
    );
    body.extend_from_slice(value.as_bytes());
    body.extend_from_slice(b"\r\n");
}

/// Parse a Whisper API transcription response (JSON `{"text": "..."}` or plain text).
///
/// # Errors
///
/// Returns [`Error::Conversion`] if the response looks like JSON but fails to parse.
#[cfg(any(feature = "audio", feature = "llm"))]
pub fn parse_whisper_transcription_response(body: &str) -> Result<Option<String>> {
    let trimmed = body.trim();
    if trimmed.is_empty() {
        return Ok(None);
    }
    if trimmed.starts_with('{') {
        let value: serde_json::Value = serde_json::from_str(trimmed)
            .map_err(|e| Error::Conversion(format!("invalid whisper JSON response: {e}")))?;
        let text = value
            .get("text")
            .and_then(serde_json::Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string);
        return Ok(text);
    }
    Ok(Some(trimmed.to_string()))
}

/// Pure-Rust audio converter extracting RIFF/WAV and `lofty` container tags and
/// properties, with optional speech transcription via [`AudioTranscriber`].
///
/// By default (`AudioConverter::new()` / `AudioConverter::default()`), this converter
/// is 100% offline and pure Rust with zero network calls and zero subprocesses.
#[derive(Default)]
pub struct AudioConverter {
    transcriber: Option<Arc<dyn AudioTranscriber>>,
}

impl fmt::Debug for AudioConverter {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("AudioConverter")
            .field("has_transcriber", &self.transcriber.is_some())
            .finish()
    }
}

impl AudioConverter {
    /// Create a pure-Rust, offline audio metadata converter (no transcriber attached).
    pub fn new() -> Self {
        Self { transcriber: None }
    }

    /// Create an audio converter with an attached [`AudioTranscriber`] hook.
    pub fn with_transcriber(transcriber: Arc<dyn AudioTranscriber>) -> Self {
        Self {
            transcriber: Some(transcriber),
        }
    }

    /// Create an audio converter with [`WhisperHttpTranscriber::from_env`] attached when
    /// `MARKITFAST_AUDIO_ENDPOINT` is explicitly set, or offline otherwise.
    #[cfg(any(feature = "audio", feature = "llm"))]
    pub fn from_env() -> Self {
        Self {
            transcriber: WhisperHttpTranscriber::from_env()
                .map(|t| Arc::new(t) as Arc<dyn AudioTranscriber>),
        }
    }
}

impl Converter for AudioConverter {
    fn accepts(&self, info: &StreamInfo) -> bool {
        info.extension
            .as_deref()
            .is_some_and(|e| AUDIO_EXTENSIONS.contains(&e))
            || info
                .mimetype_essence()
                .is_some_and(|m| m.starts_with("audio/") || m.starts_with("video/mp4"))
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
        convert_audio_with_transcriber(bytes, info, options, self.transcriber.as_deref())
    }
}

/// Convert audio bytes to Markdown metadata plus an optional speech transcript from
/// `transcriber`.
///
/// # Errors
///
/// Returns [`Error::Conversion`] if non-empty input bytes are truncated or not a
/// recognized audio container, or propagates non-dependency errors from `transcriber`.
pub fn convert_audio_with_transcriber(
    bytes: &[u8],
    info: &StreamInfo,
    options: &ConversionOptions,
    transcriber: Option<&dyn AudioTranscriber>,
) -> Result<DocumentConverterResult> {
    if bytes.is_empty() {
        return Ok(DocumentConverterResult::new(""));
    }

    let metadata = extract_audio_metadata(bytes, info)?;
    let mut md = metadata.to_markdown();

    if let (Some(tr), Some(fmt_label)) = (transcriber, audio_format_label(bytes, info)) {
        let language = options
            .language
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .or(Some(DEFAULT_TRANSCRIPTION_LANGUAGE));
        match tr.transcribe(bytes, fmt_label, language) {
            Ok(Some(transcript)) => {
                let clean = transcript.trim();
                if !clean.is_empty() {
                    md.push_str("\n\n### Audio Transcript:\n");
                    md.push_str(clean);
                }
            }
            Ok(None) | Err(Error::MissingDependency(_)) => {}
            Err(err) => return Err(err),
        }
    }

    Ok(DocumentConverterResult::new(md.trim().to_string()))
}

/// Extract pure-Rust audio metadata from RIFF/WAV headers and `lofty`-supported
/// containers (MP3, M4A, MP4, FLAC, OGG, AAC, WAV).
///
/// # Errors
///
/// Returns [`Error::Conversion`] if the audio container is truncated or unrecognized.
pub fn extract_audio_metadata(bytes: &[u8], info: &StreamInfo) -> Result<AudioMetadata> {
    if bytes.is_empty() {
        return Ok(AudioMetadata::default());
    }

    let mut meta = AudioMetadata::default();
    let is_wav_hint = info.extension.as_deref() == Some(".wav")
        || matches!(
            info.mimetype_essence(),
            Some("audio/wav" | "audio/x-wav" | "audio/wave")
        );

    if bytes.starts_with(b"RIFF") || is_wav_hint {
        parse_wav(bytes, &mut meta)?;
        // Merge any embedded ID3 chunk in WAV via lofty without failing on WAVs without ID3.
        let _ = parse_with_lofty(bytes, info, &mut meta);
        return Ok(meta);
    }

    parse_with_lofty(bytes, info, &mut meta)?;
    Ok(meta)
}

fn audio_format_label(bytes: &[u8], info: &StreamInfo) -> Option<&'static str> {
    if let Some(ext) = info.extension.as_deref() {
        match ext {
            ".wav" => return Some("wav"),
            ".mp3" => return Some("mp3"),
            ".m4a" | ".mp4" => return Some("mp4"),
            ".flac" => return Some("flac"),
            ".ogg" => return Some("ogg"),
            ".aac" => return Some("aac"),
            _ => {}
        }
    }
    if let Some(mime) = info.mimetype_essence() {
        if mime.starts_with("audio/x-wav") || mime.starts_with("audio/wav") {
            return Some("wav");
        }
        if mime.starts_with("audio/mpeg") || mime.starts_with("audio/mp3") {
            return Some("mp3");
        }
        if mime.starts_with("video/mp4")
            || mime.starts_with("audio/mp4")
            || mime.starts_with("audio/x-m4a")
        {
            return Some("mp4");
        }
        if mime.starts_with("audio/flac") {
            return Some("flac");
        }
        if mime.starts_with("audio/ogg") {
            return Some("ogg");
        }
        if mime.starts_with("audio/aac") {
            return Some("aac");
        }
    }
    if bytes.starts_with(b"RIFF") && bytes.get(8..12) == Some(b"WAVE") {
        Some("wav")
    } else if bytes.starts_with(b"ID3")
        || bytes.starts_with(&[0xFF, 0xFB])
        || bytes.starts_with(&[0xFF, 0xF3])
        || bytes.starts_with(&[0xFF, 0xF2])
    {
        Some("mp3")
    } else if bytes.starts_with(b"fLaC") {
        Some("flac")
    } else if bytes.starts_with(b"OggS") {
        Some("ogg")
    } else if bytes.get(4..8) == Some(b"ftyp") {
        Some("mp4")
    } else {
        None
    }
}

fn parse_wav(bytes: &[u8], meta: &mut AudioMetadata) -> Result<()> {
    if bytes.len() < 12 || !bytes.starts_with(b"RIFF") || bytes.get(8..12) != Some(b"WAVE") {
        return Err(Error::Conversion(
            "malformed wav audio: missing RIFF/WAVE header".into(),
        ));
    }

    let mut pos = 12usize;
    let mut saw_fmt = false;
    let mut data_bytes: u64 = 0;

    for _ in 0..MAX_RIFF_CHUNKS {
        if pos >= bytes.len() {
            break;
        }
        if bytes.len() - pos < 8 {
            if saw_fmt && bytes.len() - pos == 1 {
                break;
            }
            return Err(Error::Conversion(
                "malformed wav audio: truncated RIFF chunk header".into(),
            ));
        }

        let chunk_id = bytes.get(pos..pos + 4).unwrap_or(&[]);
        let chunk_size = usize::try_from(read_u32_le(bytes, pos + 4).unwrap_or(0)).unwrap_or(0);
        let data_start = pos + 8;

        let Some(data_end) = data_start.checked_add(chunk_size) else {
            return Err(Error::Conversion(
                "malformed wav audio: chunk size overflow".into(),
            ));
        };

        if chunk_id == b"fmt " {
            let Some(fmt_data) = bytes.get(data_start..data_end) else {
                return Err(Error::Conversion(
                    "malformed wav audio: truncated fmt chunk".into(),
                ));
            };
            if fmt_data.len() < 16 {
                return Err(Error::Conversion(
                    "malformed wav audio: fmt chunk shorter than 16 bytes".into(),
                ));
            }
            let channels = u32::from(read_u16_le(fmt_data, 2).unwrap_or(0));
            let sample_rate = read_u32_le(fmt_data, 4).unwrap_or(0);
            let avg_bytes_per_sec = read_u32_le(fmt_data, 8).unwrap_or(0);
            let bits_per_sample = u32::from(read_u16_le(fmt_data, 14).unwrap_or(0));

            if channels > 0 {
                meta.num_channels = Some(channels);
            }
            if sample_rate > 0 {
                meta.sample_rate = Some(sample_rate);
            }
            if avg_bytes_per_sec > 0 {
                meta.avg_bytes_per_sec = Some(avg_bytes_per_sec);
            }
            if bits_per_sample > 0 {
                meta.bits_per_sample = Some(bits_per_sample);
            }
            saw_fmt = true;
        } else if chunk_id == b"data" {
            let available = bytes.len().saturating_sub(data_start);
            let actual = chunk_size.min(available);
            data_bytes = data_bytes.saturating_add(u64::try_from(actual).unwrap_or(u64::MAX));
        } else if chunk_id == b"LIST" {
            let Some(list_data) = bytes.get(data_start..data_end) else {
                return Err(Error::Conversion(
                    "malformed wav audio: truncated LIST chunk".into(),
                ));
            };
            if list_data.starts_with(b"INFO") {
                parse_riff_info(list_data.get(4..).unwrap_or(&[]), meta);
            }
        } else if data_end > bytes.len() {
            return Err(Error::Conversion(
                "malformed wav audio: chunk extends past end of input".into(),
            ));
        }

        let padded = chunk_size.saturating_add(chunk_size & 1);
        pos = match data_start.checked_add(padded) {
            Some(next) => next,
            None => break,
        };
    }

    if !saw_fmt {
        return Err(Error::Conversion(
            "malformed wav audio: missing fmt chunk".into(),
        ));
    }

    if data_bytes > 0 {
        if let Some(bps) = meta.avg_bytes_per_sec.filter(|&b| b > 0) {
            #[expect(
                clippy::cast_precision_loss,
                reason = "audio duration formatting only requires floating-point precision"
            )]
            let secs = (data_bytes as f64) / f64::from(bps);
            if secs.is_finite() && secs > 0.0 {
                meta.duration = Some(format_duration_secs(secs));
            }
        }
    }

    Ok(())
}

fn parse_riff_info(info_bytes: &[u8], meta: &mut AudioMetadata) {
    let mut pos = 0usize;
    for _ in 0..MAX_RIFF_CHUNKS {
        if pos + 8 > info_bytes.len() {
            break;
        }
        let fourcc = info_bytes.get(pos..pos + 4).unwrap_or(&[]);
        let len = usize::try_from(read_u32_le(info_bytes, pos + 4).unwrap_or(0)).unwrap_or(0);
        let data_start = pos + 8;
        let Some(data_end) = data_start.checked_add(len) else {
            break;
        };
        let Some(raw) = info_bytes.get(data_start..data_end) else {
            break;
        };

        let trimmed_bytes = raw
            .iter()
            .copied()
            .take_while(|&b| b != 0)
            .collect::<Vec<_>>();
        let decoded = match std::str::from_utf8(&trimmed_bytes) {
            Ok(s) => s.trim().to_string(),
            Err(_) => decode_windows_codepage(&trimmed_bytes, 1252)
                .trim()
                .to_string(),
        };

        if !decoded.is_empty() {
            match fourcc {
                b"INAM" => set_if_none(&mut meta.title, decoded),
                b"IART" => set_if_none(&mut meta.artist, decoded),
                b"IAUT" => set_if_none(&mut meta.author, decoded),
                b"IBND" => set_if_none(&mut meta.band, decoded),
                b"IPRD" => set_if_none(&mut meta.album, decoded),
                b"IGNR" => set_if_none(&mut meta.genre, decoded),
                b"ITRK" | b"IPRT" => set_if_none(&mut meta.track, decoded),
                b"ICRD" => set_if_none(&mut meta.date_time_original, decoded),
                b"IDIT" => set_if_none(&mut meta.create_date, decoded),
                _ => {}
            }
        }

        let padded = len.saturating_add(len & 1);
        pos = match data_start.checked_add(padded) {
            Some(next) => next,
            None => break,
        };
    }
}

fn parse_with_lofty(bytes: &[u8], info: &StreamInfo, meta: &mut AudioMetadata) -> Result<()> {
    let parse_opts = ParseOptions::new().read_cover_art(false);
    let mut probe = Probe::new(Cursor::new(bytes))
        .options(parse_opts)
        .guess_file_type()
        .map_err(|e| Error::Conversion(format!("failed to probe audio stream: {e}")))?;

    if probe.file_type().is_none() {
        if let Some(ft) = file_type_from_info(info) {
            probe = probe.set_file_type(ft);
        }
    }

    let tagged_file = probe
        .read()
        .map_err(|e| Error::Conversion(format!("malformed or unsupported audio input: {e}")))?;

    if let Some(primary) = tagged_file.primary_tag() {
        apply_lofty_tag(primary, meta);
    }
    for tag in tagged_file.tags() {
        apply_lofty_tag(tag, meta);
    }

    let props = tagged_file.properties();
    if meta.num_channels.is_none() {
        if let Some(ch) = props.channels().filter(|&c| c > 0) {
            meta.num_channels = Some(u32::from(ch));
        }
    }
    if meta.sample_rate.is_none() {
        if let Some(sr) = props.sample_rate().filter(|&r| r > 0) {
            meta.sample_rate = Some(sr);
        }
    }
    if meta.bits_per_sample.is_none() {
        if let Some(bd) = props.bit_depth().filter(|&b| b > 0) {
            meta.bits_per_sample = Some(u32::from(bd));
        }
    }
    if meta.duration.is_none() {
        let dur = props.duration();
        if !dur.is_zero() {
            meta.duration = Some(format_duration_secs(dur.as_secs_f64()));
        }
    }

    Ok(())
}

fn file_type_from_info(info: &StreamInfo) -> Option<FileType> {
    match info.extension.as_deref()? {
        ".wav" => Some(FileType::Wav),
        ".mp3" => Some(FileType::Mpeg),
        ".m4a" | ".mp4" => Some(FileType::Mp4),
        ".flac" => Some(FileType::Flac),
        ".aac" => Some(FileType::Aac),
        _ => None,
    }
}

fn apply_lofty_tag(tag: &Tag, meta: &mut AudioMetadata) {
    if let Some(title) = tag.title() {
        set_if_none(&mut meta.title, clean_text(&title));
    }
    if let Some(artist) = tag.artist() {
        set_if_none(&mut meta.artist, clean_text(&artist));
    }
    if let Some(author) = tag
        .get_string(&ItemKey::Composer)
        .or_else(|| tag.get_string(&ItemKey::Writer))
    {
        set_if_none(&mut meta.author, clean_text(author));
    }
    if let Some(band) = tag.get_string(&ItemKey::AlbumArtist) {
        set_if_none(&mut meta.band, clean_text(band));
    }
    if let Some(album) = tag.album() {
        set_if_none(&mut meta.album, clean_text(&album));
    }
    if let Some(genre) = tag.genre() {
        set_if_none(&mut meta.genre, clean_text(&genre));
    }
    if meta.track.is_none() {
        if let Some(track) = tag.track() {
            let formatted = match tag.track_total() {
                Some(total) => format!("{track}/{total}"),
                None => track.to_string(),
            };
            meta.track = Some(formatted);
        } else if let Some(track_str) = tag.get_string(&ItemKey::TrackNumber) {
            set_if_none(&mut meta.track, clean_text(track_str));
        }
    }
    if let Some(orig_date) = tag
        .get_string(&ItemKey::OriginalReleaseDate)
        .or_else(|| tag.get_string(&ItemKey::RecordingDate))
        .or_else(|| tag.get_string(&ItemKey::Year))
    {
        set_if_none(&mut meta.date_time_original, clean_text(orig_date));
    }
    if let Some(create_date) = tag
        .get_string(&ItemKey::EncodingTime)
        .or_else(|| tag.get_string(&ItemKey::ReleaseDate))
        .or_else(|| tag.get_string(&ItemKey::TaggingTime))
    {
        set_if_none(&mut meta.create_date, clean_text(create_date));
    }
}

fn format_duration_secs(secs: f64) -> String {
    if secs < 60.0 {
        format!("{secs:.2} s")
    } else {
        #[expect(
            clippy::cast_possible_truncation,
            clippy::cast_sign_loss,
            reason = "duration seconds are verified finite and non-negative before truncation"
        )]
        let total = secs.round() as u64;
        let hours = total / 3600;
        let mins = (total % 3600) / 60;
        let rem_secs = total % 60;
        format!("{hours}:{mins:02}:{rem_secs:02}")
    }
}

fn clean_text(raw: &str) -> String {
    raw.trim_matches('\0').trim().to_string()
}

fn set_if_none(slot: &mut Option<String>, val: String) {
    if slot.is_none() && !val.is_empty() {
        *slot = Some(val);
    }
}

fn read_u16_le(bytes: &[u8], offset: usize) -> Option<u16> {
    let slice = bytes.get(offset..offset + 2)?;
    let arr: [u8; 2] = slice.try_into().ok()?;
    Some(u16::from_le_bytes(arr))
}

fn read_u32_le(bytes: &[u8], offset: usize) -> Option<u32> {
    let slice = bytes.get(offset..offset + 4)?;
    let arr: [u8; 4] = slice.try_into().ok()?;
    Some(u32::from_le_bytes(arr))
}

#[cfg(test)]
mod tests {
    use super::*;

    struct MockTranscriber(&'static str);

    impl AudioTranscriber for MockTranscriber {
        fn transcribe(
            &self,
            _bytes: &[u8],
            _format: &str,
            _language: Option<&str>,
        ) -> Result<Option<String>> {
            Ok(Some(self.0.to_string()))
        }
    }

    struct MissingDepTranscriber;

    impl AudioTranscriber for MissingDepTranscriber {
        fn transcribe(
            &self,
            _bytes: &[u8],
            _format: &str,
            _language: Option<&str>,
        ) -> Result<Option<String>> {
            Err(Error::MissingDependency("speech_recognition".into()))
        }
    }

    fn minimal_wav_bytes() -> Vec<u8> {
        let mut out = Vec::new();
        out.extend_from_slice(b"RIFF");
        out.extend_from_slice(&36u32.to_le_bytes());
        out.extend_from_slice(b"WAVE");
        out.extend_from_slice(b"fmt ");
        out.extend_from_slice(&16u32.to_le_bytes());
        out.extend_from_slice(&1u16.to_le_bytes()); // PCM
        out.extend_from_slice(&1u16.to_le_bytes()); // mono
        out.extend_from_slice(&16000u32.to_le_bytes()); // sample rate
        out.extend_from_slice(&32000u32.to_le_bytes()); // avg bytes/sec
        out.extend_from_slice(&2u16.to_le_bytes()); // block align
        out.extend_from_slice(&16u16.to_le_bytes()); // bits per sample
        out.extend_from_slice(b"data");
        out.extend_from_slice(&0u32.to_le_bytes());
        out
    }

    #[test]
    fn accepts_audio_extensions_and_mimes() {
        let conv = AudioConverter::new();
        for ext in AUDIO_EXTENSIONS {
            assert!(conv.accepts(&StreamInfo::with_extension(ext)));
        }
        assert!(conv.accepts(&StreamInfo::with_mimetype("audio/x-wav")));
        assert!(conv.accepts(&StreamInfo::with_mimetype("audio/mpeg")));
        assert!(conv.accepts(&StreamInfo::with_mimetype("video/mp4")));
        assert!(!conv.accepts(&StreamInfo::with_extension("pdf")));
    }

    #[test]
    fn transcriber_hook_appends_transcript_and_ignores_missing_dep() {
        let wav = minimal_wav_bytes();
        let conv = AudioConverter::with_transcriber(Arc::new(MockTranscriber("Hello world.")));
        let res = conv
            .convert(
                &wav,
                &StreamInfo::with_extension("wav"),
                &ConversionOptions::default(),
            )
            .unwrap();
        assert!(res.markdown.contains("SampleRate: 16000"));
        assert!(
            res.markdown
                .ends_with("\n\n### Audio Transcript:\nHello world.")
        );

        let fallback_conv = AudioConverter::with_transcriber(Arc::new(MissingDepTranscriber));
        let fallback_res = fallback_conv
            .convert(
                &wav,
                &StreamInfo::with_extension("wav"),
                &ConversionOptions::default(),
            )
            .unwrap();
        assert!(fallback_res.markdown.contains("SampleRate: 16000"));
        assert!(!fallback_res.markdown.contains("Audio Transcript"));
    }

    #[cfg(any(feature = "audio", feature = "llm"))]
    #[test]
    fn whisper_multipart_and_response_parser_work_offline() {
        let wav = minimal_wav_bytes();
        let (ct, body) = build_whisper_multipart_body(&wav, "wav", "whisper-1", Some("en-US"));
        assert!(ct.starts_with("multipart/form-data; boundary="));
        let body_str = String::from_utf8_lossy(&body);
        assert!(body_str.contains("filename=\"audio.wav\""));
        assert!(body_str.contains("name=\"model\"\r\n\r\nwhisper-1"));
        assert!(body_str.contains("name=\"language\"\r\n\r\nen"));

        assert_eq!(
            parse_whisper_transcription_response(r#"{"text": "  Test transcript  "}"#)
                .unwrap()
                .as_deref(),
            Some("Test transcript")
        );
    }
}
