//! Integration tests for image, audio, Bing SERP, YouTube, and Azure Document
//! Intelligence converters across default and optional Cargo feature flags.

use std::io::Write as _;
use std::sync::{Arc, Mutex};

use flate2::Compression;
use flate2::write::ZlibEncoder;
use markitfast_core::converters::audio::{AudioTranscriber, convert_audio_with_transcriber};
use markitfast_core::converters::image::{
    DEFAULT_IMAGE_CAPTION_PROMPT, ImageCaptioner, build_openai_vision_payload,
    convert_image_with_captioner, parse_openai_caption_response,
};
use markitfast_core::converters::services::{
    build_cu_analyze_url, build_docintel_analyze_url, canonical_cu_mime_type, content_type_for_cu,
    detect_cu_file_type, extract_youtube_video_id, fields_to_front_matter,
    known_prebuilt_cu_modality, parse_cu_analyze_json, parse_docintel_analyze_json,
    parse_youtube_caption_xml, resolve_cu_analyzer_modality, select_caption_track,
};
use markitfast_core::converters::{
    BingSerpConverter, ContentUnderstandingClient, ContentUnderstandingConfig,
    ContentUnderstandingContentItem, ContentUnderstandingConverter, ContentUnderstandingFileType,
    ContentUnderstandingModality, ContentUnderstandingRequest, ContentUnderstandingResponse,
    DocumentIntelligenceClient, DocumentIntelligenceConfig, DocumentIntelligenceConverter,
    DocumentIntelligenceFileType, DocumentIntelligenceRequest, DocumentIntelligenceResponse,
    ImageConverter, YouTubeCaptionTrack, YouTubeConverter, YouTubeTranscriptFetcher,
};
use markitfast_core::{
    ConversionOptions, Converter, DocumentConverterResult, Error, MarkItFast,
    PRIORITY_GENERIC_FILE_FORMAT, Result, StreamInfo,
};

fn fixture_path(rel: &str) -> String {
    format!("{}/../../tests/fixtures/{rel}", env!("CARGO_MANIFEST_DIR"))
}

fn golden_path(rel: &str) -> String {
    format!(
        "{}/../../benchmarks/golden/fixtures/{rel}.md",
        env!("CARGO_MANIFEST_DIR")
    )
}

// ---------------------------------------------------------------------------
// ImageConverter tests
// ---------------------------------------------------------------------------

#[test]
fn image_exif_jpeg_fixture_extracts_all_metadata_in_canonical_order() {
    let md = MarkItFast::new();
    let res = md
        .convert_file(fixture_path("image/sample_exif.jpg"))
        .unwrap();
    assert_eq!(res.title, None);
    assert_eq!(
        res.markdown,
        concat!(
            "ImageSize: 120x80\n",
            "Description: Synthetic benchmark test photograph\n",
            "Artist: Jane Researcher\n",
            "DateTimeOriginal: 2025:01:15 10:30:00\n",
            "CreateDate: 2025:01:15 10:30:00\n",
            "GPSPosition: 47 deg 38' 32.28\" N, 122 deg 8' 12.84\" W\n",
        )
    );
}

#[test]
fn image_meta_png_fixture_extracts_dimensions_and_text_chunks() {
    let md = MarkItFast::new();
    let res = md
        .convert_file(fixture_path("image/sample_meta.png"))
        .unwrap();
    assert_eq!(res.title, None);
    assert_eq!(
        res.markdown,
        concat!(
            "ImageSize: 96x64\n",
            "Title: MarkItFast Sample PNG\n",
            "Description: Synthetic PNG fixture with text metadata chunks\n",
            "Author: Jane Researcher\n",
            "CreateDate: 2025-01-15T10:30:00Z\n",
        )
    );
}

fn png_chunk(chunk_type: &[u8; 4], data: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(12 + data.len());
    out.extend_from_slice(&u32::try_from(data.len()).unwrap_or(0).to_be_bytes());
    out.extend_from_slice(chunk_type);
    out.extend_from_slice(data);
    // CRC placeholder (not validated by metadata reader).
    out.extend_from_slice(&0u32.to_be_bytes());
    out
}

#[test]
fn image_png_ztxt_and_itxt_xmp_extract_metadata() {
    let mut png = vec![0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A];
    let mut ihdr = [0u8; 13];
    ihdr[0..4].copy_from_slice(&320u32.to_be_bytes());
    ihdr[4..8].copy_from_slice(&200u32.to_be_bytes());
    ihdr[8] = 8; // bit depth
    ihdr[9] = 2; // RGB
    png.extend_from_slice(&png_chunk(b"IHDR", &ihdr));

    // Compressed zTXt chunk: Keywords\0\0<zlib("rust, markdown")>
    let mut z = ZlibEncoder::new(Vec::new(), Compression::default());
    z.write_all(b"rust, markdown").unwrap();
    let compressed = z.finish().unwrap();
    let mut ztxt = Vec::new();
    ztxt.extend_from_slice(b"Keywords\0\x00");
    ztxt.extend_from_slice(&compressed);
    png.extend_from_slice(&png_chunk(b"zTXt", &ztxt));

    // Uncompressed iTXt XMP chunk.
    let xmp = br#"<x:xmpmeta xmlns:x="adobe:ns:meta/"><rdf:RDF xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#"><rdf:Description xmlns:dc="http://purl.org/dc/elements/1.1/" xmlns:pdf="http://ns.adobe.com/pdf/1.3/" xmlns:photoshop="http://ns.adobe.com/photoshop/1.0/"><dc:title><rdf:Alt><rdf:li>XMP PNG Title</rdf:li></rdf:Alt></dc:title><photoshop:Headline>Hero Banner</photoshop:Headline><pdf:Author>XMP Author</pdf:Author></rdf:Description></rdf:RDF></x:xmpmeta>"#;
    let mut itxt = Vec::new();
    itxt.extend_from_slice(b"XML:com.adobe.xmp\0\x00\x00\0\0");
    itxt.extend_from_slice(xmp);
    png.extend_from_slice(&png_chunk(b"iTXt", &itxt));
    png.extend_from_slice(&png_chunk(b"IEND", &[]));

    let res = MarkItFast::new()
        .convert_bytes(&png, &StreamInfo::with_extension("png"))
        .unwrap();
    assert_eq!(
        res.markdown,
        concat!(
            "ImageSize: 320x200\n",
            "Title: XMP PNG Title\n",
            "Caption: Hero Banner\n",
            "Keywords: rust, markdown\n",
            "Author: XMP Author\n",
        )
    );
}

#[test]
fn image_jpeg_xmp_and_tiff_extract_metadata() {
    // Minimal synthetic JPEG with APP1 XMP + SOF0 (640x480) + EOI.
    let xmp = br#"http://ns.adobe.com/xap/1.0/\0<x:xmpmeta xmlns:x="adobe:ns:meta/"><rdf:RDF xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#"><rdf:Description xmlns:dc="http://purl.org/dc/elements/1.1/" xmlns:pdf="http://ns.adobe.com/pdf/1.3/"><dc:title><rdf:Alt><rdf:li>Paper Figure</rdf:li></rdf:Alt></dc:title><dc:description><rdf:Alt><rdf:li>Architecture diagram</rdf:li></rdf:Alt></dc:description><dc:subject><rdf:Bag><rdf:li>llm</rdf:li><rdf:li>rust</rdf:li></rdf:Bag></dc:subject><pdf:Author>Research Team</pdf:Author></rdf:Description></rdf:RDF></x:xmpmeta>"#;
    let mut xmp_payload = b"http://ns.adobe.com/xap/1.0/\0".to_vec();
    xmp_payload.extend_from_slice(&xmp[29..]);

    let mut jpg = vec![0xFF, 0xD8];
    // APP1 XMP
    jpg.extend_from_slice(&[0xFF, 0xE1]);
    jpg.extend_from_slice(&u16::try_from(xmp_payload.len() + 2).unwrap().to_be_bytes());
    jpg.extend_from_slice(&xmp_payload);
    // SOF0: precision=8, height=480, width=640, 1 component
    let sof = [8u8, 0x01, 0xE0, 0x02, 0x80, 1, 1, 0x11, 0];
    jpg.extend_from_slice(&[0xFF, 0xC0]);
    jpg.extend_from_slice(&u16::try_from(sof.len() + 2).unwrap().to_be_bytes());
    jpg.extend_from_slice(&sof);
    jpg.extend_from_slice(&[0xFF, 0xD9]);

    let res = MarkItFast::new()
        .convert_bytes(&jpg, &StreamInfo::default())
        .unwrap();
    assert_eq!(
        res.markdown,
        concat!(
            "ImageSize: 640x480\n",
            "Title: Paper Figure\n",
            "Description: Architecture diagram\n",
            "Keywords: llm, rust\n",
            "Author: Research Team\n",
        )
    );

    // Minimal valid Little-Endian TIFF with ImageWidth=40, ImageLength=30, Artist="Tiff Artist".
    let artist = b"Tiff Artist\0";
    let mut tiff = Vec::new();
    tiff.extend_from_slice(b"II"); // LE
    tiff.extend_from_slice(&42u16.to_le_bytes());
    tiff.extend_from_slice(&8u32.to_le_bytes()); // IFD0 offset
    tiff.extend_from_slice(&3u16.to_le_bytes()); // 3 entries
    // Tag 256 (ImageWidth), LONG(4), count=1, val=40
    tiff.extend_from_slice(&256u16.to_le_bytes());
    tiff.extend_from_slice(&4u16.to_le_bytes());
    tiff.extend_from_slice(&1u32.to_le_bytes());
    tiff.extend_from_slice(&40u32.to_le_bytes());
    // Tag 257 (ImageLength), LONG(4), count=1, val=30
    tiff.extend_from_slice(&257u16.to_le_bytes());
    tiff.extend_from_slice(&4u16.to_le_bytes());
    tiff.extend_from_slice(&1u32.to_le_bytes());
    tiff.extend_from_slice(&30u32.to_le_bytes());
    // Tag 315 (Artist), ASCII(2), count=12, offset=8 + 2 + 3*12 + 4 = 50
    let artist_offset: u32 = 8 + 2 + 3 * 12 + 4;
    tiff.extend_from_slice(&315u16.to_le_bytes());
    tiff.extend_from_slice(&2u16.to_le_bytes());
    tiff.extend_from_slice(&u32::try_from(artist.len()).unwrap().to_le_bytes());
    tiff.extend_from_slice(&artist_offset.to_le_bytes());
    tiff.extend_from_slice(&0u32.to_le_bytes()); // next IFD = 0
    tiff.extend_from_slice(artist);

    let tiff_res = MarkItFast::new()
        .convert_bytes(&tiff, &StreamInfo::default())
        .unwrap();
    assert_eq!(tiff_res.markdown, "ImageSize: 40x30\nArtist: Tiff Artist\n");
}

#[test]
fn image_empty_and_malformed_inputs_handled_safely() {
    let md = MarkItFast::new();

    // Empty bytes with image hint return empty markdown cleanly.
    let empty_jpg = md
        .convert_bytes(b"", &StreamInfo::with_extension("jpg"))
        .unwrap();
    assert_eq!(empty_jpg.markdown, "");

    let empty_png = md
        .convert_bytes(b"", &StreamInfo::with_extension("png"))
        .unwrap();
    assert_eq!(empty_png.markdown, "");

    // Malformed fixtures return Error::Conversion and never panic.
    let bad_jpg = md
        .convert_file(fixture_path("image/malformed.jpg"))
        .unwrap_err();
    assert!(matches!(bad_jpg, Error::Conversion(_)));

    let bad_png = md
        .convert_file(fixture_path("image/malformed.png"))
        .unwrap_err();
    assert!(matches!(bad_png, Error::Conversion(_)));

    let garbage = md
        .convert_bytes(b"not-an-image", &StreamInfo::with_extension("webp"))
        .unwrap_err();
    assert!(matches!(garbage, Error::Conversion(_)));
}

struct RecordingCaptioner {
    prompts: Arc<Mutex<Vec<String>>>,
    response: Result<Option<String>>,
}

impl ImageCaptioner for RecordingCaptioner {
    fn caption(&self, _bytes: &[u8], _info: &StreamInfo, prompt: &str) -> Result<Option<String>> {
        if let Ok(mut guard) = self.prompts.lock() {
            guard.push(prompt.to_string());
        }
        match &self.response {
            Ok(v) => Ok(v.clone()),
            Err(e) => Err(Error::Conversion(e.to_string())),
        }
    }
}

struct FallbackImageConverter;

impl Converter for FallbackImageConverter {
    fn accepts(&self, info: &StreamInfo) -> bool {
        info.extension.as_deref() == Some(".jpg")
    }

    fn priority(&self) -> f64 {
        PRIORITY_GENERIC_FILE_FORMAT
    }

    fn convert(
        &self,
        _bytes: &[u8],
        _info: &StreamInfo,
        _options: &ConversionOptions,
    ) -> Result<DocumentConverterResult> {
        Ok(DocumentConverterResult::new("Fallback image description"))
    }
}

#[test]
fn image_captioner_hook_formats_description_and_propagates_errors_for_fallback() {
    let jpg_bytes = std::fs::read(fixture_path("image/sample_exif.jpg")).unwrap();
    let prompts = Arc::new(Mutex::new(Vec::new()));
    let captioner = RecordingCaptioner {
        prompts: Arc::clone(&prompts),
        response: Ok(Some("  A green benchmark photo.  ".into())),
    };

    let mut opts = ConversionOptions::default();
    let res = convert_image_with_captioner(
        &jpg_bytes,
        &StreamInfo::with_extension("jpg"),
        &opts,
        Some(&captioner),
    )
    .unwrap();
    assert!(res.markdown.starts_with("ImageSize: 120x80\n"));
    assert!(
        res.markdown
            .ends_with("\n# Description:\nA green benchmark photo.\n")
    );
    assert_eq!(
        prompts.lock().unwrap().as_slice(),
        &[DEFAULT_IMAGE_CAPTION_PROMPT.to_string()]
    );

    // Custom prompt override is forwarded.
    opts.llm_prompt = Some("Describe the colors.".into());
    let _ = convert_image_with_captioner(
        &jpg_bytes,
        &StreamInfo::with_extension("jpg"),
        &opts,
        Some(&captioner),
    )
    .unwrap();
    assert_eq!(
        prompts.lock().unwrap().last().unwrap(),
        "Describe the colors."
    );

    // Captioner error propagates and lets a fallback converter handle the stream.
    let failing = Arc::new(RecordingCaptioner {
        prompts: Arc::new(Mutex::new(Vec::new())),
        response: Err(Error::Conversion("vision api unavailable".into())),
    });
    let mut md = MarkItFast::empty(ConversionOptions::default());
    md.register(Box::new(ImageConverter::with_captioner(failing)));
    md.register(Box::new(FallbackImageConverter));
    let fallback = md
        .convert_bytes(&jpg_bytes, &StreamInfo::with_extension("jpg"))
        .unwrap();
    assert_eq!(fallback.markdown, "Fallback image description");

    // Payload & response helpers stay pure-Rust and offline.
    let payload = build_openai_vision_payload(
        &jpg_bytes,
        &StreamInfo::with_extension("jpg"),
        "gpt-4o",
        Some("Caption please"),
    );
    assert_eq!(payload["model"], "gpt-4o");
    assert_eq!(
        parse_openai_caption_response(r#"{"choices":[{"message":{"content":"Done"}}]}"#)
            .unwrap()
            .as_deref(),
        Some("Done")
    );
}

#[cfg(feature = "llm")]
#[test]
fn openai_vision_config_and_captioner_compile_and_stay_offline_by_default() {
    use markitfast_core::converters::{OpenAiVisionCaptioner, OpenAiVisionConfig};

    let cfg = OpenAiVisionConfig::new("gpt-4o", Some("test-key".into()));
    let cap = OpenAiVisionCaptioner::new(cfg);
    assert_eq!(cap.config().model, "gpt-4o");
    assert_eq!(cap.config().base_url, "https://api.openai.com/v1");
}

// ---------------------------------------------------------------------------
// AudioConverter tests
// ---------------------------------------------------------------------------

#[test]
fn audio_wav_fixtures_extract_riff_info_and_properties() {
    let md = MarkItFast::new();

    let res = md.convert_file(fixture_path("audio/sample.wav")).unwrap();
    assert_eq!(res.title, None);
    assert_eq!(
        res.markdown,
        concat!(
            "Title: MarkItFast Tone Fixture\n",
            "Artist: MarkItFast Suite\n",
            "Album: Synthetic Audio\n",
            "DateTimeOriginal: 2025-01-15\n",
            "NumChannels: 1\n",
            "SampleRate: 16000\n",
            "AvgBytesPerSec: 32000\n",
            "BitsPerSample: 16\n",
            "Duration: 0.50 s",
        )
    );

    // Valid empty WAV (0 audio frames): emits fmt properties without Duration.
    let empty_wav = md.convert_file(fixture_path("audio/empty.wav")).unwrap();
    assert_eq!(
        empty_wav.markdown,
        concat!(
            "NumChannels: 1\n",
            "SampleRate: 16000\n",
            "AvgBytesPerSec: 32000\n",
            "BitsPerSample: 16",
        )
    );
}

fn syncsafe_bytes(len: u32) -> [u8; 4] {
    [
        u8::try_from((len >> 21) & 0x7F).unwrap_or(0),
        u8::try_from((len >> 14) & 0x7F).unwrap_or(0),
        u8::try_from((len >> 7) & 0x7F).unwrap_or(0),
        u8::try_from(len & 0x7F).unwrap_or(0),
    ]
}

fn id3_text_frame(frame_id: &[u8; 4], value: &str) -> Vec<u8> {
    let mut payload = Vec::with_capacity(1 + value.len());
    payload.push(3); // UTF-8 text encoding in ID3v2.4
    payload.extend_from_slice(value.as_bytes());
    let len = u32::try_from(payload.len()).unwrap_or(0);
    let size_bytes = syncsafe_bytes(len);
    let mut frame = Vec::with_capacity(10 + payload.len());
    frame.extend_from_slice(frame_id);
    frame.extend_from_slice(&size_bytes);
    frame.extend_from_slice(&[0x00, 0x00]); // flags
    frame.extend_from_slice(&payload);
    frame
}

fn build_synthetic_mp3() -> Vec<u8> {
    let mut frames = Vec::new();
    frames.extend_from_slice(&id3_text_frame(b"TIT2", "Synthetic Track"));
    frames.extend_from_slice(&id3_text_frame(b"TPE1", "Rust Artist"));
    frames.extend_from_slice(&id3_text_frame(b"TCOM", "Lead Composer"));
    frames.extend_from_slice(&id3_text_frame(b"TPE2", "The Crates"));
    frames.extend_from_slice(&id3_text_frame(b"TALB", "Pure Rust Album"));
    frames.extend_from_slice(&id3_text_frame(b"TCON", "Electronic"));
    frames.extend_from_slice(&id3_text_frame(b"TRCK", "3/10"));
    frames.extend_from_slice(&id3_text_frame(b"TDRC", "2025"));

    let tag_len = u32::try_from(frames.len()).unwrap_or(0);
    let syncsafe = syncsafe_bytes(tag_len);

    let mut mp3 = Vec::new();
    mp3.extend_from_slice(b"ID3");
    mp3.extend_from_slice(&[4, 0, 0]); // ID3v2.4.0, no flags
    mp3.extend_from_slice(&syncsafe);
    mp3.extend_from_slice(&frames);

    // Append two minimal MPEG-1 Layer III 128 kbps 44100 Hz stereo frames (417 bytes each).
    // Header: 0xFF 0xFB 0x90 0x00 (MPEG1, Layer III, no CRC, 128kbps, 44100Hz, stereo).
    let mut mpeg_frame = vec![0xFF, 0xFB, 0x90, 0x00];
    mpeg_frame.resize(417, 0);
    mp3.extend_from_slice(&mpeg_frame);
    mp3.extend_from_slice(&mpeg_frame);
    mp3
}

#[test]
fn audio_mp3_id3_tags_and_properties_extracted_via_lofty() {
    let mp3 = build_synthetic_mp3();
    let res = MarkItFast::new()
        .convert_bytes(&mp3, &StreamInfo::default())
        .unwrap();
    assert!(res.markdown.contains("Title: Synthetic Track"));
    assert!(res.markdown.contains("Artist: Rust Artist"));
    assert!(res.markdown.contains("Author: Lead Composer"));
    assert!(res.markdown.contains("Band: The Crates"));
    assert!(res.markdown.contains("Album: Pure Rust Album"));
    assert!(res.markdown.contains("Genre: Electronic"));
    assert!(res.markdown.contains("Track: 3/10"));
    assert!(res.markdown.contains("DateTimeOriginal: 2025"));
    assert!(res.markdown.contains("NumChannels: 2"));
    assert!(res.markdown.contains("SampleRate: 44100"));
}

#[test]
fn audio_empty_and_malformed_inputs_handled_safely() {
    let md = MarkItFast::new();

    let empty = md
        .convert_bytes(b"", &StreamInfo::with_extension("wav"))
        .unwrap();
    assert_eq!(empty.markdown, "");

    let bad_wav = md
        .convert_file(fixture_path("audio/malformed.wav"))
        .unwrap_err();
    assert!(matches!(bad_wav, Error::Conversion(_)));

    let bad_mp3 = md
        .convert_bytes(b"not-an-mp3-stream", &StreamInfo::with_extension("mp3"))
        .unwrap_err();
    assert!(matches!(bad_mp3, Error::Conversion(_)));
}

type TranscribeCallLog = Arc<Mutex<Vec<(String, Option<String>)>>>;

struct RecordingTranscriber {
    calls: TranscribeCallLog,
    output: Option<String>,
}

impl AudioTranscriber for RecordingTranscriber {
    fn transcribe(
        &self,
        _bytes: &[u8],
        format: &str,
        language: Option<&str>,
    ) -> Result<Option<String>> {
        if let Ok(mut guard) = self.calls.lock() {
            guard.push((format.to_string(), language.map(str::to_string)));
        }
        Ok(self.output.clone())
    }
}

#[test]
fn audio_transcriber_hook_appends_transcript_and_passes_language() {
    let wav = std::fs::read(fixture_path("audio/sample.wav")).unwrap();
    let calls = Arc::new(Mutex::new(Vec::new()));
    let transcriber = RecordingTranscriber {
        calls: Arc::clone(&calls),
        output: Some("Transcribed tone fixture.".into()),
    };
    let opts = ConversionOptions {
        language: Some("fr-FR".into()),
        ..Default::default()
    };

    let res = convert_audio_with_transcriber(
        &wav,
        &StreamInfo::with_extension("wav"),
        &opts,
        Some(&transcriber),
    )
    .unwrap();
    assert!(res.markdown.contains("Title: MarkItFast Tone Fixture"));
    assert!(
        res.markdown
            .ends_with("\n\n### Audio Transcript:\nTranscribed tone fixture.")
    );
    assert_eq!(
        calls.lock().unwrap().as_slice(),
        &[("wav".to_string(), Some("fr-FR".to_string()))]
    );
}

#[cfg(all(feature = "audio", not(feature = "llm")))]
#[test]
fn audio_feature_without_llm_returns_feature_disabled_for_http_whisper() {
    use markitfast_core::converters::{AudioConverter, WhisperApiConfig, WhisperHttpTranscriber};

    let cfg = WhisperApiConfig::new("https://api.openai.com/v1/audio/transcriptions", None);
    let tr = WhisperHttpTranscriber::new(cfg);
    let wav = std::fs::read(fixture_path("audio/sample.wav")).unwrap();
    let conv = AudioConverter::with_transcriber(Arc::new(tr));
    let err = conv
        .convert(
            &wav,
            &StreamInfo::with_extension("wav"),
            &ConversionOptions::default(),
        )
        .unwrap_err();
    assert!(matches!(err, Error::FeatureDisabled { feature: "llm", .. }));
}

#[cfg(any(feature = "audio", feature = "llm"))]
#[test]
fn audio_whisper_config_and_helpers_compile_across_audio_and_llm_features() {
    use markitfast_core::converters::{WhisperApiConfig, WhisperHttpTranscriber};

    let cfg = WhisperApiConfig::new("http://127.0.0.1:8080/v1/audio/transcriptions", None);
    let tr = WhisperHttpTranscriber::new(cfg);
    assert_eq!(tr.config().model, "whisper-1");
}

// ---------------------------------------------------------------------------
// BingSerpConverter tests
// ---------------------------------------------------------------------------

#[test]
fn bing_serp_fixture_matches_golden_byte_for_byte() {
    let html = std::fs::read(fixture_path("html/bing_serp.html")).unwrap();
    let expected = std::fs::read_to_string(golden_path("html/bing_serp.html")).unwrap();
    let info = StreamInfo::with_url("https://www.bing.com/search?q=rust+markdown")
        .copy_and_update(&StreamInfo::with_extension("html"));

    let res = MarkItFast::new().convert_bytes(&html, &info).unwrap();
    assert_eq!(res.title.as_deref(), Some("rust markdown - Search"));
    assert_eq!(res.markdown, expected);
}

#[test]
fn bing_serp_handles_tptt_slug_data_uris_empty_and_malformed() {
    let html = br#"<!DOCTYPE html><html><head><title>Test</title></head><body>
      <div class="b_algo">
        <span class="tptt">Site</span>
        <span class="algoSlug_icon">ICON</span>
        <h2><a href="https://www.bing.com/ck/a?u=a1aHR0cHM6Ly9ydXN0LWxhbmcub3Jn">Rust Lang</a></h2>
        <p><img alt="Logo" src="data:image/svg+xml;base64,PHN2Zz4=">Fast <em>systems</em> language.</p>
      </div>
      <div class="b_algo">
        <h2><a href="https://www.bing.com/ck/a?u=a1!!!invalid-base64!!!">Fallback Link</a></h2>
      </div>
    </body></html>"#;

    let info = StreamInfo::with_url("https://www.bing.com/search?q=rust")
        .copy_and_update(&StreamInfo::with_extension("html"));
    let res = MarkItFast::new().convert_bytes(html, &info).unwrap();
    assert!(res.markdown.contains("[Rust Lang](https://rust-lang.org)"));
    assert!(!res.markdown.contains("ICON"));
    assert!(res.markdown.contains("data:image/svg+xml;base64..."));
    assert!(!res.markdown.contains("PHN2Zz4="));
    assert!(res.markdown.contains("Fast *systems* language."));
    assert!(res.markdown.contains("[Fallback Link]"));

    // Empty HTML produces header without panicking.
    let empty = BingSerpConverter::new()
        .convert(b"", &info, &ConversionOptions::default())
        .unwrap();
    assert!(
        empty
            .markdown
            .starts_with("## A Bing search for 'rust' found the following results:")
    );

    // Non-Bing URL is rejected by accepts() and returns error on direct convert().
    let non_bing = StreamInfo::with_url("https://example.org/search?q=rust")
        .copy_and_update(&StreamInfo::with_extension("html"));
    assert!(!BingSerpConverter::new().accepts(&non_bing));
    let err = BingSerpConverter::new()
        .convert(html, &non_bing, &ConversionOptions::default())
        .unwrap_err();
    assert!(matches!(err, Error::Conversion(_)));
}

// ---------------------------------------------------------------------------
// YouTubeConverter tests
// ---------------------------------------------------------------------------

#[test]
fn youtube_fixture_matches_golden_exactly() {
    let html = std::fs::read(fixture_path("html/youtube.html")).unwrap();
    let expected = std::fs::read_to_string(golden_path("html/youtube.html")).unwrap();
    let info = StreamInfo::with_url("https://www.youtube.com/watch?v=dQw4w9WgXcQ")
        .copy_and_update(&StreamInfo::with_extension("html"));

    let res = MarkItFast::new().convert_bytes(&html, &info).unwrap();
    assert_eq!(res.title.as_deref(), Some("MarkItFast Demo Video"));
    assert_eq!(res.markdown.trim_end(), expected.trim_end());
}

type YouTubeFetchLog = Arc<Mutex<Vec<(String, usize, Option<String>)>>>;

struct MockYouTubeTranscriptFetcher {
    captured: YouTubeFetchLog,
    xml: String,
}

impl YouTubeTranscriptFetcher for MockYouTubeTranscriptFetcher {
    fn fetch_transcript(
        &self,
        video_id: &str,
        caption_tracks: &[YouTubeCaptionTrack],
        language: Option<&str>,
    ) -> Result<Option<String>> {
        if let Ok(mut guard) = self.captured.lock() {
            guard.push((
                video_id.to_string(),
                caption_tracks.len(),
                language.map(str::to_string),
            ));
        }
        let _selected = select_caption_track(caption_tracks, language);
        let parsed = parse_youtube_caption_xml(&self.xml)?;
        Ok(Some(parsed))
    }
}

#[test]
fn youtube_player_response_transcript_hook_and_html_fallback() {
    // 1. ytInitialPlayerResponse + captionTracks + custom transcript fetcher.
    let html = br#"<!DOCTYPE html><html><head>
      <script>
        var ytInitialPlayerResponse = {
          "videoDetails": {
            "title": "Rust Performance Deep Dive",
            "shortDescription": "Zero-copy parsing benchmarks.",
            "viewCount": "12345",
            "keywords": ["rust", "performance"],
            "lengthSeconds": "125"
          },
          "captions": {
            "playerCaptionsTracklistRenderer": {
              "captionTracks": [
                {"baseUrl": "https://www.youtube.com/api/timedtext?v=abc123&lang=en", "languageCode": "en", "name": {"simpleText": "English"}}
              ]
            }
          }
        };
      </script>
    </head><body></body></html>"#;

    let captured = Arc::new(Mutex::new(Vec::new()));
    let fetcher = Arc::new(MockYouTubeTranscriptFetcher {
        captured: Arc::clone(&captured),
        xml: r#"<transcript><text start="0">Welcome to</text><text start="2">Rust benchmarks!</text></transcript>"#.into(),
    });
    let conv = YouTubeConverter::with_transcript_fetcher(fetcher);
    let info = StreamInfo::with_url("https://youtu.be/abc123")
        .copy_and_update(&StreamInfo::with_extension("html"));
    assert!(conv.accepts(&info));
    assert_eq!(
        extract_youtube_video_id("https://www.youtube.com/shorts/xyz789").as_deref(),
        Some("xyz789")
    );

    let res = conv
        .convert(
            html,
            &info,
            &ConversionOptions {
                language: Some("en".into()),
                ..Default::default()
            },
        )
        .unwrap();
    assert_eq!(res.title.as_deref(), Some("Rust Performance Deep Dive"));
    assert!(res.markdown.contains("## Rust Performance Deep Dive"));
    assert!(res.markdown.contains("- **Views:** 12345"));
    assert!(res.markdown.contains("- **Keywords:** rust, performance"));
    assert!(res.markdown.contains("- **Runtime:** PT2M5S"));
    assert!(
        res.markdown
            .contains("### Description\nZero-copy parsing benchmarks.")
    );
    assert!(
        res.markdown
            .contains("### Transcript\nWelcome to Rust benchmarks!")
    );
    assert_eq!(
        captured.lock().unwrap().as_slice(),
        &[("abc123".to_string(), 1, Some("en".to_string()))]
    );

    // 2. HTML fallback when no video metadata or transcript is found.
    let fallback_html = br#"<html><head><title></title>
      <script>do_not_render()</script>
      <style>.hidden { display: none; }</style>
    </head><body>
      <h1>Saved transcript</h1>
      <table><tr><th>Time</th><th>Text</th></tr><tr><td>00:01</td><td>Hello</td></tr></table>
    </body></html>"#;
    let fallback = YouTubeConverter::new()
        .convert(fallback_html, &info, &ConversionOptions::default())
        .unwrap();
    assert_eq!(fallback.title, None);
    assert!(fallback.markdown.contains("# Saved transcript"));
    assert!(fallback.markdown.contains("| 00:01 | Hello |"));
    assert!(!fallback.markdown.contains("do_not_render"));
    assert!(!fallback.markdown.contains("display: none"));

    // 3. Empty YouTube HTML & malformed caption XML.
    let empty = YouTubeConverter::new()
        .convert(b"", &info, &ConversionOptions::default())
        .unwrap();
    assert_eq!(empty.markdown, "");
    assert!(parse_youtube_caption_xml("<transcript><text>unclosed").is_err());
}

// ---------------------------------------------------------------------------
// DocumentIntelligenceConverter tests
// ---------------------------------------------------------------------------

struct MockDocIntClient {
    seen_models: Arc<Mutex<Vec<String>>>,
    seen_features: Arc<Mutex<Vec<Vec<String>>>>,
    seen_query_fields: Arc<Mutex<Vec<Vec<String>>>>,
    response: DocumentIntelligenceResponse,
}

impl DocumentIntelligenceClient for MockDocIntClient {
    fn analyze(
        &self,
        request: &DocumentIntelligenceRequest<'_>,
    ) -> Result<DocumentIntelligenceResponse> {
        if let Ok(mut guard) = self.seen_models.lock() {
            guard.push(request.model_id.to_string());
        }
        if let Ok(mut guard) = self.seen_features.lock() {
            guard.push(request.features.clone());
        }
        if let Ok(mut guard) = self.seen_query_fields.lock() {
            guard.push(request.query_fields.clone());
        }
        Ok(self.response.clone())
    }
}

#[test]
fn docintel_unconfigured_never_intercepts_local_files() {
    let unconfigured = DocumentIntelligenceConverter::unconfigured();
    assert!(!unconfigured.is_configured());
    for ext in [".pdf", ".docx", ".pptx", ".xlsx", ".jpg", ".png", ".html"] {
        assert!(!unconfigured.accepts(&StreamInfo::with_extension(ext)));
    }

    // Direct convert on unconfigured returns MissingDependency.
    let err = unconfigured
        .convert(
            b"%PDF-1.4",
            &StreamInfo::with_extension("pdf"),
            &ConversionOptions::default(),
        )
        .unwrap_err();
    assert!(matches!(err, Error::MissingDependency(_)));

    // Empty endpoint config also stays unconfigured.
    let blank = DocumentIntelligenceConverter::new(DocumentIntelligenceConfig::new("   "));
    assert!(!blank.is_configured());
    assert!(!blank.accepts(&StreamInfo::with_extension("pdf")));
}

#[test]
fn docintel_mock_client_front_matter_comments_and_ocr_feature_gating() {
    let mut cfg = DocumentIntelligenceConfig::new("https://example.cognitiveservices.azure.com/");
    cfg.model_id = "prebuilt-invoice".into();
    cfg.features = vec!["ocrHighResolution".into()];
    cfg.query_fields = vec!["VendorName".into(), "InvoiceTotal".into()];
    cfg.file_types = vec![
        DocumentIntelligenceFileType::Pdf,
        DocumentIntelligenceFileType::Docx,
    ];

    let seen_models = Arc::new(Mutex::new(Vec::new()));
    let seen_features = Arc::new(Mutex::new(Vec::new()));
    let seen_query_fields = Arc::new(Mutex::new(Vec::new()));

    let mock_client = Arc::new(MockDocIntClient {
        seen_models: Arc::clone(&seen_models),
        seen_features: Arc::clone(&seen_features),
        seen_query_fields: Arc::clone(&seen_query_fields),
        response: DocumentIntelligenceResponse {
            content:
                "<!-- PageHeader=\"Draft\" -->\n# Invoice\n\nTotal due<!-- PageNumber=\"1\" -->"
                    .into(),
            documents: vec![serde_json::json!({
                "fields": {
                    "VendorName": {"type": "string", "valueString": "Contoso Ltd."},
                    "InvoiceTotal": {
                        "type": "currency",
                        "valueCurrency": {"amount": 1250.0, "currencyCode": "USD"}
                    },
                    "ContactPreference": {
                        "type": "selectionGroup",
                        "valueSelectionGroup": ["Email", "SMS"]
                    }
                }
            })],
        },
    });

    let conv = DocumentIntelligenceConverter::with_client(cfg.clone(), mock_client);
    assert!(conv.is_configured());
    assert!(conv.accepts(&StreamInfo::with_extension("pdf")));
    assert!(conv.accepts(&StreamInfo::with_extension("docx")));
    assert!(!conv.accepts(&StreamInfo::with_extension("png")));

    // PDF receives OCR features + queryFields.
    let pdf_res = conv
        .convert(
            b"%PDF-1.4 fake",
            &StreamInfo::with_extension("pdf"),
            &ConversionOptions::default(),
        )
        .unwrap();
    assert!(
        pdf_res
            .markdown
            .starts_with("---\nmodelId: prebuilt-invoice\nfields:\n")
    );
    assert!(pdf_res.markdown.contains("  VendorName: Contoso Ltd.\n"));
    assert!(
        pdf_res
            .markdown
            .contains("  InvoiceTotal: \"1250.0 USD\"\n")
    );
    assert!(
        pdf_res
            .markdown
            .contains("  ContactPreference:\n    - Email\n    - SMS\n")
    );
    assert!(pdf_res.markdown.contains("# Invoice\n\nTotal due"));
    assert!(!pdf_res.markdown.contains("PageHeader"));
    assert!(!pdf_res.markdown.contains("PageNumber"));

    // DOCX skips OCR features and queryFields.
    let _docx_res = conv
        .convert(
            b"PK\x03\x04fake",
            &StreamInfo::with_extension("docx"),
            &ConversionOptions::default(),
        )
        .unwrap();

    assert_eq!(
        seen_features.lock().unwrap().as_slice(),
        &[
            vec!["ocrHighResolution".to_string(), "queryFields".to_string()],
            Vec::<String>::new(),
        ]
    );
    assert_eq!(
        seen_query_fields.lock().unwrap().as_slice(),
        &[
            vec!["VendorName".to_string(), "InvoiceTotal".to_string()],
            Vec::<String>::new(),
        ]
    );

    // Empty bytes short-circuit cleanly.
    let empty = conv
        .convert(
            b"",
            &StreamInfo::with_extension("pdf"),
            &ConversionOptions::default(),
        )
        .unwrap();
    assert_eq!(empty.markdown, "");

    // Multi-document front matter preserves empty document positions.
    let multi_fm = fields_to_front_matter(
        &[
            serde_json::json!({"fields": {}}),
            serde_json::json!({"fields": {"Name": {"valueString": "Contoso"}}}),
            serde_json::json!({"fields": {}}),
        ],
        None,
    );
    assert_eq!(
        multi_fm,
        "---\ndocuments:\n  -\n    fields: {}\n  -\n    fields:\n      Name: Contoso\n  -\n    fields: {}\n---\n\n"
    );

    // REST URL builder and JSON parser work offline.
    let pdf_info = StreamInfo::with_extension("pdf");
    let req = DocumentIntelligenceRequest {
        bytes: b"%PDF",
        stream_info: &pdf_info,
        model_id: "prebuilt-invoice",
        features: vec!["queryFields".into()],
        query_fields: vec!["VendorName".into()],
    };
    let url = build_docintel_analyze_url(&cfg, &req).unwrap();
    assert!(url.starts_with(
        "https://example.cognitiveservices.azure.com/documentintelligence/documentModels/prebuilt-invoice:analyze?"
    ));
    assert!(url.contains("outputContentFormat=markdown"));
    assert!(url.contains("queryFields=VendorName"));

    let parsed = parse_docintel_analyze_json(
        r##"{"status":"succeeded","analyzeResult":{"content":"# OK","documents":[]}}"##,
    )
    .unwrap();
    assert_eq!(parsed.content, "# OK");
    assert!(parse_docintel_analyze_json("{bad json").is_err());
}

#[test]
fn azure_analyze_urls_require_valid_https_endpoints() {
    let info = StreamInfo::with_extension("pdf");
    let req = DocumentIntelligenceRequest {
        bytes: b"%PDF",
        stream_info: &info,
        model_id: "prebuilt-layout",
        features: Vec::new(),
        query_fields: Vec::new(),
    };
    for endpoint in [
        "http://example.org",
        "https://",
        "https://user:private@example.org",
        "https://example.org/#fragment",
        "invalid",
    ] {
        let di = DocumentIntelligenceConfig::new(endpoint);
        let cu = ContentUnderstandingConfig::new(endpoint);
        for err in [
            build_docintel_analyze_url(&di, &req).unwrap_err(),
            build_cu_analyze_url(&cu, "prebuilt-documentSearch").unwrap_err(),
        ] {
            assert!(matches!(err, Error::Conversion(_)));
            assert!(!err.to_string().contains("private"));
        }
    }
}

#[cfg(not(feature = "llm"))]
#[test]
fn docintel_returns_feature_disabled_without_llm_feature() {
    let cfg = DocumentIntelligenceConfig::new("https://example.cognitiveservices.azure.com/");
    let conv = DocumentIntelligenceConverter::new(cfg);
    let err = conv
        .convert(
            b"%PDF-1.4",
            &StreamInfo::with_extension("pdf"),
            &ConversionOptions::default(),
        )
        .unwrap_err();
    assert!(matches!(err, Error::FeatureDisabled { feature: "llm", .. }));
}

// ---------------------------------------------------------------------------
// ContentUnderstandingConverter tests
// ---------------------------------------------------------------------------

struct MockCuClient {
    base_analyzer: std::result::Result<Option<String>, String>,
    analyzer_lookups: Arc<Mutex<Vec<String>>>,
    calls: Arc<Mutex<Vec<(String, String)>>>,
    response: ContentUnderstandingResponse,
}

impl ContentUnderstandingClient for MockCuClient {
    fn get_analyzer_base_id(&self, analyzer_id: &str) -> Result<Option<String>> {
        if let Ok(mut guard) = self.analyzer_lookups.lock() {
            guard.push(analyzer_id.to_string());
        }
        match &self.base_analyzer {
            Ok(val) => Ok(val.clone()),
            Err(msg) => Err(Error::Conversion(msg.clone())),
        }
    }

    fn analyze_binary(
        &self,
        request: &ContentUnderstandingRequest<'_>,
    ) -> Result<ContentUnderstandingResponse> {
        if let Ok(mut guard) = self.calls.lock() {
            guard.push((
                request.analyzer_id.to_string(),
                request.content_type.clone(),
            ));
        }
        Ok(self.response.clone())
    }
}

#[test]
fn cu_unconfigured_never_intercepts_local_files() {
    let unconfigured = ContentUnderstandingConverter::unconfigured();
    assert!(!unconfigured.is_configured());
    for ext in [".pdf", ".docx", ".mp4", ".wav", ".jpg"] {
        assert!(!unconfigured.accepts(&StreamInfo::with_extension(ext)));
    }
    let err = unconfigured
        .convert(
            b"data",
            &StreamInfo::with_extension("pdf"),
            &ConversionOptions::default(),
        )
        .unwrap_err();
    assert!(matches!(err, Error::MissingDependency(_)));
}

#[test]
fn cu_extensions_mimes_aliases_and_conflict_resolution_match_upstream() {
    let conv = ContentUnderstandingConverter::new(ContentUnderstandingConfig::new(
        "https://example.services.ai.azure.com/",
    ));
    for ext in [
        ".pdf", ".docx", ".pptx", ".xlsx", ".html", ".txt", ".md", ".rtf", ".xml", ".eml", ".msg",
        ".jpg", ".jpeg", ".jpe", ".png", ".bmp", ".tiff", ".heif", ".heic", ".mp4", ".m4v", ".mov",
        ".avi", ".mkv", ".webm", ".flv", ".wmv", ".wav", ".mp3", ".m4a", ".flac", ".ogg", ".aac",
        ".wma",
    ] {
        assert!(conv.accepts(&StreamInfo::with_extension(ext)), "ext {ext}");
    }
    for ext in [".csv", ".json", ".zip", ".epub", ".py", ".rs"] {
        assert!(!conv.accepts(&StreamInfo::with_extension(ext)), "ext {ext}");
    }
    for mime in [
        "application/pdf",
        "image/jpeg",
        "video/mp4",
        "audio/wav",
        "audio/x-wav",
        "text/html",
        "audio/mpeg",
        "audio/x-m4a",
        "audio/x-flac",
        "video/quicktime",
        "video/webm",
        "video/x-m4v",
        "video/x-flv",
        "video/x-ms-wmv",
        "audio/aac",
        "audio/x-ms-wma",
    ] {
        assert!(
            conv.accepts(&StreamInfo::with_mimetype(mime)),
            "mime {mime}"
        );
    }
    for mime in ["text/csv", "application/json", "application/zip"] {
        assert!(
            !conv.accepts(&StreamInfo::with_mimetype(mime)),
            "mime {mime}"
        );
    }

    // CLI value names and canonical MIME aliases.
    assert_eq!(
        ContentUnderstandingFileType::from_str_name("webm"),
        Some(ContentUnderstandingFileType::Webm)
    );
    assert_eq!(
        ContentUnderstandingFileType::from_str_name("m4v"),
        Some(ContentUnderstandingFileType::M4v)
    );
    assert_eq!(canonical_cu_mime_type(Some("audio/x-wav")), "audio/wav");
    assert_eq!(canonical_cu_mime_type(Some("audio/x-flac")), "audio/flac");
    assert_eq!(canonical_cu_mime_type(Some("audio/x-m4a")), "audio/mp4");
    assert_eq!(canonical_cu_mime_type(Some("video/x-m4v")), "video/mp4");
    assert_eq!(canonical_cu_mime_type(None), "application/octet-stream");

    // Extension / file_type is single source of truth when mimetype conflicts.
    assert_eq!(
        content_type_for_cu(ContentUnderstandingFileType::Pdf, Some("audio/mpeg")),
        "application/pdf"
    );
    assert_eq!(
        content_type_for_cu(ContentUnderstandingFileType::Heif, Some("image/heic")),
        "image/heic"
    );
    assert_eq!(
        detect_cu_file_type(
            &StreamInfo::with_mimetype("video/mp4"),
            Some(&[ContentUnderstandingFileType::Pdf]),
        ),
        None
    );

    // Known prebuilt modalities resolve without API calls.
    assert_eq!(
        known_prebuilt_cu_modality("prebuilt-invoice"),
        Some(ContentUnderstandingModality::Document)
    );
    assert_eq!(
        known_prebuilt_cu_modality("prebuilt-imageSearch"),
        Some(ContentUnderstandingModality::Image)
    );
    assert_eq!(
        known_prebuilt_cu_modality("prebuilt-callCenter"),
        Some(ContentUnderstandingModality::Audio)
    );
    assert_eq!(
        known_prebuilt_cu_modality("prebuilt-videoSynopsis"),
        Some(ContentUnderstandingModality::Video)
    );
}

#[test]
fn cu_smart_routing_custom_analyzer_resolution_and_markdown_output() {
    let lookups = Arc::new(Mutex::new(Vec::new()));
    let calls = Arc::new(Mutex::new(Vec::new()));
    let mut fields = serde_json::Map::new();
    fields.insert(
        "Customer".into(),
        serde_json::json!({"type": "string", "valueString": "Ada"}),
    );

    let mock = Arc::new(MockCuClient {
        base_analyzer: Ok(Some("prebuilt-document".into())),
        analyzer_lookups: Arc::clone(&lookups),
        calls: Arc::clone(&calls),
        response: ContentUnderstandingResponse {
            contents: vec![ContentUnderstandingContentItem {
                mime_type: Some("application/pdf".into()),
                markdown: "# Test\n\n| Item | Qty |\n| --- | --- |\n| Pen | 2 |".into(),
                fields,
            }],
        },
    });

    let mut cfg = ContentUnderstandingConfig::new("https://example.services.ai.azure.com/");
    cfg.analyzer_id = Some("my-custom-doc-analyzer".into());
    let conv = ContentUnderstandingConverter::with_client(cfg.clone(), mock).unwrap();

    // Init resolved custom analyzer modality once via get_analyzer_base_id.
    assert_eq!(
        lookups.lock().unwrap().as_slice(),
        &["my-custom-doc-analyzer".to_string()]
    );

    // Document analyzer routes PDF & JPEG to custom analyzer, MP3 to audioSearch, MP4 to videoSearch.
    let pdf_res = conv
        .convert(
            b"fake pdf",
            &StreamInfo {
                extension: Some(".pdf".into()),
                mimetype: Some("audio/mpeg".into()), // conflicting MIME must resolve to application/pdf
                ..Default::default()
            },
            &ConversionOptions::default(),
        )
        .unwrap();
    assert!(pdf_res.markdown.contains("mimeType: application/pdf"));
    assert!(pdf_res.markdown.contains("Customer: Ada"));
    assert!(pdf_res.markdown.contains("| Pen | 2 |"));

    let _ = conv
        .convert(
            b"fake img",
            &StreamInfo::with_extension("jpg"),
            &ConversionOptions::default(),
        )
        .unwrap();
    let _ = conv
        .convert(
            b"fake mp3",
            &StreamInfo::with_extension("mp3"),
            &ConversionOptions::default(),
        )
        .unwrap();
    let _ = conv
        .convert(
            b"fake m4v",
            &StreamInfo::with_mimetype("video/x-m4v"),
            &ConversionOptions::default(),
        )
        .unwrap();

    assert_eq!(
        calls.lock().unwrap().as_slice(),
        &[
            (
                "my-custom-doc-analyzer".to_string(),
                "application/pdf".to_string()
            ),
            (
                "my-custom-doc-analyzer".to_string(),
                "image/jpeg".to_string()
            ),
            ("prebuilt-audioSearch".to_string(), "audio/mpeg".to_string()),
            ("prebuilt-videoSearch".to_string(), "video/mp4".to_string()),
        ]
    );

    // Failed custom analyzer lookup wraps error cleanly.
    let bad_client = MockCuClient {
        base_analyzer: Err("not found".into()),
        analyzer_lookups: Arc::new(Mutex::new(Vec::new())),
        calls: Arc::new(Mutex::new(Vec::new())),
        response: ContentUnderstandingResponse::default(),
    };
    let err = resolve_cu_analyzer_modality(Some(&bad_client), "bad-id").unwrap_err();
    assert!(
        err.to_string()
            .contains("failed to resolve analyzer 'bad-id'")
    );

    // REST URL builder and JSON parser work offline.
    let url = build_cu_analyze_url(&cfg, "prebuilt-documentSearch").unwrap();
    assert!(url.contains("/contentunderstanding/analyzers/prebuilt-documentSearch:analyzeBinary?"));
    let parsed =
        parse_cu_analyze_json(r#"{"status":"Succeeded","result":{"contents":[]}}"#).unwrap();
    assert!(parsed.contents.is_empty());
}

#[cfg(not(feature = "llm"))]
#[test]
fn cu_returns_feature_disabled_without_llm_feature() {
    let cfg = ContentUnderstandingConfig::new("https://example.services.ai.azure.com/");
    let conv = ContentUnderstandingConverter::new(cfg);
    let err = conv
        .convert(
            b"fake pdf",
            &StreamInfo::with_extension("pdf"),
            &ConversionOptions::default(),
        )
        .unwrap_err();
    assert!(matches!(err, Error::FeatureDisabled { feature: "llm", .. }));
}
