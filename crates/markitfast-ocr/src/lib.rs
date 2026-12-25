//! Pure-Rust built-in OCR engine for `markitfast`, powered by Indra Tiny.
//!
//! This crate decodes page images, preprocesses grayscale rasters, and runs
//! embedded ONNX models via RTen without external binaries or C libraries.

pub mod decode;
pub mod detect;
pub mod engine;
pub mod error;
pub mod layout;
pub mod markdown;
pub mod model;
pub mod orient;
pub mod raster;
pub mod recognize;
pub mod tables;

pub use error::{Error, Result};
