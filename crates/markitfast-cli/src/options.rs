//! Validation and normalisation of CLI hints, service flags and URI sources.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use markitfast_core::converters::{
    ContentUnderstandingConfig, ContentUnderstandingConverter, ContentUnderstandingFileType,
    DocumentIntelligenceConfig, DocumentIntelligenceConverter,
};
use markitfast_core::{
    ConversionOptions, Converter, Error, MarkItFast, PRIORITY_SPECIFIC_FILE_FORMAT, StreamInfo,
};

use crate::args::Args;
use crate::{Exit, RunError};

/// Extension, MIME type and charset hints from `-x`, `-m` and `-c`.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct Hints {
    /// Lower-case extension with a leading dot.
    pub extension: Option<String>,
    /// MIME type containing exactly one `/`.
    pub mimetype: Option<String>,
    /// Canonical (Python codec) charset name.
    pub charset: Option<String>,
}

impl Hints {
    /// The hints as a [`StreamInfo`] overlay, or `None` when no hint was given.
    pub fn to_stream_info(&self) -> Option<StreamInfo> {
        if self.extension.is_none() && self.mimetype.is_none() && self.charset.is_none() {
            return None;
        }
        Some(StreamInfo {
            extension: self.extension.clone(),
            mimetype: self.mimetype.clone(),
            charset: self.charset.clone(),
            ..StreamInfo::default()
        })
    }
}

/// Which cloud service, if any, the flags select.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Service {
    /// Offline conversion only.
    None,
    /// Azure Document Intelligence (`-d`).
    DocIntel(DocumentIntelligenceConfig),
    /// Azure Content Understanding (`--use-cu`).
    Cu(ContentUnderstandingConfig),
}

/// Parse `-x`, `-m` and `-c` exactly as `markitdown` does.
pub fn parse_hints(args: &Args) -> Result<Hints, Exit> {
    let mut hints = Hints::default();

    if let Some(raw) = args.extension.as_deref() {
        let ext = raw.trim().to_lowercase();
        if !ext.is_empty() {
            hints.extension = Some(if ext.starts_with('.') {
                ext
            } else {
                format!(".{ext}")
            });
        }
    }

    if let Some(raw) = args.mime_type.as_deref() {
        let mime = raw.trim();
        if !mime.is_empty() {
            if mime.matches('/').count() != 1 {
                return Err(Exit(format!("Invalid MIME type: {mime}")));
            }
            hints.mimetype = Some(mime.to_owned());
        }
    }

    if let Some(raw) = args.charset.as_deref() {
        let charset = raw.trim();
        if !charset.is_empty() {
            match canonical_charset(charset) {
                Some(name) => hints.charset = Some(name),
                None => return Err(Exit(format!("Invalid charset: {charset}"))),
            }
        }
    }
    Ok(hints)
}

/// `codecs.lookup(name).name` for the codecs this build can decode, or `None` if unknown.
pub fn canonical_charset(name: &str) -> Option<String> {
    let key: String = name
        .trim()
        .to_lowercase()
        .chars()
        .map(|c| if c == '-' || c == ' ' { '_' } else { c })
        .collect();
    let python = match key.as_str() {
        "utf8" | "utf_8" | "u8" | "utf" | "cp65001" | "utf8_sig" => Some("utf-8"),
        "ascii" | "us_ascii" | "646" | "ansi_x3.4_1968" => Some("ascii"),
        "latin1" | "latin_1" | "latin" | "l1" | "iso8859_1" | "iso_8859_1" | "8859" | "cp819" => {
            Some("iso8859-1")
        }
        "utf16" | "utf_16" | "u16" => Some("utf-16"),
        "utf_16le" | "utf_16_le" | "utf16le" => Some("utf-16-le"),
        "utf_16be" | "utf_16_be" | "utf16be" => Some("utf-16-be"),
        "utf32" | "utf_32" | "u32" => Some("utf-32"),
        "utf_32le" | "utf_32_le" | "utf32le" => Some("utf-32-le"),
        "utf_32be" | "utf_32_be" | "utf32be" => Some("utf-32-be"),
        _ => None,
    };
    if let Some(python) = python {
        return Some(python.to_owned());
    }

    if let Some(digits) = key
        .strip_prefix("cp")
        .or_else(|| key.strip_prefix("windows_"))
        && let Ok(page) = digits.parse::<u16>()
        && codepage::to_encoding(page).is_some()
    {
        return Some(format!("cp{page}"));
    }
    let encoding = encoding_rs::Encoding::for_label(name.trim().as_bytes())
        .or_else(|| encoding_rs::Encoding::for_label(key.replace('_', "-").as_bytes()))?;
    let label = encoding.name().to_lowercase();
    Some(match label.strip_prefix("windows-") {
        Some(page) => format!("cp{page}"),
        None => label,
    })
}

fn split_list(raw: &str) -> Vec<String> {
    raw.split(',')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .collect()
}

fn azure_api_key() -> Option<String> {
    std::env::var("AZURE_API_KEY")
        .ok()
        .map(|k| k.trim().to_owned())
        .filter(|k| !k.is_empty())
}

/// Validate `-d` / `--use-cu` and build the service configuration.
pub fn parse_service(args: &Args) -> Result<Service, Exit> {
    if args.use_docintel {
        let Some(endpoint) = args.endpoint.as_deref() else {
            return Err(Exit(
                "Document Intelligence Endpoint is required when using Document Intelligence. \
                 Pass -e/--endpoint or set MARKITDOWN_DOCINTEL_ENDPOINT."
                    .into(),
            ));
        };
        if args.filename.is_none() {
            return Err(Exit(
                "Filename is required when using Document Intelligence.".into(),
            ));
        }
        let mut config = DocumentIntelligenceConfig::new(endpoint);
        config.api_key = azure_api_key();
        if let Some(model) = args.docintel_model_id.as_deref().filter(|m| !m.is_empty()) {
            config.model_id = model.to_owned();
        }
        if let Some(raw) = args.docintel_features.as_deref() {
            config.features = if raw.trim().eq_ignore_ascii_case("none") {
                Vec::new()
            } else {
                split_list(raw)
            };
        }
        if let Some(raw) = args.docintel_query_fields.as_deref() {
            config.query_fields = split_list(raw);
        }
        return Ok(Service::DocIntel(config));
    }

    if args.use_cu {
        let Some(endpoint) = args.cu_endpoint.as_deref() else {
            return Err(Exit(
                "Content Understanding Endpoint (--cu-endpoint) is required when using --use-cu. \
                 Pass --cu-endpoint or set MARKITDOWN_CU_ENDPOINT."
                    .into(),
            ));
        };
        let mut config = ContentUnderstandingConfig::new(endpoint);
        config.api_key = azure_api_key();
        if let Some(analyzer) = args.cu_analyzer.as_deref() {
            config.analyzer_id = Some(analyzer.to_owned());
        }
        if let Some(raw) = args.cu_file_types.as_deref() {
            let mut types = Vec::new();
            for name in raw
                .split(',')
                .map(|t| t.trim().to_lowercase())
                .filter(|t| !t.is_empty())
            {
                match ContentUnderstandingFileType::from_str_name(&name) {
                    Some(file_type) => types.push(file_type),
                    None => return Err(Exit(format!("Unknown file type: {name}"))),
                }
            }
            config.file_types = types;
        }
        return Ok(Service::Cu(config));
    }
    Ok(Service::None)
}

/// Register the selected service converter ahead of the built-ins, as `MarkItDown.__init__` does.
pub fn register_service(md: &mut MarkItFast, service: Service) -> ServiceUse {
    let (converter, flag): (Box<dyn Converter>, _) = match service {
        Service::None => return ServiceUse::default(),
        Service::DocIntel(config) => (
            Box::new(DocumentIntelligenceConverter::new(config)),
            "-d/--use-docintel",
        ),
        Service::Cu(config) => (
            Box::new(ContentUnderstandingConverter::new(config)),
            "--use-cu",
        ),
    };
    let reached = Arc::new(AtomicBool::new(false));
    #[cfg(not(feature = "llm"))]
    let converter = Box::new(NoClient {
        service: converter,
        reached: Arc::clone(&reached),
    });
    md.register_first_with_priority(converter, PRIORITY_SPECIFIC_FILE_FORMAT);
    ServiceUse { flag, reached }
}

/// Tells whether a conversion needed a cloud service this build cannot call.
#[derive(Debug, Default)]
pub struct ServiceUse {
    flag: &'static str,
    reached: Arc<AtomicBool>,
}

impl ServiceUse {
    /// The flag that asked for the missing service, if the input was meant for it.
    pub fn unavailable_flag(&self) -> Option<&'static str> {
        self.reached.load(Ordering::Relaxed).then_some(self.flag)
    }
}

/// A service converter in a build without the `llm` feature. Its error alone
/// would not stop the conversion: the offline converters run next and succeed.
#[cfg(not(feature = "llm"))]
struct NoClient {
    service: Box<dyn Converter>,
    reached: Arc<AtomicBool>,
}

#[cfg(not(feature = "llm"))]
impl Converter for NoClient {
    fn accepts(&self, info: &StreamInfo) -> bool {
        self.service.accepts(info)
    }

    fn convert(
        &self,
        bytes: &[u8],
        info: &StreamInfo,
        options: &ConversionOptions,
    ) -> Result<markitfast_core::DocumentConverterResult, Error> {
        self.reached.store(true, Ordering::Relaxed);
        self.service.convert(bytes, info, options)
    }
}

/// Build the converter registry, with the `--ocr` backend in its PDF converter.
///
/// # Errors
///
/// Returns [`Error::FeatureDisabled`] when the binary lacks the `ocr` (or, for
/// `llm`, the `llm`) feature, or [`Error::MissingDependency`] when the LLM
/// backend is not configured.
pub fn build_converter(options: ConversionOptions, ocr: Option<&str>) -> Result<MarkItFast, Error> {
    let Some(backend) = ocr else {
        return Ok(MarkItFast::with_options(options));
    };
    #[cfg(not(feature = "ocr"))]
    {
        let _ = options;
        Err(Error::FeatureDisabled {
            feature: if backend == "builtin" {
                "ocr-builtin"
            } else {
                "ocr"
            },
            format: ".pdf".into(),
        })
    }
    #[cfg(feature = "ocr")]
    {
        use markitfast_core::converters::pdf::{PdfOcrBackend, TesseractOcr};

        let ocr: Arc<dyn PdfOcrBackend> = match backend {
            "builtin" => builtin_ocr_backend()?,
            "llm" => llm_ocr_backend()?,
            _ => Arc::new(TesseractOcr::new()),
        };
        Ok(MarkItFast::with_pdf_ocr_backend(options, ocr))
    }
}

/// The OCR engine compiled into this binary.
#[cfg(feature = "ocr-builtin")]
#[expect(
    clippy::unnecessary_wraps,
    reason = "the build without the engine returns an error"
)]
fn builtin_ocr_backend() -> Result<Arc<dyn markitfast_core::converters::pdf::PdfOcrBackend>, Error>
{
    Ok(Arc::new(markitfast_core::converters::pdf::BuiltinOcr::new()))
}

/// Without the `ocr-builtin` feature the engine is not compiled in.
#[cfg(all(feature = "ocr", not(feature = "ocr-builtin")))]
fn builtin_ocr_backend() -> Result<Arc<dyn markitfast_core::converters::pdf::PdfOcrBackend>, Error>
{
    Err(Error::FeatureDisabled {
        feature: "ocr-builtin",
        format: ".pdf".into(),
    })
}

/// The vision-model OCR backend configured by `MARKITFAST_LLM_*` variables.
#[cfg(all(feature = "ocr", feature = "llm"))]
fn llm_ocr_backend() -> Result<Arc<dyn markitfast_core::converters::pdf::PdfOcrBackend>, Error> {
    use markitfast_core::converters::{OpenAiVisionCaptioner, VisionOcrBackend};

    let captioner = OpenAiVisionCaptioner::from_env().ok_or_else(|| {
        Error::MissingDependency(
            "--ocr=llm needs MARKITFAST_LLM_MODEL and MARKITFAST_LLM_API_KEY \
             (or MARKITFAST_LLM_BASE_URL for a local server)"
                .into(),
        )
    })?;
    Ok(Arc::new(VisionOcrBackend::new(Arc::new(captioner))))
}

/// Without the `llm` feature there is no HTTP client for the vision backend.
#[cfg(all(feature = "ocr", not(feature = "llm")))]
fn llm_ocr_backend() -> Result<Arc<dyn markitfast_core::converters::pdf::PdfOcrBackend>, Error> {
    Err(Error::FeatureDisabled {
        feature: "llm",
        format: ".pdf".into(),
    })
}

/// Accept an absolute drive path only. Never turn a UNC or device URI
/// into a path that may trigger a network connection.
fn absolute_drive(path: &str) -> bool {
    matches!(
        path.as_bytes(),
        [b'a'..=b'z' | b'A'..=b'Z', b':', b'/' | b'\\', ..]
    )
}

/// Resolve a file URI to a path (the host must be empty or `localhost`).
pub fn file_uri_to_path(uri: &str) -> Result<String, RunError> {
    let rest = uri.trim().get("file:".len()..).unwrap_or("");
    // Windows canonicalize() emits an extended-length prefix. Strip that
    // prefix for local drives only, never pass a device namespace to File::open.
    if cfg!(windows)
        && let Some(local) = rest.strip_prefix(r"//\\?\")
        && absolute_drive(local)
    {
        return Ok(local.to_owned());
    }
    // A raw `?` or `#` starts the query or fragment, neither is part of the path.
    let rest = rest.split_once(['?', '#']).map_or(rest, |(head, _)| head);
    let (netloc, path) = match rest.strip_prefix("//") {
        Some(after) => match after.find('/') {
            Some(i) => (after.get(..i).unwrap_or(""), after.get(i..).unwrap_or("")),
            None => (after, ""),
        },
        None => ("", rest),
    };
    if !netloc.is_empty() && !netloc.eq_ignore_ascii_case("localhost") {
        return Err(RunError::Failed(format!(
            "Unsupported file URI: {uri}. Netloc must be empty or localhost."
        )));
    }
    let path = percent_encoding::percent_decode_str(path)
        .decode_utf8()
        .map_err(|_| RunError::Failed("File URI contains invalid UTF-8".into()))?;
    if matches!(path.as_bytes(), [b'/' | b'\\', b'/' | b'\\', ..]) {
        return Err(RunError::Failed(
            "UNC and device URI paths are unsupported".into(),
        ));
    }
    if cfg!(windows)
        && let Some(local) = path.strip_prefix('/')
        && absolute_drive(local)
    {
        return Ok(local.to_owned());
    }
    Ok(path.into_owned())
}

/// Decode a `data:` URI into its bytes and the MIME type / charset it declares.
pub fn decode_data_uri(uri: &str) -> Result<(Vec<u8>, StreamInfo), RunError> {
    use base64::Engine as _;

    let body = uri.trim().get("data:".len()..).unwrap_or("");
    let Some((meta, payload)) = body.split_once(',') else {
        return Err(RunError::Failed("Malformed data URI".into()));
    };
    let mut parts = meta.split(';');
    let first = parts.next().unwrap_or("");
    let mimetype = first.contains('/').then(|| first.to_owned());
    let mut charset = None;
    let mut is_base64 = false;
    for part in parts {
        if part.eq_ignore_ascii_case("base64") {
            is_base64 = true;
        } else if let Some((key, value)) = part.split_once('=')
            && key.eq_ignore_ascii_case("charset")
        {
            charset = Some(value.to_owned());
        }
    }
    // A raw `#` starts the URI fragment, which is not part of the data.
    let payload = payload.split_once('#').map_or(payload, |(data, _)| data);
    let bytes = if is_base64 {
        // Base64 may itself be percent-encoded (`%3D` for padding).
        let cleaned: String = percent_encoding::percent_decode_str(payload)
            .decode_utf8_lossy()
            .chars()
            .filter(|c| !c.is_whitespace())
            .collect();
        let decode = |engine: &base64::engine::GeneralPurpose, s: &str| engine.decode(s);
        decode(&base64::engine::general_purpose::STANDARD, &cleaned)
            .or_else(|_| {
                decode(
                    &base64::engine::general_purpose::STANDARD_NO_PAD,
                    cleaned.trim_end_matches('='),
                )
            })
            .map_err(|e| RunError::Failed(format!("Invalid base64 in data URI: {e}")))?
    } else {
        percent_encoding::percent_decode_str(payload).collect()
    };
    Ok((
        bytes,
        StreamInfo {
            mimetype,
            charset,
            ..StreamInfo::default()
        },
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::args::{Parsed, parse};

    fn args(list: &[&str]) -> Args {
        match parse(list.iter().map(|s| (*s).to_owned())) {
            Parsed::Run(a) => *a,
            other => panic!("expected Run, got {other:?}"),
        }
    }

    #[test]
    fn hints_normalise_like_markitdown() {
        let h = parse_hints(&args(&["-x", " HTML ", "-m", " text/html ", "-c", "UTF8"])).unwrap();
        assert_eq!(h.extension.as_deref(), Some(".html"));
        assert_eq!(h.mimetype.as_deref(), Some("text/html"));
        assert_eq!(h.charset.as_deref(), Some("utf-8"));
        let h = parse_hints(&args(&["-x", "  ", "-m", "", "-c", " "])).unwrap();
        assert_eq!(h, Hints::default());
        assert_eq!(
            parse_hints(&args(&["-c", "latin1"]))
                .unwrap()
                .charset
                .as_deref(),
            Some("iso8859-1")
        );
        assert_eq!(
            parse_hints(&args(&["-c", "cp1252"]))
                .unwrap()
                .charset
                .as_deref(),
            Some("cp1252")
        );
    }

    #[test]
    fn invalid_hints_exit_with_message() {
        assert_eq!(
            parse_hints(&args(&["-m", "text"])).unwrap_err().0,
            "Invalid MIME type: text"
        );
        assert_eq!(
            parse_hints(&args(&["-m", "a/b/c"])).unwrap_err().0,
            "Invalid MIME type: a/b/c"
        );
        assert_eq!(
            parse_hints(&args(&["-c", "nonsense-xyz"])).unwrap_err().0,
            "Invalid charset: nonsense-xyz"
        );
    }

    #[test]
    fn docintel_wiring() {
        let a = args(&[
            "--use-docintel",
            "--endpoint",
            "https://fake-di",
            "--docintel-model-id",
            "prebuilt-read",
            "--docintel-features",
            "formulas,ocrHighResolution",
            "--docintel-query-fields",
            "Title, Author,",
            "fake.pdf",
        ]);
        let Service::DocIntel(c) = parse_service(&a).unwrap() else {
            panic!("expected docintel")
        };
        assert_eq!(c.endpoint, "https://fake-di");
        assert_eq!(c.model_id, "prebuilt-read");
        assert_eq!(c.features, ["formulas", "ocrHighResolution"]);
        assert_eq!(c.query_fields, ["Title", "Author"]);

        let a = args(&[
            "-d",
            "-e",
            "https://x",
            "--docintel-features",
            " NONE ",
            "f.pdf",
        ]);
        let Service::DocIntel(c) = parse_service(&a).unwrap() else {
            panic!("expected docintel")
        };
        assert!(c.features.is_empty());
        assert_eq!(c.model_id, "prebuilt-layout");
    }

    #[test]
    fn docintel_requires_endpoint_then_filename() {
        let mut a = args(&["-d", "f.pdf"]);
        a.endpoint = None;
        assert!(
            parse_service(&a)
                .unwrap_err()
                .0
                .starts_with("Document Intelligence Endpoint is required")
        );
        let mut a = args(&["-d", "-e", "https://x"]);
        a.endpoint = Some("https://x".into());
        assert_eq!(
            parse_service(&a).unwrap_err().0,
            "Filename is required when using Document Intelligence."
        );
    }

    #[test]
    fn cu_file_types_parse_and_reject() {
        let a = args(&[
            "--use-cu",
            "--cu-endpoint",
            "https://c",
            "--cu-analyzer",
            "mine",
            "--cu-file-types",
            " , PDF, JPEG,, WAV, ",
        ]);
        let Service::Cu(c) = parse_service(&a).unwrap() else {
            panic!("expected cu")
        };
        assert_eq!(c.analyzer_id.as_deref(), Some("mine"));
        assert_eq!(
            c.file_types,
            [
                ContentUnderstandingFileType::Pdf,
                ContentUnderstandingFileType::Jpeg,
                ContentUnderstandingFileType::Wav
            ]
        );
        let a = args(&[
            "--use-content-understanding",
            "--cu-endpoint",
            "https://c",
            "--cu-file-types",
            "pdf,nonsense",
            "x.pdf",
        ]);
        assert_eq!(
            parse_service(&a).unwrap_err().0,
            "Unknown file type: nonsense"
        );
    }

    #[test]
    fn cu_requires_endpoint() {
        let mut a = args(&["--use-cu", "x.pdf"]);
        a.cu_endpoint = None;
        let message = parse_service(&a).unwrap_err().0;
        assert!(message.contains("--cu-endpoint") && message.contains("MARKITDOWN_CU_ENDPOINT"));
    }

    #[test]
    fn data_and_file_uris() {
        let (bytes, info) = decode_data_uri("data:text/plain;charset=utf-8;base64,aGk=").unwrap();
        assert_eq!(bytes, b"hi");
        assert_eq!(info.mimetype.as_deref(), Some("text/plain"));
        assert_eq!(info.charset.as_deref(), Some("utf-8"));
        // Parameter names are case-insensitive.
        let (_, info) = decode_data_uri("data:text/plain;CharSet=cp1252,x").unwrap();
        assert_eq!(info.charset.as_deref(), Some("cp1252"));
        let (bytes, _) = decode_data_uri("data:,a%20b").unwrap();
        assert_eq!(bytes, b"a b");
        // A raw `#` starts the fragment; an escaped one is data.
        let (bytes, _) = decode_data_uri("data:,a%23b#frag").unwrap();
        assert_eq!(bytes, b"a#b");
        for uri in [
            "data:;base64,aGk=#frag",
            "data:;base64,aGk%3D",
            "data:;base64,%61Gk%3d%0A",
        ] {
            let (bytes, _) = decode_data_uri(uri).unwrap();
            assert_eq!(bytes, b"hi", "{uri}");
        }
        assert!(decode_data_uri("data:;base64,aGk%FF").is_err());
        assert_eq!(
            file_uri_to_path("file:///tmp/a%20b.csv").unwrap(),
            "/tmp/a b.csv"
        );
        assert_eq!(
            file_uri_to_path("file://localhost/tmp/x").unwrap(),
            "/tmp/x"
        );
        assert!(file_uri_to_path("file://example.com/x").is_err());
        // The query and fragment are dropped; escaped ones are part of the name.
        assert_eq!(
            file_uri_to_path("FILE:///tmp/a%23%3F.csv?v=1#top").unwrap(),
            "/tmp/a#?.csv"
        );
        for uri in [
            "file:////host/share",
            "file:///%5Chost/share",
            "file:///%5C%3F/C:/x",
            r"file://\\?\UNC\host\share",
            r"file://\\.\device",
        ] {
            assert!(file_uri_to_path(uri).is_err(), "{uri}");
        }
        assert!(absolute_drive(r"D:\docs\a.txt"));
        assert!(!absolute_drive(r"UNC\host\share"));
        if cfg!(windows) {
            assert_eq!(
                file_uri_to_path("file:///C:/dir/a%20b").unwrap(),
                "C:/dir/a b"
            );
            assert_eq!(
                file_uri_to_path(r"file://\\?\D:\docs\a.txt").unwrap(),
                r"D:\docs\a.txt"
            );
        }
    }
}
