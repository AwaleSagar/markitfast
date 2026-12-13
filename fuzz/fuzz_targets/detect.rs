#![no_main]
//! Probe magic, character encoding and container detection with no hints.
use libfuzzer_sys::fuzz_target;
use markitfast_core::{StreamInfo, detect, detect_guesses};

fuzz_target!(|data: &[u8]| {
    let info = StreamInfo::default();
    let guesses = detect_guesses(data, &info);
    assert_eq!(guesses.first(), Some(&detect(data, &info)));
    assert!(guesses.len() <= 2);
});
