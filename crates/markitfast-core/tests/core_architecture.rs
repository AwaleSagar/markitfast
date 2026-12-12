//! Integration tests for Phase 2 core architecture: bounded I/O, limits,
//! archive safety, priority dispatch, recursive context, and normalization.

use std::io::{Cursor, Read, Write as _};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use markitfast_core::archive;
use markitfast_core::converters::decode_text;
use markitfast_core::{
    ConversionContext, ConversionOptions, Converter, DocumentConverterResult, Error, MarkItFast,
    PRIORITY_GENERIC_FILE_FORMAT, PRIORITY_SPECIFIC_FILE_FORMAT, Result, StreamInfo,
};
use zip::CompressionMethod;
use zip::write::SimpleFileOptions;

/// Infinite reader that counts how many bytes were pulled from it.
struct CountingRepeatReader {
    byte: u8,
    bytes_read: Arc<AtomicUsize>,
}

impl Read for CountingRepeatReader {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        buf.fill(self.byte);
        self.bytes_read.fetch_add(buf.len(), Ordering::Relaxed);
        Ok(buf.len())
    }
}

#[test]
fn convert_reader_enforces_limit_without_unbounded_read() {
    let opts = ConversionOptions {
        max_input_bytes: 1024,
        ..Default::default()
    };
    let md = MarkItFast::with_options(opts);
    let read_counter = Arc::new(AtomicUsize::new(0));
    let reader = CountingRepeatReader {
        byte: b'x',
        bytes_read: Arc::clone(&read_counter),
    };

    let err = md
        .convert_reader(reader, &StreamInfo::with_extension("txt"))
        .unwrap_err();
    assert!(matches!(err, Error::InputTooLarge { limit: 1024 }));
    assert!(err.is_resource_limit());
    // Must stop immediately after exceeding limit by 1 byte, never reading gigabytes.
    assert!(read_counter.load(Ordering::Relaxed) <= 1025);
}

#[test]
fn convert_reader_converts_csv_within_limit() {
    let md = MarkItFast::new();
    let res = md
        .convert_reader(
            Cursor::new(b"a,b\n1,2\n"),
            &StreamInfo::with_extension("csv"),
        )
        .unwrap();
    assert_eq!(res.markdown, "| a | b |\n| --- | --- |\n| 1 | 2 |\n");
}

#[test]
fn convert_file_rejects_oversized_file_before_reading() {
    let opts = ConversionOptions {
        max_input_bytes: 5,
        ..Default::default()
    };
    let md = MarkItFast::with_options(opts);
    let path = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../tests/fixtures/people.csv"
    );
    let err = md.convert_file(path).unwrap_err();
    assert!(matches!(err, Error::InputTooLarge { limit: 5 }));
}

#[test]
fn timeout_zero_aborts_immediately() {
    let opts = ConversionOptions::default().with_timeout(Duration::ZERO);
    let md = MarkItFast::with_options(opts);
    let err = md
        .convert_bytes(b"hello", &StreamInfo::with_extension("txt"))
        .unwrap_err();
    assert!(matches!(err, Error::Timeout { .. }));
    assert!(err.is_terminal());
}

struct BombSimConverter;

impl Converter for BombSimConverter {
    fn accepts(&self, info: &StreamInfo) -> bool {
        info.extension.as_deref() == Some(".txt")
    }

    fn convert(
        &self,
        _bytes: &[u8],
        _info: &StreamInfo,
        _options: &ConversionOptions,
    ) -> Result<DocumentConverterResult> {
        Err(Error::CompressionRatioExceeded {
            ratio: 500.0,
            limit: 100.0,
        })
    }
}

#[test]
fn terminal_resource_limit_never_falls_back_to_plain_text() {
    let mut md = MarkItFast::new();
    md.register(Box::new(BombSimConverter));
    let err = md
        .convert_bytes(b"plain text", &StreamInfo::with_extension("txt"))
        .unwrap_err();
    assert!(matches!(err, Error::CompressionRatioExceeded { .. }));
    assert!(err.is_archive_limit());
    assert!(err.is_terminal());
}

struct OverrideConverter(&'static str);

impl Converter for OverrideConverter {
    fn accepts(&self, info: &StreamInfo) -> bool {
        info.extension.as_deref() == Some(".txt")
    }

    fn convert(
        &self,
        _bytes: &[u8],
        _info: &StreamInfo,
        _options: &ConversionOptions,
    ) -> Result<DocumentConverterResult> {
        Ok(DocumentConverterResult::new(self.0))
    }
}

#[test]
fn priority_and_lifo_registration_order() {
    let mut md = MarkItFast::new();
    // Default priority (0.0) beats PlainTextConverter (10.0).
    md.register(Box::new(OverrideConverter("specific-first")));
    let res = md
        .convert_bytes(b"hi", &StreamInfo::with_extension("txt"))
        .unwrap();
    assert_eq!(res.markdown, "specific-first");

    // register_first_with_priority prepends at same priority (LIFO plugin override).
    md.register_first_with_priority(
        Box::new(OverrideConverter("plugin-override")),
        PRIORITY_SPECIFIC_FILE_FORMAT,
    );
    let res = md
        .convert_bytes(b"hi", &StreamInfo::with_extension("txt"))
        .unwrap();
    assert_eq!(res.markdown, "plugin-override");

    // Generic priority does not beat specific priority.
    md.register_first_with_priority(
        Box::new(OverrideConverter("generic")),
        PRIORITY_GENERIC_FILE_FORMAT,
    );
    let res = md
        .convert_bytes(b"hi", &StreamInfo::with_extension("txt"))
        .unwrap();
    assert_eq!(res.markdown, "plugin-override");
}

#[test]
fn global_normalization_cleans_crlf_trailing_spaces_and_extra_blank_lines() {
    let md = MarkItFast::new();
    let res = md
        .convert_bytes(
            b"Line 1   \r\n\r\n\r\n\r\nLine 2\t\r\n",
            &StreamInfo::with_extension("txt"),
        )
        .unwrap();
    assert_eq!(res.markdown, "Line 1\n\nLine 2\n");
}

struct MiniZipConverter;

impl Converter for MiniZipConverter {
    fn accepts(&self, info: &StreamInfo) -> bool {
        info.extension.as_deref() == Some(".zip")
    }

    fn priority(&self) -> f64 {
        PRIORITY_GENERIC_FILE_FORMAT
    }

    fn convert(
        &self,
        _bytes: &[u8],
        _info: &StreamInfo,
        _options: &ConversionOptions,
    ) -> Result<DocumentConverterResult> {
        unreachable!("dispatch calls convert_with_context")
    }

    fn convert_with_context(
        &self,
        bytes: &[u8],
        _info: &StreamInfo,
        ctx: &ConversionContext<'_>,
    ) -> Result<DocumentConverterResult> {
        let (mut arc, child_ctx) = archive::open_zip_archive(bytes, ctx)?;
        let mut out = String::new();
        for i in 0..arc.len() {
            let entry = arc.read_entry_by_index(i, &child_ctx)?;
            if entry.is_dir {
                continue;
            }
            let child_info = StreamInfo::from_path(std::path::Path::new(&entry.name));
            let sub = child_ctx.convert_nested(&entry.bytes, &child_info)?;
            out.push_str(&sub.markdown);
        }
        Ok(DocumentConverterResult::new(out))
    }
}

fn make_zip(entries: &[(&str, &[u8])]) -> std::result::Result<Vec<u8>, Box<dyn std::error::Error>> {
    let mut cursor = Cursor::new(Vec::new());
    {
        let mut w = zip::ZipWriter::new(&mut cursor);
        let opts = SimpleFileOptions::default().compression_method(CompressionMethod::Deflated);
        for (name, data) in entries {
            w.start_file(*name, opts)?;
            w.write_all(data)?;
        }
        w.finish()?;
    }
    Ok(cursor.into_inner())
}

#[test]
fn recursive_zip_shares_cumulative_budget_and_depth() {
    let inner = make_zip(&[("data.csv", b"k,v\n1,2\n")]).unwrap();
    let outer = make_zip(&[("inner.zip", &inner)]).unwrap();

    // Depth 2 allows outer (1) -> inner (2) -> csv.
    let opts = ConversionOptions {
        max_nesting_depth: 2,
        ..Default::default()
    };
    let mut md = MarkItFast::with_options(opts);
    md.register_first_with_priority(Box::new(MiniZipConverter), PRIORITY_SPECIFIC_FILE_FORMAT);
    let res = md.convert_bytes(&outer, &StreamInfo::default()).unwrap();
    assert_eq!(res.markdown, "| k | v |\n| --- | --- |\n| 1 | 2 |\n");

    // Depth 1 blocks outer (1) -> inner (2).
    let strict_opts = ConversionOptions {
        max_nesting_depth: 1,
        ..Default::default()
    };
    let mut strict_md = MarkItFast::with_options(strict_opts);
    strict_md
        .register_first_with_priority(Box::new(MiniZipConverter), PRIORITY_SPECIFIC_FILE_FORMAT);
    let err = strict_md
        .convert_bytes(&outer, &StreamInfo::default())
        .unwrap_err();
    assert!(matches!(err, Error::NestingDepthExceeded { limit: 1 }));
}

#[test]
fn decode_text_handles_bom_utf16_and_codepages() {
    assert_eq!(decode_text(b"\xEF\xBB\xBFhello", None).unwrap(), "hello");
    assert_eq!(decode_text(b"\xFF\xFEh\x00i\x00", None).unwrap(), "hi");
    assert_eq!(
        decode_text(&[0x63, 0x61, 0x66, 0xE9], Some("cp1252")).unwrap(),
        "caf\u{00E9}"
    );
    assert!(decode_text(b"hello", Some("no-such-charset")).is_err());
}

#[cfg(not(feature = "pdf"))]
#[test]
fn pdf_returns_feature_disabled_when_feature_off() {
    let md = MarkItFast::new();
    let err = md
        .convert_bytes(b"%PDF-1.7", &StreamInfo::default())
        .unwrap_err();
    assert!(matches!(err, Error::FeatureDisabled { feature: "pdf", .. }));
}

#[test]
fn detect_identifies_generated_fixtures_from_bytes_alone() {
    let root = concat!(env!("CARGO_MANIFEST_DIR"), "/../../tests/fixtures/");
    let cases = [
        ("docx/sample.docx", ".docx"),
        ("pptx/sample.pptx", ".pptx"),
        ("xlsx/sample.xlsx", ".xlsx"),
        ("xls/sample.xls", ".xls"),
        ("epub/sample.epub", ".epub"),
        ("msg/sample.msg", ".msg"),
        ("msg/sample_ansi.msg", ".msg"),
        ("pdf/sample_prose.pdf", ".pdf"),
        ("html/sample.html", ".html"),
        ("rss/sample_rss.xml", ".rss"),
        ("rss/sample_atom.xml", ".atom"),
        ("xml/sample.xml", ".xml"),
        ("json/sample.json", ".json"),
        ("ipynb/sample.ipynb", ".ipynb"),
        ("image/sample_exif.jpg", ".jpg"),
        ("image/sample_meta.png", ".png"),
        ("audio/sample.wav", ".wav"),
        ("text/sample_utf16.txt", ".txt"),
        ("zip/sample.zip", ".zip"),
    ];

    for (rel, expected_ext) in cases {
        let bytes = std::fs::read(format!("{root}{rel}")).unwrap();
        let detected = markitfast_core::detect(&bytes, &StreamInfo::default());
        assert_eq!(
            detected.extension.as_deref(),
            Some(expected_ext),
            "mismatch detecting {rel}"
        );
    }
}

#[test]
fn archive_blocks_zip_bomb_and_deep_nesting_fixtures() {
    let root = concat!(env!("CARGO_MANIFEST_DIR"), "/../../tests/fixtures/");

    // 1000:1 ZIP bomb metadata fixture must be rejected by compression ratio / member limit.
    let bomb = std::fs::read(format!("{root}zip/zip_bomb_metadata.zip")).unwrap();
    let opts = ConversionOptions::default();
    let tracker = markitfast_core::ResourceTracker::from_options(&opts);
    let ctx = ConversionContext::new(&opts, &tracker, None);
    let (mut arc, child_ctx) = archive::open_zip_archive(&bomb, &ctx).unwrap();
    let err = arc.read_entry_by_index(0, &child_ctx).unwrap_err();
    assert!(
        err.is_archive_limit(),
        "expected archive limit error for zip bomb, got {err:?}"
    );

    // Depth-18 nested ZIP fixture must trip NestingDepthExceeded at default depth 16.
    let deep = std::fs::read(format!("{root}zip/nested_deep.zip")).unwrap();
    let mut md = MarkItFast::new();
    md.register_first_with_priority(Box::new(MiniZipConverter), PRIORITY_SPECIFIC_FILE_FORMAT);
    let err = md.convert_bytes(&deep, &StreamInfo::default()).unwrap_err();
    assert!(
        matches!(err, Error::NestingDepthExceeded { limit: 16 }),
        "expected NestingDepthExceeded(limit: 16) for nested_deep.zip, got {err:?}"
    );
}

#[test]
fn plain_text_converter_reports_generic_priority() {
    assert_eq!(
        markitfast_core::converters::PlainTextConverter.priority(),
        PRIORITY_GENERIC_FILE_FORMAT
    );
}
