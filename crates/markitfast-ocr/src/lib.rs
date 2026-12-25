//! Pure-Rust built-in OCR engine for `markitfast`, powered by Indra Tiny.
//!
//! This crate decodes page images, preprocesses grayscale rasters, and runs
//! embedded ONNX models via RTen without external binaries or C libraries.

pub mod decode;
pub mod detect;
pub mod error;
pub mod model;
pub mod raster;
pub mod recognize;

pub use error::{Error, Result};
