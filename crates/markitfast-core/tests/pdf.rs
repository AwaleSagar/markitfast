//! Integration tests for the pure-Rust local PDF engine (`PdfConverter`).

#[cfg(feature = "pdf")]
use std::path::PathBuf;

#[cfg(feature = "pdf")]
use markitfast_core::ConversionOptions;
use markitfast_core::{Error, MarkItFast, StreamInfo};

#[cfg(feature = "pdf")]
fn fixtures_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("..")
        .join("..")
        .join("tests")
        .join("fixtures")
        .join("pdf")
}

#[cfg(not(feature = "pdf"))]
#[test]
fn pdf_without_feature_returns_feature_disabled() {
    let md = MarkItFast::new();
    let err = md
        .convert_bytes(b"%PDF-1.4\n%%EOF\n", &StreamInfo::with_extension(".pdf"))
        .unwrap_err();
    assert!(matches!(err, Error::FeatureDisabled { feature: "pdf", .. }));
}

#[cfg(feature = "pdf")]
mod pdf_enabled {
    use std::time::Duration;

    use markitfast_core::converters::PdfConverter;
    use markitfast_core::{Converter, PdfLimits};

    use super::*;

    /// Build a minimal valid single- or multi-page PDF in memory for unit/limit tests.
    fn build_minimal_pdf(page_texts: &[&str], use_form_xobject: bool) -> Vec<u8> {
        let mut objects: Vec<Vec<u8>> = Vec::new();
        let page_count = page_texts.len();
        let first_page_id = 4usize;
        let kids: Vec<String> = (0..page_count)
            .map(|i| format!("{} 0 R", first_page_id + i * 2))
            .collect();

        // 1: Catalog
        objects.push(b"<< /Type /Catalog /Pages 2 0 R >>".to_vec());
        // 2: Pages
        objects.push(
            format!(
                "<< /Type /Pages /Kids [{}] /Count {} >>",
                kids.join(" "),
                page_count
            )
            .into_bytes(),
        );
        // 3: Font
        objects.push(
            b"<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica /Encoding /WinAnsiEncoding >>"
                .to_vec(),
        );

        let form_id = first_page_id + page_count * 2;
        for (idx, text) in page_texts.iter().enumerate() {
            let content_id = first_page_id + idx * 2 + 1;
            let resources = if use_form_xobject {
                format!("/Font << /F1 3 0 R >> /XObject << /X {form_id} 0 R >>")
            } else {
                "/Font << /F1 3 0 R >>".to_string()
            };
            objects.push(
                format!(
                    "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Resources << {resources} >> /Contents {content_id} 0 R >>"
                )
                .into_bytes(),
            );
            let stream = if use_form_xobject {
                b"q /X Do Q\nq 1 0 0 1 0 -20 cm /X Do Q\n".to_vec()
            } else {
                format!("BT /F1 12 Tf 72 720 Td ({text}) Tj ET\n").into_bytes()
            };
            objects.push(
                [
                    format!("<< /Length {} >>\nstream\n", stream.len()).into_bytes(),
                    stream,
                    b"\nendstream".to_vec(),
                ]
                .concat(),
            );
        }

        if use_form_xobject {
            let first = page_texts.first().copied().unwrap_or("");
            let form_stream = format!("BT /F1 12 Tf 72 720 Td ({first}) Tj ET\n").into_bytes();
            objects.push(
                [
                    format!(
                        "<< /Type /XObject /Subtype /Form /BBox [0 0 612 792] /Resources << /Font << /F1 3 0 R >> >> /Length {} >>\nstream\n",
                        form_stream.len()
                    )
                    .into_bytes(),
                    form_stream,
                    b"\nendstream".to_vec(),
                ]
                .concat(),
            );
        }

        assemble_pdf(&objects)
    }

    fn assemble_pdf(objects: &[Vec<u8>]) -> Vec<u8> {
        let mut out = b"%PDF-1.4\n".to_vec();
        let mut offsets = vec![0usize];
        for (idx, body) in objects.iter().enumerate() {
            offsets.push(out.len());
            out.extend_from_slice(format!("{} 0 obj\n", idx + 1).as_bytes());
            out.extend_from_slice(body);
            out.extend_from_slice(b"\nendobj\n");
        }
        let startxref = out.len();
        out.extend_from_slice(
            format!("xref\n0 {}\n0000000000 65535 f \n", offsets.len()).as_bytes(),
        );
        for off in offsets.iter().skip(1) {
            out.extend_from_slice(format!("{off:010} 00000 n \n").as_bytes());
        }
        out.extend_from_slice(
            format!(
                "trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{startxref}\n%%EOF\n",
                offsets.len()
            )
            .as_bytes(),
        );
        out
    }

    #[test]
    fn pdf_prose_fixture_converts_with_masterformat_merge() {
        let md = MarkItFast::new();
        let res = md
            .convert_file(fixtures_dir().join("sample_prose.pdf"))
            .unwrap();
        assert_eq!(res.title, None);
        assert!(res.markdown.contains("MarkItFast Technical Whitepaper"));
        assert!(res.markdown.contains("1. Executive Summary"));
        assert!(res.markdown.contains("2. Specification Clauses"));
        assert!(
            res.markdown
                .contains(".1 All parsers must bound memory allocations")
        );
        assert!(
            res.markdown
                .contains(".2 Default Cargo features must remain pure Rust")
        );
        assert!(res.markdown.contains("3. Conclusion"));
        // Verify partial numbering lines are merged, not isolated.
        for line in res.markdown.lines() {
            assert_ne!(line.trim(), ".1");
            assert_ne!(line.trim(), ".2");
        }
    }

    #[test]
    fn pdf_prefixed_with_whitespace_or_bom_converts_without_hints() {
        let md = MarkItFast::new();
        let pdf = std::fs::read(fixtures_dir().join("sample_prose.pdf")).unwrap();
        let info = StreamInfo::default();
        let expected = md.convert_bytes(&pdf, &info).unwrap().markdown;
        for prefix in [b"\n".as_slice(), b"\xef\xbb\xbf", b"\xef\xbb\xbf \t\r\n"] {
            let prefixed = [prefix, &pdf].concat();
            let result = md.convert_bytes(&prefixed, &info).unwrap();
            assert_eq!(result.markdown, expected);
        }
    }

    #[test]
    fn pdf_multicolumn_reads_strictly_column_by_column() {
        let md = MarkItFast::new();
        let res = md
            .convert_file(fixtures_dir().join("sample_multicolumn.pdf"))
            .unwrap();
        let text = &res.markdown;
        let expected_order = [
            "Two-Column Academic Layout Test",
            "Left column paragraph one introduces",
            "the dual-column reading order test",
            "used to evaluate layout reconstruction.",
            "Left column paragraph two must appear",
            "completely before the right column",
            "begins in the output Markdown.",
            "Right column paragraph three follows",
            "after the left column finishes reading",
            "from top to bottom on the page.",
            "Right column paragraph four verifies",
            "that interleaved line merging does",
            "not corrupt multi-column prose.",
        ];
        let mut prev_pos = 0usize;
        for (i, phrase) in expected_order.iter().enumerate() {
            let pos = text
                .find(phrase)
                .unwrap_or_else(|| panic!("missing phrase #{i} `{phrase}` in:\n{text}"));
            if i > 0 {
                assert!(
                    pos > prev_pos,
                    "out-of-order phrase #{i} `{phrase}` (pos={pos} <= prev={prev_pos}) in:\n{text}"
                );
            }
            prev_pos = pos;
        }
    }

    #[test]
    fn pdf_bordered_table_extracts_exact_gfm_table() {
        let md = MarkItFast::new();
        let res = md
            .convert_file(fixtures_dir().join("sample_bordered_table.pdf"))
            .unwrap();
        let text = &res.markdown;
        assert!(text.contains("FY2025 Departmental Budget Report"));
        assert!(text.contains("| Department | Headcount | Budget (USD) | Status |"));
        assert!(text.contains("| --- | --- | --- | --- |"));
        assert!(text.contains("| Engineering | 42 | $4,200,000 | Approved |"));
        assert!(text.contains("| Research | 18 | $2,150,000 | Approved |"));
        assert!(text.contains("| Operations | 15 | $1,300,000 | Pending |"));
        assert!(text.contains("| Security | 11 | $1,450,000 | Approved |"));
        assert!(text.contains("Total requested budget across all four divisions is $9,100,000."));
    }

    #[test]
    fn pdf_borderless_table_extracts_exact_gfm_table() {
        let md = MarkItFast::new();
        let res = md
            .convert_file(fixtures_dir().join("sample_borderless_table.pdf"))
            .unwrap();
        let text = &res.markdown;
        assert!(text.contains("INVOICE #INV-2025-0042"));
        assert!(text.contains("| SKU | Description | Qty | Unit Price | Line Total |"));
        assert!(text.contains("| A-101 | Rust Core License | 2 | $500.00 | $1,000.00 |"));
        assert!(text.contains("| B-204 | PDF Table Module | 1 | $750.00 | $750.00 |"));
        assert!(text.contains("| C-309 | Benchmark Suite | 4 | $125.00 | $500.00 |"));
        assert!(text.contains("| D-412 | Support Package | 1 | $600.00 | $600.00 |"));
        assert!(text.contains("GRAND TOTAL: $2,850.00"));
    }

    #[test]
    fn pdf_mixed_prose_table_extracts_embedded_table_in_order() {
        let md = MarkItFast::new();
        let res = md
            .convert_file(fixtures_dir().join("sample_mixed_prose_table.pdf"))
            .unwrap();
        let text = &res.markdown;
        assert!(text.contains("| Metric | Baseline | Target |"));
        assert!(text.contains("| Latency (ms) | 18.5 | 1.5 |"));
        assert!(text.contains("| Memory (MB) | 94.0 | 12.0 |"));
        assert!(text.contains("| Cell F1 (%) | 78.0 | 98.0 |"));
        let sec3 = text.find("3. Key Summary Metrics").unwrap();
        let tbl = text.find("| Metric | Baseline | Target |").unwrap();
        let sec4 = text.find("4. Next Steps").unwrap();
        assert!(sec3 < tbl && tbl < sec4, "table out of order:\n{text}");
    }

    #[test]
    fn pdf_scanned_image_detects_scanned_page_and_degrades_cleanly() {
        let bytes = std::fs::read(fixtures_dir().join("sample_scanned_image.pdf")).unwrap();
        let conv = PdfConverter::new();
        let scanned = conv
            .inspect_scanned_pages(&bytes, &ConversionOptions::default())
            .unwrap();
        assert_eq!(scanned.len(), 1);
        assert_eq!(scanned[0].page_number, 1);
        assert!(scanned[0].image_count >= 1);
        assert_eq!(scanned[0].extracted_chars, 0);

        // Default pure-Rust conversion degrades cleanly to empty Markdown without subprocesses.
        let md = MarkItFast::new();
        let res = md
            .convert_bytes(&bytes, &StreamInfo::with_extension(".pdf"))
            .unwrap();
        assert_eq!(res.markdown.trim(), "");
    }

    #[test]
    fn pdf_empty_and_malformed_inputs_handled_safely() {
        let md = MarkItFast::new();
        let empty_res = md.convert_file(fixtures_dir().join("empty.pdf")).unwrap();
        assert_eq!(empty_res.markdown.trim(), "");

        let malformed_err = md
            .convert_file(fixtures_dir().join("malformed.pdf"))
            .unwrap_err();
        assert!(matches!(malformed_err, Error::Conversion(_)));

        let zero_err = md
            .convert_bytes(b"", &StreamInfo::with_extension(".pdf"))
            .unwrap_err();
        assert!(matches!(zero_err, Error::Conversion(_)));
    }

    #[test]
    fn pdf_rejects_zip_archives_renamed_to_pdf() {
        let conv = PdfConverter::new();
        let pdf_info = StreamInfo::with_extension(".pdf");
        for sig in [b"PK\x03\x04", b"PK\x05\x06", b"PK\x07\x08"] {
            let mut payload = sig.to_vec();
            payload.extend_from_slice(b"not-a-pdf");
            assert!(!conv.accepts_bytes(&payload, &pdf_info));
            let err = conv
                .convert(&payload, &pdf_info, &ConversionOptions::default())
                .unwrap_err();
            assert!(matches!(err, Error::Conversion(_)));
        }
    }

    #[test]
    fn pdf_limits_enforce_input_page_total_and_output_caps() {
        let single_20 = build_minimal_pdf(&["ABCDEFGHIJKLMNOPQRST"], false);

        // 1. max_input_bytes
        let opts_input = ConversionOptions::default().with_pdf_limits(PdfLimits {
            max_input_bytes: single_20.len() - 1,
            ..PdfLimits::default()
        });
        let err = MarkItFast::with_options(opts_input)
            .convert_bytes(&single_20, &StreamInfo::with_extension(".pdf"))
            .unwrap_err();
        assert!(matches!(err, Error::PdfLimitExceeded(_)));
        assert!(err.is_terminal());

        // 2. max_chars_per_page (exact boundary passes, 1 less fails)
        let opts_page_ok = ConversionOptions::default().with_pdf_limits(PdfLimits {
            max_chars_per_page: 20,
            ..PdfLimits::default()
        });
        let res = MarkItFast::with_options(opts_page_ok)
            .convert_bytes(&single_20, &StreamInfo::with_extension(".pdf"))
            .unwrap();
        assert_eq!(res.markdown, "ABCDEFGHIJKLMNOPQRST");

        let opts_page_fail = ConversionOptions::default().with_pdf_limits(PdfLimits {
            max_chars_per_page: 19,
            ..PdfLimits::default()
        });
        let err = MarkItFast::with_options(opts_page_fail)
            .convert_bytes(&single_20, &StreamInfo::with_extension(".pdf"))
            .unwrap_err();
        assert!(matches!(err, Error::PdfLimitExceeded(_)));

        // 3. Form XObject invoked twice on one page shares the per-page character counter (40 chars).
        let form_40 = build_minimal_pdf(&["ABCDEFGHIJKLMNOPQRST"], true);
        let opts_form_fail = ConversionOptions::default().with_pdf_limits(PdfLimits {
            max_chars_per_page: 25,
            ..PdfLimits::default()
        });
        let err = MarkItFast::with_options(opts_form_fail)
            .convert_bytes(&form_40, &StreamInfo::with_extension(".pdf"))
            .unwrap_err();
        assert!(matches!(err, Error::PdfLimitExceeded(_)));

        // 4. Multi-page: per-page counter resets per page while total counts across all pages.
        let two_pages_10 = build_minimal_pdf(&["AAAAA", "BBBBB"], false);
        let opts_total_ok = ConversionOptions::default().with_pdf_limits(PdfLimits {
            max_chars_per_page: 5,
            max_total_chars: 10,
            ..PdfLimits::default()
        });
        let ok = MarkItFast::with_options(opts_total_ok)
            .convert_bytes(&two_pages_10, &StreamInfo::with_extension(".pdf"))
            .unwrap();
        assert!(ok.markdown.contains("AAAAA"));
        assert!(ok.markdown.contains("BBBBB"));

        let opts_total_fail = ConversionOptions::default().with_pdf_limits(PdfLimits {
            max_chars_per_page: 5,
            max_total_chars: 9,
            ..PdfLimits::default()
        });
        let err = MarkItFast::with_options(opts_total_fail)
            .convert_bytes(&two_pages_10, &StreamInfo::with_extension(".pdf"))
            .unwrap_err();
        assert!(matches!(err, Error::PdfLimitExceeded(_)));

        // 5. max_output_chars
        let opts_out_fail = ConversionOptions::default().with_pdf_limits(PdfLimits {
            max_output_chars: 10,
            ..PdfLimits::default()
        });
        let err = MarkItFast::with_options(opts_out_fail)
            .convert_bytes(&single_20, &StreamInfo::with_extension(".pdf"))
            .unwrap_err();
        assert!(matches!(err, Error::PdfLimitExceeded(_)));
    }

    #[test]
    fn pdf_timeout_and_nesting_depth_limits_are_enforced() {
        let pdf = build_minimal_pdf(&["Hello"], true);

        let opts_timeout = ConversionOptions::default().with_timeout(Duration::ZERO);
        let err = MarkItFast::with_options(opts_timeout)
            .convert_bytes(&pdf, &StreamInfo::with_extension(".pdf"))
            .unwrap_err();
        assert!(matches!(err, Error::Timeout { .. }));

        // Deep chain of 4 nested Form XObjects rejected when max_nesting_depth = 2.
        let mut objects = vec![
            b"<< /Type /Catalog /Pages 2 0 R >>".to_vec(),
            b"<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_vec(),
            b"<< /Type /Page /Parent 2 0 R /MediaBox [0 0 200 200] /Resources << /XObject << /F0 5 0 R >> >> /Contents 4 0 R >>".to_vec(),
            b"<< /Length 6 >>\nstream\n/F0 Do\nendstream".to_vec(),
            b"<< /Type /XObject /Subtype /Form /BBox [0 0 200 200] /Resources << /XObject << /F1 6 0 R >> >> /Length 6 >>\nstream\n/F1 Do\nendstream".to_vec(),
            b"<< /Type /XObject /Subtype /Form /BBox [0 0 200 200] /Resources << /XObject << /F2 7 0 R >> >> /Length 6 >>\nstream\n/F2 Do\nendstream".to_vec(),
            b"<< /Type /XObject /Subtype /Form /BBox [0 0 200 200] /Resources << /XObject << /F3 8 0 R >> >> /Length 6 >>\nstream\n/F3 Do\nendstream".to_vec(),
            b"<< /Type /XObject /Subtype /Form /BBox [0 0 200 200] /Length 0 >>\nstream\n\nendstream".to_vec(),
        ];
        let deep_form_pdf = assemble_pdf(&objects);
        let opts_depth = ConversionOptions {
            max_nesting_depth: 2,
            ..Default::default()
        };
        let err = MarkItFast::with_options(opts_depth)
            .convert_bytes(&deep_form_pdf, &StreamInfo::with_extension(".pdf"))
            .unwrap_err();
        assert!(matches!(err, Error::NestingDepthExceeded { limit: 2 }));

        // Cyclic page tree rejected cleanly without stack overflow.
        objects.clear();
        objects.push(b"<< /Type /Catalog /Pages 2 0 R >>".to_vec());
        objects.push(b"<< /Type /Pages /Kids [2 0 R] /Count 1 >>".to_vec());
        let cyclic_pdf = assemble_pdf(&objects);
        let err = MarkItFast::new()
            .convert_bytes(&cyclic_pdf, &StreamInfo::with_extension(".pdf"))
            .unwrap_err();
        assert!(matches!(err, Error::Conversion(_)));
    }

    #[cfg(feature = "ocr")]
    #[test]
    fn pdf_opt_in_ocr_backend_recognizes_scanned_page() {
        use std::sync::Arc;

        use markitfast_core::converters::pdf::{PdfOcrBackend, ScannedPageImage};

        struct MockOcr;
        impl PdfOcrBackend for MockOcr {
            fn recognize(
                &self,
                image: &ScannedPageImage,
                _language: Option<&str>,
            ) -> markitfast_core::Result<String> {
                assert_eq!(image.page_number, 1);
                assert!(image.width > 0 && image.height > 0);
                Ok("SCANNED PAGE RECOGNIZED BY OCR".to_string())
            }
        }

        let bytes = std::fs::read(fixtures_dir().join("sample_scanned_image.pdf")).unwrap();
        let conv = PdfConverter::with_ocr_backend(Arc::new(MockOcr));
        let res = conv
            .convert(
                &bytes,
                &StreamInfo::with_extension(".pdf"),
                &ConversionOptions::default(),
            )
            .unwrap();
        assert_eq!(res.markdown, "SCANNED PAGE RECOGNIZED BY OCR");
    }
}
