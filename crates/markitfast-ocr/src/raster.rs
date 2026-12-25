//! Pure-Rust 8-bit grayscale raster operations matching OpenCV 4.x.
//!
//! Provides the [`Gray`] image type and exact ports of the OpenCV primitives
//! used by Indra Tiny (`INTER_AREA` and `INTER_LINEAR` resizing, affine
//! rotation, 4- and 8-connected components with stats, morphological dilation,
//! erosion and opening, Otsu inverse thresholding, and summed-area integral
//! images).

use crate::error::{Error, Result};

/// Default maximum permitted width or height for a [`Gray`] image.
pub const MAX_IMAGE_DIM: usize = 32_768;

/// Default maximum permitted total pixel count (`width * height`) for a [`Gray`] image.
pub const MAX_IMAGE_PIXELS: usize = 128 * 1024 * 1024;

/// Fixed-point coefficient bits used by OpenCV's `INTER_LINEAR` resize (`1 << 11 = 2048`).
const INTER_RESIZE_COEF_BITS: u32 = 11;
const INTER_RESIZE_COEF_SCALE: i32 = 1 << INTER_RESIZE_COEF_BITS;

/// Fixed-point bits used by OpenCV's `warpAffine` coordinate quantization.
const WARP_AB_BITS: u32 = 10;
const WARP_AB_SCALE: f64 = (1_u32 << WARP_AB_BITS) as f64;
const WARP_INTER_BITS: u32 = 5;
const WARP_INTER_TAB_SIZE: i32 = 1 << WARP_INTER_BITS;
const WARP_INTER_MASK: i32 = WARP_INTER_TAB_SIZE - 1;
const WARP_ROUND_DELTA: i32 = 1 << (WARP_AB_BITS - WARP_INTER_BITS - 1);

/// Border handling mode for geometric transforms such as [`Gray::rotate`] and
/// [`Gray::warp_affine`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BorderMode {
    /// Clamp out-of-bounds coordinates to the nearest edge pixel (`cv2.BORDER_REPLICATE`).
    Replicate,
    /// Fill out-of-bounds pixels with a constant grayscale value (`cv2.BORDER_CONSTANT`).
    Constant(u8),
}

/// Pixel neighbourhood connectivity for [`Gray::connected_components`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Connectivity {
    /// 4-connectivity (up, down, left, right).
    Four,
    /// 8-connectivity (4-connected plus diagonals).
    Eight,
}

/// Bounding box and pixel area of a single connected component, matching OpenCV's
/// `CC_STAT_*` columns (`[left, top, width, height, area]`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ComponentStat {
    /// Leftmost x coordinate of the component's bounding box.
    pub left: usize,
    /// Topmost y coordinate of the component's bounding box.
    pub top: usize,
    /// Width of the component's bounding box in pixels.
    pub width: usize,
    /// Height of the component's bounding box in pixels.
    pub height: usize,
    /// Number of pixels belonging to the component.
    pub area: usize,
}

/// Output of [`Gray::connected_components`], matching `cv2.connectedComponentsWithStats`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConnectedComponents {
    /// Total number of labels including label `0` (background).
    pub num_labels: usize,
    /// Image width in pixels.
    pub width: usize,
    /// Image height in pixels.
    pub height: usize,
    /// Row-major per-pixel label map (`height * width`), with `0` for background.
    pub labels: Vec<i32>,
    /// Per-label statistics indexed by label (`0..num_labels`).
    pub stats: Vec<ComponentStat>,
}

impl ConnectedComponents {
    /// Return the label at `(x, y)`, or `None` if out of bounds.
    pub fn label_at(&self, x: usize, y: usize) -> Option<i32> {
        if x >= self.width || y >= self.height {
            return None;
        }
        let idx = y.checked_mul(self.width)?.checked_add(x)?;
        self.labels.get(idx).copied()
    }
}

/// Summed-area table (integral image) matching `cv2.integral` (`int32`).
///
/// Dimensions are `(width + 1) x (height + 1)` with a leading row and column of
/// zeros so that the sum over `[x0, x1) x [y0, y1)` is
/// `at(x1, y1) - at(x1, y0) - at(x0, y1) + at(x0, y0)`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IntegralImage {
    /// Width of the integral table (`src.width() + 1`).
    pub width: usize,
    /// Height of the integral table (`src.height() + 1`).
    pub height: usize,
    /// Row-major `i32` cumulative sums (`height * width`).
    pub data: Vec<i32>,
}

impl IntegralImage {
    /// Return the integral value at `(x, y)` in `0..self.width` x `0..self.height`.
    pub fn get(&self, x: usize, y: usize) -> Option<i32> {
        if x >= self.width || y >= self.height {
            return None;
        }
        let idx = y.checked_mul(self.width)?.checked_add(x)?;
        self.data.get(idx).copied()
    }

    /// Return the sum of source pixels in the rectangle `[x0, x1) x [y0, y1)`.
    ///
    /// Returns `0` if the rectangle is empty or out of bounds.
    pub fn sum_rect(&self, x0: usize, y0: usize, x1: usize, y1: usize) -> i32 {
        if x1 <= x0 || y1 <= y0 || x1 >= self.width || y1 >= self.height {
            return 0;
        }
        let a = self.get(x1, y1).unwrap_or(0);
        let b = self.get(x1, y0).unwrap_or(0);
        let c = self.get(x0, y1).unwrap_or(0);
        let d = self.get(x0, y0).unwrap_or(0);
        a.wrapping_sub(b).wrapping_sub(c).wrapping_add(d)
    }
}

/// Single-channel 8-bit grayscale image stored in row-major order.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Gray {
    width: usize,
    height: usize,
    data: Vec<u8>,
}

/// Validate image dimensions against [`MAX_IMAGE_DIM`] and [`MAX_IMAGE_PIXELS`],
/// returning the checked pixel count `width * height`.
pub fn check_dimensions(width: usize, height: usize) -> Result<usize> {
    if width == 0 || height == 0 {
        return Err(Error::InvalidInput(format!(
            "image dimensions must be non-zero, got {width}x{height}"
        )));
    }
    if width > MAX_IMAGE_DIM {
        return Err(Error::LimitExceeded {
            what: "image width",
            actual: width,
            limit: MAX_IMAGE_DIM,
        });
    }
    if height > MAX_IMAGE_DIM {
        return Err(Error::LimitExceeded {
            what: "image height",
            actual: height,
            limit: MAX_IMAGE_DIM,
        });
    }
    let pixels = width.checked_mul(height).ok_or(Error::LimitExceeded {
        what: "image pixels",
        actual: usize::MAX,
        limit: MAX_IMAGE_PIXELS,
    })?;
    if pixels > MAX_IMAGE_PIXELS {
        return Err(Error::LimitExceeded {
            what: "image pixels",
            actual: pixels,
            limit: MAX_IMAGE_PIXELS,
        });
    }
    Ok(pixels)
}

/// Compute OpenCV's 2x3 counter-clockwise rotation matrix `cv2.getRotationMatrix2D`.
///
/// Matches `cv2.getRotationMatrix2D((cx, cy), degrees, scale)`.
pub fn rotation_matrix_2d(cx: f64, cy: f64, degrees: f64, scale: f64) -> [[f64; 3]; 2] {
    let rad = degrees * (std::f64::consts::PI / 180.0);
    let alpha = scale * rad.cos();
    let beta = scale * rad.sin();
    [
        [alpha, beta, (1.0 - alpha) * cx - beta * cy],
        [-beta, alpha, beta * cx + (1.0 - alpha) * cy],
    ]
}

impl Gray {
    /// Construct a [`Gray`] image from an existing row-major pixel buffer.
    ///
    /// # Errors
    /// Returns [`Error::InvalidInput`] if either dimension is zero or
    /// `data.len() != width * height`, or [`Error::LimitExceeded`] if dimensions
    /// exceed [`MAX_IMAGE_DIM`] or [`MAX_IMAGE_PIXELS`].
    pub fn new(width: usize, height: usize, data: Vec<u8>) -> Result<Self> {
        let expected = check_dimensions(width, height)?;
        if data.len() != expected {
            return Err(Error::InvalidInput(format!(
                "grayscale buffer length {} does not match {width}x{height} ({expected})",
                data.len()
            )));
        }
        Ok(Self {
            width,
            height,
            data,
        })
    }

    /// Construct a [`Gray`] image filled with a constant `value`.
    ///
    /// # Errors
    /// Returns an error if dimensions are zero or exceed the configured limits.
    pub fn filled(width: usize, height: usize, value: u8) -> Result<Self> {
        let pixels = check_dimensions(width, height)?;
        Ok(Self {
            width,
            height,
            data: vec![value; pixels],
        })
    }

    /// Convert a packed 24-bit RGB buffer (`width * height * 3` bytes) to grayscale
    /// using OpenCV's 14-bit fixed-point luminance formula (`0.299 R + 0.587 G + 0.114 B`).
    ///
    /// # Errors
    /// Returns an error if dimensions are invalid or `rgb.len() != width * height * 3`.
    pub fn from_rgb(width: usize, height: usize, rgb: &[u8]) -> Result<Self> {
        let pixels = check_dimensions(width, height)?;
        let expected_bytes = pixels.checked_mul(3).ok_or(Error::LimitExceeded {
            what: "rgb bytes",
            actual: usize::MAX,
            limit: MAX_IMAGE_PIXELS,
        })?;
        if rgb.len() != expected_bytes {
            return Err(Error::InvalidInput(format!(
                "rgb buffer length {} does not match {width}x{height}x3 ({expected_bytes})",
                rgb.len()
            )));
        }
        let mut data = Vec::with_capacity(pixels);
        for &[r, g, b] in rgb.as_chunks::<3>().0 {
            let y = (u32::from(r) * 4899 + u32::from(g) * 9617 + u32::from(b) * 1868 + 8192) >> 14;
            #[expect(
                clippy::cast_possible_truncation,
                reason = "luminance weights sum to 16384, so y is in 0..=255"
            )]
            data.push(y as u8);
        }
        Ok(Self {
            width,
            height,
            data,
        })
    }

    /// Convert a packed 24-bit BGR buffer (`width * height * 3` bytes) to grayscale
    /// using OpenCV's luminance formula.
    ///
    /// # Errors
    /// Returns an error if dimensions are invalid or `bgr.len() != width * height * 3`.
    pub fn from_bgr(width: usize, height: usize, bgr: &[u8]) -> Result<Self> {
        let pixels = check_dimensions(width, height)?;
        let expected_bytes = pixels.checked_mul(3).ok_or(Error::LimitExceeded {
            what: "bgr bytes",
            actual: usize::MAX,
            limit: MAX_IMAGE_PIXELS,
        })?;
        if bgr.len() != expected_bytes {
            return Err(Error::InvalidInput(format!(
                "bgr buffer length {} does not match {width}x{height}x3 ({expected_bytes})",
                bgr.len()
            )));
        }
        let mut data = Vec::with_capacity(pixels);
        for &[b, g, r] in bgr.as_chunks::<3>().0 {
            let y = (u32::from(r) * 4899 + u32::from(g) * 9617 + u32::from(b) * 1868 + 8192) >> 14;
            #[expect(
                clippy::cast_possible_truncation,
                reason = "luminance weights sum to 16384, so y is in 0..=255"
            )]
            data.push(y as u8);
        }
        Ok(Self {
            width,
            height,
            data,
        })
    }

    /// Image width in pixels.
    pub fn width(&self) -> usize {
        self.width
    }

    /// Image height in pixels.
    pub fn height(&self) -> usize {
        self.height
    }

    /// Total number of pixels (`width * height`).
    pub fn len(&self) -> usize {
        self.data.len()
    }

    /// Whether the image contains zero pixels (always `false` for valid [`Gray`] values).
    pub fn is_empty(&self) -> bool {
        self.data.is_empty()
    }

    /// Borrow the underlying row-major pixel slice.
    pub fn as_slice(&self) -> &[u8] {
        &self.data
    }

    /// Mutably borrow the underlying row-major pixel slice.
    pub fn as_mut_slice(&mut self) -> &mut [u8] {
        &mut self.data
    }

    /// Consume the image and return the underlying row-major pixel buffer.
    pub fn into_vec(self) -> Vec<u8> {
        self.data
    }

    /// Read a pixel at `(x, y)`, returning `None` if out of bounds.
    pub fn get(&self, x: usize, y: usize) -> Option<u8> {
        if x >= self.width || y >= self.height {
            return None;
        }
        let idx = y.checked_mul(self.width)?.checked_add(x)?;
        self.data.get(idx).copied()
    }

    /// Borrow row `y` as a slice of length `width`, or `None` if `y >= height`.
    pub fn row(&self, y: usize) -> Option<&[u8]> {
        if y >= self.height {
            return None;
        }
        let start = y.checked_mul(self.width)?;
        let end = start.checked_add(self.width)?;
        self.data.get(start..end)
    }

    /// Mutably borrow row `y` as a slice of length `width`, or `None` if `y >= height`.
    pub fn row_mut(&mut self, y: usize) -> Option<&mut [u8]> {
        if y >= self.height {
            return None;
        }
        let start = y.checked_mul(self.width)?;
        let end = start.checked_add(self.width)?;
        self.data.get_mut(start..end)
    }

    /// Extract the sub-image `[x0, x1) x [y0, y1)`.
    ///
    /// # Errors
    /// Returns [`Error::InvalidInput`] if the region is empty or out of bounds.
    pub fn crop(&self, x0: usize, y0: usize, x1: usize, y1: usize) -> Result<Self> {
        if x0 >= x1 || y0 >= y1 || x1 > self.width || y1 > self.height {
            return Err(Error::InvalidInput(format!(
                "invalid crop region [{x0}..{x1}, {y0}..{y1}] for {}x{} image",
                self.width, self.height
            )));
        }
        let cw = x1 - x0;
        let ch = y1 - y0;
        let pixels = check_dimensions(cw, ch)?;
        let mut out = Vec::with_capacity(pixels);
        for y in y0..y1 {
            if let Some(row) = self.row(y)
                && let Some(slice) = row.get(x0..x1)
            {
                out.extend_from_slice(slice);
            }
        }
        Self::new(cw, ch, out)
    }

    /// Extract the signed region `[ix0, ix1) x [iy0, iy1)`, filling any out-of-bounds
    /// pixels with `fill`.
    ///
    /// # Errors
    /// Returns an error if `ix1 <= ix0`, `iy1 <= iy0`, or the output dimensions exceed limits.
    pub fn crop_padded(
        &self,
        ix0: isize,
        iy0: isize,
        ix1: isize,
        iy1: isize,
        fill: u8,
    ) -> Result<Self> {
        let cw = usize::try_from(ix1.saturating_sub(ix0)).map_err(|_| {
            Error::InvalidInput(format!("invalid padded crop x range [{ix0}..{ix1}]"))
        })?;
        let ch = usize::try_from(iy1.saturating_sub(iy0)).map_err(|_| {
            Error::InvalidInput(format!("invalid padded crop y range [{iy0}..{iy1}]"))
        })?;
        let mut out = Self::filled(cw, ch, fill)?;

        let w_isize = isize::try_from(self.width).unwrap_or(isize::MAX);
        let h_isize = isize::try_from(self.height).unwrap_or(isize::MAX);
        let sx0 = ix0.max(0);
        let sy0 = iy0.max(0);
        let sx1 = ix1.min(w_isize);
        let sy1 = iy1.min(h_isize);

        if sx1 > sx0 && sy1 > sy0 {
            let src_x0 = usize::try_from(sx0).unwrap_or(0);
            let src_x1 = usize::try_from(sx1).unwrap_or(0);
            let dst_x0 = usize::try_from(sx0 - ix0).unwrap_or(0);
            let copy_w = src_x1 - src_x0;

            for sy in sy0..sy1 {
                let src_y = usize::try_from(sy).unwrap_or(0);
                let dst_y = usize::try_from(sy - iy0).unwrap_or(0);
                if let Some(src_row) = self.row(src_y)
                    && let Some(src_slice) = src_row.get(src_x0..src_x1)
                    && let Some(dst_row) = out.row_mut(dst_y)
                    && let Some(dst_slice) = dst_row.get_mut(dst_x0..dst_x0 + copy_w)
                {
                    dst_slice.copy_from_slice(src_slice);
                }
            }
        }
        Ok(out)
    }

    /// Pad the image on all four sides with `fill`.
    ///
    /// # Errors
    /// Returns an error if the padded dimensions overflow or exceed limits.
    pub fn pad(
        &self,
        top: usize,
        bottom: usize,
        left: usize,
        right: usize,
        fill: u8,
    ) -> Result<Self> {
        let new_w = self
            .width
            .checked_add(left)
            .and_then(|v| v.checked_add(right))
            .ok_or(Error::LimitExceeded {
                what: "padded width",
                actual: usize::MAX,
                limit: MAX_IMAGE_DIM,
            })?;
        let new_h = self
            .height
            .checked_add(top)
            .and_then(|v| v.checked_add(bottom))
            .ok_or(Error::LimitExceeded {
                what: "padded height",
                actual: usize::MAX,
                limit: MAX_IMAGE_DIM,
            })?;
        let mut out = Self::filled(new_w, new_h, fill)?;
        for y in 0..self.height {
            if let Some(src_row) = self.row(y)
                && let Some(dst_row) = out.row_mut(y + top)
                && let Some(dst_slice) = dst_row.get_mut(left..left + self.width)
            {
                dst_slice.copy_from_slice(src_row);
            }
        }
        Ok(out)
    }

    /// Rotate the image by `90 * (k % 4)` degrees counter-clockwise, matching `numpy.rot90(img, k)`.
    ///
    /// # Errors
    /// Returns an error if allocating the rotated image fails dimension checks.
    pub fn rot90(&self, k: u8) -> Result<Self> {
        let turns = k % 4;
        if turns == 0 {
            return Ok(self.clone());
        }
        let (out_w, out_h) = match turns {
            1 | 3 => (self.height, self.width),
            _ => (self.width, self.height),
        };
        let mut out = Self::filled(out_w, out_h, 0)?;
        match turns {
            1 => {
                // out[r, c] = src[c, W - 1 - r]
                for r in 0..out_h {
                    let src_x = self.width - 1 - r;
                    if let Some(dst_row) = out.row_mut(r) {
                        for (c, dst_px) in dst_row.iter_mut().enumerate() {
                            if let Some(val) = self.get(src_x, c) {
                                *dst_px = val;
                            }
                        }
                    }
                }
            }
            2 => {
                // out[r, c] = src[H - 1 - r, W - 1 - c]
                for r in 0..out_h {
                    if let Some(src_row) = self.row(self.height - 1 - r)
                        && let Some(dst_row) = out.row_mut(r)
                    {
                        for (dst_px, &src_px) in dst_row.iter_mut().zip(src_row.iter().rev()) {
                            *dst_px = src_px;
                        }
                    }
                }
            }
            3 => {
                // out[r, c] = src[H - 1 - c, r]
                for r in 0..out_h {
                    if let Some(dst_row) = out.row_mut(r) {
                        for (c, dst_px) in dst_row.iter_mut().enumerate() {
                            if let Some(val) = self.get(r, self.height - 1 - c) {
                                *dst_px = val;
                            }
                        }
                    }
                }
            }
            _ => {}
        }
        Ok(out)
    }

    /// Resize the image using bilinear interpolation, matching `cv2.resize(..., INTER_LINEAR)`.
    ///
    /// # Errors
    /// Returns an error if `dst_w` or `dst_h` is zero or exceeds image limits.
    pub fn resize_linear(&self, dst_w: usize, dst_h: usize) -> Result<Self> {
        let pixels = check_dimensions(dst_w, dst_h)?;
        if dst_w == self.width && dst_h == self.height {
            return Ok(self.clone());
        }

        let inv_scale_x = self.width as f64 / dst_w as f64;
        let inv_scale_y = self.height as f64 / dst_h as f64;

        let x_tabs = build_linear_tab(self.width, dst_w, inv_scale_x);
        let y_tabs = build_linear_tab(self.height, dst_h, inv_scale_y);

        // Two-row horizontal accumulator cache (shifted right by 4 like OpenCV's HResizeLinear/VResizeLinear).
        let mut row0_buf = vec![0_i32; dst_w];
        let mut row1_buf = vec![0_i32; dst_w];
        let mut cached_y0: Option<usize> = None;
        let mut cached_y1: Option<usize> = None;

        let mut out = vec![0_u8; pixels];
        for (dy, &(sy0, sy1, wy0, wy1)) in y_tabs.iter().enumerate() {
            if cached_y0 != Some(sy0) {
                if cached_y1 == Some(sy0) {
                    std::mem::swap(&mut row0_buf, &mut row1_buf);
                    cached_y0 = Some(sy0);
                    cached_y1 = None;
                } else {
                    h_resize_linear_row(self.row(sy0).unwrap_or(&[]), &x_tabs, &mut row0_buf);
                    cached_y0 = Some(sy0);
                }
            }
            if sy1 != sy0 && cached_y1 != Some(sy1) {
                h_resize_linear_row(self.row(sy1).unwrap_or(&[]), &x_tabs, &mut row1_buf);
                cached_y1 = Some(sy1);
            }

            let src_r0 = &row0_buf;
            let src_r1 = if sy1 == sy0 { &row0_buf } else { &row1_buf };
            let wy0_i32 = i32::from(wy0);
            let wy1_i32 = i32::from(wy1);
            let dst_start = dy * dst_w;
            if let Some(dst_row) = out.get_mut(dst_start..dst_start + dst_w) {
                for ((dst_px, &r0), &r1) in dst_row.iter_mut().zip(src_r0.iter()).zip(src_r1.iter())
                {
                    let v = (((r0 >> 4) * wy0_i32 + (r1 >> 4) * wy1_i32) + (1 << 17)) >> 18;
                    *dst_px = v.clamp(0, 255) as u8;
                }
            }
        }

        Ok(Self {
            width: dst_w,
            height: dst_h,
            data: out,
        })
    }

    /// Resize the image using pixel-area relation, matching `cv2.resize(..., INTER_AREA)`.
    ///
    /// # Errors
    /// Returns an error if `dst_w` or `dst_h` is zero or exceeds image limits.
    pub fn resize_area(&self, dst_w: usize, dst_h: usize) -> Result<Self> {
        let pixels = check_dimensions(dst_w, dst_h)?;
        if dst_w == self.width && dst_h == self.height {
            return Ok(self.clone());
        }

        // Case 1: exact integer downscale in both dimensions (OpenCV's resizeAreaFast).
        if self.width.is_multiple_of(dst_w) && self.height.is_multiple_of(dst_h) {
            let scale_x = self.width / dst_w;
            let scale_y = self.height / dst_h;
            let area = u32::try_from(scale_x * scale_y).unwrap_or(1);
            let half = area / 2;
            let mut out = vec![0_u8; pixels];
            for dy in 0..dst_h {
                let sy0 = dy * scale_y;
                let dst_start = dy * dst_w;
                if let Some(dst_row) = out.get_mut(dst_start..dst_start + dst_w) {
                    for (dx, dst_px) in dst_row.iter_mut().enumerate() {
                        let sx0 = dx * scale_x;
                        let mut sum = 0_u32;
                        for ky in 0..scale_y {
                            if let Some(row) = self.row(sy0 + ky)
                                && let Some(slice) = row.get(sx0..sx0 + scale_x)
                            {
                                for &v in slice {
                                    sum += u32::from(v);
                                }
                            }
                        }
                        #[expect(
                            clippy::cast_possible_truncation,
                            reason = "average of u8 values is in 0..=255"
                        )]
                        {
                            *dst_px = ((sum + half) / area) as u8;
                        }
                    }
                }
            }
            return Ok(Self {
                width: dst_w,
                height: dst_h,
                data: out,
            });
        }

        // Case 2: upscaling in both dimensions (OpenCV's INTER_AREA upscale path).
        if dst_w >= self.width && dst_h >= self.height {
            return self.resize_area_upscale(dst_w, dst_h);
        }

        // Case 3: general area resampling (OpenCV's computeResizeAreaTab + resizeArea_).
        let scale_x = self.width as f64 / dst_w as f64;
        let scale_y = self.height as f64 / dst_h as f64;
        let x_tab = build_area_tab(self.width, dst_w, scale_x);
        let y_tab = build_area_tab(self.height, dst_h, scale_y);

        let mut buf = vec![0.0_f32; dst_w];
        let mut sum = vec![0.0_f32; dst_w];
        let mut out = vec![0_u8; pixels];

        let mut tab_idx = 0_usize;
        while tab_idx < y_tab.len() {
            let dy = y_tab.get(tab_idx).map_or(0, |t| t.di);
            sum.fill(0.0);

            while let Some(yt) = y_tab.get(tab_idx) {
                if yt.di != dy {
                    break;
                }
                buf.fill(0.0);
                if let Some(src_row) = self.row(yt.si) {
                    for xt in &x_tab {
                        if let Some(&px) = src_row.get(xt.si)
                            && let Some(acc) = buf.get_mut(xt.di)
                        {
                            *acc += f32::from(px) * xt.alpha;
                        }
                    }
                }
                let beta = yt.alpha;
                for (s_acc, &b_val) in sum.iter_mut().zip(buf.iter()) {
                    *s_acc += b_val * beta;
                }
                tab_idx += 1;
            }

            let dst_start = dy * dst_w;
            if let Some(dst_row) = out.get_mut(dst_start..dst_start + dst_w) {
                for (dst_px, &val) in dst_row.iter_mut().zip(sum.iter()) {
                    *dst_px = round_f32_to_u8(val);
                }
            }
        }

        Ok(Self {
            width: dst_w,
            height: dst_h,
            data: out,
        })
    }

    /// OpenCV's `INTER_AREA` upscale path (`dst_w >= src_w && dst_h >= src_h`).
    fn resize_area_upscale(&self, dst_w: usize, dst_h: usize) -> Result<Self> {
        let pixels = check_dimensions(dst_w, dst_h)?;
        let inv_scale_x = self.width as f64 / dst_w as f64;
        let inv_scale_y = self.height as f64 / dst_h as f64;

        let x_tabs = build_area_upscale_tab(self.width, dst_w, inv_scale_x);
        let y_tabs = build_area_upscale_tab(self.height, dst_h, inv_scale_y);

        let mut row0_buf = vec![0_i32; dst_w];
        let mut row1_buf = vec![0_i32; dst_w];
        let mut cached_y0: Option<usize> = None;
        let mut cached_y1: Option<usize> = None;

        let mut out = vec![0_u8; pixels];
        for (dy, &(sy0, sy1, wy0, wy1)) in y_tabs.iter().enumerate() {
            if cached_y0 != Some(sy0) {
                h_resize_linear_row(self.row(sy0).unwrap_or(&[]), &x_tabs, &mut row0_buf);
                cached_y0 = Some(sy0);
            }
            if sy1 != sy0 && cached_y1 != Some(sy1) {
                h_resize_linear_row(self.row(sy1).unwrap_or(&[]), &x_tabs, &mut row1_buf);
                cached_y1 = Some(sy1);
            }
            let src_r0 = &row0_buf;
            let src_r1 = if sy1 == sy0 { &row0_buf } else { &row1_buf };
            let wy0_i32 = i32::from(wy0);
            let wy1_i32 = i32::from(wy1);
            let dst_start = dy * dst_w;
            if let Some(dst_row) = out.get_mut(dst_start..dst_start + dst_w) {
                for ((dst_px, &r0), &r1) in dst_row.iter_mut().zip(src_r0.iter()).zip(src_r1.iter())
                {
                    let v = (((r0 >> 4) * wy0_i32 + (r1 >> 4) * wy1_i32) + (1 << 17)) >> 18;
                    *dst_px = v.clamp(0, 255) as u8;
                }
            }
        }
        Ok(Self {
            width: dst_w,
            height: dst_h,
            data: out,
        })
    }

    /// Rotate the image counter-clockwise by `degrees` around its center
    /// `(width / 2.0, height / 2.0)`, preserving dimensions.
    ///
    /// Matches `cv2.getRotationMatrix2D((w / 2.0, h / 2.0), degrees, 1.0)` followed by
    /// `cv2.warpAffine(..., flags=cv2.INTER_LINEAR, borderMode=border)`.
    ///
    /// # Errors
    /// Returns an error if the output image exceeds size limits.
    pub fn rotate(&self, degrees: f64, border: BorderMode) -> Result<Self> {
        let mat = rotation_matrix_2d(
            self.width as f64 / 2.0,
            self.height as f64 / 2.0,
            degrees,
            1.0,
        );
        self.warp_affine(mat, self.width, self.height, border)
    }

    /// Apply a 2x3 forward affine transformation `matrix` using bilinear interpolation,
    /// matching `cv2.warpAffine(..., flags=cv2.INTER_LINEAR, borderMode=border)`.
    ///
    /// # Errors
    /// Returns an error if `dst_w` or `dst_h` is zero or exceeds image limits.
    pub fn warp_affine(
        &self,
        matrix: [[f64; 3]; 2],
        dst_w: usize,
        dst_h: usize,
        border: BorderMode,
    ) -> Result<Self> {
        let pixels = check_dimensions(dst_w, dst_h)?;

        // Invert the 2x3 affine matrix exactly as OpenCV's warpAffine does.
        let m00 = matrix[0][0];
        let m01 = matrix[0][1];
        let m02 = matrix[0][2];
        let m10 = matrix[1][0];
        let m11 = matrix[1][1];
        let m12 = matrix[1][2];

        let det = m00 * m11 - m01 * m10;
        let inv_det = if det != 0.0 { 1.0 / det } else { 0.0 };
        let a11 = m11 * inv_det;
        let a22 = m00 * inv_det;
        let a12 = -m01 * inv_det;
        let a21 = -m10 * inv_det;
        let b1 = -a11 * m02 - a12 * m12;
        let b2 = -a21 * m02 - a22 * m12;

        // Precompute per-x fixed-point deltas (OpenCV adelta / bdelta).
        let mut adelta = Vec::with_capacity(dst_w);
        let mut bdelta = Vec::with_capacity(dst_w);
        for x in 0..dst_w {
            adelta.push(cv_round_i32(a11 * x as f64 * WARP_AB_SCALE));
            bdelta.push(cv_round_i32(a21 * x as f64 * WARP_AB_SCALE));
        }

        let src_w_i32 = i32::try_from(self.width).unwrap_or(i32::MAX);
        let src_h_i32 = i32::try_from(self.height).unwrap_or(i32::MAX);
        let shift = WARP_AB_BITS - WARP_INTER_BITS;

        let mut out = vec![0_u8; pixels];
        for y in 0..dst_h {
            let x0_base = cv_round_i32((a12 * y as f64 + b1) * WARP_AB_SCALE) + WARP_ROUND_DELTA;
            let y0_base = cv_round_i32((a22 * y as f64 + b2) * WARP_AB_SCALE) + WARP_ROUND_DELTA;
            let dst_start = y * dst_w;

            if let Some(dst_row) = out.get_mut(dst_start..dst_start + dst_w) {
                for ((dst_px, &ad), &bd) in dst_row.iter_mut().zip(adelta.iter()).zip(bdelta.iter())
                {
                    let x_fixed = x0_base.wrapping_add(ad) >> shift;
                    let y_fixed = y0_base.wrapping_add(bd) >> shift;
                    let sx = x_fixed >> WARP_INTER_BITS;
                    let sy = y_fixed >> WARP_INTER_BITS;
                    let fx = x_fixed & WARP_INTER_MASK;
                    let fy = y_fixed & WARP_INTER_MASK;

                    // Inside the image, read each pair of neighbours with one lookup.
                    let inner = if sx >= 0 && sy >= 0 && sx + 1 < src_w_i32 && sy + 1 < src_h_i32 {
                        self.pixel_pairs(sx, sy)
                    } else {
                        None
                    };
                    let (p00, p01, p10, p11) = inner.unwrap_or_else(|| {
                        (
                            self.sample_border(sx, sy, src_w_i32, src_h_i32, border),
                            self.sample_border(sx + 1, sy, src_w_i32, src_h_i32, border),
                            self.sample_border(sx, sy + 1, src_w_i32, src_h_i32, border),
                            self.sample_border(sx + 1, sy + 1, src_w_i32, src_h_i32, border),
                        )
                    });

                    // Exact 15-bit bilinear weight matching OpenCV's bilinearTab.
                    let w00 = (WARP_INTER_TAB_SIZE - fx) * (WARP_INTER_TAB_SIZE - fy);
                    let w01 = fx * (WARP_INTER_TAB_SIZE - fy);
                    let w10 = (WARP_INTER_TAB_SIZE - fx) * fy;
                    let w11 = fx * fy;
                    let sum = i32::from(p00) * w00
                        + i32::from(p01) * w01
                        + i32::from(p10) * w10
                        + i32::from(p11) * w11;
                    // OpenCV uses 15-bit weights (32*32 = 1024, shifted by 10 with +512 rounding).
                    let val = (sum + 512) >> 10;
                    *dst_px = val.clamp(0, 255) as u8;
                }
            }
        }

        Ok(Self {
            width: dst_w,
            height: dst_h,
            data: out,
        })
    }

    /// The 2x2 pixels whose top-left corner is `(sx, sy)`, row by row.
    #[inline]
    fn pixel_pairs(&self, sx: i32, sy: i32) -> Option<(u8, u8, u8, u8)> {
        let start = usize::try_from(sy).ok()? * self.width + usize::try_from(sx).ok()?;
        let &[p00, p01] = self.data.get(start..)?.first_chunk::<2>()?;
        let &[p10, p11] = self.data.get(start + self.width..)?.first_chunk::<2>()?;
        Some((p00, p01, p10, p11))
    }

    /// Sample a pixel at signed coordinates `(sx, sy)` according to `border`.
    #[inline]
    fn sample_border(&self, sx: i32, sy: i32, src_w: i32, src_h: i32, border: BorderMode) -> u8 {
        match border {
            BorderMode::Replicate => {
                let cx = usize::try_from(sx.clamp(0, src_w - 1)).unwrap_or(0);
                let cy = usize::try_from(sy.clamp(0, src_h - 1)).unwrap_or(0);
                self.get(cx, cy).unwrap_or(0)
            }
            BorderMode::Constant(val) => {
                if sx < 0 || sy < 0 || sx >= src_w || sy >= src_h {
                    val
                } else {
                    let cx = usize::try_from(sx).unwrap_or(0);
                    let cy = usize::try_from(sy).unwrap_or(0);
                    self.get(cx, cy).unwrap_or(val)
                }
            }
        }
    }

    /// Label connected components of non-zero pixels and compute per-component
    /// bounding boxes and areas, matching `cv2.connectedComponentsWithStats`.
    ///
    /// # Errors
    /// Returns an error if the image exceeds `i32::MAX` pixels.
    pub fn connected_components(&self, connectivity: Connectivity) -> Result<ConnectedComponents> {
        let pixels = self.data.len();
        if i32::try_from(pixels).is_err() {
            return Err(Error::LimitExceeded {
                what: "connected components pixels",
                actual: pixels,
                limit: usize::try_from(i32::MAX).unwrap_or(usize::MAX),
            });
        }

        let w = self.width;
        let h = self.height;
        let mut labels = vec![0_u32; pixels];
        // Disjoint-set forest: parent[0] = 0 (background).
        let mut parent: Vec<u32> = vec![0];

        let eight = matches!(connectivity, Connectivity::Eight);

        for y in 0..h {
            let row_off = y * w;
            for x in 0..w {
                let idx = row_off + x;
                let px = self.data.get(idx).copied().unwrap_or(0);
                if px == 0 {
                    continue;
                }

                let mut best = 0_u32;
                // Left
                if x > 0 {
                    let l = labels.get(idx - 1).copied().unwrap_or(0);
                    if l != 0 {
                        best = uf_merge(&mut parent, best, l);
                    }
                }
                // Up
                if y > 0 {
                    let up = idx - w;
                    let u = labels.get(up).copied().unwrap_or(0);
                    if u != 0 {
                        best = uf_merge(&mut parent, best, u);
                    }
                    if eight {
                        // Up-left
                        if x > 0 {
                            let ul = labels.get(up - 1).copied().unwrap_or(0);
                            if ul != 0 {
                                best = uf_merge(&mut parent, best, ul);
                            }
                        }
                        // Up-right
                        if x + 1 < w {
                            let ur = labels.get(up + 1).copied().unwrap_or(0);
                            if ur != 0 {
                                best = uf_merge(&mut parent, best, ur);
                            }
                        }
                    }
                }

                if best == 0 {
                    #[expect(
                        clippy::cast_possible_truncation,
                        reason = "number of provisional labels cannot exceed pixels <= i32::MAX"
                    )]
                    let next_label = parent.len() as u32;
                    parent.push(next_label);
                    if let Some(slot) = labels.get_mut(idx) {
                        *slot = next_label;
                    }
                } else if let Some(slot) = labels.get_mut(idx) {
                    *slot = best;
                }
            }
        }

        // Flatten union-find and assign dense labels in raster-scan order of first appearance.
        let mut remap = vec![0_i32; parent.len()];
        let mut next_id = 1_i32;
        let mut final_labels = vec![0_i32; pixels];

        for (dst, &prov) in final_labels.iter_mut().zip(labels.iter()) {
            if prov == 0 {
                continue;
            }
            let root = uf_find(&mut parent, prov) as usize;
            let mapped = remap.get(root).copied().unwrap_or(0);
            let id = if mapped == 0 {
                let assigned = next_id;
                next_id += 1;
                if let Some(slot) = remap.get_mut(root) {
                    *slot = assigned;
                }
                assigned
            } else {
                mapped
            };
            *dst = id;
        }

        let num_labels = usize::try_from(next_id).unwrap_or(1);
        let mut min_x = vec![usize::MAX; num_labels];
        let mut min_y = vec![usize::MAX; num_labels];
        let mut max_x = vec![0_usize; num_labels];
        let mut max_y = vec![0_usize; num_labels];
        let mut area = vec![0_usize; num_labels];

        for y in 0..h {
            let row_off = y * w;
            for x in 0..w {
                let lbl = final_labels
                    .get(row_off + x)
                    .copied()
                    .and_then(|v| usize::try_from(v).ok())
                    .unwrap_or(0);
                if let Some(a) = area.get_mut(lbl) {
                    *a += 1;
                }
                if let Some(mx) = min_x.get_mut(lbl)
                    && x < *mx
                {
                    *mx = x;
                }
                if let Some(my) = min_y.get_mut(lbl)
                    && y < *my
                {
                    *my = y;
                }
                if let Some(mx) = max_x.get_mut(lbl)
                    && x > *mx
                {
                    *mx = x;
                }
                if let Some(my) = max_y.get_mut(lbl)
                    && y > *my
                {
                    *my = y;
                }
            }
        }

        let mut stats = Vec::with_capacity(num_labels);
        for i in 0..num_labels {
            let a = area.get(i).copied().unwrap_or(0);
            if a == 0 {
                stats.push(ComponentStat {
                    left: 0,
                    top: 0,
                    width: 0,
                    height: 0,
                    area: 0,
                });
            } else {
                let lx = min_x.get(i).copied().unwrap_or(0);
                let ty = min_y.get(i).copied().unwrap_or(0);
                let rx = max_x.get(i).copied().unwrap_or(0);
                let by = max_y.get(i).copied().unwrap_or(0);
                stats.push(ComponentStat {
                    left: lx,
                    top: ty,
                    width: rx - lx + 1,
                    height: by - ty + 1,
                    area: a,
                });
            }
        }

        Ok(ConnectedComponents {
            num_labels,
            width: w,
            height: h,
            labels: final_labels,
            stats,
        })
    }

    /// Dilate with a rectangular structuring element of size `kernel_w x kernel_h`,
    /// matching `cv2.dilate(src, cv2.getStructuringElement(cv2.MORPH_RECT, (kernel_w, kernel_h)))`.
    ///
    /// # Errors
    /// Returns [`Error::InvalidInput`] if `kernel_w == 0` or `kernel_h == 0`.
    pub fn dilate(&self, kernel_w: usize, kernel_h: usize) -> Result<Self> {
        self.morph_rect(kernel_w, kernel_h, true)
    }

    /// Erode with a rectangular structuring element of size `kernel_w x kernel_h`,
    /// matching `cv2.erode(src, cv2.getStructuringElement(cv2.MORPH_RECT, (kernel_w, kernel_h)))`.
    ///
    /// # Errors
    /// Returns [`Error::InvalidInput`] if `kernel_w == 0` or `kernel_h == 0`.
    pub fn erode(&self, kernel_w: usize, kernel_h: usize) -> Result<Self> {
        self.morph_rect(kernel_w, kernel_h, false)
    }

    /// Morphological opening (`erode` followed by `dilate`) with a rectangular structuring
    /// element, matching `cv2.morphologyEx(src, cv2.MORPH_OPEN, ...)`.
    ///
    /// # Errors
    /// Returns [`Error::InvalidInput`] if `kernel_w == 0` or `kernel_h == 0`.
    pub fn morph_open(&self, kernel_w: usize, kernel_h: usize) -> Result<Self> {
        self.erode(kernel_w, kernel_h)?.dilate(kernel_w, kernel_h)
    }

    /// Separable rectangular dilation (`is_max = true`) or erosion (`is_max = false`).
    fn morph_rect(&self, kernel_w: usize, kernel_h: usize, is_max: bool) -> Result<Self> {
        if kernel_w == 0 || kernel_h == 0 {
            return Err(Error::InvalidInput(format!(
                "morphological kernel dimensions must be non-zero, got {kernel_w}x{kernel_h}"
            )));
        }
        if kernel_w == 1 && kernel_h == 1 {
            return Ok(self.clone());
        }

        let w = self.width;
        let h = self.height;
        let anchor_x = kernel_w / 2;
        let right_x = kernel_w - 1 - anchor_x;
        let anchor_y = kernel_h / 2;
        let bottom_y = kernel_h - 1 - anchor_y;

        // Horizontal pass.
        let horiz = if kernel_w == 1 {
            self.data.clone()
        } else {
            let mut tmp = vec![0_u8; self.data.len()];
            for y in 0..h {
                let row_off = y * w;
                if let Some(src_row) = self.data.get(row_off..row_off + w)
                    && let Some(dst_row) = tmp.get_mut(row_off..row_off + w)
                {
                    for (x, dst_px) in dst_row.iter_mut().enumerate() {
                        let x0 = x.saturating_sub(anchor_x);
                        let x1 = (x + right_x).min(w - 1);
                        let mut acc = if is_max { 0_u8 } else { u8::MAX };
                        if let Some(window) = src_row.get(x0..=x1) {
                            for &v in window {
                                acc = if is_max { acc.max(v) } else { acc.min(v) };
                            }
                        }
                        *dst_px = acc;
                    }
                }
            }
            tmp
        };

        if kernel_h == 1 {
            return Ok(Self {
                width: w,
                height: h,
                data: horiz,
            });
        }

        // Vertical pass.
        let mut out = vec![0_u8; self.data.len()];
        for y in 0..h {
            let y0 = y.saturating_sub(anchor_y);
            let y1 = (y + bottom_y).min(h - 1);
            let dst_off = y * w;
            if let Some(dst_row) = out.get_mut(dst_off..dst_off + w) {
                dst_row.fill(if is_max { 0_u8 } else { u8::MAX });
                for sy in y0..=y1 {
                    let src_off = sy * w;
                    if let Some(src_row) = horiz.get(src_off..src_off + w) {
                        for (dst_px, &src_px) in dst_row.iter_mut().zip(src_row.iter()) {
                            *dst_px = if is_max {
                                (*dst_px).max(src_px)
                            } else {
                                (*dst_px).min(src_px)
                            };
                        }
                    }
                }
            }
        }

        Ok(Self {
            width: w,
            height: h,
            data: out,
        })
    }

    /// Compute Otsu's threshold and apply inverse binary thresholding, matching
    /// `cv2.threshold(src, 0, maxval, cv2.THRESH_BINARY_INV | cv2.THRESH_OTSU)`.
    ///
    /// Returns `(threshold, binary_image)` where pixels `<= threshold` become `maxval`
    /// and pixels `> threshold` become `0`.
    ///
    /// # Errors
    /// Returns an error if the image is invalid.
    pub fn otsu_threshold_inv(&self, maxval: u8) -> Result<(u8, Self)> {
        let mut hist = [0_u64; 256];
        for &px in &self.data {
            if let Some(bin) = hist.get_mut(usize::from(px)) {
                *bin += 1;
            }
        }

        let scale = 1.0_f64 / self.data.len() as f64;
        let mut mu = 0.0_f64;
        for (i, &count) in hist.iter().enumerate() {
            mu += (i as f64) * (count as f64);
        }
        mu *= scale;

        let mut mu1 = 0.0_f64;
        let mut q1 = 0.0_f64;
        let mut max_sigma = 0.0_f64;
        let mut best_thresh = 0_u8;
        let flt_eps = f64::from(f32::EPSILON);

        for (i, &count) in hist.iter().enumerate() {
            let p_i = (count as f64) * scale;
            mu1 *= q1;
            q1 += p_i;
            let q2 = 1.0 - q1;
            if q1.min(q2) < flt_eps || q1.max(q2) > 1.0 - flt_eps {
                continue;
            }
            mu1 = (mu1 + (i as f64) * p_i) / q1;
            let mu2 = (mu - q1 * mu1) / q2;
            let diff = mu1 - mu2;
            let sigma = q1 * q2 * diff * diff;
            if sigma > max_sigma {
                max_sigma = sigma;
                #[expect(
                    clippy::cast_possible_truncation,
                    reason = "histogram index i is in 0..256"
                )]
                {
                    best_thresh = i as u8;
                }
            }
        }

        let out_data: Vec<u8> = self
            .data
            .iter()
            .map(|&px| if px > best_thresh { 0 } else { maxval })
            .collect();

        Ok((
            best_thresh,
            Self {
                width: self.width,
                height: self.height,
                data: out_data,
            },
        ))
    }

    /// Compute the `i32` summed-area table (integral image), matching `cv2.integral`.
    ///
    /// # Errors
    /// Returns [`Error::LimitExceeded`] if the `(width + 1) x (height + 1)` table
    /// exceeds limits or if the cumulative sum overflows `i32`.
    pub fn integral(&self) -> Result<IntegralImage> {
        let out_w = self.width.checked_add(1).ok_or(Error::LimitExceeded {
            what: "integral width",
            actual: usize::MAX,
            limit: MAX_IMAGE_DIM + 1,
        })?;
        let out_h = self.height.checked_add(1).ok_or(Error::LimitExceeded {
            what: "integral height",
            actual: usize::MAX,
            limit: MAX_IMAGE_DIM + 1,
        })?;
        let total = out_w.checked_mul(out_h).ok_or(Error::LimitExceeded {
            what: "integral elements",
            actual: usize::MAX,
            limit: MAX_IMAGE_PIXELS,
        })?;

        let mut data = vec![0_i32; total];
        for y in 0..self.height {
            let mut row_sum = 0_i32;
            let prev_off = y * out_w;
            let curr_off = (y + 1) * out_w;
            if let Some(src_row) = self.row(y) {
                for (x, &px) in src_row.iter().enumerate() {
                    row_sum = row_sum
                        .checked_add(i32::from(px))
                        .ok_or(Error::LimitExceeded {
                            what: "integral sum",
                            actual: usize::MAX,
                            limit: usize::try_from(i32::MAX).unwrap_or(usize::MAX),
                        })?;
                    let above = data.get(prev_off + x + 1).copied().unwrap_or(0);
                    let val = above.checked_add(row_sum).ok_or(Error::LimitExceeded {
                        what: "integral sum",
                        actual: usize::MAX,
                        limit: usize::try_from(i32::MAX).unwrap_or(usize::MAX),
                    })?;
                    if let Some(slot) = data.get_mut(curr_off + x + 1) {
                        *slot = val;
                    }
                }
            }
        }

        Ok(IntegralImage {
            width: out_w,
            height: out_h,
            data,
        })
    }
}

/// Resize a row-major `f32` single-channel plane using bilinear interpolation,
/// matching `cv2.resize(float32_img, (dst_w, dst_h), interpolation=cv2.INTER_LINEAR)`.
///
/// # Errors
/// Returns an error if dimensions are invalid or `src.len() != src_w * src_h`.
pub fn resize_f32_linear(
    src: &[f32],
    src_w: usize,
    src_h: usize,
    dst_w: usize,
    dst_h: usize,
) -> Result<Vec<f32>> {
    let src_pixels = check_dimensions(src_w, src_h)?;
    if src.len() != src_pixels {
        return Err(Error::InvalidInput(format!(
            "f32 buffer length {} does not match {src_w}x{src_h} ({src_pixels})",
            src.len()
        )));
    }
    let dst_pixels = check_dimensions(dst_w, dst_h)?;
    if src_w == dst_w && src_h == dst_h {
        return Ok(src.to_vec());
    }

    let inv_scale_x = src_w as f64 / dst_w as f64;
    let inv_scale_y = src_h as f64 / dst_h as f64;

    let mut x_tab = Vec::with_capacity(dst_w);
    for dx in 0..dst_w {
        let fx = (dx as f64 + 0.5) * inv_scale_x - 0.5;
        let sx = fx.floor();
        let mut frac = fx - sx;
        #[expect(
            clippy::cast_possible_truncation,
            reason = "sx is bounded by src_w <= MAX_IMAGE_DIM"
        )]
        let mut sx_i = sx as isize;
        let max_sx = isize::try_from(src_w - 1).unwrap_or(0);
        if sx_i < 0 {
            frac = 0.0;
            sx_i = 0;
        } else if sx_i >= max_sx {
            frac = 0.0;
            sx_i = max_sx;
        }
        let x0 = usize::try_from(sx_i).unwrap_or(0);
        let x1 = (x0 + 1).min(src_w - 1);
        #[expect(
            clippy::cast_possible_truncation,
            reason = "interpolation fraction in [0, 1] fits f32"
        )]
        x_tab.push((x0, x1, frac as f32));
    }

    let mut out = vec![0.0_f32; dst_pixels];
    let max_sy = isize::try_from(src_h - 1).unwrap_or(0);
    for dy in 0..dst_h {
        let fy = (dy as f64 + 0.5) * inv_scale_y - 0.5;
        let sy = fy.floor();
        let mut frac_y = fy - sy;
        #[expect(
            clippy::cast_possible_truncation,
            reason = "sy is bounded by src_h <= MAX_IMAGE_DIM"
        )]
        let mut sy_i = sy as isize;
        if sy_i < 0 {
            frac_y = 0.0;
            sy_i = 0;
        } else if sy_i >= max_sy {
            frac_y = 0.0;
            sy_i = max_sy;
        }
        let y0 = usize::try_from(sy_i).unwrap_or(0);
        let y1 = (y0 + 1).min(src_h - 1);
        #[expect(
            clippy::cast_possible_truncation,
            reason = "interpolation fraction in [0, 1] fits f32"
        )]
        let wy1 = frac_y as f32;
        let wy0 = 1.0 - wy1;

        let row0 = src.get(y0 * src_w..(y0 + 1) * src_w).unwrap_or(&[]);
        let row1 = src.get(y1 * src_w..(y1 + 1) * src_w).unwrap_or(&[]);
        let dst_start = dy * dst_w;
        if let Some(dst_row) = out.get_mut(dst_start..dst_start + dst_w) {
            for (dst_px, &(x0, x1, wx1)) in dst_row.iter_mut().zip(x_tab.iter()) {
                let wx0 = 1.0 - wx1;
                let v00 = row0.get(x0).copied().unwrap_or(0.0);
                let v01 = row0.get(x1).copied().unwrap_or(0.0);
                let v10 = row1.get(x0).copied().unwrap_or(0.0);
                let v11 = row1.get(x1).copied().unwrap_or(0.0);
                let top = v00 * wx0 + v01 * wx1;
                let bot = v10 * wx0 + v11 * wx1;
                *dst_px = top * wy0 + bot * wy1;
            }
        }
    }

    Ok(out)
}

/// OpenCV `cvRound`: round to nearest integer with ties to even.
#[inline]
fn cv_round_i32(v: f64) -> i32 {
    #[expect(
        clippy::cast_possible_truncation,
        reason = "callers pass bounded image coordinates"
    )]
    {
        v.round_ties_even() as i32
    }
}

/// Round an `f32` value using round-to-nearest-even and clamp to `0..=255`.
#[inline]
fn round_f32_to_u8(v: f32) -> u8 {
    let r = v.round_ties_even().clamp(0.0, 255.0);
    #[expect(
        clippy::cast_possible_truncation,
        reason = "r is clamped to 0.0..=255.0 before casting to u8"
    )]
    {
        r as u8
    }
}

/// Build OpenCV's 11-bit fixed-point linear interpolation table `(s0, s1, w0, w1)`.
fn build_linear_tab(
    src_len: usize,
    dst_len: usize,
    inv_scale: f64,
) -> Vec<(usize, usize, i16, i16)> {
    let mut tab = Vec::with_capacity(dst_len);
    let max_s = isize::try_from(src_len - 1).unwrap_or(0);
    for d in 0..dst_len {
        let f = (d as f64 + 0.5) * inv_scale - 0.5;
        let s_floor = f.floor();
        let mut frac = f - s_floor;
        #[expect(
            clippy::cast_possible_truncation,
            reason = "s_floor is bounded by src_len <= MAX_IMAGE_DIM"
        )]
        let mut s = s_floor as isize;
        if s < 0 {
            frac = 0.0;
            s = 0;
        } else if s >= max_s {
            frac = 0.0;
            s = max_s;
        }
        let s0 = usize::try_from(s).unwrap_or(0);
        let s1 = (s0 + 1).min(src_len - 1);
        #[expect(
            clippy::cast_possible_truncation,
            reason = "fixed-point weights are in 0..=2048 and fit i16"
        )]
        let w0 = ((1.0 - frac) * INTER_RESIZE_COEF_SCALE as f64).round_ties_even() as i16;
        #[expect(
            clippy::cast_possible_truncation,
            reason = "fixed-point weights are in 0..=2048 and fit i16"
        )]
        let w1 = (frac * INTER_RESIZE_COEF_SCALE as f64).round_ties_even() as i16;
        tab.push((s0, s1, w0, w1));
    }
    tab
}

/// Build OpenCV's `INTER_AREA` upscale table `(s0, s1, w0, w1)`.
fn build_area_upscale_tab(
    src_len: usize,
    dst_len: usize,
    inv_scale: f64,
) -> Vec<(usize, usize, i16, i16)> {
    let mut tab = Vec::with_capacity(dst_len);
    let max_s = isize::try_from(src_len - 1).unwrap_or(0);
    for d in 0..dst_len {
        let s_floor = (d as f64 * inv_scale).floor();
        let mut frac = (d as f64 + 1.0) - (s_floor + 1.0) / inv_scale;
        frac = if frac <= 0.0 {
            0.0
        } else {
            frac - frac.floor()
        };
        #[expect(
            clippy::cast_possible_truncation,
            reason = "s_floor is bounded by src_len <= MAX_IMAGE_DIM"
        )]
        let mut s = s_floor as isize;
        if s < 0 {
            frac = 0.0;
            s = 0;
        } else if s >= max_s {
            frac = 0.0;
            s = max_s;
        }
        let s0 = usize::try_from(s).unwrap_or(0);
        let s1 = (s0 + 1).min(src_len - 1);
        #[expect(
            clippy::cast_possible_truncation,
            reason = "fixed-point weights are in 0..=2048 and fit i16"
        )]
        let w0 = ((1.0 - frac) * INTER_RESIZE_COEF_SCALE as f64).round_ties_even() as i16;
        #[expect(
            clippy::cast_possible_truncation,
            reason = "fixed-point weights are in 0..=2048 and fit i16"
        )]
        let w1 = (frac * INTER_RESIZE_COEF_SCALE as f64).round_ties_even() as i16;
        tab.push((s0, s1, w0, w1));
    }
    tab
}

/// Horizontal linear interpolation of one `u8` row into an `i32` accumulator row.
#[inline]
fn h_resize_linear_row(src_row: &[u8], x_tabs: &[(usize, usize, i16, i16)], dst: &mut [i32]) {
    for (out_slot, &(x0, x1, wx0, wx1)) in dst.iter_mut().zip(x_tabs.iter()) {
        let p0 = i32::from(src_row.get(x0).copied().unwrap_or(0));
        let p1 = i32::from(src_row.get(x1).copied().unwrap_or(0));
        *out_slot = p0 * i32::from(wx0) + p1 * i32::from(wx1);
    }
}

/// One entry in OpenCV's `DecimateAlpha` area-resampling table.
#[derive(Debug, Clone, Copy)]
struct AreaTap {
    si: usize,
    di: usize,
    alpha: f32,
}

/// Build OpenCV's `computeResizeAreaTab` table for one axis.
fn build_area_tab(src_len: usize, dst_len: usize, scale: f64) -> Vec<AreaTap> {
    let mut tab = Vec::with_capacity(src_len + dst_len * 2);
    for di in 0..dst_len {
        let fs1 = di as f64 * scale;
        let fs2 = fs1 + scale;
        let cell_width = scale.min(src_len as f64 - fs1);

        #[expect(
            clippy::cast_possible_truncation,
            reason = "coordinates are non-negative and bounded by src_len <= MAX_IMAGE_DIM"
        )]
        let mut s1 = fs1.ceil() as usize;
        #[expect(
            clippy::cast_possible_truncation,
            reason = "coordinates are non-negative and bounded by src_len <= MAX_IMAGE_DIM"
        )]
        let mut s2 = fs2.floor() as usize;
        s2 = s2.min(src_len - 1);
        s1 = s1.min(s2);

        if cell_width > 0.0 && (s1 as f64 - fs1) > 1e-3 && s1 > 0 {
            #[expect(
                clippy::cast_possible_truncation,
                reason = "area weight in [0, 1] fits f32"
            )]
            let alpha = ((s1 as f64 - fs1) / cell_width) as f32;
            tab.push(AreaTap {
                si: s1 - 1,
                di,
                alpha,
            });
        }
        for si in s1..s2 {
            #[expect(
                clippy::cast_possible_truncation,
                reason = "area weight in (0, 1] fits f32"
            )]
            let alpha = (1.0 / cell_width) as f32;
            tab.push(AreaTap { si, di, alpha });
        }
        if cell_width > 0.0 && (fs2 - s2 as f64) > 1e-3 {
            #[expect(
                clippy::cast_possible_truncation,
                reason = "area weight in [0, 1] fits f32"
            )]
            let alpha = ((fs2.min(src_len as f64) - s2 as f64) / cell_width) as f32;
            tab.push(AreaTap { si: s2, di, alpha });
        }
    }
    tab
}

/// Union-find `find` with path halving.
#[inline]
fn uf_find(parent: &mut [u32], mut x: u32) -> u32 {
    while let Some(&p) = parent.get(x as usize) {
        if p == x {
            return x;
        }
        let gp = parent.get(p as usize).copied().unwrap_or(p);
        if let Some(slot) = parent.get_mut(x as usize) {
            *slot = gp;
        }
        x = gp;
    }
    x
}

/// Union two labels (if `a == 0`, returns `find(b)`), returning the merged root.
#[inline]
fn uf_merge(parent: &mut [u32], a: u32, b: u32) -> u32 {
    let rb = uf_find(parent, b);
    if a == 0 {
        return rb;
    }
    let ra = uf_find(parent, a);
    if ra == rb {
        return ra;
    }
    let (lo, hi) = if ra < rb { (ra, rb) } else { (rb, ra) };
    if let Some(slot) = parent.get_mut(hi as usize) {
        *slot = lo;
    }
    lo
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn gray_dimension_validation() {
        assert!(Gray::new(0, 10, vec![]).is_err());
        assert!(Gray::new(10, 0, vec![]).is_err());
        assert!(Gray::new(4, 4, vec![0; 15]).is_err());
        assert!(Gray::filled(MAX_IMAGE_DIM + 1, 1, 0).is_err());
        assert!(Gray::filled(MAX_IMAGE_DIM, MAX_IMAGE_DIM, 0).is_err());
    }

    #[test]
    fn gray_from_rgb_luminance() {
        // Pure red, green, blue, white, black.
        let rgb = [
            255, 0, 0, // R -> 76
            0, 255, 0, // G -> 150
            0, 0, 255, // B -> 29
            255, 255, 255, // W -> 255
            0, 0, 0, // K -> 0
        ];
        let g = Gray::from_rgb(5, 1, &rgb).unwrap();
        assert_eq!(g.as_slice(), &[76, 150, 29, 255, 0]);
    }

    #[test]
    fn gray_crop_pad_and_rot90() {
        let g = Gray::new(3, 2, vec![1, 2, 3, 4, 5, 6]).unwrap();
        let cropped = g.crop(1, 0, 3, 2).unwrap();
        assert_eq!(cropped.width(), 2);
        assert_eq!(cropped.height(), 2);
        assert_eq!(cropped.as_slice(), &[2, 3, 5, 6]);

        let padded = cropped.pad(1, 0, 1, 0, 9).unwrap();
        assert_eq!(padded.width(), 3);
        assert_eq!(padded.height(), 3);
        assert_eq!(padded.as_slice(), &[9, 9, 9, 9, 2, 3, 9, 5, 6]);

        let cp = g.crop_padded(-1, 0, 2, 2, 7).unwrap();
        assert_eq!(cp.as_slice(), &[7, 1, 2, 7, 4, 5]);

        // np.rot90([[1,2,3],[4,5,6]], 1) == [[3,6],[2,5],[1,4]]
        let r1 = g.rot90(1).unwrap();
        assert_eq!((r1.width(), r1.height()), (2, 3));
        assert_eq!(r1.as_slice(), &[3, 6, 2, 5, 1, 4]);

        let r2 = g.rot90(2).unwrap();
        assert_eq!((r2.width(), r2.height()), (3, 2));
        assert_eq!(r2.as_slice(), &[6, 5, 4, 3, 2, 1]);

        let r3 = g.rot90(3).unwrap();
        assert_eq!((r3.width(), r3.height()), (2, 3));
        assert_eq!(r3.as_slice(), &[4, 1, 5, 2, 6, 3]);

        assert_eq!(r1.rot90(3).unwrap(), g);
    }

    #[test]
    fn connected_components_4_vs_8() {
        // Two pixels touching only diagonally.
        let g = Gray::new(3, 3, vec![1, 0, 0, 0, 1, 0, 0, 0, 0]).unwrap();
        let c4 = g.connected_components(Connectivity::Four).unwrap();
        assert_eq!(c4.num_labels, 3);
        assert_eq!(c4.stats[1].area, 1);
        assert_eq!(c4.stats[2].area, 1);

        let c8 = g.connected_components(Connectivity::Eight).unwrap();
        assert_eq!(c8.num_labels, 2);
        assert_eq!(
            c8.stats[1],
            ComponentStat {
                left: 0,
                top: 0,
                width: 2,
                height: 2,
                area: 2,
            }
        );
    }

    #[test]
    fn dilate_erode_open_basic() {
        let mut data = vec![0_u8; 25];
        data[12] = 1; // single center pixel in 5x5
        let g = Gray::new(5, 5, data).unwrap();
        let d = g.dilate(3, 3).unwrap();
        assert_eq!(d.as_slice().iter().filter(|&&v| v == 1).count(), 9);
        let e = d.erode(3, 3).unwrap();
        assert_eq!(e, g);
        let o = g.morph_open(3, 3).unwrap();
        assert!(o.as_slice().iter().all(|&v| v == 0));
    }

    #[test]
    fn otsu_and_integral_basic() {
        // Bimodal image: left half = 20, right half = 220.
        let mut data = Vec::with_capacity(40);
        for _ in 0..4 {
            data.extend_from_slice(&[20; 5]);
            data.extend_from_slice(&[220; 5]);
        }
        let g = Gray::new(10, 4, data).unwrap();
        let (t, bin) = g.otsu_threshold_inv(1).unwrap();
        assert!((20..220).contains(&t));
        assert_eq!(
            bin.as_slice()
                .iter()
                .map(|&v| usize::from(v))
                .sum::<usize>(),
            20
        );

        let ii = bin.integral().unwrap();
        assert_eq!((ii.width, ii.height), (11, 5));
        assert_eq!(ii.sum_rect(0, 0, 5, 4), 20);
        assert_eq!(ii.sum_rect(5, 0, 10, 4), 0);
        assert_eq!(ii.sum_rect(0, 0, 10, 4), 20);
    }

    #[test]
    fn resize_identity_and_f32_linear() {
        let g = Gray::new(4, 3, (0..12_u8).collect()).unwrap();
        assert_eq!(g.resize_area(4, 3).unwrap(), g);
        assert_eq!(g.resize_linear(4, 3).unwrap(), g);

        let src = vec![0.0_f32, 1.0, 0.0, 1.0];
        let up = resize_f32_linear(&src, 2, 2, 4, 4).unwrap();
        assert_eq!(up.len(), 16);
        assert!((up[0] - 0.0).abs() < 1e-6);
        assert!((up[3] - 1.0).abs() < 1e-6);
    }
}
