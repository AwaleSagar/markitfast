#![no_main]
//! Run the whole OCR engine on arbitrary small pages.
use libfuzzer_sys::fuzz_target;
use markitfast_ocr::engine::{Engine, Options};
use markitfast_ocr::raster::Gray;
use std::sync::OnceLock;

static ENGINE: OnceLock<Engine> = OnceLock::new();

fuzz_target!(|input: &[u8]| {
    let Some((&[w, h], pattern)) = input.split_first_chunk::<2>() else {
        return;
    };
    if pattern.is_empty() {
        return;
    }
    // Repeat the input over a page of up to 510 x 510 pixels.
    let (width, height) = (usize::from(w) * 2, usize::from(h) * 2);
    let pixels = pattern.iter().copied().cycle().take(width * height).collect();
    let Ok(page) = Gray::new(width, height, pixels) else {
        return;
    };
    let engine = ENGINE.get_or_init(|| {
        Engine::new(Options {
            threads: Some(1),
            ..Options::default()
        })
        .expect("valid options")
    });
    engine.recognize_gray(&page, None).expect("every valid page is readable");
});
