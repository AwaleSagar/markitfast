//! Bounded image decoding for JPEG, CCITT fax, and raw pixel buffers.
//!
//! Every decoder validates byte lengths, image dimensions, and total pixel
//! counts against [`DecodeLimits`] before allocating pixel buffers.

use fax::decoder::{decode_g4, pels};
use fax::maps::{black, white};
use fax::{BitReader, Color, slice_reader};
use zune_jpeg::JpegDecoder;
use zune_jpeg::zune_core::bytestream::ZCursor;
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
/// Handles gray, YCbCr, RGB, CMYK and YCCK files. CMYK samples are read as
/// inverted when the file has an Adobe marker, as Adobe software writes them;
/// use [`decode_jpeg_with`] when the container states the polarity.
///
/// # Errors
///
/// Returns an error if the input is empty, exceeds `limits`, has invalid
/// headers, or fails JPEG decoding.
pub fn decode_jpeg(bytes: &[u8], limits: &DecodeLimits) -> Result<Gray> {
    decode_jpeg_with(bytes, None, limits)
}

/// Like [`decode_jpeg`], with an explicit sample polarity.
///
/// `inverted` is the PDF `/Decode [1 0 ...]` flag: `Some(true)` inverts every
/// component, `Some(false)` reads samples as stored, and `None` inverts only
/// CMYK files with an Adobe marker.
///
/// Headers are parsed first so dimensions and total pixel count are checked
/// against `limits` before allocating the output buffer.
///
/// # Errors
///
/// Returns an error if the input is empty, exceeds `limits`, has invalid
/// headers, or fails JPEG decoding.
pub fn decode_jpeg_with(
    bytes: &[u8],
    inverted: Option<bool>,
    limits: &DecodeLimits,
) -> Result<Gray> {
    limits.check_bytes(bytes.len())?;
    // The JPEG crate has assertions that damaged files can fail. The closure owns
    // all its state, so nothing half-changed survives a panic.
    std::panic::catch_unwind(|| decode_jpeg_unguarded(bytes, inverted, limits))
        .unwrap_or_else(|_| Err(Error::Decode("JPEG decoder failed on damaged data".into())))
}

fn decode_jpeg_unguarded(
    bytes: &[u8],
    inverted: Option<bool>,
    limits: &DecodeLimits,
) -> Result<Gray> {
    let options = DecoderOptions::default()
        .set_max_width(MAX_IMAGE_DIM)
        .set_max_height(MAX_IMAGE_DIM)
        .jpeg_set_out_colorspace(ColorSpace::Luma);

    let mut decoder = JpegDecoder::new_with_options(ZCursor::new(bytes), options);
    decoder
        .decode_headers()
        .map_err(|err| Error::Decode(format!("invalid JPEG headers: {err}")))?;

    let info = decoder
        .info()
        .ok_or_else(|| Error::Decode("JPEG headers missing image dimensions".to_string()))?;
    let width = usize::from(info.width);
    let height = usize::from(info.height);
    let expected_pixels = limits.check_dimensions(width, height)?;

    // The decoder converts only YCbCr and gray to luma. Ask for the other color
    // spaces as stored and convert them here.
    let stored = match decoder.input_colorspace() {
        // Adobe's "no transform" marker means CMYK or, with three components, RGB.
        Some(ColorSpace::CMYK) if info.components == 3 => ColorSpace::RGB,
        other => other.unwrap_or(ColorSpace::Luma),
    };
    let output = match stored {
        ColorSpace::RGB | ColorSpace::CMYK | ColorSpace::YCCK => stored,
        _ => ColorSpace::Luma,
    };
    decoder.set_options(options.jpeg_set_out_colorspace(output));

    let samples = decoder
        .decode()
        .map_err(|err| Error::Decode(format!("JPEG decode failed: {err}")))?;
    if samples.len() != expected_pixels.saturating_mul(output.num_components()) {
        return Err(Error::Decode(format!(
            "JPEG decoded {} bytes for {width}x{height} {output:?}",
            samples.len()
        )));
    }

    let pixels: Vec<u8> = match output {
        ColorSpace::CMYK | ColorSpace::YCCK => {
            let inverted = inverted.unwrap_or_else(|| has_adobe_marker(bytes));
            let ycck = output == ColorSpace::YCCK;
            let (quads, _) = samples.as_chunks::<4>();
            quads
                .iter()
                .map(|&[a, b, c, k]| {
                    // Luminance of the stored ink values. YCCK stores C, M and Y
                    // as the YCbCr form of their complement.
                    let ink = if ycck { 255 - a } else { luminance(a, b, c) };
                    let (light, white) = if inverted {
                        (ink, k)
                    } else {
                        (255 - ink, 255 - k)
                    };
                    let product = u32::from(light) * u32::from(white) + 127;
                    u8::try_from(product / 255).unwrap_or(u8::MAX)
                })
                .collect()
        }
        _ => {
            let mut gray = if output == ColorSpace::RGB {
                let (triples, _) = samples.as_chunks::<3>();
                triples
                    .iter()
                    .map(|&[r, g, b]| luminance(r, g, b))
                    .collect()
            } else {
                samples
            };
            if inverted == Some(true) {
                for px in &mut gray {
                    *px = 255 - *px;
                }
            }
            gray
        }
    };
    Gray::new(width, height, pixels)
}

/// Luminance with the 14-bit weights OpenCV uses (see [`Gray::from_rgb`]).
fn luminance(r: u8, g: u8, b: u8) -> u8 {
    let y = (u32::from(r) * 4899 + u32::from(g) * 9617 + u32::from(b) * 1868 + 8192) >> 14;
    u8::try_from(y).unwrap_or(u8::MAX)
}

/// Whether the JPEG header has an Adobe `APP14` segment.
fn has_adobe_marker(bytes: &[u8]) -> bool {
    let mut rest = bytes.get(2..).unwrap_or_default();
    // Each header segment is `FF marker`, then a big-endian length that counts itself.
    while let [0xFF, marker, hi, lo, body @ ..] = rest {
        match marker {
            0xFF => {
                rest = rest.get(1..).unwrap_or_default();
                continue;
            }
            0xEE if body.starts_with(b"Adobe") => return true,
            // Start of scan: the header is over.
            0xDA => return false,
            _ => {}
        }
        let skip = usize::from(u16::from_be_bytes([*hi, *lo])).saturating_sub(2);
        rest = body.get(skip..).unwrap_or_default();
    }
    false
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
        decode_g3_rows(bytes, width_u16, height, &mut write_row)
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

/// Decode Group 3 one-dimensional rows of `width` pixels.
///
/// PDF writers may leave out the end-of-line codes (`/EndOfLine false` is the
/// default) and the end-of-data marker, so rows end when their runs fill
/// `width`, and end-of-line codes are skipped where they appear. After a damaged
/// row, decoding resumes at the next end-of-line code.
fn decode_g3_rows(
    bytes: &[u8],
    width: u16,
    height: usize,
    mut write_row: impl FnMut(&[u16]),
) -> Option<()> {
    /// Consecutive end-of-line codes that mark the end of the data.
    const END_OF_DATA_EOLS: usize = 6;

    let mut reader = slice_reader(bytes);
    let mut transitions: Vec<u16> = Vec::new();
    for _ in 0..height {
        let mut eols = 0usize;
        while reader.peek(11) == Some(0) {
            skip_eol(&mut reader)?;
            eols += 1;
            if eols == END_OF_DATA_EOLS {
                return Some(());
            }
        }

        transitions.clear();
        let mut color = Color::White;
        let mut position: u16 = 0;
        while position < width {
            let Some(run) = read_run(&mut reader, color) else {
                break;
            };
            position = position.saturating_add(run).min(width);
            transitions.push(position);
            color = !color;
        }
        if position < width {
            // Damaged row: look for the next line, and keep the pixels read so far.
            let resumed = seek_eol(&mut reader).is_some();
            if resumed || !transitions.is_empty() {
                write_row(&transitions);
            }
            if !resumed {
                return None;
            }
            continue;
        }
        write_row(&transitions);
    }
    Some(())
}

/// Read one run length: any number of make-up codes, then a terminating code.
fn read_run(reader: &mut impl BitReader, color: Color) -> Option<u16> {
    let mut total: u16 = 0;
    loop {
        // A failed lookup consumes bits, so never look up an end-of-line code.
        if reader.peek(11) == Some(0) {
            return None;
        }
        let run = match color {
            Color::White => white::decode(reader),
            Color::Black => black::decode(reader),
        }?;
        total = total.checked_add(run)?;
        if run < 64 {
            return Some(total);
        }
    }
}

/// Skip damaged data up to the next end-of-line code, or `None` at the end.
fn seek_eol(reader: &mut impl BitReader) -> Option<()> {
    while reader.peek(11)? != 0 {
        reader.consume(1).ok()?;
    }
    Some(())
}

/// Consume fill bits and the end-of-line code (at least eleven zeros, then a one).
fn skip_eol(reader: &mut impl BitReader) -> Option<()> {
    while reader.peek(1)? == 0 {
        reader.consume(1).ok()?;
    }
    reader.consume(1).ok()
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

    const CMYK_JPEG: &[u8] = include_bytes!("../tests/data/cmyk.jpg");
    const RGB_JPEG: &[u8] = include_bytes!("../tests/data/rgb.jpg");

    /// Gray values inside the dark left half and the white right half.
    fn halves(img: &Gray) -> (u8, u8) {
        assert_eq!((img.width(), img.height()), (32, 16));
        (img.get(4, 4).unwrap(), img.get(28, 4).unwrap())
    }

    #[test]
    fn color_jpegs_match_the_luminance_other_decoders_give() {
        let limits = DecodeLimits::default();
        // Pillow reads both files as 81 and 255.
        for file in [CMYK_JPEG, RGB_JPEG] {
            let (dark, white) = halves(&decode_jpeg(file, &limits).unwrap());
            assert!(dark.abs_diff(81) <= 2 && white >= 253, "{dark} {white}");
        }
        // The container's polarity wins over the Adobe marker.
        let (dark, white) = halves(&decode_jpeg_with(RGB_JPEG, Some(true), &limits).unwrap());
        assert!(dark.abs_diff(174) <= 2 && white <= 2, "{dark} {white}");
        let (_, white) = halves(&decode_jpeg_with(CMYK_JPEG, Some(false), &limits).unwrap());
        assert!(white <= 2, "{white}");
    }

    #[test]
    fn damaged_jpegs_never_panic() {
        let limits = DecodeLimits::default();
        // Found by fuzzing: fails an assertion in the JPEG crate in debug builds.
        let _ = decode_jpeg(include_bytes!("../tests/data/damaged_huffman.jpg"), &limits);
        for file in [CMYK_JPEG, RGB_JPEG] {
            for i in 0..file.len() {
                let _ = decode_jpeg(&file[..i], &limits);
                let mut damaged = file.to_vec();
                damaged[i] ^= 0x55;
                let _ = decode_jpeg(&damaged, &limits);
            }
        }
    }

    #[test]
    fn ycck_jpegs_use_the_complement_of_their_luma() {
        // The Adobe transform byte (0 = CMYK, 2 = YCCK) follows "Adobe" and six bytes.
        let mut file = CMYK_JPEG.to_vec();
        let adobe = file.windows(5).position(|w| w == b"Adobe").unwrap();
        file[adobe + 11] = 2;
        // Stored samples are (200, 30, 30, 255) and (255, 255, 255, 255), read as Y, Cb, Cr, K.
        let (left, right) = halves(&decode_jpeg(&file, &DecodeLimits::default()).unwrap());
        assert!(left.abs_diff(55) <= 2 && right <= 2, "{left} {right}");
    }

    #[test]
    fn adobe_marker_search_stops_at_the_scan_and_survives_truncation() {
        assert!(has_adobe_marker(CMYK_JPEG));
        assert!(!has_adobe_marker(&sample_1x1_jpeg()));
        for end in 0..CMYK_JPEG.len() {
            let _ = has_adobe_marker(&CMYK_JPEG[..end]);
        }
        let after_scan = b"\xFF\xD8\xFF\xDA\x00\x02\xFF\xEE\x00\x0EAdobe";
        assert!(!has_adobe_marker(after_scan));
    }

    /// Pack a string of `0`, `1` and spaces into bytes, padding with zeros.
    fn bits(text: &str) -> Vec<u8> {
        let digits: Vec<u8> = text
            .bytes()
            .filter(|b| *b != b' ')
            .map(|b| b - b'0')
            .collect();
        digits
            .chunks(8)
            .map(|byte| (0..8).fold(0, |acc, i| (acc << 1) | byte.get(i).copied().unwrap_or(0)))
            .collect()
    }

    #[test]
    fn group_3_rows_decode_with_and_without_end_of_line_codes() {
        // Eight pixels: 2 white, 3 black, 3 white; then all black (0 white first).
        const ROW_A: &str = "0111 10 1000";
        const ROW_B: &str = "00110101 000101";
        const EOL: &str = "000000000001";
        let expected = [
            [255, 255, 0, 0, 0, 255, 255, 255],
            [0; 8],
            [255, 255, 0, 0, 0, 255, 255, 255],
        ]
        .concat();
        let streams = [
            // PDF default: no end-of-line codes at all.
            format!("{ROW_A}{ROW_B}{ROW_A}"),
            // Codes before each row, no end-of-data marker: the last row counts.
            format!("{EOL}{ROW_A}{EOL}{ROW_B}{EOL}{ROW_A}"),
            // Fill bits before a code, and the six-code end-of-data marker.
            format!("{EOL}{ROW_A}0000{EOL}{ROW_B}{EOL}{ROW_A}{}", EOL.repeat(6)),
        ];
        let limits = DecodeLimits::default();
        for stream in &streams {
            let img = decode_ccitt_fax(&bits(stream), 8, 3, 0, false, &limits).unwrap();
            assert_eq!(img.as_slice(), expected, "{stream}");
        }
        // Rows after the end-of-data marker or the end of the data are white.
        let img = decode_ccitt_fax(&bits(&streams[2]), 8, 5, 0, false, &limits).unwrap();
        assert_eq!(img.as_slice()[24..], [255; 16]);
    }

    #[test]
    fn group_3_resumes_after_a_damaged_row() {
        // "0000 0001 1" is no white code; the next end-of-line code starts a good row.
        let stream = "000000000001 000000011111 000000000001 0111 10 1000";
        let limits = DecodeLimits::default();
        let img = decode_ccitt_fax(&bits(stream), 8, 2, 0, false, &limits).unwrap();
        assert_eq!(img.as_slice()[8..], [255, 255, 0, 0, 0, 255, 255, 255]);
        assert!(decode_ccitt_fax(&[0], 8, 2, 0, false, &limits).is_err());
    }
}
