//! Python bindings. The Python package in `python/markitfast` wraps these
//! to match MarkItDown's interface (`MarkItDown().convert(...)`).
//!
//! The native layer is deliberately small and policy free. Python owns the
//! registry, plugin discovery and exception hierarchy, while this module exposes:
//!
//! * [`Session`]: one conversion's limits and shared resource budgets, with
//!   whole-registry dispatch and per-converter `accepts` / `convert` calls.
//! * [`NativeError`]: a single exception carrying a `kind` string that the
//!   Python layer maps onto MarkItDown's typed exceptions.
//!
//! The GIL is released for every conversion. Immutable Python `bytes` are
//! borrowed while the GIL is released; other buffers are snapshotted first.

use std::collections::HashMap;
use std::fs::File;
use std::sync::{Arc, OnceLock};
use std::time::Duration;

use markitfast_core::converters::html::plain_text_fallbacks;
#[cfg(feature = "ocr-builtin")]
use markitfast_core::converters::pdf::BuiltinOcr;
use markitfast_core::converters::pdf::{PdfOcrBackend, TesseractOcr};
use pyo3::create_exception;
use pyo3::exceptions::{PyException, PyValueError};
use pyo3::prelude::*;
use pyo3::types::PyBytes;

use markitfast_core::converters::{
    AudioConverter, BingSerpConverter, CsvConverter, DocxConverter, EpubConverter, HtmlConverter,
    ImageConverter, IpynbConverter, OutlookMsgConverter, PlainTextConverter, PptxConverter,
    RssConverter, WikipediaConverter, XlsConverter, XlsxConverter, YouTubeConverter, ZipConverter,
};
use markitfast_core::{
    ArchiveLimits, ConversionContext, ConversionOptions, Converter, DocumentConverterResult, Error,
    MarkItFast, PdfLimits, ResourceTracker, StreamInfo, detect_guesses, read_bounded,
};

create_exception!(
    _markitfast,
    NativeError,
    PyException,
    "A conversion failed. `args` is `(kind, message)`."
);

/// `(mimetype, extension, charset, filename, local_path, url)`, the field order
/// of the Python `StreamInfo`.
type InfoTuple = (
    Option<String>,
    Option<String>,
    Option<String>,
    Option<String>,
    Option<String>,
    Option<String>,
);

/// `(markdown, title, warnings)`.
type ResultTuple = (String, Option<String>, Vec<String>);

fn info_from(t: InfoTuple) -> StreamInfo {
    StreamInfo {
        mimetype: t.0,
        extension: t.1,
        charset: t.2,
        filename: t.3,
        local_path: t.4,
        url: t.5,
    }
}

fn info_to(i: StreamInfo) -> InfoTuple {
    (
        i.mimetype,
        i.extension,
        i.charset,
        i.filename,
        i.local_path,
        i.url,
    )
}

fn error_kind(e: &Error) -> &'static str {
    if e.is_archive_limit() {
        "archive_limit"
    } else if e.is_resource_limit() {
        "resource_limit"
    } else {
        match e {
            Error::UnsupportedFormat(_) => "unsupported",
            Error::FeatureDisabled { .. } | Error::MissingDependency(_) => "missing_dependency",
            Error::Io(_) => "io",
            _ => "conversion",
        }
    }
}

fn native_err(e: &Error) -> PyErr {
    NativeError::new_err((error_kind(e), e.to_string()))
}

fn wrap(
    py: Python<'_>,
    before: u64,
    r: markitfast_core::Result<DocumentConverterResult>,
) -> PyResult<ResultTuple> {
    if r.is_ok() && plain_text_fallbacks() != before {
        py.import("warnings")?.call_method1(
            "warn",
            ("HTML is too deeply nested for Markdown rendering. Falling back to plain text.",),
        )?;
    }
    r.map(|r| {
        let warnings = r.warnings.iter().map(ToString::to_string).collect();
        (r.markdown, r.title, warnings)
    })
    .map_err(|e| native_err(&e))
}

/// Registry of the built-in converters, keyed by their upstream class name.
fn builtins() -> &'static HashMap<&'static str, Box<dyn Converter>> {
    static REGISTRY: OnceLock<HashMap<&'static str, Box<dyn Converter>>> = OnceLock::new();
    REGISTRY.get_or_init(|| {
        let mut map: HashMap<&'static str, Box<dyn Converter>> = HashMap::new();
        map.insert("PlainTextConverter", Box::new(PlainTextConverter));
        map.insert("ZipConverter", Box::new(ZipConverter));
        map.insert("HtmlConverter", Box::new(HtmlConverter));
        map.insert("RssConverter", Box::new(RssConverter));
        map.insert("WikipediaConverter", Box::new(WikipediaConverter));
        map.insert("YouTubeConverter", Box::new(YouTubeConverter::new()));
        map.insert("BingSerpConverter", Box::new(BingSerpConverter::new()));
        map.insert("DocxConverter", Box::new(DocxConverter));
        map.insert("XlsxConverter", Box::new(XlsxConverter));
        map.insert("XlsConverter", Box::new(XlsConverter));
        map.insert("PptxConverter", Box::new(PptxConverter));
        map.insert("AudioConverter", Box::new(AudioConverter::new()));
        map.insert("ImageConverter", Box::new(ImageConverter::new()));
        map.insert("IpynbConverter", Box::new(IpynbConverter));
        map.insert(
            "PdfConverter",
            Box::new(markitfast_core::converters::PdfConverter::new()),
        );
        map.insert("OutlookMsgConverter", Box::new(OutlookMsgConverter));
        map.insert("EpubConverter", Box::new(EpubConverter));
        map.insert("CsvConverter", Box::new(CsvConverter));
        map
    })
}

/// A dispatcher with the core's registration order, minus `ImageConverter`,
/// `AudioConverter` and `ZipConverter`.
///
/// MarkItDown reads image metadata only through ExifTool and LLM captions, both
/// of which live in the Python `ImageConverter`. Leaving the native image
/// converter out sends images through that class and keeps output identical.
/// Audio likewise goes through the Python `AudioConverter`, which adds optional
/// speech transcription to the native metadata.
/// ZIP members are converted by the Python `ZipConverter` through the owning
/// `MarkItDown`, so registered converters also apply inside archives.
fn dispatcher(
    options: ConversionOptions,
    native_pdf: bool,
    ocr: Option<&Arc<dyn PdfOcrBackend>>,
) -> MarkItFast {
    use markitfast_core::converters::{JsonConverter, PdfConverter, XmlConverter};
    use markitfast_core::{
        PRIORITY_GENERIC_FILE_FORMAT as GENERIC, PRIORITY_SPECIFIC_FILE_FORMAT as SPECIFIC,
    };
    let mut md = MarkItFast::empty(options);
    md.register_with_priority(Box::new(CsvConverter), SPECIFIC);
    md.register_with_priority(Box::new(EpubConverter), SPECIFIC);
    md.register_with_priority(Box::new(OutlookMsgConverter), SPECIFIC);
    if native_pdf {
        let pdf = match ocr {
            Some(backend) => PdfConverter::with_ocr_backend(Arc::clone(backend)),
            None => PdfConverter::new(),
        };
        md.register_with_priority(Box::new(pdf), SPECIFIC);
    }
    let specific: Vec<Box<dyn Converter>> = vec![
        Box::new(IpynbConverter),
        Box::new(PptxConverter),
        Box::new(XlsConverter),
        Box::new(XlsxConverter),
        Box::new(DocxConverter),
        Box::new(BingSerpConverter::new()),
        Box::new(YouTubeConverter::new()),
        Box::new(WikipediaConverter),
        Box::new(RssConverter),
        Box::new(JsonConverter),
        Box::new(XmlConverter),
    ];
    for converter in specific {
        md.register_with_priority(converter, SPECIFIC);
    }
    let generic: Vec<Box<dyn Converter>> =
        vec![Box::new(HtmlConverter), Box::new(PlainTextConverter)];
    for converter in generic {
        md.register_with_priority(converter, GENERIC);
    }
    md
}

fn lookup(name: &str) -> PyResult<&'static dyn Converter> {
    builtins().get(name).map(|b| b.as_ref()).ok_or_else(|| {
        NativeError::new_err(("missing_dependency", format!("no native converter {name}")))
    })
}

fn to_usize(value: u64) -> usize {
    usize::try_from(value).unwrap_or(usize::MAX)
}

/// Run `f` on the bytes of `data` with the GIL released.
///
/// Immutable `bytes` are borrowed. Anything else (bytearray, memoryview, ...) is
/// copied first, since another thread could mutate it once the GIL is released.
fn with_bytes<R: Send>(
    py: Python<'_>,
    data: &Bound<'_, PyAny>,
    f: impl FnOnce(&[u8]) -> R + Send,
) -> PyResult<R> {
    if let Ok(buffer) = data.cast::<PyBytes>() {
        let bytes = buffer.as_bytes();
        return Ok(py.detach(|| f(bytes)));
    }
    let snapshot = py.get_type::<PyBytes>().call1((data,))?;
    let snapshot = snapshot.cast::<PyBytes>()?;
    let owned = snapshot.as_bytes();
    Ok(py.detach(|| f(owned)))
}

/// The OCR backend named by the Python `ocr` option.
fn ocr_backend(name: Option<&str>) -> PyResult<Option<Arc<dyn PdfOcrBackend>>> {
    match name {
        None => Ok(None),
        Some("tesseract") => Ok(Some(Arc::new(TesseractOcr::new()))),
        #[cfg(feature = "ocr-builtin")]
        Some("builtin") => Ok(Some(Arc::new(BuiltinOcr::new()))),
        #[cfg(not(feature = "ocr-builtin"))]
        Some("builtin") => Err(PyValueError::new_err(
            "ocr='builtin' is not available: this markitfast extension was built without the \
             'ocr-builtin' feature; use ocr='tesseract' or reinstall a build with built-in OCR",
        )),
        Some(other) => Err(PyValueError::new_err(format!(
            "ocr must be None, 'tesseract' or 'builtin', not {other:?}"
        ))),
    }
}

/// One top-level conversion: options plus resource budgets shared by every
/// attempt made through it (guesses, converter fallbacks and nested archives).
#[pyclass(name = "Session", frozen)]
struct Session {
    options: ConversionOptions,
    tracker: ResourceTracker,
    dispatcher: MarkItFast,
    /// The PDF converter with an OCR backend, used in place of the built-in one.
    ocr_pdf: Option<markitfast_core::converters::PdfConverter>,
}

#[pymethods]
impl Session {
    /// `archive` is `(max_member_bytes, max_total_bytes, max_entries, max_depth,
    /// max_compression_ratio, ratio_grace_bytes)`, `pdf` is `(max_input_bytes,
    /// max_chars_per_page, max_total_chars, max_output_chars)`.
    #[new]
    #[pyo3(signature = (archive=None, pdf=None, keep_data_uris=false, style_map=None,
                        llm_prompt=None, language=None, timeout=None, max_input_bytes=None,
                        strict=false, archive_used=None, native_pdf=true,
                        warn_on_scanned_pages=false, ocr=None))]
    #[expect(clippy::too_many_arguments, reason = "mirrors the Python keyword set")]
    fn new(
        archive: Option<(u64, u64, u64, u32, f64, u64)>,
        pdf: Option<(u64, u64, u64, u64)>,
        keep_data_uris: bool,
        style_map: Option<String>,
        llm_prompt: Option<String>,
        language: Option<String>,
        timeout: Option<f64>,
        max_input_bytes: Option<u64>,
        strict: bool,
        archive_used: Option<(usize, usize, u32)>,
        native_pdf: bool,
        warn_on_scanned_pages: bool,
        ocr: Option<String>,
    ) -> PyResult<Self> {
        let ocr = ocr_backend(ocr.as_deref())?;
        let mut options = ConversionOptions::default();
        if let Some((member, total, entries, depth, ratio, grace)) = archive {
            let limits = ArchiveLimits {
                max_member_bytes: to_usize(member),
                max_total_bytes: to_usize(total),
                max_entries: to_usize(entries),
                max_depth: depth,
                max_compression_ratio: ratio,
                ratio_grace_bytes: to_usize(grace),
            };
            limits.validate().map_err(|e| native_err(&e))?;
            options = options.with_archive_limits(limits);
        }
        // Public limits must be positive. A parent ZIP can legitimately leave
        // zero for its children, which can still convert non-archive files.
        if let Some((bytes, entries, depth)) = archive_used {
            let mut remaining = options.archive_limits.clone();
            remaining.max_total_bytes = remaining.max_total_bytes.saturating_sub(bytes);
            remaining.max_entries = remaining.max_entries.saturating_sub(entries);
            remaining.max_depth = remaining.max_depth.saturating_sub(depth);
            options = options.with_archive_limits(remaining);
        }
        if let Some((input, per_page, total, output)) = pdf {
            let limits = PdfLimits {
                max_input_bytes: to_usize(input),
                max_chars_per_page: to_usize(per_page),
                max_total_chars: to_usize(total),
                max_output_chars: to_usize(output),
            };
            limits.validate().map_err(|e| native_err(&e))?;
            options = options.with_pdf_limits(limits);
        }
        options.keep_data_uris = keep_data_uris;
        options.style_map = style_map;
        options.llm_prompt = llm_prompt;
        options.language = language;
        options.strict = strict;
        options.warn_on_scanned_pages = warn_on_scanned_pages;
        if let Some(limit) = max_input_bytes {
            options.max_input_bytes = to_usize(limit);
        }
        if let Some(seconds) = timeout.filter(|s| s.is_finite() && *s > 0.0) {
            let timeout = Duration::try_from_secs_f64(seconds)
                .map_err(|_| PyValueError::new_err("timeout is out of range"))?;
            options = options.with_timeout(timeout);
        }
        let tracker = ResourceTracker::from_options(&options);
        let dispatcher = dispatcher(options.clone(), native_pdf, ocr.as_ref());
        let ocr_pdf = ocr.map(markitfast_core::converters::PdfConverter::with_ocr_backend);
        Ok(Self {
            options,
            tracker,
            dispatcher,
            ocr_pdf,
        })
    }

    /// Native archive consumption to charge to the enclosing Python conversion.
    fn archive_usage(&self) -> (usize, usize) {
        (self.tracker.unpacked_bytes(), self.tracker.entries_seen())
    }

    /// Whether the named built-in converter accepts `data` with `info`.
    fn accepts(
        &self,
        py: Python<'_>,
        name: &str,
        data: &Bound<'_, PyAny>,
        info: InfoTuple,
    ) -> PyResult<bool> {
        let converter = lookup(name)?;
        let info = info_from(info);
        with_bytes(py, data, |bytes| converter.accepts_bytes(bytes, &info))
    }

    /// Run only the named built-in converter.
    fn convert_one(
        &self,
        py: Python<'_>,
        name: &str,
        data: &Bound<'_, PyAny>,
        info: InfoTuple,
    ) -> PyResult<ResultTuple> {
        let converter = match (&self.ocr_pdf, name) {
            (Some(pdf), "PdfConverter") => pdf as &dyn Converter,
            _ => lookup(name)?,
        };
        let info = info_from(info);
        let before = plain_text_fallbacks();
        let result = with_bytes(py, data, |bytes| {
            let ctx = ConversionContext::new(&self.options, &self.tracker, Some(&self.dispatcher));
            ctx.check_timeout()?;
            converter
                .convert_with_context(bytes, &info, &ctx)
                .map(|mut r| {
                    r.markdown = markitfast_core::markdown::normalize_output(&r.markdown);
                    r
                })
        })?;
        wrap(py, before, result)
    }

    /// Dispatch `data` through the complete built-in registry.
    fn convert(
        &self,
        py: Python<'_>,
        data: &Bound<'_, PyAny>,
        info: InfoTuple,
    ) -> PyResult<ResultTuple> {
        let info = info_from(info);
        let before = plain_text_fallbacks();
        let result = with_bytes(py, data, |bytes| {
            let ctx = ConversionContext::new(&self.options, &self.tracker, Some(&self.dispatcher));
            self.dispatcher.convert_bytes_in_context(bytes, &info, &ctx)
        })?;
        wrap(py, before, result)
    }

    /// Read `path` (bounded) and dispatch it through the built-in registry.
    fn convert_path(&self, py: Python<'_>, path: &str, info: InfoTuple) -> PyResult<ResultTuple> {
        let info = info_from(info);
        let before = plain_text_fallbacks();
        let result = py.detach(|| {
            let file = File::open(path)?;
            let limit = self.options.max_input_bytes;
            if let Ok(meta) = file.metadata()
                && meta.is_file()
                && meta.len() > u64::try_from(limit).unwrap_or(u64::MAX)
            {
                return Err(Error::InputTooLarge { limit });
            }
            let bytes = read_bounded(file, limit)?;
            let ctx = ConversionContext::new(&self.options, &self.tracker, Some(&self.dispatcher));
            self.dispatcher
                .convert_bytes_in_context(&bytes, &info, &ctx)
        });
        wrap(py, before, result)
    }
}

/// Ordered stream-info guesses for `data`, as `StreamInfo`-ordered tuples.
#[pyfunction]
fn guess_stream_info(
    py: Python<'_>,
    data: &Bound<'_, PyAny>,
    info: InfoTuple,
) -> PyResult<Vec<InfoTuple>> {
    let info = info_from(info);
    let guesses = with_bytes(py, data, |bytes| detect_guesses(bytes, &info))?;
    Ok(guesses.into_iter().map(info_to).collect())
}

/// Names of the converters that can be run natively.
#[pyfunction]
fn native_converters() -> Vec<&'static str> {
    let mut names: Vec<&'static str> = builtins().keys().copied().collect();
    names.sort_unstable();
    names
}

#[pymodule]
fn _markitfast(m: &Bound<'_, PyModule>) -> PyResult<()> {
    m.add("__version__", env!("CARGO_PKG_VERSION"))?;
    m.add("HAS_BUILTIN_OCR", cfg!(feature = "ocr-builtin"))?;
    m.add("NativeError", m.py().get_type::<NativeError>())?;
    m.add_class::<Session>()?;
    m.add_function(wrap_pyfunction!(guess_stream_info, m)?)?;
    m.add_function(wrap_pyfunction!(native_converters, m)?)?;
    Ok(())
}
