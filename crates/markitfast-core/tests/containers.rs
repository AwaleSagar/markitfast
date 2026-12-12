//! Integration tests for container & archive converters:
//! Jupyter Notebook (`.ipynb`), recursive ZIP (`.zip`), Outlook MSG (`.msg`),
//! and EPUB (`.epub`).

use std::io::{Cursor, Write as _};
use std::path::PathBuf;

use markitfast_core::{
    ArchiveLimits, ConversionOptions, Converter, DocumentConverterResult, Error, MarkItFast,
    PRIORITY_SPECIFIC_FILE_FORMAT, Result, StreamInfo,
};
use zip::CompressionMethod;
use zip::write::SimpleFileOptions;

fn fixture_path(rel: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../tests/fixtures")
        .join(rel)
}

fn golden_text(rel: &str) -> std::io::Result<String> {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../benchmarks/golden/fixtures")
        .join(format!("{rel}.md"));
    std::fs::read_to_string(path)
}

fn make_zip(
    entries: &[(&str, &[u8], CompressionMethod)],
) -> std::result::Result<Vec<u8>, Box<dyn std::error::Error>> {
    let mut cursor = Cursor::new(Vec::new());
    {
        let mut w = zip::ZipWriter::new(&mut cursor);
        for (name, data, method) in entries {
            let opts = SimpleFileOptions::default().compression_method(*method);
            w.start_file(*name, opts)?;
            w.write_all(data)?;
        }
        w.finish()?;
    }
    Ok(cursor.into_inner())
}

fn build_msg_cfb(
    streams: &[(&str, &[u8])],
) -> std::result::Result<Vec<u8>, Box<dyn std::error::Error>> {
    let mut comp = cfb::CompoundFile::create(Cursor::new(Vec::new()))?;
    for (name, data) in streams {
        let mut s = comp.create_stream(name)?;
        s.write_all(data)?;
    }
    Ok(comp.into_inner().into_inner())
}

fn msg_properties(pairs: &[(u32, u32)]) -> Vec<u8> {
    let mut buf = vec![0u8; 32];
    for &(prop_id, val) in pairs {
        let tag = (prop_id << 16) | 0x0003;
        buf.extend_from_slice(&tag.to_le_bytes());
        buf.extend_from_slice(&0x0000_0006u32.to_le_bytes());
        buf.extend_from_slice(&val.to_le_bytes());
        buf.extend_from_slice(&0u32.to_le_bytes());
    }
    buf
}

fn utf16le(s: &str) -> Vec<u8> {
    s.encode_utf16().flat_map(u16::to_le_bytes).collect()
}

/// Minimal HTML converter registered in tests to verify `convert_nested` delegation
/// from EPUB, MSG, and ZIP independently of the parallel `HtmlConverter` branch.
struct TestHtmlConverter;

impl Converter for TestHtmlConverter {
    fn accepts(&self, info: &StreamInfo) -> bool {
        info.extension.as_deref() == Some(".html")
            || info.extension.as_deref() == Some(".htm")
            || info.mimetype_essence() == Some("text/html")
    }

    fn convert(
        &self,
        bytes: &[u8],
        _info: &StreamInfo,
        options: &ConversionOptions,
    ) -> Result<DocumentConverterResult> {
        let html = std::str::from_utf8(bytes)
            .map_err(|e| Error::Conversion(format!("invalid utf-8 html: {e}")))?;
        let doc = scraper::Html::parse_document(html);
        let body_sel = scraper::Selector::parse("body")
            .map_err(|e| Error::Conversion(format!("invalid selector: {e}")))?;
        let root = doc
            .select(&body_sel)
            .next()
            .unwrap_or_else(|| doc.root_element());

        let mut out = String::new();
        render_test_html_node(root, &mut out, options.keep_data_uris);
        Ok(DocumentConverterResult::new(out.trim()))
    }
}

fn render_test_html_node(node: scraper::ElementRef<'_>, out: &mut String, keep_data_uris: bool) {
    for child in node.children() {
        match child.value() {
            scraper::node::Node::Text(t) => {
                let text = t.text.as_ref();
                if !text.trim().is_empty() {
                    out.push_str(text);
                } else if text.contains(' ') && !out.ends_with('\n') && !out.ends_with(' ') {
                    out.push(' ');
                }
            }
            scraper::node::Node::Element(el) => {
                let Some(el_ref) = scraper::ElementRef::wrap(child) else {
                    continue;
                };
                match el.name() {
                    "h1" => {
                        out.push_str("\n\n# ");
                        render_test_html_node(el_ref, out, keep_data_uris);
                        out.push_str("\n\n");
                    }
                    "h2" => {
                        out.push_str("\n\n## ");
                        render_test_html_node(el_ref, out, keep_data_uris);
                        out.push_str("\n\n");
                    }
                    "p" => {
                        out.push_str("\n\n");
                        render_test_html_node(el_ref, out, keep_data_uris);
                        out.push_str("\n\n");
                    }
                    "strong" | "b" => {
                        out.push_str("**");
                        render_test_html_node(el_ref, out, keep_data_uris);
                        out.push_str("**");
                    }
                    "em" | "i" => {
                        out.push('*');
                        render_test_html_node(el_ref, out, keep_data_uris);
                        out.push('*');
                    }
                    "ul" => {
                        out.push('\n');
                        render_test_html_node(el_ref, out, keep_data_uris);
                        out.push('\n');
                    }
                    "li" => {
                        out.push_str("* ");
                        render_test_html_node(el_ref, out, keep_data_uris);
                        out.push('\n');
                    }
                    "blockquote" => {
                        let mut inner = String::new();
                        render_test_html_node(el_ref, &mut inner, keep_data_uris);
                        out.push_str("\n\n> ");
                        out.push_str(inner.trim());
                        out.push_str("\n\n");
                    }
                    "a" => {
                        let mut label = String::new();
                        render_test_html_node(el_ref, &mut label, keep_data_uris);
                        let href = el.attr("href").unwrap_or("");
                        out.push_str(&format!("[{}]({href})", label.trim()));
                    }
                    "img" => {
                        let alt = el.attr("alt").unwrap_or("");
                        let raw_src = el.attr("src").unwrap_or("");
                        let src =
                            markitfast_core::markdown::truncate_data_uri(raw_src, keep_data_uris);
                        out.push_str(&format!("![{alt}]({src})"));
                    }
                    _ => render_test_html_node(el_ref, out, keep_data_uris),
                }
            }
            _ => {}
        }
    }
}

fn md_with_test_html(options: ConversionOptions) -> MarkItFast {
    let mut md = MarkItFast::with_options(options);
    md.register_with_priority(Box::new(TestHtmlConverter), PRIORITY_SPECIFIC_FILE_FORMAT);
    md
}

/// Build a minimal valid uncompressed (Stored) ZIP archive in pure Rust.
/// Unlike `zip::ZipWriter`, this allows duplicate entry names and custom
/// compression method IDs so tests can exercise duplicate-entry preservation
/// and unsupported codec handling cleanly.
fn build_raw_zip(
    entries: &[(&str, &[u8], u16)],
) -> std::result::Result<Vec<u8>, Box<dyn std::error::Error>> {
    fn crc32(data: &[u8]) -> u32 {
        let mut crc: u32 = 0xFFFF_FFFF;
        for &byte in data {
            crc ^= u32::from(byte);
            for _ in 0..8 {
                let mask = (crc & 1).wrapping_neg();
                crc = (crc >> 1) ^ (0xEDB8_8320 & mask);
            }
        }
        !crc
    }

    let mut out = Vec::new();
    let mut cd = Vec::new();

    for &(name, data, method) in entries {
        let name_bytes = name.as_bytes();
        let offset = u32::try_from(out.len())?;
        let size = u32::try_from(data.len())?;
        let crc = crc32(data);
        let name_len = u16::try_from(name_bytes.len())?;

        // Local file header (PK\x03\x04)
        out.extend_from_slice(&0x0403_4B50u32.to_le_bytes());
        out.extend_from_slice(&20u16.to_le_bytes()); // version needed
        out.extend_from_slice(&0u16.to_le_bytes()); // flags
        out.extend_from_slice(&method.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes()); // mod time
        out.extend_from_slice(&0u16.to_le_bytes()); // mod date
        out.extend_from_slice(&crc.to_le_bytes());
        out.extend_from_slice(&size.to_le_bytes());
        out.extend_from_slice(&size.to_le_bytes());
        out.extend_from_slice(&name_len.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes()); // extra len
        out.extend_from_slice(name_bytes);
        out.extend_from_slice(data);

        // Central directory header (PK\x01\x02)
        cd.extend_from_slice(&0x0201_4B50u32.to_le_bytes());
        cd.extend_from_slice(&20u16.to_le_bytes()); // version made by
        cd.extend_from_slice(&20u16.to_le_bytes()); // version needed
        cd.extend_from_slice(&0u16.to_le_bytes()); // flags
        cd.extend_from_slice(&method.to_le_bytes());
        cd.extend_from_slice(&0u16.to_le_bytes()); // mod time
        cd.extend_from_slice(&0u16.to_le_bytes()); // mod date
        cd.extend_from_slice(&crc.to_le_bytes());
        cd.extend_from_slice(&size.to_le_bytes());
        cd.extend_from_slice(&size.to_le_bytes());
        cd.extend_from_slice(&name_len.to_le_bytes());
        cd.extend_from_slice(&0u16.to_le_bytes()); // extra len
        cd.extend_from_slice(&0u16.to_le_bytes()); // comment len
        cd.extend_from_slice(&0u16.to_le_bytes()); // disk start
        cd.extend_from_slice(&0u16.to_le_bytes()); // internal attr
        cd.extend_from_slice(&0u32.to_le_bytes()); // external attr
        cd.extend_from_slice(&offset.to_le_bytes());
        cd.extend_from_slice(name_bytes);
    }

    let cd_offset = u32::try_from(out.len())?;
    let cd_size = u32::try_from(cd.len())?;
    let count = u16::try_from(entries.len())?;
    out.extend_from_slice(&cd);

    // End of central directory (PK\x05\x06)
    out.extend_from_slice(&0x0605_4B50u32.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes()); // disk num
    out.extend_from_slice(&0u16.to_le_bytes()); // cd start disk
    out.extend_from_slice(&count.to_le_bytes());
    out.extend_from_slice(&count.to_le_bytes());
    out.extend_from_slice(&cd_size.to_le_bytes());
    out.extend_from_slice(&cd_offset.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes()); // comment len
    Ok(out)
}

// ---------------------------------------------------------------------------
// IPYNB tests
// ---------------------------------------------------------------------------

#[test]
fn ipynb_sample_fixture_matches_golden_and_title() {
    let md = MarkItFast::new();
    let res = md.convert_file(fixture_path("ipynb/sample.ipynb")).unwrap();
    assert_eq!(res.title.as_deref(), Some("Benchmark Analysis Notebook"));
    assert_eq!(res.markdown, golden_text("ipynb/sample.ipynb").unwrap());
}

#[test]
fn ipynb_empty_and_malformed_fixtures() {
    let md = MarkItFast::new();

    let empty = md.convert_file(fixture_path("ipynb/empty.ipynb")).unwrap();
    assert_eq!(empty.markdown, "");
    assert_eq!(empty.title, None);

    let zero = md
        .convert_bytes(b"", &StreamInfo::with_extension("ipynb"))
        .unwrap();
    assert_eq!(zero.markdown, "");

    let err = md
        .convert_file(fixture_path("ipynb/malformed.ipynb"))
        .unwrap_err();
    assert!(matches!(err, Error::Conversion(_)));

    let non_obj = md
        .convert_bytes(b"[1, 2, 3]", &StreamInfo::with_extension("ipynb"))
        .unwrap_err();
    assert!(matches!(non_obj, Error::Conversion(_)));
}

#[test]
fn ipynb_detects_from_json_mime_with_bom_and_ignores_plain_json() {
    let md = MarkItFast::new();

    let mut bom_nb = vec![0xEF, 0xBB, 0xBF];
    bom_nb.extend_from_slice(
        br##"{
            "nbformat": 4,
            "nbformat_minor": 5,
            "metadata": {
                "kernelspec": { "language": "r" },
                "title": "R Stats"
            },
            "cells": [
                { "cell_type": "markdown", "source": ["# Heading"] },
                { "cell_type": "code", "source": ["summary(cars)"] }
            ]
        }"##,
    );

    let res = md
        .convert_bytes(&bom_nb, &StreamInfo::with_mimetype("application/json"))
        .unwrap();
    assert_eq!(res.title.as_deref(), Some("R Stats"));
    assert_eq!(res.markdown, "# Heading\n\n```r\nsummary(cars)\n```");

    // Plain JSON must NOT be claimed by IpynbConverter.
    let plain = br#"{"hello": "world"}"#;
    let plain_res = md
        .convert_bytes(plain, &StreamInfo::with_mimetype("application/json"))
        .unwrap();
    assert_eq!(plain_res.markdown, "{\"hello\": \"world\"}");
}

#[test]
fn ipynb_matches_upstream_hashtag_utf8_sig_non_ascii_and_trailing_newline_cases() {
    use markitfast_core::converters::IpynbConverter;

    // 1. Heading marker removal preserves a leading '#' in title text (#2367).
    let hashtag_nb = br##"{
        "nbformat": 4,
        "nbformat_minor": 5,
        "metadata": {},
        "cells": [
            {"cell_type": "markdown", "source": ["# #hashtag campaign results\n"]}
        ]
    }"##;
    let res = IpynbConverter
        .convert(
            hashtag_nb,
            &StreamInfo::with_extension("ipynb"),
            &ConversionOptions::default(),
        )
        .unwrap();
    assert_eq!(res.title.as_deref(), Some("#hashtag campaign results"));

    // 2. Direct conversion matches upstream's exact newline convention for cells ending in \n
    //    and handles charset="utf-8-sig" with a leading UTF-8 BOM.
    let mut bom_nb = vec![0xEF, 0xBB, 0xBF];
    let raw_nb = br##"{"nbformat": 4, "nbformat_minor": 5, "metadata": {}, "cells": [{"cell_type": "markdown", "source": ["# Quarterly notes\n"]}, {"cell_type": "code", "source": ["print('hello')\n"]}]}"##;
    bom_nb.extend_from_slice(raw_nb);

    let direct = IpynbConverter
        .convert(
            raw_nb,
            &StreamInfo {
                extension: Some(".ipynb".into()),
                charset: Some("utf-8".into()),
                ..Default::default()
            },
            &ConversionOptions::default(),
        )
        .unwrap();
    assert_eq!(
        direct.markdown,
        "# Quarterly notes\n\n\n```python\nprint('hello')\n\n```"
    );

    let sig = IpynbConverter
        .convert(
            &bom_nb,
            &StreamInfo {
                extension: Some(".ipynb".into()),
                charset: Some("utf-8-sig".into()),
                ..Default::default()
            },
            &ConversionOptions::default(),
        )
        .unwrap();
    assert_eq!(sig.title.as_deref(), Some("Quarterly notes"));
    assert!(sig.markdown.starts_with("# Quarterly notes"));

    // 3. Non-ASCII binary / French bytes with json mimetype & utf-8/ascii charset are rejected.
    let utf8_json = StreamInfo {
        mimetype: Some("application/json".into()),
        charset: Some("utf-8".into()),
        ..Default::default()
    };
    assert!(!IpynbConverter.accepts_bytes(&[0x80, 0x81, 0x82, 0x83], &utf8_json));

    let ascii_json = StreamInfo {
        mimetype: Some("application/json".into()),
        charset: Some("ascii".into()),
        ..Default::default()
    };
    assert!(!IpynbConverter.accepts_bytes(
        "lettre d'information sur l'événement".as_bytes(),
        &ascii_json
    ));
}

// ---------------------------------------------------------------------------
// ZIP tests
// ---------------------------------------------------------------------------

#[test]
fn zip_sample_fixture_converts_recursively_matching_golden_structure() {
    let md = md_with_test_html(ConversionOptions::default());
    let path = fixture_path("zip/sample.zip");
    let res = md.convert_file(&path).unwrap();

    // Normalize the machine-specific local path on line 1 before comparing verbatim.
    let expected_golden = golden_text("zip/sample.zip").unwrap();
    let (_, expected_body) = expected_golden.split_once('\n').unwrap();
    let (actual_header, actual_body) = res.markdown.split_once('\n').unwrap();

    assert_eq!(
        actual_header,
        format!("Content from the zip file `{}`:", path.display())
    );
    assert_eq!(actual_body, expected_body);
}

#[test]
fn zip_nested_deep_fixture_rejected_at_default_depth_16() {
    let md = MarkItFast::new();
    let err = md
        .convert_file(fixture_path("zip/nested_deep.zip"))
        .unwrap_err();
    assert!(
        matches!(err, Error::NestingDepthExceeded { limit: 16 }),
        "expected NestingDepthExceeded(16), got {err:?}"
    );
    assert!(err.is_archive_limit());
    assert!(err.is_terminal());

    // Verify exact boundary: depth 16 succeeds, depth 17 fails.
    let mut depth16 = make_zip(&[("leaf.txt", b"ok", CompressionMethod::Deflated)]).unwrap();
    for lvl in 1..16 {
        depth16 = make_zip(&[(
            &format!("l{lvl}.zip"),
            &depth16,
            CompressionMethod::Deflated,
        )])
        .unwrap();
    }
    let ok = md.convert_bytes(&depth16, &StreamInfo::default()).unwrap();
    assert!(ok.markdown.contains("ok"));

    let depth17 = make_zip(&[("outer.zip", &depth16, CompressionMethod::Deflated)]).unwrap();
    let err17 = md
        .convert_bytes(&depth17, &StreamInfo::default())
        .unwrap_err();
    assert!(matches!(err17, Error::NestingDepthExceeded { limit: 16 }));
}

#[test]
fn zip_bomb_fixture_rejected_terminally() {
    let md = MarkItFast::new();
    let err = md
        .convert_file(fixture_path("zip/zip_bomb_metadata.zip"))
        .unwrap_err();
    assert!(
        matches!(err, Error::CompressionRatioExceeded { .. }),
        "expected CompressionRatioExceeded, got {err:?}"
    );
    assert!(err.is_archive_limit());
    assert!(err.is_terminal());
}

#[test]
fn zip_enforces_cumulative_unpacked_budget_across_nested_zips() {
    let inner = make_zip(&[("payload.txt", b"1234567890", CompressionMethod::Stored)]).unwrap();
    let outer = make_zip(&[("inner.zip", &inner, CompressionMethod::Stored)]).unwrap();

    let opts = ConversionOptions::default().with_archive_limits(ArchiveLimits {
        max_total_bytes: inner.len() + 5,
        ..ArchiveLimits::default()
    });
    let md = MarkItFast::with_options(opts);
    let err = md
        .convert_bytes(&outer, &StreamInfo::with_extension("zip"))
        .unwrap_err();
    assert!(matches!(err, Error::UnpackedLimitExceeded { .. }));
    assert!(err.is_terminal());
}

#[test]
fn zip_skips_unsupported_member_codec_but_propagates_nested_epub_codec_error() {
    // 1. Plain ZIP with an unsupported compression method (12 = BZip2, disabled in pure-Rust build)
    // alongside a valid Stored sibling: skips only the unsupported entry and keeps `kept.txt`.
    let bad_plus_good =
        build_raw_zip(&[("bad.txt", b"secret", 12), ("kept.txt", b"kept safely", 0)]).unwrap();
    let md = MarkItFast::new();
    let res = md
        .convert_bytes(
            &bad_plus_good,
            &StreamInfo {
                extension: Some(".zip".into()),
                filename: Some("mixed_codec.zip".into()),
                ..Default::default()
            },
        )
        .unwrap();
    assert_eq!(
        res.markdown,
        "Content from the zip file `mixed_codec.zip`:\n\n## File: kept.txt\n\nkept safely"
    );

    // 2. Nested EPUB containing an unsupported-codec member inside a plain ZIP:
    // must propagate UnsupportedArchiveCodec terminally without returning partial output.
    let bad_epub = build_raw_zip(&[("META-INF/container.xml", b"<container/>", 12)]).unwrap();
    let outer = make_zip(&[
        ("book.epub", &bad_epub, CompressionMethod::Stored),
        (
            "kept.txt",
            b"must not return partial",
            CompressionMethod::Stored,
        ),
    ])
    .unwrap();
    let err = md
        .convert_bytes(&outer, &StreamInfo::with_extension("zip"))
        .unwrap_err();
    assert!(
        matches!(err, Error::UnsupportedArchiveCodec { .. }),
        "expected terminal UnsupportedArchiveCodec from nested epub, got {err:?}"
    );
    assert!(err.is_archive_limit());
    assert!(err.is_terminal());
}

#[test]
fn zip_sanitizes_traversal_preserves_order_and_drops_outer_url() {
    let data = build_raw_zip(&[
        ("a_first.txt", b"First entry.", 0),
        ("../etc/passwd", b"blocked", 0),
        ("b_second.txt", b"Second entry.", 0),
    ])
    .unwrap();

    let md = MarkItFast::new();
    let res = md
        .convert_bytes(
            &data,
            &StreamInfo {
                extension: Some(".zip".into()),
                filename: Some("ordered.zip".into()),
                url: Some("https://example.org/ordered.zip".into()),
                ..Default::default()
            },
        )
        .unwrap();
    assert_eq!(
        res.markdown,
        "Content from the zip file `https://example.org/ordered.zip`:\n\n\
         ## File: a_first.txt\n\nFirst entry.\n\n\
         ## File: b_second.txt\n\nSecond entry."
    );
}

#[test]
fn zip_empty_and_malformed_fixtures() {
    let md = MarkItFast::new();
    let empty_path = fixture_path("zip/empty.zip");
    let empty = md.convert_file(&empty_path).unwrap();
    assert_eq!(
        empty.markdown,
        format!("Content from the zip file `{}`:", empty_path.display())
    );

    let err = md
        .convert_file(fixture_path("zip/malformed.zip"))
        .unwrap_err();
    assert!(matches!(err, Error::Conversion(_)));
}

// ---------------------------------------------------------------------------
// Outlook MSG tests
// ---------------------------------------------------------------------------

#[test]
fn msg_unicode_and_ansi_fixtures_match_goldens_and_titles() {
    let md = MarkItFast::new();

    let unicode_res = md.convert_file(fixture_path("msg/sample.msg")).unwrap();
    assert_eq!(
        unicode_res.title.as_deref(),
        Some("Milestone 1 Benchmark Ready")
    );
    assert_eq!(unicode_res.markdown, golden_text("msg/sample.msg").unwrap());

    let ansi_res = md
        .convert_file(fixture_path("msg/sample_ansi.msg"))
        .unwrap();
    assert_eq!(
        ansi_res.title.as_deref(),
        Some("R\u{00E9}sum\u{00E9} Review")
    );
    assert_eq!(
        ansi_res.markdown,
        golden_text("msg/sample_ansi.msg").unwrap()
    );

    // Raw bytes without extension must also detect and convert identically.
    let raw_bytes = std::fs::read(fixture_path("msg/sample_ansi.msg")).unwrap();
    let detected_res = md
        .convert_bytes(&raw_bytes, &StreamInfo::default())
        .unwrap();
    assert_eq!(detected_res, ansi_res);
}

#[test]
fn msg_empty_and_malformed_fixtures() {
    let md = MarkItFast::new();

    let empty = md.convert_file(fixture_path("msg/empty.msg")).unwrap();
    assert_eq!(empty.title, None);
    assert_eq!(empty.markdown, golden_text("msg/empty.msg").unwrap());

    let err = md
        .convert_file(fixture_path("msg/malformed.msg"))
        .unwrap_err();
    assert!(matches!(err, Error::Conversion(_)));
}

#[test]
fn msg_decodes_multilingual_codepages_and_iso2022jp() {
    let md = MarkItFast::new();

    // Greek CP1253 subject + ISO-2022-JP CP50222 SO/SI Katakana body.
    let props = msg_properties(&[(0x3FFD, 1253), (0x3FDE, 50222)]);
    let greek_subj: &[u8] = &[0xC5, 0xEB, 0xEB, 0xE7, 0xED, 0xE9, 0xEA, 0xDC, 0x00]; // Ελληνικά
    let jp_body: &[u8] = b"\x0e6@6E\x0f\x00"; // ｶﾀｶﾅ
    let msg = build_msg_cfb(&[
        ("__properties_version1.0", &props),
        ("__substg1.0_0037001E", greek_subj),
        ("__substg1.0_1000001E", jp_body),
    ])
    .unwrap();

    let res = md.convert_bytes(&msg, &StreamInfo::default()).unwrap();
    assert_eq!(res.title.as_deref(), Some("Ελληνικά"));
    assert!(res.markdown.contains("ｶﾀｶﾅ"));

    // Contradicted US-ASCII (20127) declaration with CP1252 bytes falls back cleanly.
    let bad_ascii_props = msg_properties(&[(0x3FFD, 20127)]);
    let latin_body = b"Caf\xe9\x00";
    let fallback_msg = build_msg_cfb(&[
        ("__properties_version1.0", &bad_ascii_props),
        ("__substg1.0_1000001E", latin_body),
    ])
    .unwrap();
    let fallback_res = md
        .convert_bytes(&fallback_msg, &StreamInfo::with_extension("msg"))
        .unwrap();
    assert!(fallback_res.markdown.contains("Caf\u{00E9}"));

    // ISO-8859-5 (CP 28595) and UTF-8 (CP 65001) codepage declarations.
    // "Привет" in ISO-8859-5: BF E0 D8 D2 D5 E2
    let iso8859_5_props = msg_properties(&[(0x3FFD, 28595), (0x3FDE, 65001)]);
    let iso8859_5_subj: &[u8] = &[0xBF, 0xE0, 0xD8, 0xD2, 0xD5, 0xE2, 0x00];
    let utf8_body = "Confirmación UTF-8\0".as_bytes();
    let multi_msg = build_msg_cfb(&[
        ("__properties_version1.0", &iso8859_5_props),
        ("__substg1.0_0037001E", iso8859_5_subj),
        ("__substg1.0_1000001E", utf8_body),
    ])
    .unwrap();
    let multi_res = md
        .convert_bytes(&multi_msg, &StreamInfo::with_extension("msg"))
        .unwrap();
    assert_eq!(multi_res.title.as_deref(), Some("Привет"));
    assert!(multi_res.markdown.contains("Confirmación UTF-8"));

    // All upstream Japanese ISO-2022-JP wire byte sequences (50220 / 50221 / 50222).
    let jp_cases: &[(u32, &[u8], &str)] = &[
        (50220, b"\x1b$BF|K\\8l\x1b(B", "日本語"),
        (50221, b"\x1b(I6@6E\x1b(B", "ｶﾀｶﾅ"),
        (50221, b"\x1b$BF|K\\\x1b(I6@6E\x1b(B ABC", "日本ｶﾀｶﾅ ABC"),
        (50222, b"Plain ASCII", "Plain ASCII"),
        (50222, b"\x0e6@6E\x0f", "ｶﾀｶﾅ"),
        (50222, b"ABC \x0e6@6E\x0f XYZ", "ABC ｶﾀｶﾅ XYZ"),
        (50222, b"\x1b$BF|\x0e6@6E\x0fK\\\x1b(B", "日ｶﾀｶﾅ本"),
        (50222, b"\x1b(J\\\x0e6@6E\x0f~\x1b(B", "¥ｶﾀｶﾅ‾"),
        (50222, b"\x0e6@\x0f/\x0e6E\x0f", "ｶﾀ/ｶﾅ"),
        (50222, b"\x0e6@6E", "ｶﾀｶﾅ"),
    ];
    for &(cp, raw_bytes, expected) in jp_cases {
        let mut with_nul = raw_bytes.to_vec();
        with_nul.push(0);
        let p = msg_properties(&[(0x3FFD, cp)]);
        let m = build_msg_cfb(&[
            ("__properties_version1.0", &p),
            ("__substg1.0_0037001E", &with_nul),
        ])
        .unwrap();
        let r = md
            .convert_bytes(&m, &StreamInfo::with_extension("msg"))
            .unwrap();
        assert_eq!(
            r.title.as_deref(),
            Some(expected),
            "cp {cp} failed for {raw_bytes:?}"
        );
    }
}

#[test]
fn msg_html_body_fallback_used_only_when_plain_body_absent() {
    let md = md_with_test_html(ConversionOptions::default());

    let subj = utf16le("Newsletter");
    let html_only = build_msg_cfb(&[
        ("__properties_version1.0", &msg_properties(&[])),
        ("__substg1.0_0037001F", &subj),
        (
            "__substg1.0_10130102",
            b"<html><body><h1>Welcome</h1><p>Read <strong>now</strong>.</p></body></html>\x00",
        ),
    ])
    .unwrap();
    let res = md
        .convert_bytes(&html_only, &StreamInfo::with_extension("msg"))
        .unwrap();
    assert_eq!(res.title.as_deref(), Some("Newsletter"));
    assert_eq!(
        res.markdown,
        "# Email Message\n\n**Subject:** Newsletter\n\n## Content\n\n# Welcome\n\nRead **now**."
    );

    // When PR_BODY is present, plain text takes precedence over PR_HTML.
    let plain_body = utf16le("Plain body wins.");
    let both = build_msg_cfb(&[
        ("__properties_version1.0", &msg_properties(&[])),
        ("__substg1.0_1000001F", &plain_body),
        (
            "__substg1.0_10130102",
            b"<html><body><p>HTML ignored</p></body></html>",
        ),
    ])
    .unwrap();
    let res_both = md
        .convert_bytes(&both, &StreamInfo::with_extension("msg"))
        .unwrap();
    assert!(res_both.markdown.contains("Plain body wins."));
    assert!(!res_both.markdown.contains("HTML ignored"));
}

// ---------------------------------------------------------------------------
// EPUB tests
// ---------------------------------------------------------------------------

#[test]
fn epub_sample_fixture_matches_golden_with_html_delegation() {
    let md = md_with_test_html(ConversionOptions::default());
    let res = md.convert_file(fixture_path("epub/sample.epub")).unwrap();
    assert_eq!(res.title.as_deref(), Some("The Rust Document Handbook"));
    assert_eq!(res.markdown, golden_text("epub/sample.epub").unwrap());
}

#[test]
fn epub_empty_and_malformed_fixtures() {
    let md = md_with_test_html(ConversionOptions::default());

    let empty = md.convert_file(fixture_path("epub/empty.epub")).unwrap();
    assert_eq!(empty.markdown, "");
    assert_eq!(empty.title, None);

    let err = md
        .convert_file(fixture_path("epub/malformed.epub"))
        .unwrap_err();
    assert!(matches!(err, Error::Conversion(_)));

    // Valid ZIP without META-INF/container.xml returns Conversion error.
    let missing_container = make_zip(&[(
        "mimetype",
        b"application/epub+zip",
        CompressionMethod::Stored,
    )])
    .unwrap();
    let err2 = md
        .convert_bytes(&missing_container, &StreamInfo::with_extension("epub"))
        .unwrap_err();
    assert!(matches!(err2, Error::Conversion(_)));
}

#[test]
fn epub_forwards_keep_data_uris_and_resolves_non_ascii_hrefs() {
    let container = br#"<?xml version="1.0"?>
<container version="1.0" xmlns="urn:oasis:names:tc:opendocument:xmlns:container">
  <rootfiles><rootfile full-path="OEBPS/content.opf" media-type="application/oebps-package+xml"/></rootfiles>
</container>"#;
    let opf = br#"<?xml version="1.0"?>
<package xmlns="http://www.idpf.org/2007/opf" version="3.0">
  <metadata xmlns:dc="http://purl.org/dc/elements/1.1/">
    <dc:title>Data URI Book</dc:title>
  </metadata>
  <manifest>
    <item id="c1" href="cap%C3%ADtulo.xhtml" media-type="application/xhtml+xml"/>
  </manifest>
  <spine><itemref idref="c1"/></spine>
</package>"#;
    let chapter = br#"<html><body><p>Pic: <img alt="dot" src="data:image/png;base64,iVBORw0KGgo="/></p></body></html>"#;

    let epub = make_zip(&[
        (
            "mimetype",
            b"application/epub+zip",
            CompressionMethod::Stored,
        ),
        (
            "META-INF/container.xml",
            container,
            CompressionMethod::Deflated,
        ),
        ("OEBPS/content.opf", opf, CompressionMethod::Deflated),
        (
            "OEBPS/cap\u{00ED}tulo.xhtml",
            chapter,
            CompressionMethod::Deflated,
        ),
    ])
    .unwrap();

    let default_md = md_with_test_html(ConversionOptions::default());
    let truncated = default_md
        .convert_bytes(&epub, &StreamInfo::with_extension("epub"))
        .unwrap();
    assert!(
        truncated
            .markdown
            .contains("![dot](data:image/png;base64...)")
    );
    assert!(!truncated.markdown.contains("iVBORw0KGgo="));

    let keep_md = md_with_test_html(ConversionOptions::default().with_keep_data_uris(true));
    let kept = keep_md
        .convert_bytes(&epub, &StreamInfo::with_extension("epub"))
        .unwrap();
    assert!(
        kept.markdown
            .contains("![dot](data:image/png;base64,iVBORw0KGgo=)")
    );
}

#[test]
fn epub_enforces_archive_limits_standalone_and_nested_in_zip() {
    let opts = ConversionOptions::default().with_archive_limits(ArchiveLimits {
        max_compression_ratio: 2.0,
        ratio_grace_bytes: 128,
        ..ArchiveLimits::default()
    });
    let md = md_with_test_html(opts);

    // Every EPUB part (container.xml, OPF package, and chapter XHTML) must be read
    // through bounded archive limits both standalone and inside a plain ZIP.
    for bloated_part in ["META-INF/container.xml", "book.opf", "ch.xhtml"] {
        let mut container = br#"<container><rootfile full-path="book.opf"/></container>"#.to_vec();
        let mut opf = br#"<package><manifest><item id="c" href="ch.xhtml"/></manifest><spine><itemref idref="c"/></spine></package>"#.to_vec();
        let mut chapter = b"<html><body><p>hi</p></body></html>".to_vec();

        match bloated_part {
            "META-INF/container.xml" => container.extend(std::iter::repeat_n(b' ', 1024)),
            "book.opf" => opf.extend(std::iter::repeat_n(b' ', 1024)),
            _ => chapter.extend(std::iter::repeat_n(b' ', 1024)),
        }

        let epub = make_zip(&[
            (
                "META-INF/container.xml",
                &container,
                CompressionMethod::Deflated,
            ),
            ("book.opf", &opf, CompressionMethod::Deflated),
            ("ch.xhtml", &chapter, CompressionMethod::Deflated),
        ])
        .unwrap();

        let err = md
            .convert_bytes(&epub, &StreamInfo::with_extension("epub"))
            .unwrap_err();
        assert!(
            matches!(err, Error::CompressionRatioExceeded { .. }),
            "expected CompressionRatioExceeded for {bloated_part}, got {err:?}"
        );
        assert!(err.is_terminal());

        let outer = make_zip(&[("book.epub", &epub, CompressionMethod::Stored)]).unwrap();
        let nested_err = md
            .convert_bytes(&outer, &StreamInfo::with_extension("zip"))
            .unwrap_err();
        assert!(
            matches!(nested_err, Error::CompressionRatioExceeded { .. }),
            "expected nested CompressionRatioExceeded for {bloated_part}, got {nested_err:?}"
        );
        assert!(nested_err.is_terminal());
    }
}
