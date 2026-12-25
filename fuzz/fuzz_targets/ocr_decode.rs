#![no_main]
//! Decode hostile page images: JPEG, CCITT fax and raw samples.
use libfuzzer_sys::fuzz_target;
use markitfast_ocr::decode::{
    DecodeLimits, decode_ccitt_fax, decode_jpeg_with, decode_raw_1bit, decode_raw_gray,
    decode_raw_rgb,
};

fuzz_target!(|input: &[u8]| {
    let Some((&[selector, w, h, flags], data)) = input.split_first_chunk::<4>() else {
        return;
    };
    let limits = DecodeLimits {
        max_dimension: 4096,
        max_pixels: 1 << 20,
        max_bytes: 1 << 20,
    };
    // Widths up to 2,040 pixels cover the usual 1,728-pixel fax line.
    let (width, height) = (usize::from(w) * 8, usize::from(h));
    let inverted = flags & 1 != 0;
    let decoded = match selector % 6 {
        0 => decode_jpeg_with(data, (flags & 2 != 0).then_some(inverted), &limits),
        1 => decode_ccitt_fax(data, width, height, 0, inverted, &limits),
        2 => decode_ccitt_fax(data, width, height, -1, inverted, &limits),
        3 => decode_raw_gray(data, width, height, inverted, &limits),
        4 => decode_raw_rgb(data, width, height, &limits),
        _ => decode_raw_1bit(data, width, height, inverted, &limits),
    };
    if let Ok(image) = decoded {
        assert_eq!(image.as_slice().len(), image.width() * image.height());
        assert!(image.as_slice().len() <= limits.max_pixels);
    }
});
