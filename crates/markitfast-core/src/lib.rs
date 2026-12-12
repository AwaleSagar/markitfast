//! markitfast-core: convert documents to Markdown.
//!
//! The design mirrors MarkItDown's converter model: a list of converters,
//! each of which says whether it accepts an input and, if so, converts it.

mod converter;
pub mod converters;
mod detect;

pub use converter::{ConversionOptions, Converter, DocumentConverterResult, StreamInfo};
pub use detect::detect;

use std::path::Path;

/// Errors returned by a conversion.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    /// No registered converter accepts this input. Holds the detected extension.
    #[error("unsupported format: {0}")]
    UnsupportedFormat(String),
    /// The input exceeds [`ConversionOptions::max_input_bytes`].
    #[error("input is larger than the {limit}-byte limit")]
    InputTooLarge {
        /// The limit that was exceeded, in bytes.
        limit: usize,
    },
    /// A converter accepted the input but could not convert it.
    #[error("conversion failed: {0}")]
    Conversion(String),
    /// Reading the input failed.
    #[error(transparent)]
    Io(#[from] std::io::Error),
}

/// Result type used throughout this crate.
pub type Result<T> = std::result::Result<T, Error>;

/// The entry point, equivalent to MarkItDown's `MarkItDown` class.
pub struct MarkItFast {
    converters: Vec<Box<dyn Converter>>,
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

    /// Create a converter with every built-in format registered and custom limits.
    pub fn with_options(options: ConversionOptions) -> Self {
        let mut md = Self {
            converters: Vec::new(),
            options,
        };
        md.register(Box::new(converters::CsvConverter));
        // Plain text goes last: it is the fallback for any text input.
        md.register(Box::new(converters::PlainTextConverter));
        md
    }

    /// Add a converter. Converters are tried in the order they were added.
    pub fn register(&mut self, converter: Box<dyn Converter>) {
        self.converters.push(converter);
    }

    /// Convert a file on disk.
    pub fn convert_file(&self, path: impl AsRef<Path>) -> Result<DocumentConverterResult> {
        let path = path.as_ref();
        let bytes = std::fs::read(path)?;
        let info = StreamInfo::from_path(path);
        self.convert_bytes(&bytes, &info)
    }

    /// Convert bytes already in memory. `info` may carry a file name or extension hint.
    pub fn convert_bytes(
        &self,
        bytes: &[u8],
        info: &StreamInfo,
    ) -> Result<DocumentConverterResult> {
        if bytes.len() > self.options.max_input_bytes {
            return Err(Error::InputTooLarge {
                limit: self.options.max_input_bytes,
            });
        }
        let info = detect(bytes, info);
        for converter in &self.converters {
            if converter.accepts(&info) {
                return converter.convert(bytes, &info, &self.options);
            }
        }
        Err(Error::UnsupportedFormat(
            info.extension.unwrap_or_else(|| "unknown".into()),
        ))
    }
}
