//! Error types for `markitfast-ocr`.

use thiserror::Error;

/// Result type returned by `markitfast-ocr` operations.
pub type Result<T> = std::result::Result<T, Error>;

/// Errors returned by the built-in OCR engine.
#[derive(Debug, Error)]
pub enum Error {
    /// Input parameters or image buffers are empty or invalid.
    #[error("invalid input: {0}")]
    InvalidInput(String),

    /// An image dimension, pixel count, or byte length exceeded a configured limit.
    #[error("{what} limit exceeded: {actual} > {limit}")]
    LimitExceeded {
        /// Description of the limit that was exceeded.
        what: &'static str,
        /// Observed value.
        actual: usize,
        /// Maximum permitted value.
        limit: usize,
    },

    /// Image decoding failed.
    #[error("image decode error: {0}")]
    Decode(String),

    /// Loading or executing an embedded ONNX model failed.
    #[error("model error: {0}")]
    Model(String),

    /// A model returned an unexpected tensor shape or element type.
    #[error("unexpected output shape from {model}.{output}: {detail}")]
    InvalidShape {
        /// Model name.
        model: &'static str,
        /// Output tensor name.
        output: &'static str,
        /// Explanation of the shape or type mismatch.
        detail: String,
    },

    /// An unsupported option, format, or language was requested.
    #[error("unsupported: {0}")]
    Unsupported(String),

    /// Processing was cancelled by the caller (for example via a timeout callback).
    #[error("ocr cancelled")]
    Cancelled,
}
