#![no_main]
//! Force parser selection even after a mutation destroys the signature.
use libfuzzer_sys::fuzz_target;
use markitfast_core::{ArchiveLimits, ConversionOptions, MarkItFast, PdfLimits, StreamInfo};
use std::time::Duration;

const FORMATS: &str = include_str!("../formats.txt");

fuzz_target!(|input: &[u8]| {
    let Some((&selector, data)) = input.split_first() else {
        return;
    };
    let mut formats = FORMATS.split_ascii_whitespace();
    let count = formats.clone().count().max(1);
    let Some(extension) = formats.nth(usize::from(selector) % count) else {
        return;
    };
    let options = ConversionOptions {
        max_input_bytes: 1 << 20,
        ..ConversionOptions::default()
    }
    .with_timeout(Duration::from_millis(250))
    .with_archive_limits(ArchiveLimits {
        max_member_bytes: 1 << 20,
        max_total_bytes: 4 << 20,
        max_entries: 128,
        max_depth: 4,
        ..ArchiveLimits::default()
    })
    .with_pdf_limits(PdfLimits {
        max_input_bytes: 1 << 20,
        max_chars_per_page: 10_000,
        max_total_chars: 50_000,
        max_output_chars: 100_000,
    });
    let md = MarkItFast::with_options(options);
    let _ = md.convert_bytes(data, &StreamInfo::with_extension(extension));
});
