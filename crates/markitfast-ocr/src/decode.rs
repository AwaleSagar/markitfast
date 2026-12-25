//! Bounded image decoding for JPEG, CCITT fax, and raw pixel buffers.
//!
//! Every decoder validates byte lengths, image dimensions, and total pixel
//! counts against [`DecodeLimits`] before allocating pixel buffers.

use fax::Color;
use fax::decoder::{decode_g3, decode_g4, pels};
use zune_jpeg::JpegDecoder;
use zune_jpeg::zune_core::colorspace::ColorSpace;
use zune_jpeg::zune_core::options::DecoderOptions;

use crate::raster::{Gray, MAX_IMAGE_DIM, MAX_IMAGE_PIXELS};
use crate::{Error, Result};

/// Default maximum encoded or raw input size in bytes (32 MiB).
pub const DEFAULT_MAX_BYTES: usize = 32 * 1024 * 1024;

/// Resource limits enforced before allocating decoded image buffers.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DecodeLimits {
    /// Maximum allowed width or height in pixels.
    pub max_dimension: usize,
    /// Maximum allowed total pixel count (`width * height`).
    pub max_pixels: usize,
    /// Maximum allowed input byte length.
    pub max_bytes: usize,
}

impl Default for DecodeLimits {
    fn default() -> Self {
        Self {
            max_dimension: MAX_IMAGE_DIM,
            max_pixels: MAX_IMAGE_PIXELS,
            max_bytes: DEFAULT_MAX_BYTES,
        }
    }
}

impl DecodeLimits {
    /// Validate an input byte slice length against [`Self::max_bytes`].
    ///
    /// # Errors
    ///
    /// Returns [`Error::InvalidInput`] if `len == 0` or [`Error::LimitExceeded`]
    /// if `len > self.max_bytes`.
    pub fn check_bytes(&self, len: usize) -> Result<()> {
        if len == 0 {
            return Err(Error::InvalidInput("empty image input".to_string()));
        }
        if len > self.max_bytes {
            return Err(Error::LimitExceeded {
                what: "image input bytes",
                actual: len,
                limit: self.max_bytes,
            });
        }
        Ok(())
    }

    /// Validate `width` and `height` and return `width * height`.
    ///
    /// # Errors
    ///
    /// Returns [`Error::InvalidInput`] if either dimension is zero, or
    /// [`Error::LimitExceeded`] if dimensions or total pixels exceed the limits
    /// (including [`MAX_IMAGE_DIM`] and [`MAX_IMAGE_PIXELS`]).
    pub fn check_dimensions(&self, width: usize, height: usize) -> Result<usize> {
        if width == 0 || height == 0 {
            return Err(Error::InvalidInput(format!(
                "image dimensions must be non-zero, got {width}x{height}"
            )));
        }
        let max_dim = self.max_dimension.min(MAX_IMAGE_DIM);
        if width > max_dim {
            return Err(Error::LimitExceeded {
                what: "image width",
                actual: width,
                limit: max_dim,
            });
        }
        if height > max_dim {
            return Err(Error::LimitExceeded {
                what: "image height",
                actual: height,
                limit: max_dim,
            });
        }
        let max_pix = self.max_pixels.min(MAX_IMAGE_PIXELS);
        let pixels = width.checked_mul(height).ok_or(Error::LimitExceeded {
            what: "image pixels",
            actual: usize::MAX,
            limit: max_pix,
        })?;
        if pixels > max_pix {
            return Err(Error::LimitExceeded {
                what: "image pixels",
                actual: pixels,
                limit: max_pix,
            });
        }
        Ok(pixels)
    }
}

/// Decode a JPEG byte stream into an 8-bit grayscale [`Gray`] image.
///
/// Headers are parsed first so dimensions and total pixel count are checked
/// against `limits` before allocating the output buffer.
///
/// # Errors
///
/// Returns an error if the input is empty, exceeds `limits`, has invalid
/// headers, or fails JPEG decoding.
pub fn decode_jpeg(bytes: &[u8], limits: &DecodeLimits) -> Result<Gray> {
    limits.check_bytes(bytes.len())?;

    let options = DecoderOptions::default()
        .set_max_width(MAX_IMAGE_DIM)
        .set_max_height(MAX_IMAGE_DIM)
        .jpeg_set_out_colorspace(ColorSpace::Luma);

    let mut decoder = JpegDecoder::new_with_options(bytes, options);
    decoder
        .decode_headers()
        .map_err(|err| Error::Decode(format!("invalid JPEG headers: {err}")))?;

    let info = decoder
        .info()
        .ok_or_else(|| Error::Decode("JPEG headers missing image dimensions".to_string()))?;
    let width = usize::from(info.width);
    let height = usize::from(info.height);
    let expected_pixels = limits.check_dimensions(width, height)?;

    let pixels = decoder
        .decode()
        .map_err(|err| Error::Decode(format!("JPEG decode failed: {err}")))?;
    if pixels.len() != expected_pixels {
        return Err(Error::Decode(format!(
            "JPEG decoded {} bytes, expected {expected_pixels} for {width}x{height}",
            pixels.len()
        )));
    }
    Gray::new(width, height, pixels)
}

/// Decode a CCITT fax stream (Group 4 when `k < 0`, Group 3 1-D when `k == 0`)
/// into an 8-bit grayscale [`Gray`] image.
///
/// By default, white runs map to `255` and black runs map to `0`. Setting
/// `inverted = true` swaps those values (matching PDF `/Decode [1 0]` or
/// `/BlackIs1 true`).
///
/// # Errors
///
/// Returns [`Error::Unsupported`] for Group 3 2-D (`k > 0`), or an error if
/// dimensions/bytes exceed `limits` or decoding fails.
pub fn decode_ccitt_fax(
    bytes: &[u8],
    width: usize,
    height: usize,
    k: i64,
    inverted: bool,
    limits: &DecodeLimits,
) -> Result<Gray> {
    limits.check_bytes(bytes.len())?;
    let total_pixels = limits.check_dimensions(width, height)?;

    if k > 0 {
        return Err(Error::Unsupported(format!(
            "CCITT Group 3 2-D (K={k}) is not supported"
        )));
    }

    let width_u16 = u16::try_from(width).map_err(|_| Error::LimitExceeded {
        what: "CCITT image width",
        actual: width,
        limit: usize::from(u16::MAX),
    })?;
    let height_u16 = u16::try_from(height).map_err(|_| Error::LimitExceeded {
        what: "CCITT image height",
        actual: height,
        limit: usize::from(u16::MAX),
    })?;

    let white_val: u8 = if inverted { 0 } else { 255 };
    let black_val: u8 = if inverted { 255 } else { 0 };

    let mut data = Vec::with_capacity(total_pixels);
    let mut rows_decoded: usize = 0;

    let mut write_row = |transitions: &[u16]| {
        if rows_decoded >= height {
            return;
        }
        let mut count = 0usize;
        for color in pels(transitions, width_u16).take(width) {
            data.push(match color {
                Color::White => white_val,
                Color::Black => black_val,
            });
            count += 1;
        }
        if count < width {
            data.resize(data.len() + (width - count), white_val);
        }
        rows_decoded += 1;
    };

    let status = if k < 0 {
        decode_g4(
            bytes.iter().copied(),
            width_u16,
            Some(height_u16),
            &mut write_row,
        )
    } else {
        decode_g3(bytes.iter().copied(), &mut write_row)
    };

    if status.is_none() && rows_decoded == 0 {
        return Err(Error::Decode(format!(
            "CCITT fax decode failed (K={k}, {width}x{height})"
        )));
    }

    if rows_decoded < height {
        data.resize(total_pixels, white_val);
    }

    Gray::new(width, height, data)
}

/// Decode a raw 8-bit grayscale buffer (`width * height` bytes) into [`Gray`].
///
/// # Errors
///
/// Returns an error if the buffer is empty, exceeds `limits`, or does not match
/// `width * height` bytes.
pub fn decode_raw_gray(
    bytes: &[u8],
    width: usize,
    height: usize,
    inverted: bool,
    limits: &DecodeLimits,
) -> Result<Gray> {
    limits.check_bytes(bytes.len())?;
    let expected = limits.check_dimensions(width, height)?;
    if bytes.len() != expected {
        return Err(Error::InvalidInput(format!(
            "raw gray buffer length {} does not match {width}x{height} ({expected} bytes)",
            bytes.len()
        )));
    }
    let data = if inverted {
        bytes.iter().map(|&px| 255 - px).collect()
    } else {
        bytes.to_vec()
    };
    Gray::new(width, height, data)
}

/// Decode a raw 24-bit interleaved RGB buffer (`width * height * 3` bytes) into
/// [`Gray`] using OpenCV-compatible luminance weights.
///
/// # Errors
///
/// Returns an error if the buffer is empty, exceeds `limits`, or does not match
/// `width * height * 3` bytes.
pub fn decode_raw_rgb(
    bytes: &[u8],
    width: usize,
    height: usize,
    limits: &DecodeLimits,
) -> Result<Gray> {
    limits.check_bytes(bytes.len())?;
    let pixels = limits.check_dimensions(width, height)?;
    let expected = pixels.checked_mul(3).ok_or(Error::LimitExceeded {
        what: "RGB buffer bytes",
        actual: usize::MAX,
        limit: limits.max_bytes,
    })?;
    if bytes.len() != expected {
        return Err(Error::InvalidInput(format!(
            "raw RGB buffer length {} does not match {width}x{height}x3 ({expected} bytes)",
            bytes.len()
        )));
    }
    Gray::from_rgb(width, height, bytes)
}

/// Decode a raw 1-bit-per-pixel packed buffer (MSB first, byte-aligned rows)
/// into an 8-bit grayscale [`Gray`] image.
///
/// By default, bit `1` maps to `255` (white) and bit `0` maps to `0` (black),
/// matching PDF `DeviceGray` with `/Decode [0 1]`. Set `inverted = true` to
/// swap them.
///
/// # Errors
///
/// Returns an error if the buffer is empty, exceeds `limits`, or does not have
/// `height * ceil(width / 8)` bytes.
pub fn decode_raw_1bit(
    bytes: &[u8],
    width: usize,
    height: usize,
    inverted: bool,
    limits: &DecodeLimits,
) -> Result<Gray> {
    limits.check_bytes(bytes.len())?;
    let total_pixels = limits.check_dimensions(width, height)?;
    let row_bytes = width.div_ceil(8);
    let expected = row_bytes.checked_mul(height).ok_or(Error::LimitExceeded {
        what: "1-bit buffer bytes",
        actual: usize::MAX,
        limit: limits.max_bytes,
    })?;
    if bytes.len() != expected {
        return Err(Error::InvalidInput(format!(
            "raw 1-bit buffer length {} does not match {height}x{row_bytes} ({expected} bytes)",
            bytes.len()
        )));
    }

    let one_val: u8 = if inverted { 0 } else { 255 };
    let zero_val: u8 = if inverted { 255 } else { 0 };
    let mut data = Vec::with_capacity(total_pixels);

    for row in bytes.chunks_exact(row_bytes) {
        let mut col = 0usize;
        for &byte in row {
            for bit in (0..8).rev() {
                if col >= width {
                    break;
                }
                let is_set = (byte >> bit) & 1 != 0;
                data.push(if is_set { one_val } else { zero_val });
                col += 1;
            }
        }
    }

    Gray::new(width, height, data)
}

#[cfg(test)]
mod tests {
    use fax::VecWriter;
    use fax::encoder::Encoder;

    use super::*;

    /// Minimal valid 1x1 grayscale baseline JPEG (SOI, APP0, DQT, SOF0, DHT, SOS, EOI).
    fn sample_1x1_jpeg() -> Vec<u8> {
        vec![
            0xFF, 0xD8, // SOI
            0xFF, 0xE0, 0x00, 0x10, b'J', b'F', b'I', b'F', 0x00, 0x01, 0x01, 0x00, 0x00, 0x01,
            0x00, 0x01, 0x00, 0x00, // APP0
            0xFF, 0xDB, 0x00, 0x43, 0x00, // DQT (table 0, 8-bit)
            1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1,
            1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1,
            1, 1, 1, 1, 1, 1, //
            0xFF, 0xC0, 0x00, 0x0B, 0x08, 0x00, 0x01, 0x00, 0x01, 0x01, 0x01, 0x11,
            0x00, // SOF0 1x1 gray
            0xFF, 0xC4, 0x00, 0x14, 0x00, 1, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0,
            0, // DHT DC
            0xFF, 0xC4, 0x00, 0x14, 0x10, 1, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0,
            0, // DHT AC
            0xFF, 0xDA, 0x00, 0x08, 0x01, 0x01, 0x00, 0x00, 0x3F, 0x00, // SOS
            0x3F, // entropy-coded 0 (DC=0 -> gray 128, AC=EOB)
            0xFF, 0xD9, // EOI
        ]
    }

    #[test]
    fn jpeg_valid_and_invalid() {
        let limits = DecodeLimits::default();
        let jpg = sample_1x1_jpeg();
        let img = decode_jpeg(&jpg, &limits).unwrap();
        assert_eq!(img.width(), 1);
        assert_eq!(img.height(), 1);
        assert_eq!(img.as_slice().len(), 1);

        // Empty
        assert!(matches!(
            decode_jpeg(&[], &limits),
            Err(Error::InvalidInput(_))
        ));
        // Corrupt
        assert!(matches!(
            decode_jpeg(b"not a jpeg", &limits),
            Err(Error::Decode(_))
        ));
        // Truncated
        assert!(matches!(
            decode_jpeg(&jpg[..20], &limits),
            Err(Error::Decode(_))
        ));
        // Exceeds max_bytes
        let tiny_bytes = DecodeLimits {
            max_bytes: 10,
            ..limits
        };
        assert!(matches!(
            decode_jpeg(&jpg, &tiny_bytes),
            Err(Error::LimitExceeded { .. })
        ));
        // Exceeds max_dimension (enforced from header before decode)
        let zero_dim = DecodeLimits {
            max_dimension: 0,
            ..limits
        };
        assert!(matches!(
            decode_jpeg(&jpg, &zero_dim),
            Err(Error::LimitExceeded { .. })
        ));
    }

    #[test]
    fn ccitt_g4_roundtrip_and_errors() {
        let width = 8usize;
        let height = 2usize;
        let row0 = [
            Color::White,
            Color::Black,
            Color::Black,
            Color::White,
            Color::White,
            Color::Black,
            Color::White,
            Color::White,
        ];
        let row1 = [
            Color::Black,
            Color::Black,
            Color::White,
            Color::White,
            Color::Black,
            Color::Black,
            Color::Black,
            Color::White,
        ];

        let mut enc = Encoder::new(VecWriter::new());
        enc.encode_line(row0.iter().copied(), 8).unwrap();
        enc.encode_line(row1.iter().copied(), 8).unwrap();
        let encoded = enc.finish().unwrap().finish();

        let limits = DecodeLimits::default();
        let img = decode_ccitt_fax(&encoded, width, height, -1, false, &limits).unwrap();
        assert_eq!(img.width(), 8);
        assert_eq!(img.height(), 2);
        let expected: Vec<u8> = row0
            .iter()
            .chain(row1.iter())
            .map(|c| match c {
                Color::White => 255,
                Color::Black => 0,
            })
            .collect();
        assert_eq!(img.as_slice(), expected.as_slice());

        // Inverted
        let inv = decode_ccitt_fax(&encoded, width, height, -1, true, &limits).unwrap();
        let expected_inv: Vec<u8> = expected.iter().map(|&v| 255 - v).collect();
        assert_eq!(inv.as_slice(), expected_inv.as_slice());

        // Unsupported K > 0
        assert!(matches!(
            decode_ccitt_fax(&encoded, width, height, 2, false, &limits),
            Err(Error::Unsupported(_))
        ));
        // Empty input
        assert!(matches!(
            decode_ccitt_fax(&[], width, height, -1, false, &limits),
            Err(Error::InvalidInput(_))
        ));
        // Oversized dimensions rejected before allocation
        let tight = DecodeLimits {
            max_pixels: 10,
            ..limits
        };
        assert!(matches!(
            decode_ccitt_fax(&encoded, width, height, -1, false, &tight),
            Err(Error::LimitExceeded { .. })
        ));
    }

    #[test]
    fn raw_gray_rgb_and_1bit() {
        let limits = DecodeLimits::default();

        // Raw gray
        let gray = decode_raw_gray(&[10, 20, 30, 40], 2, 2, false, &limits).unwrap();
        assert_eq!(gray.as_slice(), &[10, 20, 30, 40]);
        let inv = decode_raw_gray(&[10, 20, 30, 40], 2, 2, true, &limits).unwrap();
        assert_eq!(inv.as_slice(), &[245, 235, 225, 215]);
        assert!(decode_raw_gray(&[10, 20], 2, 2, false, &limits).is_err());

        // Raw RGB (pure white, pure black)
        let rgb = decode_raw_rgb(&[255, 255, 255, 0, 0, 0], 2, 1, &limits).unwrap();
        assert_eq!(rgb.as_slice(), &[255, 0]);
        assert!(decode_raw_rgb(&[255, 255], 1, 1, &limits).is_err());

        // Raw 1-bit: 5 pixels wide -> 1 byte per row, MSB first
        let bits = decode_raw_1bit(&[0b1011_0000, 0b0100_1000], 5, 2, false, &limits).unwrap();
        assert_eq!(bits.as_slice(), &[255, 0, 255, 255, 0, 0, 255, 0, 0, 255]);
        assert!(decode_raw_1bit(&[0b1011_0000], 5, 2, false, &limits).is_err());

        // Oversized rejected before allocation
        let tight = DecodeLimits {
            max_dimension: 1,
            ..limits
        };
        assert!(matches!(
            decode_raw_gray(&[1, 2, 3, 4], 2, 2, false, &tight),
            Err(Error::LimitExceeded { .. })
        ));
    }
}
