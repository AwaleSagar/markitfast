//! `markitfast-core`: pure-Rust document-to-Markdown conversion library.
//!
//! The design mirrors Microsoft MarkItDown's converter model: a priority-ordered
//! list of converters, each deciding whether it accepts an input and, if so,
//! converting it under shared safety limits and consistent Markdown formatting.

pub mod archive;
mod converter;
pub mod converters;
mod detect;
pub mod limits;
pub mod markdown;

pub use converter::{
    ConversionOptions, ConversionWarning, Converter, DocumentConverterResult,
    PRIORITY_GENERIC_FILE_FORMAT, PRIORITY_SPECIFIC_FILE_FORMAT, StreamInfo, WarningKind,
};
pub use detect::{detect, detect_guesses};
pub use limits::{ArchiveLimits, ConversionContext, PdfLimits, ResourceTracker, read_bounded};

use std::io::Read;
use std::path::Path;
use std::time::Duration;

/// Errors returned by a conversion.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    /// No registered converter accepts this input. Holds the detected extension or label.
    #[error("unsupported format: {0}")]
    UnsupportedFormat(String),

    /// The input exceeds [`ConversionOptions::max_input_bytes`].
    #[error("input is larger than the {limit}-byte limit")]
    InputTooLarge {
        /// The limit that was exceeded, in bytes.
        limit: usize,
    },

    /// The parsed or padded CSV table exceeds the cell budget.
    #[error("CSV table exceeds the {limit}-cell limit")]
    TableCellLimitExceeded {
        /// Maximum number of cells, including padding.
        limit: usize,
    },

    /// Padding the short rows of tables needs more empty cells than allowed.
    #[error("table padding exceeds the {limit}-cell limit")]
    TablePaddingLimitExceeded {
        /// Maximum number of padding cells in one conversion.
        limit: usize,
    },

    /// Cumulative unpacked bytes from archives exceed the configured limit.
    #[error("unpacked archive size exceeds the {limit}-byte limit")]
    UnpackedLimitExceeded {
        /// The cumulative unpacked byte limit that was exceeded.
        limit: usize,
    },

    /// A single archive member exceeds [`ArchiveLimits::max_member_bytes`].
    #[error("archive member exceeds the {limit}-byte limit")]
    MemberSizeLimitExceeded {
        /// The per-member byte limit that was exceeded.
        limit: usize,
    },

    /// Total archive entries exceed [`ArchiveLimits::max_entries`].
    #[error("archive entry count exceeds the {limit}-entry limit")]
    ArchiveEntryLimitExceeded {
        /// The entry count limit that was exceeded.
        limit: usize,
    },

    /// Archive or document nesting depth exceeds the configured limit.
    #[error("nesting depth exceeds the {limit}-level limit")]
    NestingDepthExceeded {
        /// The maximum allowed nesting depth.
        limit: u32,
    },

    /// An archive member's compression ratio exceeds [`ArchiveLimits::max_compression_ratio`].
    #[error("archive compression ratio {ratio:.1}x exceeds the {limit:.1}x limit")]
    CompressionRatioExceeded {
        /// The observed compression ratio.
        ratio: f64,
        /// The maximum allowed compression ratio.
        limit: f64,
    },

    /// An archive member uses a compression method other than stored or deflated.
    #[error(
        "Unsupported ZIP compression method ({method}); only stored and deflated members are supported"
    )]
    UnsupportedArchiveCodec {
        /// Description of the disallowed compression method.
        method: String,
    },

    /// A PDF-specific safety limit ([`PdfLimits`]) was exceeded.
    #[error("pdf resource limit exceeded: {0}")]
    PdfLimitExceeded(String),

    /// Conversion exceeded [`ConversionOptions::timeout`].
    #[error("conversion timed out after {limit:?}")]
    Timeout {
        /// The configured timeout that elapsed.
        limit: Duration,
    },

    /// The requested format requires a Cargo feature that was not enabled at build time.
    #[error("format '{format}' requires the '{feature}' feature to be enabled")]
    FeatureDisabled {
        /// Cargo feature name (e.g. `"pdf"`, `"llm"`, `"audio"`, `"ocr"`).
        feature: &'static str,
        /// Format or extension that required the feature.
        format: String,
    },

    /// A required external runtime dependency or configuration is missing.
    #[error("missing dependency: {0}")]
    MissingDependency(String),

    /// A converter accepted the input but could not convert it.
    #[error("conversion failed: {0}")]
    Conversion(String),

    /// Reading the input failed.
    #[error(transparent)]
    Io(#[from] std::io::Error),
}

impl Error {
    /// Returns `true` if this error is an archive resource limit violation
    /// (mapping to MarkItDown's `ArchiveLimitExceeded`).
    pub fn is_archive_limit(&self) -> bool {
        matches!(
            self,
            Self::UnpackedLimitExceeded { .. }
                | Self::MemberSizeLimitExceeded { .. }
                | Self::ArchiveEntryLimitExceeded { .. }
                | Self::NestingDepthExceeded { .. }
                | Self::CompressionRatioExceeded { .. }
                | Self::UnsupportedArchiveCodec { .. }
        )
    }

    /// Returns `true` if this error is any resource limit or timeout violation
    /// (mapping to MarkItDown's `ResourceLimitExceeded`).
    pub fn is_resource_limit(&self) -> bool {
        self.is_archive_limit()
            || matches!(
                self,
                Self::InputTooLarge { .. }
                    | Self::TableCellLimitExceeded { .. }
                    | Self::TablePaddingLimitExceeded { .. }
                    | Self::PdfLimitExceeded(_)
                    | Self::Timeout { .. }
            )
    }

    /// Returns `true` if dispatch must abort immediately without falling back to
    /// subsequent converters.
    pub fn is_terminal(&self) -> bool {
        self.is_resource_limit()
    }
}

/// Result type used throughout this crate.
pub type Result<T> = std::result::Result<T, Error>;

struct RegisteredConverter {
    converter: Box<dyn Converter>,
    priority: f64,
}

/// The entry point, equivalent to MarkItDown's `MarkItDown` class.
pub struct MarkItFast {
    converters: Vec<RegisteredConverter>,
    options: ConversionOptions,
}

impl Default for MarkItFast {
    fn default() -> Self {
        Self::new()
    }
}

impl MarkItFast {
    /// Create a converter with every built-in format registered.
    pub fn new() -> Self {
        Self::with_options(ConversionOptions::default())
    }

    /// Create a converter with no built-in converters registered.
    pub fn empty(options: ConversionOptions) -> Self {
        Self {
            converters: Vec::new(),
            options,
        }
    }

    /// Create a converter with every built-in format registered and custom options.
    ///
    /// Built-in registration order mirrors Microsoft MarkItDown `v0.1.10`
    /// (`docs/MAPPING_PLAN.md` and `docs/COMPATIBILITY_SPEC.md`).
    pub fn with_options(options: ConversionOptions) -> Self {
        #[cfg(feature = "pdf")]
        let pdf: Option<Box<dyn Converter>> = Some(Box::new(converters::PdfConverter::new()));
        #[cfg(not(feature = "pdf"))]
        let pdf: Option<Box<dyn Converter>> = None;
        Self::with_builtins(options, pdf)
    }

    /// Create a converter like [`Self::with_options`] whose PDF converter runs
    /// `backend` on scanned pages (see [`converters::pdf::TesseractOcr`]).
    ///
    /// The OCR-enabled converter replaces the built-in one, so an OCR failure
    /// (such as a missing `tesseract` program) is reported instead of falling
    /// back to text-layer-only output.
    #[cfg(all(feature = "pdf", feature = "ocr"))]
    pub fn with_pdf_ocr_backend(
        options: ConversionOptions,
        backend: std::sync::Arc<dyn converters::pdf::PdfOcrBackend>,
    ) -> Self {
        Self::with_builtins(
            options,
            Some(Box::new(converters::PdfConverter::with_ocr_backend(
                backend,
            ))),
        )
    }

    /// Register every built-in converter, using `pdf` as the PDF converter.
    fn with_builtins(options: ConversionOptions, pdf: Option<Box<dyn Converter>>) -> Self {
        let mut md = Self::empty(options);
        // Specific format converters (PRIORITY_SPECIFIC_FILE_FORMAT = 0.0) in exact
        // MarkItDown v0.1.10 evaluation order:
        md.register_with_priority(
            Box::new(converters::CsvConverter),
            PRIORITY_SPECIFIC_FILE_FORMAT,
        );
        md.register_with_priority(
            Box::new(converters::EpubConverter),
            PRIORITY_SPECIFIC_FILE_FORMAT,
        );
        md.register_with_priority(
            Box::new(converters::OutlookMsgConverter),
            PRIORITY_SPECIFIC_FILE_FORMAT,
        );
        if let Some(pdf) = pdf {
            md.register_with_priority(pdf, PRIORITY_SPECIFIC_FILE_FORMAT);
        }
        md.register_with_priority(
            Box::new(converters::IpynbConverter),
            PRIORITY_SPECIFIC_FILE_FORMAT,
        );
        md.register_with_priority(
            Box::new(converters::ImageConverter::new()),
            PRIORITY_SPECIFIC_FILE_FORMAT,
        );
        md.register_with_priority(
            Box::new(converters::AudioConverter::new()),
            PRIORITY_SPECIFIC_FILE_FORMAT,
        );
        md.register_with_priority(
            Box::new(converters::PptxConverter),
            PRIORITY_SPECIFIC_FILE_FORMAT,
        );
        md.register_with_priority(
            Box::new(converters::XlsConverter),
            PRIORITY_SPECIFIC_FILE_FORMAT,
        );
        md.register_with_priority(
            Box::new(converters::XlsxConverter),
            PRIORITY_SPECIFIC_FILE_FORMAT,
        );
        md.register_with_priority(
            Box::new(converters::DocxConverter),
            PRIORITY_SPECIFIC_FILE_FORMAT,
        );
        md.register_with_priority(
            Box::new(converters::BingSerpConverter::new()),
            PRIORITY_SPECIFIC_FILE_FORMAT,
        );
        md.register_with_priority(
            Box::new(converters::YouTubeConverter::new()),
            PRIORITY_SPECIFIC_FILE_FORMAT,
        );
        md.register_with_priority(
            Box::new(converters::WikipediaConverter),
            PRIORITY_SPECIFIC_FILE_FORMAT,
        );
        md.register_with_priority(
            Box::new(converters::RssConverter),
            PRIORITY_SPECIFIC_FILE_FORMAT,
        );
        md.register_with_priority(
            Box::new(converters::JsonConverter),
            PRIORITY_SPECIFIC_FILE_FORMAT,
        );
        md.register_with_priority(
            Box::new(converters::XmlConverter),
            PRIORITY_SPECIFIC_FILE_FORMAT,
        );
        // Generic fallback converters (PRIORITY_GENERIC_FILE_FORMAT = 10.0).
        // Plain text stays strictly last.
        md.register_with_priority(
            Box::new(converters::HtmlConverter),
            PRIORITY_GENERIC_FILE_FORMAT,
        );
        md.register_with_priority(
            Box::new(converters::ZipConverter),
            PRIORITY_GENERIC_FILE_FORMAT,
        );
        md.register_with_priority(
            Box::new(converters::PlainTextConverter),
            PRIORITY_GENERIC_FILE_FORMAT,
        );
        md
    }

    /// Access the active [`ConversionOptions`].
    pub fn options(&self) -> &ConversionOptions {
        &self.options
    }

    /// Add a converter using its [`Converter::priority`].
    ///
    /// Lower-priority values run first; converters with equal priority run in
    /// registration order.
    pub fn register(&mut self, converter: Box<dyn Converter>) {
        let priority = converter.priority();
        self.register_with_priority(converter, priority);
    }

    /// Add a converter at an explicit `priority`, appended after existing
    /// converters of the same priority.
    pub fn register_with_priority(&mut self, converter: Box<dyn Converter>, priority: f64) {
        let insert_idx = self
            .converters
            .iter()
            .position(|entry| entry.priority.total_cmp(&priority).is_gt())
            .unwrap_or(self.converters.len());
        self.converters.insert(
            insert_idx,
            RegisteredConverter {
                converter,
                priority,
            },
        );
    }

    /// Add a converter at an explicit `priority`, inserted before existing
    /// converters of the same priority (matching MarkItDown's LIFO plugin override order).
    pub fn register_first_with_priority(&mut self, converter: Box<dyn Converter>, priority: f64) {
        let insert_idx = self
            .converters
            .iter()
            .position(|entry| !entry.priority.total_cmp(&priority).is_lt())
            .unwrap_or(self.converters.len());
        self.converters.insert(
            insert_idx,
            RegisteredConverter {
                converter,
                priority,
            },
        );
    }

    /// Convert a file on disk, enforcing [`ConversionOptions::max_input_bytes`] before
    /// and while reading so unbounded files are never loaded into memory.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Io`], [`Error::InputTooLarge`], [`Error::Timeout`],
    /// [`Error::UnsupportedFormat`], [`Error::FeatureDisabled`], or converter errors.
    pub fn convert_file(&self, path: impl AsRef<Path>) -> Result<DocumentConverterResult> {
        let path = path.as_ref();
        let tracker = ResourceTracker::from_options(&self.options);
        tracker.check_timeout()?;

        let file = std::fs::File::open(path)?;
        let meta = file.metadata()?;
        let max_bytes = self.options.max_input_bytes;
        let size_hint = if meta.is_file() {
            let len = meta.len();
            if len > u64::try_from(max_bytes).unwrap_or(u64::MAX) {
                return Err(Error::InputTooLarge { limit: max_bytes });
            }
            Some(len)
        } else {
            None
        };

        let bytes = limits::read_bounded_with_deadline(
            file,
            max_bytes,
            size_hint,
            tracker.deadline(),
            tracker.timeout(),
        )?;
        let info = StreamInfo::from_path(path);
        let ctx = ConversionContext::new(&self.options, &tracker, Some(self));
        self.convert_bytes_in_context(&bytes, &info, &ctx)
    }

    /// Convert a streaming reader, enforcing [`ConversionOptions::max_input_bytes`]
    /// and [`ConversionOptions::timeout`] while reading.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Io`], [`Error::InputTooLarge`], [`Error::Timeout`],
    /// [`Error::UnsupportedFormat`], or converter errors.
    pub fn convert_reader(
        &self,
        reader: impl Read,
        info: &StreamInfo,
    ) -> Result<DocumentConverterResult> {
        let tracker = ResourceTracker::from_options(&self.options);
        tracker.check_timeout()?;

        let bytes = limits::read_bounded_with_deadline(
            reader,
            self.options.max_input_bytes,
            None,
            tracker.deadline(),
            tracker.timeout(),
        )?;
        let ctx = ConversionContext::new(&self.options, &tracker, Some(self));
        self.convert_bytes_in_context(&bytes, info, &ctx)
    }

    /// Convert bytes already in memory. `info` may carry a file name, extension,
    /// MIME type, charset, local path, or URL hint.
    ///
    /// # Errors
    ///
    /// Returns [`Error::InputTooLarge`], [`Error::Timeout`], [`Error::UnsupportedFormat`],
    /// [`Error::FeatureDisabled`], or converter errors.
    pub fn convert_bytes(
        &self,
        bytes: &[u8],
        info: &StreamInfo,
    ) -> Result<DocumentConverterResult> {
        let tracker = ResourceTracker::from_options(&self.options);
        let ctx = ConversionContext::new(&self.options, &tracker, Some(self));
        self.convert_bytes_in_context(bytes, info, &ctx)
    }

    /// Dispatch entry shared by top-level conversions and recursive
    /// [`ConversionContext::convert_nested`] calls.
    ///
    /// Callers that keep one [`ConversionContext`] across several calls (such as
    /// the Python bindings) share resource budgets between those calls.
    ///
    /// # Errors
    ///
    /// Returns [`Error::InputTooLarge`], [`Error::Timeout`], [`Error::UnsupportedFormat`],
    /// [`Error::FeatureDisabled`], or converter errors.
    pub fn convert_bytes_in_context(
        &self,
        bytes: &[u8],
        info: &StreamInfo,
        ctx: &ConversionContext<'_>,
    ) -> Result<DocumentConverterResult> {
        ctx.check_timeout()?;
        if bytes.len() > self.options.max_input_bytes {
            return Err(Error::InputTooLarge {
                limit: self.options.max_input_bytes,
            });
        }

        let primary = detect(bytes, info);
        let try_guess = |guess: &StreamInfo| -> Result<Option<DocumentConverterResult>> {
            let mut first_error: Option<Error> = None;

            for entry in &self.converters {
                ctx.check_timeout()?;
                if entry.converter.accepts_bytes(bytes, guess) {
                    match entry.converter.convert_with_context(bytes, guess, ctx) {
                        Ok(mut result) => {
                            markdown::normalize_output_in_place(&mut result.markdown);
                            return Ok(Some(result));
                        }
                        Err(err) if err.is_terminal() => return Err(err),
                        Err(err) => {
                            if first_error.is_none() {
                                first_error = Some(err);
                            }
                        }
                    }
                }
            }

            // If at least one converter accepted this guess and none succeeded,
            // surface the conversion error instead of falling back to a conflicting guess.
            match first_error {
                Some(err) => Err(err),
                None => Ok(None),
            }
        };

        if let Some(result) = try_guess(&primary)? {
            return Ok(result);
        }
        if let Some(fallback) = detect::fallback_guess(bytes, info, &primary)
            && let Some(result) = try_guess(&fallback)?
        {
            return Ok(result);
        }
        if let Some(result) = try_guess(&StreamInfo::default())? {
            return Ok(result);
        }

        #[cfg(not(feature = "pdf"))]
        if primary.extension.as_deref() == Some(".pdf")
            || primary.mimetype_essence() == Some("application/pdf")
        {
            return Err(Error::FeatureDisabled {
                feature: "pdf",
                format: ".pdf".into(),
            });
        }

        Err(Error::UnsupportedFormat(
            primary.extension.unwrap_or_else(|| "unknown".into()),
        ))
    }
}
